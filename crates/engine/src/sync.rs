//! Simultaneous editing.
//!
//! The server orders every change; a client applies the ordered stream. Three kinds of op:
//!
//! * **Registers** (cells, row, column, sheet property): what an edit changed is found afterwards
//!   by comparing the workbook with the one last synced (so every edit path counts, not only
//!   [`crate::Session::execute`]): one op per changed key holding the *resolved* new content (a
//!   `Style`, not a workbook-local `StyleId`; no calculated values, which every client derives
//!   itself). The last op in server order wins. The ordered stream is run by
//!   [`craft_collab_ot::client::SyncClient`] (shared with the other crafts): an op is transformed
//!   over the entries its author had not seen and over my unconfirmed ops, and the transform
//!   (`sync_xform.rs`) drops the register writes that lose to a later one.
//! * **Lines** (insert/delete rows or columns): the command is replayed by every client (the
//!   formulas of the whole workbook are rewritten by the same code), and the unconfirmed local ops
//!   are transformed over it (and it over them): see `sync_xform.rs`.
//! * **Sheet names in formulas** travel as room ids (`'#12'!A1`), so a rename never races with a
//!   formula written meanwhile: the receiver turns the ids back into the names it has.
//! * **Sheet list** (add, delete, move): by sheet id and an anchor sheet, never by index. The
//!   order is rebuilt from the confirmed order plus the unconfirmed sheet ops, so two people
//!   adding after the same sheet end in the same order. A sheet's own cells follow as registers.
//! * **Defined names** are registers keyed by scope (a sheet id, 0 for the workbook) and the
//!   name in lower case ([`Op::Name`]); their formulas follow line edits as the replay moves
//!   them. Renaming a name is removing the old key and putting the new one: a change someone
//!   made to the old one meanwhile puts it back (no edit is lost). A sheet's names go with it.
//! * **Table names** are unique in the workbook: two tables given one name at once (made or
//!   renamed), the one the server puts later becomes `Name_2`. A formula its author wrote with
//!   the old name meanwhile (not yet confirmed) follows it to `Name_2`: the rename carries the
//!   name it gave up, and the transform rewrites the author's formulas over it (a bare name too,
//!   even where a defined name of that name stands in front of the table). A table may share its
//!   name with a defined name, as a rename alone allows (the defined name wins).
//! * **Workbook settings** (properties, calculation, structure lock, theme, custom lists) are
//!   registers by slot ([`BookProp`]); named cell styles are registers by name. With iterative
//!   calculation on, a circular reference starts from the value it shows, so its value depends on
//!   how often each client worked it out (as in Excel): it is the one value that may differ.
//!
//! Other structural commands (move columns, insert cells, sort, paste…) travel as the cell
//! registers they changed: they converge, but formulas elsewhere that point into the moved cells
//! are not rewritten in a concurrent edit. Objects (tables, charts, merges…) are in
//! [`crate::sync_obj`]. Someone who comes midway opens the saved copy with its meta
//! ([`DocState::sync_snapshot`], [`DocState::sync_join`]): the line ids, object keys and anchors
//! a file does not hold. Not here yet: an undo that leaves other people's cells alone; snapshot
//! undo restores whole workbooks, so `edit.undo`/`edit.redo` are off in sync mode.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use craft_collab_ot::client::{Batch, Entry, SyncClient};

use gridcraft_core::{CellRef, MAX_COLS, MAX_ROWS, RangeRef, Value};
use gridcraft_formula::adjust::{Axis, Edit};
use gridcraft_model::{
    CalcMode, CalcSettings, Cell, Color, DefinedName, DocProps, Formula, LineInfo, PasswordHash, PrintSettings, Sheet, SheetProtection, Style, Theme, Visibility,
    Workbook,
};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::DocState;
use crate::sync_anchor::{self, Anchors};
use crate::sync_ids::{self, LineIds, PENDING, Stamp};
use crate::sync_obj::{self, Keys, ObjEdit, ObjKind};
use crate::sync_pack as pack;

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
    /// The print area: a range of the sheet, so line edits move it (see [`crate::sync_xform`]).
    PrintArea(Option<RangeRef>),
    /// The rest of the page setup (titles, margins, breaks, header and footer): no line edit moves it.
    Print(Box<PrintSettings>),
    Protection(Option<Box<SheetProtection>>),
}

impl SheetProp {
    pub(crate) fn slot(&self) -> u8 {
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
            SheetProp::PrintArea(_) => 11,
            SheetProp::Print(_) => 12,
            SheetProp::Protection(_) => 13,
        }
    }
    pub(crate) fn read(sh: &Sheet) -> Vec<SheetProp> {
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
            SheetProp::PrintArea(sh.print.print_area),
            SheetProp::Print(Box::new(PrintSettings { print_area: None, ..sh.print.clone() })),
            SheetProp::Protection(sh.protection.clone().map(Box::new)),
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
            SheetProp::PrintArea(v) => sh.print.print_area = *v,
            SheetProp::Print(v) => sh.print = PrintSettings { print_area: sh.print.print_area, ..(**v).clone() },
            SheetProp::Protection(v) => sh.protection = v.as_deref().cloned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum Op {
    /// Cell writes of one sheet, one entry per cell (row, column, content; `None` clears it).
    /// Formulas name sheets by id (see [`to_wire_text`]).
    Cells {
        s: SheetId,
        items: Vec<(u32, u32, Option<WireCell>)>,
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
    /// Insert (or delete) `count` rows (or columns) at `at`. A delete may leave `holes` standing:
    /// `(offset, len)` runs inside `at..at + count` that were inserted by someone else meanwhile
    /// and stay (the lines are removed as if the new ones were not there, and the new ones are
    /// put back at `at`: ranges that ended in the deleted lines end before them).
    Lines {
        s: SheetId,
        rows: bool,
        at: u32,
        count: u32,
        insert: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        holes: Vec<(u32, u32)>,
        /// The ids of the lines (see [`crate::sync_ids`]), as the author saw them.
        #[serde(default, skip_serializing_if = "LineRef::is_empty")]
        ids: LineRef,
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
    /// An object of the sheet (see [`crate::sync_obj`]).
    Obj {
        s: SheetId,
        kind: ObjKind,
        #[serde(with = "crate::sync_wire::id")]
        key: u64,
        edit: ObjEdit,
    },
    /// A defined name: `scope` is the sheet of a sheet-level name (0: the workbook), `key` the name
    /// in lower case (names are told apart without case); `def: None` removes it. A register:
    /// renaming a name is removing the old one and putting the new one.
    Name {
        scope: SheetId,
        key: String,
        def: Option<WireName>,
    },
    /// A workbook setting.
    Book {
        p: BookProp,
    },
    /// A named cell style (Home › Cell Styles), keyed by its name in lower case; `def: None`
    /// removes it.
    CellStyle {
        key: String,
        def: Option<(String, Style)>,
    },
}

/// A workbook-level setting (shared by everyone; the last write wins). The active sheet and the
/// parts a file brings that no command changes (macros, the date system, kept parts) never travel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum BookProp {
    Props(Box<DocProps>),
    Calc(Box<CalcSettings>),
    /// Whether the sheet list is locked, and the password hash that unlocks it.
    Structure(bool, Option<PasswordHash>),
    Theme(Box<Theme>),
    CustomLists(Vec<Vec<String>>),
}

impl BookProp {
    pub(crate) fn slot(&self) -> u8 {
        match self {
            BookProp::Props(_) => 0,
            BookProp::Calc(_) => 1,
            BookProp::Structure(..) => 2,
            BookProp::Theme(_) => 3,
            BookProp::CustomLists(_) => 4,
        }
    }
    /// The settings that differ between `old` and `new`, as `new` has them.
    fn changed(old: &Workbook, new: &Workbook) -> Vec<BookProp> {
        let mut out = Vec::new();
        if old.props != new.props {
            out.push(BookProp::Props(Box::new(new.props.clone())));
        }
        if old.calc != new.calc {
            out.push(BookProp::Calc(Box::new(new.calc.clone())));
        }
        if (old.protected_structure, &old.structure_password) != (new.protected_structure, &new.structure_password) {
            out.push(BookProp::Structure(new.protected_structure, new.structure_password.clone()));
        }
        if old.theme != new.theme {
            out.push(BookProp::Theme(Box::new(new.theme.clone())));
        }
        if old.custom_lists != new.custom_lists {
            out.push(BookProp::CustomLists(new.custom_lists.clone()));
        }
        out
    }
    fn write(&self, wb: &mut Workbook) {
        match self {
            BookProp::Props(v) => wb.props = (**v).clone(),
            BookProp::Calc(v) => wb.calc = (**v).clone(),
            BookProp::Structure(on, pw) => {
                wb.protected_structure = *on;
                wb.structure_password = pw.clone();
            }
            BookProp::Theme(v) => wb.theme = (**v).clone(),
            BookProp::CustomLists(v) => wb.custom_lists = v.clone(),
        }
    }
}

/// A defined name as it travels: its formula names sheets by id (see [`to_wire_text`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WireName {
    pub name: String,
    pub formula: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hidden: bool,
}

/// What a line edit carries of the line ids: an insert the id of its first new line and of the
/// line the author saw just after it; a delete the runs of ids it removes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LineRef {
    // (Line ids travel as text: see [`crate::sync_wire`].)
    #[serde(with = "crate::sync_wire::id")]
    pub base: u64,
    #[serde(with = "crate::sync_wire::id")]
    pub before: u64,
    /// The line the author saw just before the new ones (0: none).
    #[serde(with = "crate::sync_wire::id")]
    pub after: u64,
    #[serde(with = "crate::sync_wire::id_pairs")]
    pub del: Vec<(u64, u32)>,
    /// The author (the first id of their lease), the last server order they had seen, and their
    /// own count of edits: what a range end on a deleted line needs to tell a line put in by
    /// someone who saw it go from one put in by someone who did not (see [`LineIds::resolve`]).
    #[serde(default, skip_serializing_if = "is_zero")]
    pub by: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub seen: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub n: u64,
}

fn is_zero(v: &u64) -> bool {
    *v == 0
}

impl LineRef {
    fn is_empty(&self) -> bool {
        self.base == 0 && self.before == 0 && self.after == 0 && self.del.is_empty()
    }

    /// The edit as the id lists record it, ordered `rev` by the server ([`PENDING`] + `n` while
    /// it is mine and not confirmed).
    pub(crate) fn stamp(&self, rev: u64) -> Stamp {
        Stamp { by: self.by, seen: self.seen, n: self.n, rev }
    }
}

impl Op {
    fn is_list(&self) -> bool {
        matches!(self, Op::SheetAdd { .. } | Op::SheetDelete { .. } | Op::SheetMove { .. })
    }
}

/// The name a sheet id has inside a wire formula (a name no sheet can be given by hand: a
/// leading `#` is allowed in a sheet name, but a formula the receiver reads back only treats it
/// as an id when it is all digits).
pub(crate) fn host_name(id: SheetId) -> String {
    format!("#{id}")
}

/// The name after `name` in Excel's way of naming a copy: `Name (2)`, `Name (3)`... (a name that
/// already ends in ` (k)` goes on to `k + 1`), shortened so it fits in 31 characters.
pub(crate) fn next_sheet_name(name: &str) -> String {
    // The number stays in u32 and starts at 2 again past it, so the name always changes.
    let (base, k) = match name.strip_suffix(')').and_then(|x| x.rsplit_once(" (")) {
        Some((b, d)) if !d.is_empty() && d.bytes().all(|c| c.is_ascii_digit()) => {
            (b, d.parse::<u32>().ok().and_then(|k| k.checked_add(1)).filter(|k| *k >= 2).unwrap_or(2))
        }
        _ => (name, 2),
    };
    let suffix = format!(" ({k})");
    let keep = 31usize.saturating_sub(suffix.chars().count());
    format!("{}{suffix}", base.chars().take(keep).collect::<String>().trim_end())
}

/// `name`, or the first name after it no sheet of `wb` but `own` has (see [`next_sheet_name`]).
/// The names tried are bounded: past them the sheet's id makes the name.
pub(crate) fn free_sheet_name(wb: &Workbook, own: SheetId, name: &str) -> String {
    let names: Vec<(SheetId, &str)> = wb.sheets.iter().map(|x| (x.sync_id, x.name.as_str())).collect();
    free_name_among(&names, own, name)
}

/// [`free_sheet_name`] among the sheets `names` (id, name).
fn free_name_among(names: &[(SheetId, &str)], own: SheetId, name: &str) -> String {
    let taken = |n: &str| names.iter().any(|x| x.0 != own && x.1.eq_ignore_ascii_case(n));
    let mut next = name.to_string();
    for _ in 0..=names.len() {
        if !taken(&next) {
            return next;
        }
        next = next_sheet_name(&next);
    }
    let suffix = format!(" ({own})");
    let keep = 31usize.saturating_sub(suffix.chars().count());
    format!("{}{suffix}", name.chars().take(keep).collect::<String>().trim_end())
}

#[derive(Clone, Debug)]
pub struct SyncState {
    /// The ordered-stream client: unconfirmed batches and the transform material.
    pub(crate) client: SyncClient<Op>,
    /// The server's state as of the last entry applied: what a saved copy is made from.
    confirmed: Box<DocState>,
    /// The local workbook as of the last diff: the base of the next one.
    pub(crate) last: Arc<Workbook>,
    /// Structural ops the commands that just ran report (see [`DocState::sync_log_lines`]).
    struct_log: Vec<Op>,
    /// The ids this client may hand out (its leased ranges), for sheets, objects and line edits.
    pub(crate) next_id: Lease,
    /// Who I am in the line edits I make: the first id of my lease.
    by: u64,
    /// Keys of the objects of the local workbook and of the confirmed one.
    pub(crate) keys: Keys,
    pub(crate) ckeys: Keys,
    /// The line ids of the local workbook and of the confirmed one.
    pub(crate) lids: Lids,
    pub(crate) clids: Lids,
    /// The line ids the range objects stand on, local and confirmed.
    pub(crate) anchors: Anchors,
    pub(crate) canchors: Anchors,
    /// What the idle resync had to change (it should find nothing: tests check it).
    healed: Vec<String>,
    /// The (limit, revision, my edit count) the held-back check last looked at (see
    /// [`DocState::sync_take_local`]); `None` when a batch was taken back.
    pub(crate) old_looked: Option<(u64, u64, u64)>,
    /// Since the last idle moment, sheets were added, moved or renamed or names changed: the
    /// values are worked out again at the next one.
    names_moved: bool,
    /// What the person should be told (status bar): taken with [`DocState::sync_take_notices`].
    notices: Vec<String>,
    /// Edits of others turned down by [`crate::sync_check`]: taken with [`DocState::sync_take_rejected`].
    rejected: Vec<String>,
    /// The line edits of others the last [`DocState::sync_apply`] made here, in order: the sheet
    /// (by its name then) and the edit, as formulas see it (see [`DocState::sync_line_edits`]).
    line_edits: Vec<(String, Edit)>,
    /// The server order of the last line edit this side has (the order it joined at for the ones
    /// before): see [`DocState::sync_line_rev`].
    line_rev: u64,
    /// My own edits to take back, newest last (see [`DocState::sync_undo_take`]), and the ones taken back.
    hist: Vec<Arc<Step>>,
    hist_redo: Vec<Arc<Step>>,
    /// What takes back the edit the last collect found (the command that ran takes it), and what
    /// an undo or redo running now records it as.
    last_inv: Option<Inverse>,
    /// An undo (`true`) or redo running now, and the name of the step it takes.
    replaying: Option<(bool, String)>,
    /// The ops of my edits collected while a command runs, held back from the client until the
    /// command stands (see [`DocState::sync_point`]); `None` outside commands.
    held: Option<Vec<Vec<Op>>>,
    /// Ids a command turned down for want of them needed past my leases (see
    /// [`DocState::sync_ids_wanted`]). Every lease that comes takes its size off, asked for this
    /// or not: an id is an id.
    wanted: u64,
    /// The keys of the objects as an undo or redo left them (the edit that sends it gives some
    /// others).
    applied: Option<Keys>,
    /// My edits are counted (`edits`); `sent` were in the batch on its way, `acked` are ordered.
    /// `split`: the batch on its way left some of them behind (see [`DocState::sync_set_send_cap`]),
    /// so its order confirms none for sure.
    edits: u64,
    sent: u64,
    acked: u64,
    split: bool,
    /// A batch of mine is on its way (the client's own flag, kept here so the frame-by-frame
    /// [`DocState::sync_take_local`] can tell without copying the batch).
    pub(crate) out: bool,
    /// The most ops and JSON bytes in one batch (the server turns a larger one down); no ops holds
    /// my edits back.
    send_cap: (usize, usize),
    /// The server's floor as last told, how far behind it the id lists keep dead lines (see
    /// [`DocState::sync_gc`]), and the order they were last cleared up to.
    pub(crate) floor: u64,
    pub(crate) gc_window: u64,
    gc_floor: u64,
    /// Why my edits can not go out but by a resync (see [`DocState::sync_take_resync`]).
    resync: Option<String>,
}

/// One undo (or redo) step: the ops that take back one command of mine, in the local model's
/// places of now (each edit of others that comes in is transformed into them).
#[derive(Clone, Debug)]
pub(crate) struct Step {
    inv: Vec<Op>,
    /// The edit the step takes back (see `SyncState::edits`): it is unconfirmed while above `acked`.
    edit: u64,
    /// The command changed nothing (taking it back says nothing either).
    quiet: bool,
    /// The name of the command, as the undo list shows it.
    label: String,
}

impl Step {
    /// The ops that take the step back (see [`DocState::sync_undo_take`]).
    pub(crate) fn ops(&self) -> &[Op] {
        &self.inv
    }
}

/// What takes back an edit: the ops (line edits among them run as commands do), or none (the
/// history starts again).
#[derive(Clone, Debug)]
enum Inverse {
    Ops(Vec<Op>),
    None,
}

impl Inverse {
    /// What takes back `self`'s edit and then the edit `earlier` took back (one command
    /// collected more than once).
    fn then(self, earlier: Option<Inverse>) -> Inverse {
        match (self, earlier) {
            (Inverse::Ops(mut n), Some(Inverse::Ops(o))) => {
                n.extend(o);
                Inverse::Ops(n)
            }
            (n @ Inverse::Ops(_), None) => n,
            _ => Inverse::None,
        }
    }
}

/// What takes `now` back to `then`: the line edits `lines` (each turned round, last first),
/// then the changes from there (objects it brings back get keys of their own: see
/// [`UNDO_KEYS`]). `keys` are those of `now`.
fn inverse_of(now: &Arc<Workbook>, lines: &[Op], then: &Workbook, keys: &Keys, then_keys: &Keys) -> Inverse {
    let here = sheet_ids(now);
    let mut keys: Keys = keys.iter().filter(|((sh, _), _)| here.contains(sh)).map(|(k, v)| (*k, v.clone())).collect();
    let mut back = Vec::new();
    for op in lines.iter().rev() {
        let Op::Lines { s, rows, at, count, insert, holes, .. } = op else { continue };
        if !holes.is_empty() {
            return Inverse::None;
        }
        back.push(Op::Lines { s: *s, rows: *rows, at: *at, count: *count, insert: !*insert, holes: Vec::new(), ids: LineRef::default() });
    }
    let mut renum = Vec::new();
    let mut scratch = Lease::new(UNDO_KEYS, 1 << 32);
    let regs = if back.is_empty() {
        diff_objects(now, then, &mut keys, &mut scratch, &mut renum)
    } else {
        let mut probe = DocState::new((**now).clone(), None, String::new());
        let none = HashSet::new();
        apply_to_doc(&mut probe, &back, &mut keys, None, None, &mut sync_obj::Gate::new(sync_obj::GateMode::Off, &none, None), false, 0);
        diff_objects(&probe.wb, then, &mut keys, &mut scratch, &mut renum)
    };
    // (A sheet my edit deleted comes back under its old id here; the undo gives it a new one:
    // see [`DocState::sync_apply_inverse`]. New numbers objects that come back take here are
    // local: the edit that brings them back gives them leased ones.)
    let mut regs = replacements(regs, UNDO_KEYS);
    // An object my edit removed comes back under its key (the steps below name it so).
    let mut was: HashMap<(SheetId, ObjKind, u64), u64> = HashMap::new();
    for (sk, ks) in &keys {
        if let Some(old) = then_keys.get(sk).filter(|o| o.len() == ks.len()) {
            was.extend(ks.iter().zip(old).filter(|(k, _)| **k >= UNDO_KEYS).map(|(k, o)| ((sk.0, sk.1, *k), *o)));
        }
    }
    for op in &mut regs {
        if let Op::Obj { s, kind, key, .. } = op
            && let Some(k) = was.get(&(*s, *kind, *key))
        {
            *key = *k;
        }
    }
    back.extend(regs);
    Inverse::Ops(back)
}

/// Pairs (in order) each object a diff removes with a new one of the same kind it puts in, as
/// the object changed (an object without an id or a cell is not matched otherwise): so an undo
/// puts the old one back in its place, and one changed or removed by someone else since stays
/// theirs. New objects are the ones with keys from `fresh` on.
fn replacements(ops: Vec<Op>, fresh: u64) -> Vec<Op> {
    let mut dels: HashMap<(SheetId, ObjKind), std::collections::VecDeque<u64>> = HashMap::new();
    for op in &ops {
        if let Op::Obj { s, kind, key, edit: ObjEdit::Del } = op {
            dels.entry((*s, *kind)).or_default().push_back(*key);
        }
    }
    let mut out = Vec::with_capacity(ops.len());
    let mut paired = HashSet::new();
    for op in ops {
        match op {
            Op::Obj { s, kind, key, edit: ObjEdit::Put { item, props: None, ends, sizes } } if key >= fresh => {
                match dels.get_mut(&(s, kind)).and_then(|d| d.pop_front()) {
                    Some(old) => {
                        paired.insert((s, kind, old));
                        out.push(Op::Obj { s, kind, key: old, edit: ObjEdit::Put { item, props: None, ends, sizes } });
                    }
                    None => out.push(Op::Obj { s, kind, key, edit: ObjEdit::Put { item, props: None, ends, sizes } }),
                }
            }
            op => out.push(op),
        }
    }
    out.retain(|o| !matches!(o, Op::Obj { s, kind, key, edit: ObjEdit::Del } if paired.contains(&(*s, *kind, *key))));
    out
}

/// The keys an edit of mine gave objects it changed (one removed and one new of a kind, see
/// [`replacements`]), put in the steps of the undo history that name them.
fn follow_keys(st: &mut SyncState, ops: &[Op], fresh: u64) {
    let mut moved: HashMap<(SheetId, ObjKind), (Vec<u64>, Vec<u64>)> = HashMap::new();
    for op in ops {
        match op {
            Op::Obj { s, kind, key, edit: ObjEdit::Del } => moved.entry((*s, *kind)).or_default().0.push(*key),
            Op::Obj { s, kind, key, edit: ObjEdit::Put { props: None, .. } } if *key >= fresh && *key < UNDO_KEYS => {
                moved.entry((*s, *kind)).or_default().1.push(*key)
            }
            _ => {}
        }
    }
    let alias: HashMap<(SheetId, ObjKind, u64), u64> =
        moved.into_iter().filter(|(_, (d, p))| d.len() == 1 && p.len() == 1).map(|((s, k), (d, p))| ((s, k, d[0]), p[0])).collect();
    rename_keys(st, &alias);
}

/// Puts the keys `alias` gives in the steps of the undo history.
fn rename_keys(st: &mut SyncState, alias: &HashMap<(SheetId, ObjKind, u64), u64>) {
    if alias.is_empty() {
        return;
    }
    let hit = |op: &Op| matches!(op, Op::Obj { s, kind, key, .. } if alias.contains_key(&(*s, *kind, *key)));
    // (Only the steps it changes are written: a step a command's point holds is copied then.)
    for step in st.hist.iter_mut().chain(st.hist_redo.iter_mut()).filter(|x| x.inv.iter().any(hit)) {
        for op in &mut Arc::make_mut(step).inv {
            if let Op::Obj { s, kind, key, .. } = op
                && let Some(k) = alias.get(&(*s, *kind, *key))
            {
                *key = *k;
            }
        }
    }
}

/// Puts the sheet id `to` for `from` in the steps of the undo history: where they name the
/// sheet, and in the formulas they carry (which name sheets by id, see [`to_wire_text`]).
fn rename_sheet(st: &mut SyncState, from: SheetId, to: SheetId) {
    let id = |s: &mut SheetId| {
        if *s == from {
            *s = to;
        }
    };
    let (old, new) = (host_name(from), host_name(to));
    let text = |t: &str| -> String {
        if !t.contains(&old) {
            return t.to_string();
        }
        let Ok(e) = gridcraft_formula::parse(t) else { return t.to_string() };
        gridcraft_formula::print(&map_sheet_names(e, &|n| (n == old).then(|| new.clone())))
    };
    // (Only the steps that name the sheet, by id or by name, are written: one a command's point
    // holds is copied then.)
    let named = |op: &Op| match op {
        Op::Cells { s, items } => *s == from || items.iter().any(|(_, _, c)| c.as_ref().and_then(|c| c.formula.as_ref()).is_some_and(|f| f.text.contains(&old))),
        Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } | Op::Lines { s, .. } | Op::SheetDelete { id: s } => *s == from,
        Op::SheetAdd { id: s, after, .. } | Op::SheetMove { id: s, after } => *s == from || *after == Some(from),
        Op::Obj { s, edit, .. } => *s == from || matches!(edit, ObjEdit::Put { item, .. } if json_has(item, &old)),
        Op::Name { scope, def, .. } => *scope == from || def.as_ref().is_some_and(|d| d.formula.contains(&old)),
        Op::Book { .. } | Op::CellStyle { .. } => false,
    };
    for step in st.hist.iter_mut().chain(st.hist_redo.iter_mut()).filter(|x| x.inv.iter().any(named)) {
        for op in &mut Arc::make_mut(step).inv {
            match op {
                Op::Cells { s, items } => {
                    id(s);
                    for f in items.iter_mut().filter_map(|(_, _, c)| c.as_mut()?.formula.as_mut()) {
                        f.text = text(&f.text);
                    }
                }
                Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } | Op::Lines { s, .. } | Op::SheetDelete { id: s } => id(s),
                Op::SheetAdd { id: s, after, .. } | Op::SheetMove { id: s, after } => {
                    id(s);
                    if let Some(a) = after {
                        id(a);
                    }
                }
                Op::Obj { s, kind, edit, .. } => {
                    id(s);
                    if let ObjEdit::Put { item, .. } = edit {
                        sync_obj::map_wire_texts(*kind, item, &text);
                    }
                }
                Op::Name { scope, def, .. } => {
                    id(scope);
                    if let Some(d) = def {
                        d.formula = text(&d.formula);
                    }
                }
                Op::Book { .. } | Op::CellStyle { .. } => {}
            }
        }
    }
}

/// Whether a string in `v` (a key or a value) holds `text`.
fn json_has(v: &Json, text: &str) -> bool {
    match v {
        Json::String(x) => x.contains(text),
        Json::Array(a) => a.iter().any(|x| json_has(x, text)),
        Json::Object(o) => o.iter().any(|(k, x)| k.contains(text) || json_has(x, text)),
        _ => false,
    }
}

/// The keys of objects an undo step brings back, apart from the leased ones (which count up from
/// low ids) and the initial ones (top bit set): they never reach the room.
const UNDO_KEYS: u64 = 1 << 62;

/// Told when an undo finds every change of its step changed again by others: nothing is taken back.
pub const UNDO_NOTHING: &str = "되돌릴 편집을 다른 사람이 이미 바꿔 되돌리지 않았습니다";

/// What a saved copy needs besides its file for its reader to edit along: the confirmed line
/// ids, object keys and anchors (and the objects' own numbers, which a file numbers again). Lists
/// in a fixed order, so one state gives one text.
#[derive(Serialize, Deserialize)]
struct Meta {
    v: u32,
    /// (As text: the stand-in sheet's id is `u64::MAX`, which JavaScript would round.)
    #[serde(with = "crate::sync_wire::ids")]
    sheets: Vec<SheetId>,
    lids: Vec<(SheetId, bool, LineIds)>,
    /// Packed ([`pack::Ids`], [`pack::Recs`], [`pack::Texts`]; the starting keys told by their place).
    keys: Vec<(SheetId, ObjKind, String)>,
    ids: Vec<(SheetId, ObjKind, String)>,
    /// The anchors of each list's objects.
    recs: Vec<(SheetId, ObjKind, String)>,
    order: Vec<(SheetId, ObjKind, String)>,
    /// The stacking keys of the charts, pictures and shapes, in list order (the file has none).
    zs: Vec<(SheetId, ObjKind, String)>,
}

/// What a saved copy's meta may hold, read alone (it comes from whoever saved it): ids below
/// [`crate::sync_check::MAX_ID`] (object keys worked out from the sheet have the top bit), each sheet
/// once, anchors whose series fields are ones a chart has and whose offsets are numbers. Checked
/// before the meta touches the workbook, on the lists unpacked (`lists`: the keys, ids and order).
fn check_meta(m: &Meta, lists: &[&[((SheetId, ObjKind), Vec<u64>)]], recs: &[(SheetId, ObjKind, u64, &sync_anchor::Rec)]) -> Result<(), String> {
    use crate::sync_check::{MAX_ID, MAX_RANGES};
    let sheet = |s: SheetId| if s == FALLBACK || (s != 0 && s < MAX_ID) { Ok(()) } else { Err(format!("bad sheet id {s}")) };
    let key = |k: u64| if k >> 63 == 1 || k < MAX_ID { Ok(()) } else { Err(format!("bad object key {k}")) };
    let mut seen = HashSet::new();
    for s in &m.sheets {
        sheet(*s)?;
        if !seen.insert(*s) {
            return Err(format!("sheet {s} twice"));
        }
    }
    for (s, _, l) in &m.lids {
        sheet(*s)?;
        if l.top_leased() >= MAX_ID {
            return Err("line ids of a lease out of range".into());
        }
    }
    for ((s, _), list) in lists.iter().flat_map(|l| l.iter()) {
        sheet(*s)?;
        list.iter().try_for_each(|k| key(*k))?;
    }
    for (s, kind, k, r) in recs {
        sheet(*s)?;
        key(*k)?;
        // A hidden object comes back as it is held (its ranges are worked out again from the
        // ids, its other fields are not): checked as an op's item is (security review 12-04 S4).
        if let Some(h) = &r.hidden {
            crate::sync_check::obj_item(*kind, h)?;
        }
        if r.parts.len() > MAX_RANGES || r.series.len() > 4 * MAX_RANGES {
            return Err("an object anchor with too many ranges".into());
        }
        if r.series.iter().any(|x| x.field >= sync_anchor::SERIES_FIELDS.len() || x.series >= MAX_RANGES) {
            return Err("a chart series reference out of range".into());
        }
        if r.float.is_some_and(|(dx, dy, _)| !dx.is_finite() || !dy.is_finite()) {
            return Err("a floating object's offset that is not a number".into());
        }
    }
    m.zs.iter().try_for_each(|(s, _, _)| sheet(*s))
}

/// The largest leased id a saved copy's meta uses (see [`DocState::sync_max_id`]), read through
/// [`Meta`] so a change of its form is a change here too; `None` when it is not a meta this reads.
/// Ids past the ones leases give are left out (the meta is turned down when joined, and a lease
/// asked for above them would be refused again and again); keys with the top bit are worked out
/// from the sheet, not leased.
pub(crate) fn meta_top_id(meta: &str) -> Option<u64> {
    use crate::sync_check::MAX_ID;
    let m: Meta = serde_json::from_str(meta).ok().filter(|m: &Meta| u64::from(m.v) == META_VERSION)?;
    let mut top = m.sheets.iter().copied().filter(|s| *s < MAX_ID).max().unwrap_or(0);
    for (s, kind, t) in m.keys.iter().chain(&m.order) {
        if let Ok(ids) = pack::Ids::unpack(t, Some(&pack::Start::new(*s, *kind, 0))) {
            top = ids.0.into_iter().filter(|k| k >> 63 == 0 && *k < MAX_ID).fold(top, u64::max);
        }
    }
    // A leased insert's line ids are `1 << 63 | id << 22 | i`, and each run records who put it in
    // and deleted it with their own count.
    for (_, _, l) in &m.lids {
        top = Some(l.top_leased()).filter(|v| *v < MAX_ID).map_or(top, |v| top.max(v));
    }
    Some(top)
}

/// The meta's form: 2 has the line ids, object ids and anchors packed ([`LineIds::pack`],
/// [`pack`]).
const META_VERSION: u64 = 2;

fn kind_rank(k: ObjKind) -> usize {
    sync_obj::ALL.iter().position(|x| *x == k).unwrap_or(usize::MAX)
}

/// Told to the person whose merge lost to one the server ordered first.
pub const MERGE_DROPPED: &str = "다른 사람이 먼저 병합한 영역과 겹쳐 병합하지 않았습니다";

/// Told to the person whose value went off the end of the sheet: someone put a line in before
/// it at the same time.
pub const PUSHED_OFF: &str = "다른 사람이 동시에 줄을 넣어 시트 끝의 값이 시트 밖으로 밀려 빠졌습니다";

/// Told to the person whose command needed more edit ids than were left: it was not done (the
/// host is asking for more).
pub const IDS_SHORT: &str = "편집 번호를 더 받는 중이라 하지 않았습니다. 잠시 뒤 다시 해 주세요";

/// Told to the person whose command needed more edit ids than [`WANTED_MAX`] past my leases: it
/// was not done, and no more are asked for it.
pub const IDS_TOO_MANY: &str = "편집이 너무 커서 하지 않았습니다. 더 작게 나눠서 해 주세요";

/// The most ids asked for on behalf of one command turned down (a quarter of the server's
/// default share per person, 4,194,304): a larger one would spend the share, and the person's
/// editing with it, on a command that may never fit.
pub const WANTED_MAX: u64 = 1 << 20;

/// My side of the sync state before a command (see [`DocState::sync_point`]).
pub(crate) struct SyncPoint(Box<Point>);

/// The fields of [`SyncState`] a command may change (see [`DocState::sync_point`]).
struct Point {
    last: Arc<Workbook>,
    struct_log: Vec<Op>,
    next_id: Lease,
    keys: Keys,
    lids: Lids,
    anchors: Anchors,
    healed: Vec<String>,
    old_looked: Option<(u64, u64, u64)>,
    names_moved: bool,
    notices: Vec<String>,
    rejected: Vec<String>,
    hist: Vec<Arc<Step>>,
    hist_redo: Vec<Arc<Step>>,
    last_inv: Option<Inverse>,
    replaying: Option<(bool, String)>,
    applied: Option<Keys>,
    edits: u64,
    sent: u64,
    acked: u64,
    split: bool,
    out: bool,
    send_cap: (usize, usize),
    floor: u64,
    gc_window: u64,
    gc_floor: u64,
    resync: Option<String>,
    wanted: u64,
    /// What the room's side was (see [`room_mark`]).
    #[cfg(debug_assertions)]
    mark: RoomMark,
}

/// Signs that the room's side of the sync state changed (debug builds check a command left it).
#[cfg(debug_assertions)]
type RoomMark = (u64, usize, bool, usize, usize, usize, usize);

#[cfg(debug_assertions)]
fn room_mark(st: &SyncState) -> RoomMark {
    let anchors = st.canchors.recs.len() + st.canchors.order.len();
    (st.client.rev(), st.client.buffered().len(), st.client.has_pending(), st.ckeys.len(), st.clids.len(), anchors, Arc::as_ptr(&st.confirmed.wb) as usize)
}

/// How often the ids and the positions disagreed (the tests assert it stays 0).
pub(crate) static ID_MISMATCHES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
#[cfg(test)]
thread_local! {
    pub(crate) static ID_MISMATCH_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Line edits a model could not take in (left out, or their command failed).
    pub(crate) static LINES_DROPPED_HERE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Runs the id lists dropped in [`DocState::sync_gc`].
    pub(crate) static GC_DROPPED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// Ops [`DocState::sync_take_local`] sized to make a batch.
    pub(crate) static OPS_SIZED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The next edit recorded (with something to record) cannot be taken back.
    pub(crate) static NO_INVERSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Totals for the tests to report: resync heals and id list alignments.
pub(crate) static HEALS_TOTAL: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// How many times the idle resync found the same objects listed in another order (must stay 0).
/// How many times the objects came out different when worked out again on the id lists with nothing pending (must stay 0).
pub(crate) static RESOLVED_AGAIN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(crate) static ORDER_ALIGNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);


/// The line ids of each sheet's rows (`true`) and columns.
pub(crate) type Lids = HashMap<(SheetId, bool), LineIds>;

pub(crate) fn lids_for(l: &mut Lids, s: SheetId, rows: bool) -> &mut LineIds {
    l.entry((s, rows)).or_insert_with(|| LineIds::new(sync_ids::initial_id(s, rows, 0)))
}

/// The id lease of a line insert: ids `base..` for its lines (one `next_id` per insert).
pub(crate) fn new_line_base(next_id: &mut Lease) -> u64 {
    (1u64 << 63) | (next_id.take() << 22)
}

/// The ids a client hands out: the range in use, then the ones the host leased for later (each
/// above the last, so the ids also count my edits in order: see [`sync_ids::Stamp`]).
#[derive(Clone, Debug)]
pub(crate) struct Lease {
    next: u64,
    end: u64,
    later: std::collections::VecDeque<(u64, u64)>,
    /// An id past every leased range was handed out (see [`Self::take`]).
    pub(crate) over: bool,
    /// How many were.
    pub(crate) past: u64,
}

impl Lease {
    pub(crate) fn new(from: u64, count: u64) -> Self {
        let from = from.max(1);
        Lease { next: from, end: from.saturating_add(count), later: Default::default(), over: false, past: 0 }
    }

    /// The next id to hand out (moving on to the next range when this one is used up).
    pub(crate) fn peek(&mut self) -> u64 {
        if self.next >= self.end
            && let Some((from, end)) = self.later.pop_front()
        {
            (self.next, self.end) = (from, end);
        }
        self.next
    }

    /// Hands out an id. Past every leased range it goes on counting (ids another client may
    /// hand out too) and says so (`over`): the host asks for more before that (see
    /// [`DocState::sync_ids_left`]), but one command may take more than are left; what it made
    /// does not go out (see [`DocState::sync_take_local`]).
    pub(crate) fn take(&mut self) -> u64 {
        let k = self.peek();
        if k >= self.end {
            self.over = true;
            self.past += 1;
        }
        self.next += 1;
        k
    }

    fn left(&self) -> u64 {
        self.end.saturating_sub(self.next) + self.later.iter().map(|(f, e)| e - f).sum::<u64>()
    }

    /// Adds a range for later; a range at or below the ids handed out or leased is turned down.
    fn add(&mut self, from: u64, count: u64) -> bool {
        let top = self.later.back().map_or(self.end.max(self.next), |x| x.1);
        if count == 0 || from < top || from.checked_add(count).is_none() {
            return false;
        }
        self.later.push_back((from, from + count));
        true
    }
}

/// Whether a leased range stays below [`crate::sync_check::MAX_ID`]: the others drop an op naming an id
/// past it, so an edit made with one would be lost to everyone.
fn lease_fits(from: u64, count: u64) -> bool {
    from.checked_add(count).is_some_and(|end| end <= crate::sync_check::MAX_ID)
}

// ------------------------------------------------------------------ wire conversion

/// Sheet names (ASCII lower case, as the workbook matches them) to room ids.
pub(crate) type Ids = HashMap<String, SheetId>;

fn ids_of(wb: &Workbook) -> Ids {
    wb.sheets.iter().filter(|s| s.sync_id != 0 && s.sync_id != FALLBACK).map(|s| (s.name.to_ascii_lowercase(), s.sync_id)).collect()
}

pub(crate) fn map_sheet_names(e: gridcraft_formula::Expr, f: &dyn Fn(&str) -> Option<String>) -> gridcraft_formula::Expr {
    use gridcraft_formula::{Expr, SheetSel};
    e.map(&mut |x| match x {
        Expr::Ref(mut r) => {
            match &mut r.sheet {
                SheetSel::Named(n) => {
                    if let Some(m) = f(n) {
                        *n = m;
                    }
                }
                SheetSel::Span(a, b) => {
                    for n in [a, b] {
                        if let Some(m) = f(n) {
                            *n = m;
                        }
                    }
                }
                SheetSel::Current => {}
            }
            Expr::Ref(r)
        }
        other => other,
    })
}

/// A formula as it travels: the sheets it names become `#id`.
pub(crate) fn to_wire_text(text: &str, ids: &Ids) -> String {
    let Ok(e) = gridcraft_formula::parse(text) else { return text.to_string() };
    let changed = std::cell::Cell::new(false);
    let e = map_sheet_names(e, &|n| {
        ids.get(&n.to_ascii_lowercase()).map(|id| {
            changed.set(true);
            host_name(*id)
        })
    });
    if changed.get() { gridcraft_formula::print(&e) } else { text.to_string() }
}

/// The inverse: ids become the names `wb` gives those sheets now. An id no sheet has any more
/// (deleted) turns the reference into `#REF!`, as deleting the sheet does.
pub(crate) fn from_wire_text(text: &str, wb: &Workbook) -> String {
    if !text.contains('#') {
        return text.to_string();
    }
    let Ok(e) = gridcraft_formula::parse(text) else { return text.to_string() };
    let names: HashMap<SheetId, &str> = wb.sheets.iter().map(|s| (s.sync_id, s.name.as_str())).collect();
    let gone = std::cell::RefCell::new(Vec::<String>::new());
    let changed = std::cell::Cell::new(false);
    let mut e = map_sheet_names(e, &|n| {
        let id: SheetId = n.strip_prefix('#')?.parse().ok()?;
        changed.set(true);
        match names.get(&id) {
            Some(name) => Some((*name).to_string()),
            None => {
                gone.borrow_mut().push(n.to_string());
                None
            }
        }
    });
    if !changed.get() {
        return text.to_string();
    }
    for n in gone.into_inner() {
        e = gridcraft_formula::adjust::delete_sheet(e, &n, &[]);
    }
    gridcraft_formula::print(&e)
}

fn wire_cell(wb: &Workbook, ids: &Ids, c: &Cell) -> WireCell {
    let formula = c.formula.as_ref().map(|f| WireFormula { text: to_wire_text(&f.text, ids), array: f.array });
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

fn cell_same(a_wb: &Workbook, a_ids: &Ids, a: &Cell, b_wb: &Workbook, b_ids: &Ids, b: &Cell) -> bool {
    let content = match (&a.formula, &b.formula) {
        // A renamed sheet changes the text of the formulas that name it, not what they say.
        (Some(x), Some(y)) => x.array == y.array && (x.text == y.text || to_wire_text(&x.text, a_ids) == to_wire_text(&y.text, b_ids)),
        (None, None) => a.value == b.value,
        _ => false,
    };
    // Style ids mean something only inside their own table: compare what they resolve to.
    content && a_wb.styles.get(a.style) == b_wb.styles.get(b.style)
}

/// The two models take each op apart, so a band one edit touched stays a copy of its own on each
/// side (and the local one has values): the heal's diff then compares it on every entry, and after
/// a line edit that is every band below it (100k rows: tens of ms an entry). Where a confirmed band
/// holds the same cells as the local one it takes the local one (values and all: the confirmed
/// model's values are worked out again whenever they are read), so the next diff skips it.
/// Same here is stricter than `cell_same`: the same style id and formula text, not only the same
/// meaning, so the confirmed model keeps what its own table and names say.
fn share_same_bands(confirmed: &mut Arc<Workbook>, local: &Arc<Workbook>) {
    for si in 0..confirmed.sheets.len() {
        let id = confirmed.sheets[si].sync_id;
        if id == FALLBACK {
            continue;
        }
        let Some(lsh) = local.sheets.iter().find(|x| x.sync_id == id) else { continue };
        let csh = &confirmed.sheets[si];
        if Arc::ptr_eq(csh, lsh) || !csh.cells.differs_by_pointer(&lsh.cells) {
            continue;
        }
        let (cstyles, lstyles) = (&confirmed.styles, &local.styles);
        let same = |a: &Cell, b: &Cell| {
            a.style == b.style
                && cstyles.get(a.style) == lstyles.get(b.style)
                && match (&a.formula, &b.formula) {
                    (Some(x), Some(y)) => Arc::ptr_eq(x, y) || (x.text == y.text && x.array == y.array),
                    (None, None) => a.value == b.value,
                    _ => false,
                }
        };
        // (Checked before the copy-on-write: nothing to take leaves the sheet as it is.)
        let mut probe = csh.cells.clone();
        if probe.adopt_same(&lsh.cells, &same) == 0 {
            continue;
        }
        if let Some(sh) = Arc::make_mut(confirmed).sheet_mut(si) {
            sh.cells = probe;
        }
    }
}

/// The tables of each sheet and their ranges (what structured references point at).
fn table_ranges(wb: &Workbook) -> Vec<Vec<(String, RangeRef)>> {
    wb.sheets.iter().map(|s| s.tables.iter().map(|t| (t.name.clone(), t.range)).collect()).collect()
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

fn diff_sheet(old: &Workbook, old_ids: &Ids, o: &Sheet, new: &Workbook, new_ids: &Ids, sh: &Sheet, ops: &mut Vec<Op>) {
    let id = sh.sync_id;
    for (a, b) in SheetProp::read(o).into_iter().zip(SheetProp::read(sh)) {
        if a != b {
            ops.push(Op::Prop { s: id, p: b });
        }
    }
    let mut items: Vec<_> = o
        .cells
        .diff_with(&sh.cells, &|a, b| cell_same(old, old_ids, a, new, new_ids, b))
        .into_iter()
        .map(|at| (at.row, at.col, sh.cells.get(at).map(|c| wire_cell(new, new_ids, c))))
        .collect();
    // A sheet name a formula named while no sheet had it, now given to a sheet: the text is the
    // same but the formula names that sheet now, which the others must learn (they may have given
    // the name to another sheet, or to none).
    let fresh: Vec<&String> = new_ids.iter().filter(|(n, v)| old_ids.get(*n) != Some(*v)).map(|x| x.0).collect();
    if !fresh.is_empty() {
        for (at, c) in sh.cells.iter() {
            let Some(f) = &c.formula else { continue };
            let lower = f.text.to_ascii_lowercase();
            if !fresh.iter().any(|n| lower.contains(n.as_str())) || items.iter().any(|x| (x.0, x.1) == (at.row, at.col)) {
                continue;
            }
            if o.cells.get(at).and_then(|x| x.formula.as_ref()).is_some_and(|g| g.text == f.text && to_wire_text(&g.text, old_ids) != to_wire_text(&f.text, new_ids)) {
                items.push((at.row, at.col, Some(wire_cell(new, new_ids, c))));
            }
        }
        items.sort_by_key(|x| (x.0, x.1));
    }
    if !items.is_empty() {
        ops.push(Op::Cells { s: id, items });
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
    let mut copy = sh.clone();
    strip_shell(&mut copy);
    serde_json::to_value(&copy).unwrap_or(Json::Null)
}

/// A sheet without what follows a new sheet as ops of its own: cells, rows, columns and objects.
/// The receiver strips a shell the same way, whatever it carries.
fn strip_shell(sh: &mut Sheet) {
    sh.cells = Default::default();
    sh.rows.clear();
    sh.cols.clear();
    for kind in sync_obj::ALL {
        kind.set_items(sh, Vec::new());
    }
}

/// What changed between `old` and `new`, as ops: sheets added, deleted and moved first, then the
/// registers of every sheet. Sheets are matched by their sync id (unnumbered sheets are skipped).
pub fn diff(old: &Workbook, new: &Workbook) -> Vec<Op> {
    diff_impl(old, new, None)
}

/// [`diff`], with the sheets' objects too: they are keyed in `keys`, which holds the keys of
/// `old`'s on the way in and those of `new`'s on the way out.
fn diff_objects(old: &Workbook, new: &Workbook, keys: &mut Keys, next: &mut Lease, renum: &mut Vec<sync_obj::Renum>) -> Vec<Op> {
    diff_impl(old, new, Some((keys, next, renum)))
}

fn diff_impl(old: &Workbook, new: &Workbook, mut objects: Option<(&mut Keys, &mut Lease, &mut Vec<sync_obj::Renum>)>) -> Vec<Op> {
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
    let (old_ids_map, new_ids_map) = (ids_of(old), ids_of(new));
    let olds: HashMap<SheetId, &Arc<Sheet>> = old.sheets.iter().filter(|s| s.sync_id != 0 && s.sync_id != FALLBACK).map(|s| (s.sync_id, s)).collect();
    for sh in new.sheets.iter().filter(|s| s.sync_id != 0 && s.sync_id != FALLBACK) {
        match olds.get(&sh.sync_id) {
            // (A sheet given a name a formula of it named may name another sheet now.)
            Some(o) if Arc::ptr_eq(o, sh) && old_ids_map == new_ids_map => {}
            Some(o) => {
                diff_sheet(old, &old_ids_map, o, new, &new_ids_map, sh, &mut ops);
                if let Some((keys, next, renum)) = objects.as_mut() {
                    ops.extend(sync_obj::diff(sh.sync_id, o, sh, &old_ids_map, &new_ids_map, keys, next, renum));
                }
            }
            None => {
                let mut empty = Sheet::new(sh.name.clone());
                empty.sync_id = sh.sync_id;
                // The name travels with the shell; a new sheet's other settings too.
                empty.name = sh.name.clone();
                diff_sheet(old, &old_ids_map, &empty, new, &new_ids_map, sh, &mut ops);
                if let Some((keys, next, renum)) = objects.as_mut() {
                    ops.extend(sync_obj::diff(sh.sync_id, &empty, sh, &old_ids_map, &new_ids_map, keys, next, renum));
                }
            }
        }
    }
    if old.names != new.names || old_ids_map != new_ids_map {
        diff_names(old, &old_ids_map, new, &new_ids_map, &mut ops);
    }
    ops.extend(BookProp::changed(old, new).into_iter().map(|p| Op::Book { p }));
    if old.cell_styles != new.cell_styles {
        diff_cell_styles(old, new, &mut ops);
    }
    ops
}

/// The defined names of `wb` by scope and key (see [`Op::Name`]). Names of a sheet without an id
/// yet, or of the stand-in sheet, are not shared.
fn names_by_key(wb: &Workbook, ids: &Ids) -> BTreeMap<(SheetId, String), WireName> {
    wb.names
        .iter()
        .filter_map(|n| {
            let def = WireName { name: n.name.clone(), formula: to_wire_text(&n.formula, ids), comment: n.comment.clone(), hidden: n.hidden };
            Some((name_key(wb, n)?, def))
        })
        .collect()
}

/// The scope and key a name travels under ([`Op::Name`]), if it is shared.
fn name_key(wb: &Workbook, n: &DefinedName) -> Option<(SheetId, String)> {
    let scope = match n.scope {
        None => 0,
        Some(i) => wb.sheets.get(i).map(|s| s.sync_id).filter(|id| *id != 0 && *id != FALLBACK)?,
    };
    Some((scope, n.name.to_lowercase()))
}

/// The names that changed, as [`Op::Name`]s. The formulas are compared as they travel: one whose
/// text stayed may name another sheet now (see [`diff_sheet`]).
fn diff_names(old: &Workbook, old_ids: &Ids, new: &Workbook, new_ids: &Ids, ops: &mut Vec<Op>) {
    let (a, b) = (names_by_key(old, old_ids), names_by_key(new, new_ids));
    let sheets: HashSet<SheetId> = new.sheets.iter().map(|s| s.sync_id).collect();
    // In the list's order: a new name goes at the end of the others' list, so several go in the
    // order they have here.
    let mut sent = HashSet::new();
    for k in new.names.iter().filter_map(|n| name_key(new, n)) {
        let Some(v) = b.get(&k) else { continue };
        if a.get(&k) != Some(v) && sent.insert(k.clone()) {
            ops.push(Op::Name { scope: k.0, key: k.1, def: Some(v.clone()) });
        }
    }
    // (The names of a deleted sheet go with it.)
    for k in a.keys().filter(|k| !b.contains_key(*k) && (k.0 == 0 || sheets.contains(&k.0))) {
        ops.push(Op::Name { scope: k.0, key: k.1.clone(), def: None });
    }
}

/// The named cell styles that changed, as [`Op::CellStyle`]s.
fn diff_cell_styles(old: &Workbook, new: &Workbook, ops: &mut Vec<Op>) {
    let by_key = |wb: &Workbook| -> BTreeMap<String, (String, Style)> { wb.cell_styles.iter().map(|(n, s)| (n.to_lowercase(), (n.clone(), s.clone()))).collect() };
    let (a, b) = (by_key(old), by_key(new));
    for (k, v) in &b {
        if a.get(k) != Some(v) {
            ops.push(Op::CellStyle { key: k.clone(), def: Some(v.clone()) });
        }
    }
    for k in a.keys().filter(|k| !b.contains_key(*k)) {
        ops.push(Op::CellStyle { key: k.clone(), def: None });
    }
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
            Op::Cells { s, items } => {
                let Some(&si) = index.get(s) else { continue };
                for (r, c, cell) in items {
                    let at = CellRef::new(*r, *c);
                    if !at.is_valid() {
                        continue;
                    }
                    match cell {
                        Some(w) => {
                            let formula = w.formula.as_ref().map(|f| {
                                let mut p = Formula::new(&from_wire_text(&f.text, wb));
                                p.array = f.array;
                                Arc::new(p)
                            });
                            let style = wb.styles.intern(w.style.clone());
                            let value = if formula.is_some() { Value::Empty } else { w.value.clone() };
                            if let Some(sh) = wb.sheet_mut(si) {
                                sh.cells.set(at, Cell { value, formula, style });
                            }
                        }
                        None => {
                            if let Some(sh) = wb.sheet_mut(si) {
                                sh.cells.remove(at);
                            }
                        }
                    }
                    t.cells.push((si, at));
                    t.rows.push((si, at.row));
                }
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
            Op::Book { p } => p.write(wb),
            Op::CellStyle { key, def } => {
                let at = wb.cell_styles.iter().position(|(n, _)| n.to_lowercase() == *key);
                match (def, at) {
                    (Some(d), Some(i)) => wb.cell_styles[i] = d.clone(),
                    (Some(d), None) => wb.cell_styles.push(d.clone()),
                    (None, Some(i)) => {
                        wb.cell_styles.remove(i);
                    }
                    (None, None) => {}
                }
            }
            Op::Name { scope, key, def } => {
                let scope = match *scope {
                    0 => None,
                    s => match index.get(&s) {
                        Some(&si) => Some(si),
                        None => continue,
                    },
                };
                let at = wb.names.iter().position(|n| n.scope == scope && n.name.to_lowercase() == *key);
                match (def, at) {
                    (Some(w), at) => {
                        let n = DefinedName {
                            name: w.name.clone(),
                            scope,
                            formula: from_wire_text(&w.formula, wb),
                            comment: w.comment.clone(),
                            hidden: w.hidden,
                        };
                        match at {
                            Some(i) => wb.names[i] = n,
                            None => wb.names.push(n),
                        }
                    }
                    (None, Some(i)) => {
                        wb.names.remove(i);
                    }
                    (None, None) => {}
                }
            }
            _ => {}
        }
    }
}

/// `wb` with the cell and setting ops among `ops` applied (what the protection check of an undo
/// step looks at, see [`crate::cmd::sync_run_inverse`]).
pub(crate) fn preview_registers(wb: &mut Workbook, ops: &[Op]) {
    apply_registers(wb, ops, &mut Touched::default());
}

/// Runs `f`, which adds, removes or reorders the sheets of `wb`, keeping each sheet-level name on
/// its sheet (names hold a sheet index). The names of a sheet that goes go with it, as when the
/// sheet is deleted by hand.
fn keep_name_scopes(wb: &mut Workbook, f: impl FnOnce(&mut Workbook)) {
    let ids: Vec<Option<SheetId>> = wb.names.iter().map(|n| n.scope.map(|i| wb.sheets.get(i).map_or(0, |s| s.sync_id))).collect();
    f(wb);
    if ids.iter().all(Option::is_none) {
        return;
    }
    let at: HashMap<SheetId, usize> = wb.sheets.iter().enumerate().map(|(i, s)| (s.sync_id, i)).collect();
    let mut ids = ids.into_iter();
    wb.names.retain_mut(|n| match ids.next().flatten() {
        // (A sheet without an id yet is not moved by the room.)
        None | Some(0) => true,
        Some(id) => match at.get(&id) {
            Some(&i) => {
                n.scope = Some(i);
                true
            }
            None => false,
        },
    });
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
                strip_shell(&mut sh);
                sh.sync_id = *id;
                // Concurrent names are told apart by the transform; this keeps a name the author
                // could not see taken from being given twice all the same.
                sh.name = free_sheet_name(wb, *id, &sh.name);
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
                sync_obj::sheet_deleted(wb, &name, &order);
                // Its names go with it (see [`keep_name_scopes`]); the others that point at it become #REF!.
                for n in wb.names.iter_mut() {
                    if let Ok(e) = gridcraft_formula::parse(&n.formula) {
                        let ne = gridcraft_formula::adjust::delete_sheet(e.clone(), &name, &order);
                        if ne != e {
                            n.formula = gridcraft_formula::print(&ne);
                        }
                    }
                }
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

/// A floating object sized by its cells that came with its author's line sizes gets the size its
/// author gave it (see [`sync_anchor::author_size`]), and its far corner is set again from that.
fn fit_to_author(d: &mut DocState, keys: &mut Keys, lids: &Lids, an: &mut Anchors, si: usize, (kind, key): (ObjKind, u64), (author, sizes): (&Json, &[(u64, u32)])) {
    let Some(sh) = d.wb.sheets.get(si) else { return };
    let s = sh.sync_id;
    let Some((w, h)) = sync_anchor::author_size(an, (s, kind, key), author, sizes, lids, sh) else { return };
    let mut items = kind.items(sh);
    let ks = sync_obj::keys_for(keys, s, kind, items.len()).clone();
    let Some(n) = ks.iter().position(|k| *k == key) else { return };
    let Some(anchor) = items.get_mut(n).and_then(|it| it.get_mut("anchor")) else { return };
    if anchor.get("width").and_then(Json::as_f64) == Some(f64::from(w)) && anchor.get("height").and_then(Json::as_f64) == Some(f64::from(h)) {
        return;
    }
    anchor["width"] = Json::from(w);
    anchor["height"] = Json::from(h);
    let item = items[n].clone();
    let wb = Arc::make_mut(&mut d.wb);
    if let Some(sh) = wb.sheet_mut(si) {
        kind.set_items(sh, items);
    }
    sync_anchor::set_far(an, (s, kind, key), &item, lids, &d.wb);
}

/// The sheet whose line sizes an op changes (a line, or the default size of a line).
fn sized_sheet(op: &Op) -> Option<SheetId> {
    match op {
        Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, p: SheetProp::ColWidth(_) | SheetProp::RowHeight(_) } => Some(*s),
        _ => None,
    }
}

/// [`sync_anchor::refit_floats`] on the sheets with these ids.
fn refit_sheets(wb: &Workbook, sheets: &[SheetId], an: &mut Anchors, keys: &mut Keys, lids: &Lids) {
    for sh in wb.sheets.iter().filter(|x| sheets.contains(&x.sync_id)) {
        sync_anchor::refit_floats(an, wb, sh, keys, lids);
    }
}

/// Applies `ops` to a document: registers directly; `Lines`, renames and the sheet list through
/// the same code the commands use. One calculation for the whole slice.
/// One sheet's `kind` objects worked out again from their anchors on `lids`: the numbers, which
/// ones are hidden and which come back.
/// Returns whether the sheet's list changed.
fn settle_kind(d: &mut DocState, keys: &mut Keys, lids: &Lids, an: &mut Anchors, conf: Option<&Anchors>, si: usize, kind: ObjKind) -> bool {
    settle_kind_wb(&mut d.wb, keys, lids, an, conf, si, kind)
}

#[cfg(test)]
thread_local! {
    /// Charts worked out again on this thread (tests count what an edit costs).
    pub(crate) static CHART_SETTLES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// [`settle_kind`] on the workbook alone.
fn settle_kind_wb(wb: &mut Arc<Workbook>, keys: &mut Keys, lids: &Lids, an: &mut Anchors, conf: Option<&Anchors>, si: usize, kind: ObjKind) -> bool {
    let Some(sh) = wb.sheets.get(si) else { return false };
    let s = sh.sync_id;
    if !an.any(s, kind) {
        return false;
    }
    #[cfg(test)]
    if kind == ObjKind::Chart {
        CHART_SETTLES.with(|c| c.set(c.get() + 1));
    }
    let items = kind.items(sh);
    let ks = sync_obj::keys_for(keys, s, kind, items.len()).clone();
    let cur: Vec<(u64, Json)> = ks.iter().copied().zip(items.iter().cloned()).collect();
    let done = if sync_anchor::is_float_kind(kind) {
        sync_anchor::settle_floats(an, s, kind, cur, lids, sh, &sheet_names(wb))
    } else {
        sync_anchor::settle(an, conf, s, kind, cur, lids)
    };
    if done.len() == items.len() && done.iter().zip(&items).zip(&ks).all(|((d, it), k)| d.0 == *k && d.1 == *it) {
        return false;
    }
    let (nk, now): (Vec<u64>, Vec<Json>) = done.into_iter().unzip();
    if let Some(sh) = Arc::make_mut(wb).sheet_mut(si) {
        kind.set_items(sh, now);
    }
    keys.insert((s, kind), nk);
    true
}

/// The charts whose series references stand on the lines of the sheets `edited`, worked out
/// again on every sheet (an edit of one sheet's lines moves what the charts of the others name).
fn settle_series(wb: &mut Arc<Workbook>, keys: &mut Keys, lids: &Lids, an: &mut Anchors, conf: Option<&Anchors>, edited: &[SheetId]) {
    for si in 0..wb.sheets.len() {
        let s = wb.sheets[si].sync_id;
        if an.has_series_on(s, edited) {
            settle_kind_wb(wb, keys, lids, an, conf, si, ObjKind::Chart);
        }
    }
}

/// The range and floating objects of the sheets `on` worked out again (the id lists changed
/// under them), and the charts of the other sheets that name their lines.
fn settle_sheets(d: &mut DocState, keys: &mut Keys, lids: &Lids, an: &mut Anchors, conf: Option<&Anchors>, on: &[SheetId]) -> bool {
    let mut changed = false;
    for si in 0..d.wb.sheets.len() {
        let s = d.wb.sheets[si].sync_id;
        if !on.contains(&s) {
            if an.has_series_on(s, on) {
                changed |= settle_kind(d, keys, lids, an, conf, si, ObjKind::Chart);
            }
            continue;
        }
        for kind in sync_obj::ALL {
            if sync_anchor::is_range_kind(kind) || sync_anchor::is_float_kind(kind) {
                changed |= settle_kind(d, keys, lids, an, conf, si, kind);
            }
        }
    }
    changed
}

/// The sheets' names by id (the series references of a chart name sheets).
fn sheet_names(wb: &Workbook) -> HashMap<SheetId, String> {
    wb.sheets.iter().map(|x| (x.sync_id, x.name.clone())).collect()
}

/// Whether two id lists put the lines the same way (a sheet that has no list yet has its initial one).
fn lids_same(a: &Lids, b: &Lids) -> bool {
    lids_differ(a, b).is_empty()
}

/// The sheets whose lines stand otherwise in `a` than in `b` (each once).
/// Makes `dst` equal to `src`, copying only the lists that are not the same already (an entry
/// usually leaves most of them alone, and a list can be long).
fn copy_changed_lids(dst: &mut Lids, src: &Lids) {
    dst.retain(|k, _| src.contains_key(k));
    for (k, l) in src {
        if dst.get(k) != Some(l) {
            dst.insert(*k, l.clone());
        }
    }
}

fn lids_differ(a: &Lids, b: &Lids) -> Vec<SheetId> {
    fn get<'a>(l: &'a Lids, k: &(SheetId, bool)) -> std::borrow::Cow<'a, LineIds> {
        l.get(k).map_or_else(|| std::borrow::Cow::Owned(LineIds::new(sync_ids::initial_id(k.0, k.1, 0))), std::borrow::Cow::Borrowed)
    }
    let mut out: Vec<SheetId> = a
        .keys()
        .chain(b.keys())
        .filter(|k| k.0 != FALLBACK && !get(a, k).same_lines(&get(b, k)))
        .map(|k| k.0)
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// The sheet an op can move a floating object on or change a line size of (none for the others).
fn float_sheet(op: &Op) -> Option<SheetId> {
    match op {
        Op::Lines { s, .. } => Some(*s),
        Op::Obj { s, kind, .. } if sync_anchor::is_float_kind(*kind) => Some(*s),
        _ => sized_sheet(op),
    }
}

/// What an op can move on a sheet: bit 0 the floating objects, bit 1 the print area, bit 2 the
/// formats of the lines (a new line takes the format of the one before it).
fn position_sheet(op: &Op) -> Option<(SheetId, u8)> {
    match op {
        // (8: the lines themselves, which the defined names follow.)
        Op::Lines { s, .. } => Some((*s, 15)),
        Op::Row { s, .. } | Op::Col { s, .. } => Some((*s, 5)),
        Op::Prop { s, p: SheetProp::PrintArea(_) } => Some((*s, 2)),
        _ => float_sheet(op).map(|s| (s, 1)),
    }
}

/// The floating objects sized by their cells, the print area and the formats of the lines, on the sheets that both my
/// unconfirmed edits (`moved`, as they were before the entry and after) and the ops just confirmed
/// (`incoming`) move them on, are the ones my edits give them on top of the confirmed ones: my
/// edits replayed on a copy of the confirmed model, as each client works it out from the confirmed
/// state and its own edits alone (see [`replay_lids`]). Returns whether the local model changed.
fn replay_positions(d: &mut DocState, st: &mut SyncState, incoming: &[Op], moved: Vec<(SheetId, u8)>, stepped: bool) -> bool {
    let sized = |an: &Anchors, s: SheetId| an.recs.iter().any(|(rk, r)| rk.0 == s && r.hidden.is_none() && r.float.is_some_and(|f| f.2));
    let area = |wb: &Workbook, s: SheetId| wb.sheets.iter().find(|x| x.sync_id == s).and_then(|x| x.print.print_area);
    let incoming: Vec<(SheetId, u8)> = incoming.iter().filter_map(position_sheet).collect();
    let (mut floats, mut areas, mut formats): (Vec<SheetId>, Vec<SheetId>, Vec<SheetId>) = (Vec::new(), Vec::new(), Vec::new());
    let mut both_lines = false;
    for (s, m) in moved {
        let both = incoming.iter().filter(|x| x.0 == s).fold(0, |a, x| a | x.1) & m;
        both_lines |= both & 8 != 0;
        if both & 1 != 0 && (sized(&st.anchors, s) || sized(&st.canchors, s)) {
            floats.push(s);
        }
        if both & 2 != 0 && (area(&d.wb, s).is_some() || area(&st.confirmed.wb, s).is_some()) {
            areas.push(s);
        }
        if both & 4 != 0 {
            formats.push(s);
        }
    }
    // The defined names point at ranges of positions on any sheet.
    let names = (!d.wb.names.is_empty() || !st.confirmed.wb.names.is_empty()) && both_lines;
    // So do the cells' formulas: a range whose edge line went takes its edge from the order of
    // the line edits (a line put in just inside it, its neighbours gone at once). And those
    // that named a table of mine that stepped aside (`stepped`).
    let formulas = both_lines || stepped;
    if floats.is_empty() && areas.is_empty() && formats.is_empty() && !names && !formulas {
        return false;
    }
    floats.sort_unstable();
    floats.dedup();
    // The copy needs no calculation state or history (the cells it moves are thrown away).
    let calc = std::mem::take(&mut st.confirmed.calc);
    let (undo, redo) = (std::mem::take(&mut st.confirmed.undo), std::mem::take(&mut st.confirmed.redo));
    let mut scratch = (*st.confirmed).clone();
    st.confirmed.calc = calc;
    st.confirmed.undo = undo;
    st.confirmed.redo = redo;
    // (For the names, their own edits and the renames that rewrite them as well; for the
    // formulas, the cells written among the line edits and the renames.)
    let ops: Vec<Op> = st
        .client
        .pending()
        .iter()
        .filter(|o| {
            o.is_list()
                || position_sheet(o).is_some()
                || (names && matches!(o, Op::Name { .. }))
                || ((names || formulas) && matches!(o, Op::Prop { p: SheetProp::Name(_), .. }))
                || (formulas && matches!(o, Op::Cells { .. }))
        })
        .cloned()
        .collect();
    let (mut keys, mut lids, mut an) = (st.ckeys.clone(), st.clids.clone(), st.canchors.clone());
    let none = std::collections::HashSet::new();
    let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Confirmed, &none, None);
    apply_to_doc(&mut scratch, &ops, &mut keys, Some(&mut lids), Some(&mut an), &mut gate, false, 0);
    debug_assert!(lids_same(&lids, &st.lids), "the replayed id lists differ from the local ones");
    let (mut changed, mut values) = (false, false);
    for s in areas {
        let pa = area(&scratch.wb, s);
        if let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == s)
            && d.wb.sheets[si].print.print_area != pa
            && let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(si)
        {
            sh.print.print_area = pa;
            changed = true;
        }
    }
    if names {
        // A sheet's names stay on it (scopes are sheet positions).
        // Those on the stand-in sheet never travel: they stay as they are.
        let at: HashMap<SheetId, usize> = d.wb.sheets.iter().enumerate().map(|(i, x)| (x.sync_id, i)).collect();
        let on_stand_in = |wb: &Workbook, n: &DefinedName| n.scope.and_then(|i| wb.sheets.get(i)).is_some_and(|x| x.sync_id == FALLBACK);
        let mut got: Vec<DefinedName> = scratch
            .wb
            .names
            .iter()
            .filter(|n| !on_stand_in(&scratch.wb, n))
            .filter_map(|n| {
                let scope = match n.scope {
                    None => None,
                    Some(i) => Some(*at.get(&scratch.wb.sheets.get(i)?.sync_id)?),
                };
                Some(DefinedName { scope, ..n.clone() })
            })
            .collect();
        got.extend(d.wb.names.iter().filter(|n| on_stand_in(&d.wb, n)).cloned());
        if got != d.wb.names {
            Arc::make_mut(&mut d.wb).names = got;
            changed = true;
            values = true;
        }
    }
    if formulas {
        // Only the text of a formula both have (the rest of a cell is no position). Bands the
        // copy shares with the local model (the heal shares the same ones with the confirmed
        // model) are passed over without a look.
        let moved_text = |a: &gridcraft_model::Cell, b: &gridcraft_model::Cell| match (&a.formula, &b.formula) {
            (Some(x), Some(y)) => !(x.text != y.text && x.array == y.array),
            _ => true,
        };
        for si in 0..d.wb.sheets.len() {
            let id = d.wb.sheets[si].sync_id;
            let Some(sc) = scratch.wb.sheets.iter().find(|x| x.sync_id == id && id != FALLBACK) else { continue };
            let here = &d.wb.sheets[si].cells;
            let fix: Vec<(CellRef, Arc<gridcraft_model::Formula>)> = here
                .diff_with(&sc.cells, &moved_text)
                .into_iter()
                .filter_map(|c| here.get(c).map(|x| (c, x)))
                .filter_map(|(c, x)| {
                    let (a, b) = (x.formula.as_ref()?, sc.cells.get(c)?.formula.as_ref()?);
                    (a.text != b.text && a.array == b.array).then(|| (c, b.clone()))
                })
                .collect();
            if fix.is_empty() {
                continue;
            }
            if let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(si) {
                for (c, f) in fix {
                    if let Some(cell) = sh.cells.get_mut(c) {
                        cell.formula = Some(f);
                    }
                }
                changed = true;
                values = true;
            }
        }
    }
    if values {
        // Other formulas and names than the commits had: their values are worked out again.
        crate::cmd::recalc_all(&mut d.calc, Arc::make_mut(&mut d.wb));
    }
    // The lines' formats: an object sized by its cells is placed on them again.
    let mut touched = false;
    for s in formats {
        let (Some(si), Some(sc)) = (d.wb.sheets.iter().position(|x| x.sync_id == s), scratch.wb.sheets.iter().find(|x| x.sync_id == s)) else { continue };
        let sh = &d.wb.sheets[si];
        if sh.rows == sc.rows && sh.cols == sc.cols {
            continue;
        }
        let (rows, cols) = (sc.rows.clone(), sc.cols.clone());
        if let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(si) {
            sh.rows = rows;
            sh.cols = cols;
            changed = true;
            touched |= sized(&st.anchors, s);
            if !floats.contains(&s) {
                floats.push(s);
            }
        }
    }
    for (rk, r) in an.recs.iter().filter(|(rk, r)| floats.contains(&rk.0) && sync_anchor::is_float_kind(rk.1) && r.float.is_some()) {
        if let Some(l) = st.anchors.recs.get_mut(rk)
            && (l.parts != r.parts || l.float != r.float)
        {
            l.parts.clone_from(&r.parts);
            l.float = r.float;
            touched = true;
        }
    }
    if touched {
        for si in 0..d.wb.sheets.len() {
            if floats.contains(&d.wb.sheets[si].sync_id) {
                for kind in sync_obj::ALL.into_iter().filter(|k| sync_anchor::is_float_kind(*k)) {
                    changed |= settle_kind(d, &mut st.keys, &st.lids, &mut st.anchors, Some(&st.canchors), si, kind);
                }
            }
        }
    }
    changed
}

/// The sheet names: the confirmed ones with my unconfirmed renames and new sheets put on them in
/// order, a name taken there stepping aside ([`free_sheet_name`]) as it does on the server. So a
/// name two others gave at once steps aside from the name a sheet I renamed meanwhile still has
/// there, the same way everywhere. Returns whether the local model changed.
fn replay_sheet_names(d: &mut DocState, st: &SyncState, pending: &[Op]) -> bool {
    let mut names: Vec<(SheetId, String)> = st.confirmed.wb.sheets.iter().map(|x| (x.sync_id, x.name.clone())).collect();
    for op in pending {
        let (id, name) = match op {
            Op::Prop { s, p: SheetProp::Name(n) } => (*s, n.as_str()),
            Op::SheetAdd { id, shell, .. } => (*id, shell.get("name").and_then(Json::as_str).unwrap_or_default()),
            Op::SheetDelete { id } => {
                names.retain(|x| x.0 != *id);
                continue;
            }
            _ => continue,
        };
        let refs: Vec<(SheetId, &str)> = names.iter().map(|x| (x.0, x.1.as_str())).collect();
        let free = free_name_among(&refs, id, name);
        match names.iter_mut().find(|x| x.0 == id) {
            Some(x) => x.1 = free,
            None if matches!(op, Op::SheetAdd { .. }) => names.push((id, free)),
            None => {}
        }
    }
    let mut changed = false;
    // A name another sheet still has here waits for that one to move (two sheets trading names).
    for _ in 0..d.wb.sheets.len() {
        let Some((si, name)) = d.wb.sheets.iter().enumerate().find_map(|(si, sh)| {
            let (_, want) = names.iter().find(|x| x.0 == sh.sync_id && sh.sync_id != FALLBACK && x.1 != sh.name)?;
            let free = !d.wb.sheets.iter().any(|o| o.sync_id != sh.sync_id && o.name.eq_ignore_ascii_case(want));
            free.then(|| (si, want.clone()))
        }) else {
            break;
        };
        let r = crate::cmd::commit(d, |cx| {
            cx.protection_checked = true;
            crate::cmd::sheet::rename_sheet_core(cx, si, &name)
        });
        if let Err(e) = r {
            log::warn!("sync: a sheet name the server will give failed: {e}");
            break;
        }
        changed = true;
    }
    changed
}

/// The id lists of the local model: the confirmed lists with my unconfirmed line edits put on them
/// (the same for every client given the confirmed lists and the pending ops, nothing else).
pub(crate) fn replay_lids(clids: &Lids, pending: &[Op]) -> Lids {
    let mut l = clids.clone();
    for op in pending {
        match op {
            Op::Lines { s, rows, insert, at, count, ids, .. } => {
                let list = lids_for(&mut l, *s, *rows);
                let st = ids.stamp(PENDING + ids.n);
                if *insert {
                    if ids.base != 0 {
                        list.insert((ids.after != 0).then_some(ids.after), *at, ids.base, *count, st);
                    }
                } else {
                    list.delete_ids(&ids.del, st);
                }
            }
            Op::SheetDelete { id } => l.retain(|(s, _), _| s != id),
            _ => {}
        }
    }
    l
}

/// How many server orders below the floor the id lists keep the lines deleted (see
/// [`DocState::sync_gc`]). An edit is sent only when what it names is younger (the send check),
/// so a sender held back this long by a slow connection resyncs rather than sends.
pub(crate) const GC_WINDOW: u64 = 1000;

/// The ids my unconfirmed edits name, as `[first, end)` spans: the id lists keep their lines.
fn pending_ids(pending: &[Op]) -> Vec<(u64, u64)> {
    let mut out = Vec::new();
    for op in pending {
        match op {
            Op::Lines { ids, .. } => {
                out.extend([ids.after, ids.before].into_iter().filter(|&x| x != 0).map(|x| (x, x + 1)));
                out.extend(ids.del.iter().map(|&(a, n)| (a, a.saturating_add(u64::from(n)))));
            }
            Op::Obj { edit: ObjEdit::Put { ends, sizes, .. }, .. } => {
                // (A floating object's offsets ride along: keeping a line too many costs nothing.)
                out.extend(ends.iter().chain(sizes.iter().map(|x| &x.0)).filter(|&&x| x > 1).map(|&x| (x, x + 1)));
            }
            _ => {}
        }
    }
    out.sort_unstable();
    out
}

impl DocState {
    /// The server's floor ([`SyncState::floor`]): no edit to come was made before it (the server turns down a
    /// batch whose base is below), and none names a line that had died more than
    /// [`GC_WINDOW`] orders before its base (the send check). So the id lists drop the lines that
    /// died at or before the floor less [`GC_WINDOW`] (and before any of my unconfirmed line edits was
    /// made), keeping the ones my unconfirmed edits name; the objects' ends on them move to where
    /// they stand ([`LineIds::gc`]). Every list resolves as before for the edits to come, whenever
    /// each client does this.
    pub(crate) fn sync_gc(&mut self) {
        self.sync_outside_command();
        let Some(st) = self.sync.as_deref_mut() else { return };
        let floor = st.floor;
        // Lines put in by a command that is not collected yet are in the local lists only.
        if !st.struct_log.is_empty() {
            return;
        }
        let pend = st.client.pending();
        let mine = pend.iter().filter_map(|o| match o {
            Op::Lines { ids, .. } if !ids.is_empty() => Some(ids.seen),
            _ => None,
        });
        let f = mine.fold(floor.saturating_sub(st.gc_window), u64::min);
        if f < st.gc_floor.saturating_add((st.gc_window / 4).max(1)) {
            return;
        }
        st.gc_floor = f;
        let pins = pending_ids(&pend);
        let pinned = |id: u64, len: u32| {
            let end = id.saturating_add(u64::from(len));
            // A span that starts before the run's end and ends after its start.
            pins[..pins.partition_point(|p| p.0 < end)].iter().any(|p| p.1 > id)
        };
        // The ends on each list, from both models' objects.
        let mut ends: HashMap<(SheetId, bool), Vec<(u64, bool)>> = HashMap::new();
        for an in [&mut st.canchors, &mut st.anchors] {
            an.ends_mut(&mut |s, rows, id, is_end| ends.entry((s, rows)).or_default().push((*id, is_end)));
        }
        let mut moved: HashMap<(SheetId, bool, u64, bool), u64> = HashMap::new();
        for (k, l) in st.clids.iter_mut() {
            let mut on = ends.remove(k).unwrap_or_default();
            on.sort_unstable();
            on.dedup();
            #[cfg(test)]
            let before = l.run_count();
            let now = l.gc(f, &pinned, &on);
            #[cfg(test)]
            GC_DROPPED.with(|c| c.set(c.get() + before.saturating_sub(l.run_count())));
            moved.extend(on.into_iter().zip(now).filter(|(a, b)| a.0 != *b).map(|((id, e), to)| ((k.0, k.1, id, e), to)));
        }
        if !moved.is_empty() {
            for an in [&mut st.canchors, &mut st.anchors] {
                an.ends_mut(&mut |s, rows, id, is_end| {
                    if let Some(to) = moved.get(&(s, rows, *id, is_end)) {
                        *id = *to;
                    }
                });
            }
        }
        st.lids = replay_lids(&st.clids, &pend);
    }
}

/// The line ids in the `ends` of an object write that the receivers resolve (see
/// [`sync_anchor::ends_of`]), with their list (sheet, rows) and whether each is an end: every end
/// of a range, a floating object's near cell and its chart's series references. (Its far corner
/// counts only an alive line: a dead one and one a list has dropped come to the same.)
pub(crate) fn put_ends_mut(kind: ObjKind, s: SheetId, ends: &mut [u64], f: &mut dyn FnMut(SheetId, bool, &mut u64, bool)) {
    fn part(t: SheetId, g: &mut [u64], f: &mut dyn FnMut(SheetId, bool, &mut u64, bool)) {
        f(t, true, &mut g[0], false);
        f(t, true, &mut g[1], true);
        f(t, false, &mut g[2], false);
        f(t, false, &mut g[3], true);
    }
    if sync_anchor::is_float_kind(kind) {
        if ends.len() < 6 {
            return;
        }
        f(s, true, &mut ends[0], false);
        f(s, false, &mut ends[2], false);
        for g in ends[6..].chunks_mut(5).filter(|g| g.len() == 5 && g[4] >> 8 != 0) {
            part(g[4] >> 8, g, f);
        }
    } else if sync_anchor::is_range_kind(kind) {
        for g in ends.chunks_mut(4).filter(|g| g.len() == 4) {
            part(s, g, f);
        }
    }
}

/// Whether `op`, sent at `base`, names a line some client may have dropped (see
/// [`DocState::sync_gc`]): one that died at or before `limit` (`base - GC_WINDOW`) where the
/// receivers look it up, or it puts lines in and was made before `limit` (who put lines in decides
/// where the ends on dead lines go). The lines a delete names are not looked at: a delete of a
/// line long dead changes nothing to come. [`crate::collab_host`]'s reset lays such edits again
/// with lines that pass.
fn too_old(op: &Op, lids: &Lids, limit: u64) -> bool {
    let old = |s: SheetId, rows: bool, id: u64| id > 1 && lids.get(&(s, rows)).and_then(|l| l.died_at(id)).is_some_and(|d| d <= limit);
    match op {
        Op::Lines { s, rows, insert: true, ids, .. } if ids.base != 0 => ids.seen < limit || old(*s, *rows, ids.after),
        Op::Obj { s, kind, edit: ObjEdit::Put { ends, sizes, .. }, .. } => {
            let mut any = false;
            put_ends_mut(*kind, *s, &mut ends.clone(), &mut |t, rows, id, _| any |= old(t, rows, *id));
            any || sizes.iter().any(|&(id, _)| old(*s, true, id) || old(*s, false, id))
        }
        _ => false,
    }
}

/// My undo and redo steps taken out over a reset (see [`DocState::sync_take_history`]).
pub struct SyncHistory {
    hist: Vec<Arc<Step>>,
    redo: Vec<Arc<Step>>,
    /// The local workbook, line ids and object keys the steps' places are of.
    wb: Arc<Workbook>,
    lids: Lids,
    keys: Keys,
    /// My edits then: up to `acked` confirmed, up to `sent` in the batch on its way.
    acked: u64,
    sent: u64,
}

/// The line edits that take the lines of `old` to those of `new`, for every sheet and axis where
/// they differ: the lines gone, deleted from the bottom up, then the lines new, put in from the
/// top down (each in the places the ones before it left).
pub(crate) fn line_edits(old: &mut Lids, new: &mut Lids) -> Vec<Op> {
    let mut keys: Vec<(SheetId, bool)> = old.keys().chain(new.keys()).copied().collect();
    keys.sort_unstable();
    keys.dedup();
    let mut out = Vec::new();
    for (s, rows) in keys {
        let a = lids_for(old, s, rows).clone();
        let b = lids_for(new, s, rows);
        if a.same_lines(b) {
            continue;
        }
        let (ra, rb) = (a.alive_runs(), b.alive_runs());
        let lines = |at: u32, count: u32, insert: bool| Op::Lines { s, rows, at, count, insert, holes: Vec::new(), ids: LineRef::default() };
        // A list may name more lines than a sheet has (an insert does not drop the ids it pushed
        // off, a delete adds ids at the end): the ones past the sheet's end are left out.
        let max = if rows { MAX_ROWS } else { MAX_COLS };
        let on_sheet = |(at, n): (u32, u32)| (at < max).then(|| (at, n.min(max - at)));
        let gone = spans_outside(&ra, &rb);
        out.extend(gone.into_iter().rev().filter_map(on_sheet).map(|(at, n)| lines(at, n, false)));
        out.extend(spans_outside(&rb, &ra).into_iter().filter_map(on_sheet).map(|(at, n)| lines(at, n, true)));
    }
    out
}

/// The positions of the lines of `runs` whose ids `other` does not have, as `(at, count)` spans.
fn spans_outside(runs: &[(u64, u32)], other: &[(u64, u32)]) -> Vec<(u32, u32)> {
    let mut ids: Vec<(u64, u64)> = other.iter().map(|&(id, n)| (id, id + u64::from(n))).collect();
    ids.sort_unstable();
    let mut out: Vec<(u32, u32)> = Vec::new();
    let mut pos = 0u32;
    for &(first, len) in runs {
        let (mut cur, end) = (first, first + u64::from(len));
        while cur < end {
            // The first span of `other` that ends after `cur`.
            let k = ids.partition_point(|iv| iv.1 <= cur);
            let (inside, stop) = match ids.get(k) {
                Some(&(a, b)) if a <= cur => (true, b.min(end)),
                Some(&(a, _)) => (false, a.min(end)),
                None => (false, end),
            };
            let n = (stop - cur) as u32;
            if !inside {
                match out.last_mut() {
                    Some((at, c)) if *at + *c == pos => *c += n,
                    _ => out.push((pos, n)),
                }
            }
            pos += n;
            cur = stop;
        }
    }
    out
}

/// The steps of an undo history after an edit of others came in (`local`: as it applies to the
/// local model). Each step's ops are transformed over it, the newest first, and the edit over
/// them on the way down (so that it reaches each step in that step's places). A step's change to
/// a register the edit also wrote is dropped (theirs stays), unless my edit was still unconfirmed:
/// then the server ordered theirs first, and what taking mine back leaves is their value
/// (`confirmed`, the edit as ordered; none when my unconfirmed edits move lines).
fn rebase(stack: &mut [Arc<Step>], local: &[Op], confirmed: Option<&[Op]>, acked: u64) {
    let mut cur = local.to_vec();
    // The cells `cur` writes when it writes cells only (else `None`): a step of cell writes none of
    // which is on them is left as it is, and so is `cur` (the transform would copy both whole,
    // for every step, on every entry received).
    let cells_only = |cur: &[Op]| -> Option<HashSet<(SheetId, u32, u32)>> {
        cur.iter().all(|o| matches!(o, Op::Cells { .. })).then(|| cur.iter().flat_map(cells_of).collect())
    };
    let mut written = cells_only(&cur);
    for step in stack.iter_mut().rev() {
        // (Outside commands no point holds the steps: nothing is copied.)
        let step = Arc::make_mut(step);
        let apart = written.as_ref().is_some_and(|w| {
            step.inv.iter().all(|o| match o {
                Op::Cells { s, items } => items.iter().all(|(r, c, _)| !w.contains(&(*s, *r, *c))),
                _ => false,
            })
        });
        if !apart {
            let (inv, next) = craft_collab_ot::core::transform_seq(&step.inv, &cur, true);
            step.inv = inv;
            cur = next;
            written = cells_only(&cur);
        }
        if step.edit > acked
            && let Some(conf) = confirmed
        {
            // (Their write did not reach the local model, mine stood over it: it is in `confirmed` only.)
            let mine: HashSet<(SheetId, u32, u32)> = step.inv.iter().flat_map(cells_of).collect();
            let theirs: Vec<(SheetId, (u32, u32, Option<WireCell>))> = conf
                .iter()
                .flat_map(|op| match op {
                    Op::Cells { s, items } => items.iter().filter(|(r, c, _)| mine.contains(&(*s, *r, *c))).map(|it| (*s, it.clone())).collect(),
                    _ => Vec::new(),
                })
                .collect();
            if !theirs.is_empty() {
                let taken: HashSet<(SheetId, u32, u32)> = theirs.iter().map(|(s, (r, c, _))| (*s, *r, *c)).collect();
                for op in &mut step.inv {
                    if let Op::Cells { s, items } = op {
                        items.retain(|(r, c, _)| !taken.contains(&(*s, *r, *c)));
                    }
                }
                step.inv.retain(|op| !matches!(op, Op::Cells { items, .. } if items.is_empty()));
                for (s, it) in theirs {
                    step.inv.push(Op::Cells { s, items: vec![it] });
                }
            }
            // So with the other registers (row, column, sheet and workbook settings, names, cell
            // styles): their write is what my undo puts back. (Objects are not: their properties
            // are written one by one, a known limit.)
            let mut theirs: HashMap<Reg, &Op> = HashMap::new();
            for op in conf {
                if let Some(r) = reg_of(op) {
                    theirs.insert(r, op);
                }
            }
            if !theirs.is_empty() {
                for op in &mut step.inv {
                    if let Some(t) = reg_of(op).and_then(|r| theirs.get(&r)) {
                        *op = (*t).clone();
                    }
                }
            }
        }
    }
}

/// A register an op writes whole (the last write wins).
#[derive(PartialEq, Eq, Hash)]
enum Reg {
    Row(SheetId, u32),
    Col(SheetId, u32),
    Prop(SheetId, u8),
    Name(SheetId, String),
    Book(u8),
    CellStyle(String),
}

fn reg_of(op: &Op) -> Option<Reg> {
    Some(match op {
        Op::Row { s, i, .. } => Reg::Row(*s, *i),
        Op::Col { s, i, .. } => Reg::Col(*s, *i),
        Op::Prop { s, p } => Reg::Prop(*s, p.slot()),
        Op::Name { scope, key, .. } => Reg::Name(*scope, key.clone()),
        Op::Book { p } => Reg::Book(p.slot()),
        Op::CellStyle { key, .. } => Reg::CellStyle(key.clone()),
        _ => return None,
    })
}

fn cells_of(op: &Op) -> Vec<(SheetId, u32, u32)> {
    match op {
        Op::Cells { s, items } => items.iter().map(|(r, c, _)| (*s, *r, *c)).collect(),
        _ => Vec::new(),
    }
}

pub(crate) fn apply_to_doc(
    d: &mut DocState,
    ops: &[Op],
    keys: &mut Keys,
    mut lids: Option<&mut Lids>,
    mut anchors: Option<&mut Anchors>,
    gate: &mut sync_obj::Gate,
    calc: bool,
    rev: u64,
) -> bool {
    let active_id = d.wb.sheets.get(d.wb.active_sheet).map(|s| s.sync_id);
    let mut t = Touched::default();
    let (mut structural, mut changed) = (false, false);
    // `structural`: a change that moves what formulas point at (names, sheets added or moved,
    // tables), the values are worked out again at the end. `moved`: line edits and renames,
    // whose commit worked the values out already (`recalc` when it could not cover them all).
    let (mut moved, mut recalc) = (false, false);
    let mut merged: Vec<(SheetId, u64)> = Vec::new();
    let mut run: Vec<&Op> = Vec::new();
    // Applies the register ops gathered so far; the objects sized by cells on a sheet whose line
    // sizes changed get their far corners set again (see [`sync_anchor::refit_floats`]).
    let flush = |d: &mut DocState, run: &mut Vec<&Op>, t: &mut Touched, an: Option<&mut Anchors>, ll: Option<&Lids>, keys: &mut Keys| {
        if run.is_empty() {
            return;
        }
        let mut sized: Vec<SheetId> = run.iter().copied().filter_map(sized_sheet).collect();
        apply_registers(Arc::make_mut(&mut d.wb), run.drain(..), t);
        sized.dedup();
        if let (Some(an), Some(ll)) = (an, ll) {
            refit_sheets(&d.wb, &sized, an, keys, ll);
        }
    };
    for op in ops {
        match op {
            Op::Cells { .. } | Op::Row { .. } | Op::Col { .. } => {
                run.push(op);
                changed = true;
            }
            Op::Prop { s, p: SheetProp::Name(name) } => {
                flush(d, &mut run, &mut t, anchors.as_deref_mut(), lids.as_deref(), keys);
                let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == *s) else { continue };
                let name = free_sheet_name(&d.wb, *s, name);
                let r = crate::cmd::commit_with(d, calc, |cx| {
                    // The formulas it rewrites may be on a protected sheet: the author was allowed the rename.
                    cx.protection_checked = true;
                    crate::cmd::sheet::rename_sheet_core(cx, si, &name)
                });
                if let Err(e) = r {
                    log::warn!("sync: a replayed rename failed: {e}");
                    recalc = true;
                }
                // (The commit worked every value out.)
                t.cells.clear();
                moved = true;
                changed = true;
            }
            Op::Prop { .. } => {
                run.push(op);
                changed = true;
            }
            Op::Name { .. } => {
                // What every formula using it gives changes.
                run.push(op);
                structural = true;
                changed = true;
            }
            Op::Book { p } => {
                // Calculation settings other than manual work the workbook out again (as the command does).
                structural |= matches!(p, BookProp::Calc(c) if c.mode != CalcMode::Manual);
                run.push(op);
                changed = true;
            }
            Op::CellStyle { .. } => {
                run.push(op);
                changed = true;
            }
            Op::Lines { s, rows, at, count, insert, holes, ids: lref } => {
                flush(d, &mut run, &mut t, anchors.as_deref_mut(), lids.as_deref(), keys);
                let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == *s) else { continue };
                if !*insert && *count == 0 {
                    // A delete whose lines were all gone already: no line moves, the ids note
                    // that its author saw them go.
                    if let Some(lids) = lids.as_deref_mut() {
                        lids_for(lids, *s, *rows).delete_ids(&lref.del, lref.stamp(rev));
                    }
                    continue;
                }
                let (axis, limit) = if *rows { (Axis::Rows, MAX_ROWS) } else { (Axis::Cols, MAX_COLS) };
                // What a delete with holes does: the whole span goes, and the lines standing in
                // it come back at its start (so the ranges that ended in it end before them).
                let held: u32 = holes.iter().map(|h| h.1).sum();
                // A delete's span holds the lines it keeps: those were put in by someone at the
                // same time, so the span may reach past the end by them.
                let reach = if *insert { *count } else { count.saturating_sub(held) };
                if *count == 0 || *at >= limit || at.checked_add(reach).is_none_or(|e| e > limit) {
                    log::warn!("sync: a line edit outside the sheet was left out");
                    #[cfg(test)]
                    LINES_DROPPED_HERE.with(|c| c.set(c.get() + 1));
                    continue;
                }
                // The ids: an insert puts its new ids in, a delete marks the ids it names.
                if let Some(lids) = lids.as_deref_mut() {
                    #[cfg(test)]
                    if std::env::var_os("SYNC_IDTRACE").is_some() {
                        eprintln!("apply uid{} s{s} rows{rows} at {at} n {count} ins {insert} ids {lref:?} calc {calc}", d.uid);
                    }
                    let l = lids_for(lids, *s, *rows);
                    // (A column delete needs it only for the tables that are hidden.)
                    let hidden_table = || anchors.as_deref().is_some_and(|an| an.recs.iter().any(|(rk, r)| rk.0 == *s && rk.1 == ObjKind::Table && r.hidden.is_some()));
                    let pre = if anchors.is_some() && (*insert && lref.base != 0 || !*insert && !*rows && hidden_table()) { Some(l.clone()) } else { None };
                    if *insert {
                        if lref.base != 0 {
                            // Ids someone else's list holds already: taken by nobody (an editor hands
                            // out each lease once), so the edit is turned down here and everywhere.
                            if l.rank(lref.base).is_some() {
                                log::warn!("sync: a line insert reuses ids the sheet has");
                                continue;
                            }
                            l.insert((lref.after != 0).then_some(lref.after), *at, lref.base, *count, lref.stamp(rev));
                            if l.rank(lref.base) != Some((*at, true)) {
                                log::warn!("sync: line ids and positions disagree after an insert at {at}");
                                #[cfg(test)]
                                eprintln!(
                                    "MISMATCH uid{} s{s} rows{rows} at {at} n {count} ids {lref:?} rank {:?} list {:?}",
                                    d.uid,
                                    l.rank(lref.base),
                                    l.debug_runs()
                                );
                                ID_MISMATCHES.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                #[cfg(test)]
                                ID_MISMATCH_HERE.with(|c| c.set(c.get() + 1));
                            }
                        }
                    } else {
                        l.delete_ids(&lref.del, lref.stamp(rev));
                    }
                    match (pre, anchors.as_deref_mut()) {
                        (Some(pre), Some(an)) if *insert => sync_anchor::insert_into_hidden(an, *s, *rows, &pre, lids, lref.base, *count),
                        (Some(pre), Some(an)) => sync_anchor::delete_from_hidden(an, *s, &pre, lids),
                        _ => {}
                    }
                }
                let stash = if *insert || holes.is_empty() { None } else { Some(stash_holes(&d.wb, si, *rows, *at, holes)) };
                // Which objects the edit leaves, under which keys. A range or floating object that
                // has anchors is not lost here: one the plain move drops is kept hidden, and where
                // they all stand is worked out from the ids below.
                let tracking = lids.is_some() && anchors.is_some();
                let mut left: Vec<(ObjKind, Vec<(u64, Json)>)> = Vec::new();
                for kind in &sync_obj::ALL {
                    let items = d.wb.sheets.get(si).map(|sh| kind.items(sh)).unwrap_or_default();
                    let ks = sync_obj::keys_for(keys, *s, *kind, items.len()).clone();
                    let cur: Vec<(u64, Json)> = ks.into_iter().zip(items).collect();
                    let shift = |it: &Json| {
                        if held > 0 && kind.cell_bound() {
                            // A cell's own object stays with its cell when its line is one that stands.
                            return sync_obj::keep_at_item(it, *rows, *at, *count, holes);
                        }
                        if held > 0 {
                            return sync_obj::shift_item_keep(*kind, it, *rows, *at, *count, holes);
                        }
                        sync_obj::survivors(vec![(0, it.clone())], *kind, *rows, *at, *count, *insert).into_iter().next().map(|x| x.1)
                    };
                    let kept = match anchors.as_deref_mut() {
                        Some(an) if tracking && (sync_anchor::is_range_kind(*kind) || sync_anchor::is_float_kind(*kind)) && an.any(*s, *kind) => {
                            sync_anchor::step(an, *s, *kind, cur, &shift)
                        }
                        _ => cur.into_iter().filter_map(|(k, it)| shift(&it).map(|n| (k, n))).collect(),
                    };
                    left.push((*kind, kept));
                }
                // The insert wins over a value typed at the same time in the lines it pushes off
                // the sheet (the server orders the two either way); the person who sees it go is told.
                if *insert && gate.mode == sync_obj::GateMode::Local
                    && let Some(u) = d.wb.sheets.get(si).and_then(|sh| sh.used_range())
                {
                    let last = if *rows { u.end.row } else { u.end.col };
                    gate.pushed_off |= last >= *at && last as u64 + *count as u64 >= limit as u64;
                }
                let r = crate::cmd::commit_with(d, calc, |cx| {
                    if *insert {
                        crate::cmd::sheet::insert_lines_core(cx, si, axis, *at, *count)?;
                    } else {
                        crate::cmd::sheet::delete_lines_keeping(cx, si, axis, *at, *count, holes)?;
                        if let Some(stash) = &stash {
                            crate::cmd::sheet::insert_lines_with(cx, si, axis, *at, held, false)?;
                            restore_holes(cx, si, axis, *at, *count, holes, stash);
                        }
                    }
                    // The names of new table columns come with the author's ops (a name made up
                    // here would depend on the order the edits reached this client in).
                    Ok(())
                });
                if let Err(e) = r {
                    log::warn!("sync: a replayed line edit failed: {e}");
                    #[cfg(test)]
                    LINES_DROPPED_HERE.with(|c| c.set(c.get() + 1));
                    recalc = true;
                }
                // The commit worked every value out; the tables (structured references) and
                // pivots it moved are set again from the ids below, so their sheet is worked out again.
                t.cells.clear();
                recalc |= d.wb.sheets.get(si).is_some_and(|sh| !sh.tables.is_empty() || !sh.pivots.is_empty());
                for (kind, mut kept) in left {
                    if held > 0 && kind.cell_bound() {
                        // The command drops the objects of the lines that stand; they are put back
                        // where their cells went (in the map's order, which the keys follow).
                        kept.sort_by_key(|(_, it)| sync_obj::at_cell(it));
                        if let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(si) {
                            kind.set_items(sh, kept.iter().map(|x| x.1.clone()).collect());
                        }
                    }
                    let tracked = tracking && sync_anchor::is_range_kind(kind) && anchors.as_deref().is_some_and(|an| an.any(*s, kind));
                    // The command's own result stands (a table's new column is named by it) when it
                    // kept the same objects; the ranges are the ones worked out from the ids below.
                    // Not the tables' columns after a delete with holes: the command put the
                    // standing columns in again as new ones, while they keep their own names.
                    let columns = held > 0 && !*rows && kind == ObjKind::Table;
                    if (columns || tracked && d.wb.sheets.get(si).is_some_and(|sh| kind.count(sh) != kept.len()))
                        && let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(si)
                    {
                        kind.set_items(sh, kept.iter().map(|x| x.1.clone()).collect());
                    }
                    if d.wb.sheets.get(si).is_some_and(|sh| kind.count(sh) == kept.len()) {
                        keys.insert((*s, kind), kept.into_iter().map(|(k, _)| k).collect());
                    }
                }
                if let (Some(an), Some(ll)) = (anchors.as_deref_mut(), lids.as_deref()) {
                    for kind in sync_obj::ALL.into_iter().filter(|k| sync_anchor::is_range_kind(*k) || sync_anchor::is_float_kind(*k)) {
                        settle_kind(d, keys, ll, an, gate.confirmed_anchors, si, kind);
                    }
                    settle_series(&mut d.wb, keys, ll, an, gate.confirmed_anchors, &[*s]);
                }
                moved = true;
                changed = true;
            }
            Op::Obj { s, kind, key, edit } => {
                flush(d, &mut run, &mut t, anchors.as_deref_mut(), lids.as_deref(), keys);
                let ends: &[u64] = match edit {
                    ObjEdit::Put { ends, .. } => ends,
                    ObjEdit::Del => &[],
                };
                let hidden = anchors.as_deref_mut().is_some_and(|an| sync_anchor::note_obj(an, *s, *kind, *key, edit));
                if hidden && ends.is_empty() {
                    changed = true;
                    continue;
                }
                if !hidden && sync_obj::apply(Arc::make_mut(&mut d.wb), keys, *s, *kind, *key, edit, gate.own) {
                    structural |= matches!(kind, ObjKind::Table | ObjKind::Slicer | ObjKind::Filter | ObjKind::Pivot);
                    changed = true;
                }
                // A removed merge may let one it kept away come back.
                if matches!(edit, ObjEdit::Del)
                    && *kind == ObjKind::Merge
                    && let (Some(an), Some(ll)) = (anchors.as_deref_mut(), lids.as_deref())
                    && let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == *s)
                {
                    settle_kind(d, keys, ll, an, gate.confirmed_anchors, si, ObjKind::Merge);
                }
                if !ends.is_empty()
                    && (sync_anchor::is_range_kind(*kind) || sync_anchor::is_float_kind(*kind))
                    && let (Some(an), Some(ll)) = (anchors.as_deref_mut(), lids.as_deref())
                    && let ObjEdit::Put { item, props, .. } = edit
                    && let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == *s)
                {
                    // The ranges of an object that came with ids are the ones the ids give here.
                    sync_anchor::set_anchors_of(an, *s, *kind, *key, ends, Some(item), props.as_deref());
                    // A merge is settled after the gate has judged it (below).
                    if !(*kind == ObjKind::Merge && matches!(edit, ObjEdit::Put { props: None, .. }) && gate.mode != sync_obj::GateMode::Off) {
                        settle_kind(d, keys, ll, an, gate.confirmed_anchors, si, *kind);
                    }
                    if let ObjEdit::Put { sizes, .. } = edit
                        && !sizes.is_empty()
                    {
                        fit_to_author(d, keys, ll, an, si, (*kind, *key), (item, sizes));
                    }
                    structural |= matches!(kind, ObjKind::Table | ObjKind::Filter);
                    changed = true;
                }
                if *kind == ObjKind::Merge && matches!(edit, ObjEdit::Put { props: None, .. }) && gate.mode != sync_obj::GateMode::Off {
                    merged.push((*s, *key));
                }
            }
            Op::SheetAdd { .. } | Op::SheetDelete { .. } | Op::SheetMove { .. } => {
                flush(d, &mut run, &mut t, anchors.as_deref_mut(), lids.as_deref(), keys);
                if let (Op::SheetDelete { id }, Some(l)) = (op, lids.as_deref_mut()) {
                    l.retain(|(s, _), _| s != id);
                }
                keep_name_scopes(Arc::make_mut(&mut d.wb), |wb| apply_list_op(wb, op));
                structural = true;
                changed = true;
            }
        }
    }
    flush(d, &mut run, &mut t, anchors.as_deref_mut(), lids.as_deref(), keys);
    // The merges this batch put, checked once all of its ops are in (a merge command puts the new
    // area before it takes the old ones out): each against the ones that stood before and the earlier ones.
    for (n, (s, key)) in merged.iter().enumerate() {
        let later: Vec<u64> = merged[n + 1..].iter().filter(|m| m.0 == *s).map(|m| m.1).collect();
        let lost = sync_obj::merge_gate(Arc::make_mut(&mut d.wb), keys, *s, *key, gate, &later);
        if let Some(an) = anchors.as_deref_mut() {
            // Lost: the server did not take it, so no hidden form of it is kept either (it would
            // come back when lines do).
            let turned_down = gate.mode == sync_obj::GateMode::Local
                && !gate.confirmed.and_then(|c| c.get(&(*s, ObjKind::Merge))).is_some_and(|c| c.contains(key))
                && !gate.confirmed_anchors.is_some_and(|c| c.recs.contains_key(&(*s, ObjKind::Merge, *key)));
            if lost || turned_down {
                an.recs.remove(&(*s, ObjKind::Merge, *key));
            }
        }
        if lost {
            changed = true;
            // A merge that was kept from coming back over it may come back now.
            if let (Some(an), Some(ll), Some(si)) = (anchors.as_deref_mut(), lids.as_deref(), d.wb.sheets.iter().position(|x| x.sync_id == *s)) {
                settle_kind(d, keys, ll, an, gate.confirmed_anchors, si, ObjKind::Merge);
            }
        }
    }
    if let (Some(an), Some(ll)) = (anchors.as_deref_mut(), lids.as_deref()) {
        let mut sheets: Vec<SheetId> = merged.iter().map(|m| m.0).collect();
        sheets.sort_unstable();
        sheets.dedup();
        for s in sheets {
            if let Some(si) = d.wb.sheets.iter().position(|x| x.sync_id == s) {
                settle_kind(d, keys, ll, an, gate.confirmed_anchors, si, ObjKind::Merge);
            }
        }
    }
    if let (Some(an), Some(ll)) = (anchors, lids.as_deref()) {
        // An object nothing gave ends to (a copied sheet's) stands on the ids its numbers say.
        for sh in d.wb.sheets.iter() {
            sync_anchor::ensure_sheet(an, &d.wb, sh, keys, ll);
        }
    }
    if !changed {
        return false;
    }
    t.cells.sort_unstable();
    t.cells.dedup();
    t.rows.sort_unstable();
    t.rows.dedup();
    let wb = Arc::make_mut(&mut d.wb);
    keep_name_scopes(wb, drop_fallback);
    if let Some(i) = active_id.and_then(|id| wb.sheets.iter().position(|s| s.sync_id == id)) {
        wb.active_sheet = i;
    } else {
        wb.active_sheet = wb.active_sheet.min(wb.sheets.len().saturating_sub(1));
    }
    // The confirmed model keeps no values (the saved copy is worked out when it is made).
    if calc && (structural || recalc) {
        crate::cmd::recalc_all(&mut d.calc, wb);
    } else if calc {
        d.calc.cells_changed(wb, &t.cells);
    }
    if structural || moved {
        d.sheet_selections.clear();
    }
    for (si, row) in t.rows {
        crate::cmd::auto_row_height(wb, si, row);
    }
    d.revision += 1;
    true
}

// ------------------------------------------------------------------ the document side

/// What the resyncs found different, by kind (for the tests to report).
pub(crate) static HEAL_KINDS: std::sync::Mutex<std::collections::BTreeMap<String, u64>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Gives the object ops that set a range the ids of its ends (the author's lines).
fn fill_ends(ops: &mut [Op], lids: &Lids, wb: &Workbook) {
    for op in ops {
        if let Op::Obj { s, kind, edit: ObjEdit::Put { item, props, ends, sizes }, .. } = op
            && (sync_anchor::is_range_kind(*kind) || sync_anchor::is_float_kind(*kind))
            && props.as_ref().is_none_or(|p| p.iter().any(|f| sync_anchor::is_range_field(f)))
        {
            *ends = sync_anchor::ends_of(*kind, item, *s, lids, wb);
            *sizes = if ends.first().is_some_and(|e| *e != 0) { sync_anchor::span_sizes(*kind, item, *s, lids, wb) } else { Vec::new() };
        }
    }
}

/// My own object ops against the anchors: a change of the position gives the ids of its ends.
fn note_local(an: &mut Anchors, ops: &[Op]) {
    for op in ops {
        if let Op::Obj { s, kind, key, edit } = op {
            sync_anchor::note_obj(an, *s, *kind, *key, edit);
            if let ObjEdit::Put { item, ends, props, .. } = edit
                && !ends.is_empty()
            {
                sync_anchor::set_anchors_of(an, *s, *kind, *key, ends, Some(item), props.as_deref());
            }
        }
    }
}

fn count_heal_kind(key: String) {
    if let Ok(mut m) = HEAL_KINDS.lock() {
        *m.entry(key).or_insert(0) += 1;
    }
}

/// The differing fields of an object heal text, as `Kind.field` keys (indices dropped).
fn heal_object_keys(kind: ObjKind, why: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for item in why {
        let item = item.trim_start_matches('#');
        let item = item.split_once(' ').map_or(item, |x| x.1);
        if item.starts_with("only ") {
            out.push(format!("obj {kind:?} only-one-side"));
            continue;
        }
        for seg in item.split("; ") {
            let path = seg.split_once(": ").map_or(seg, |x| x.0);
            let clean: String = {
                let mut d = 0;
                path.chars()
                    .filter(|c| match c {
                        '[' => {
                            d += 1;
                            false
                        }
                        ']' => {
                            d -= 1;
                            false
                        }
                        _ => d == 0,
                    })
                    .collect()
            };
            out.push(format!("obj {kind:?}{clean}"));
        }
    }
    out.sort();
    out.dedup();
    out
}

/// Counts a heal; its text (made only in tests: an op list or an object with pictures can be large,
/// and nothing reads it in use) is kept for the assertions.
fn note_heal(list: &mut Vec<String>, why: impl FnOnce() -> String) {
    HEALS_TOTAL.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if cfg!(test) {
        list.push(why());
    }
}

impl DocState {
    /// Starts simultaneous editing: gives the sheets their room ids (one per sheet, in order) and
    /// makes the current workbook the confirmed state as of `rev`. `last_seq` is the last batch
    /// number the server confirmed from this client (welcome). `id_base` is the first id this
    /// client may give a sheet it creates. Errors when the count doesn't match.
    pub fn sync_enable(&mut self, ids: &[SheetId], lease: (u64, u64), rev: u64, last_seq: u64) -> Result<(), String> {
        if ids.len() != self.wb.sheets.len() || ids.contains(&0) {
            return Err(format!("sheet id count mismatch: {} ids for {} sheets", ids.len(), self.wb.sheets.len()));
        }
        if !lease_fits(lease.0, lease.1) {
            return Err(format!("sync: ids leased past {}", crate::sync_check::MAX_ID));
        }
        let clean = !self.is_dirty();
        let wb = Arc::make_mut(&mut self.wb);
        for (sh, id) in wb.sheets.iter_mut().zip(ids) {
            if sh.sync_id != *id {
                Arc::make_mut(sh).sync_id = *id;
            }
            // Charts, pictures and shapes stack by keys from here on (a joiner has them from the meta).
            if !sync_obj::z_fits(sh) {
                sync_obj::ensure_z(Arc::make_mut(sh));
            }
        }
        // History taken before the ids existed would bring the old (id-less) sheets back.
        self.undo.clear();
        self.redo.clear();
        if clean {
            self.saved = self.wb.clone();
        }
        // The confirmed model keeps no values: no calculation state (its commits skip it).
        let calc = std::mem::replace(&mut self.calc, gridcraft_calc::Calc::new());
        let confirmed = Box::new(DocState { sync: None, ..self.clone() });
        self.calc = calc;
        let mut keys = Keys::new();
        let mut anchors = Anchors::default();
        for sh in &self.wb.sheets {
            sync_obj::assign_initial(&mut keys, sh);
            sync_anchor::ensure_sheet(&mut anchors, &self.wb, sh, &mut keys, &Lids::new());
        }
        let canchors = anchors.clone();
        self.sync = Some(Box::new(SyncState {
            client: SyncClient::new(rev, last_seq),
            confirmed,
            last: self.wb.clone(),
            struct_log: Vec::new(),
            next_id: Lease::new(lease.0, lease.1),
            by: lease.0.max(1),
            ckeys: keys.clone(),
            lids: Lids::new(),
            clids: Lids::new(),
            anchors,
            canchors,
            keys,
            healed: Vec::new(),
            old_looked: None,
            hist: Vec::new(),
            hist_redo: Vec::new(),
            last_inv: None,
            replaying: None,
            held: None,
            wanted: 0,
            applied: None,
            edits: 0,
            sent: 0,
            acked: 0,
            split: false,
            out: false,
            send_cap: (usize::MAX, usize::MAX),
            names_moved: false,
            notices: Vec::new(),
            rejected: Vec::new(),
            line_edits: Vec::new(),
            line_rev: rev,
            floor: 0,
            gc_window: GC_WINDOW,
            gc_floor: 0,
            resync: None,
        }));
        Ok(())
    }

    /// The saved copy: the confirmed workbook, its meta (for [`Self::sync_join`]) and its
    /// revision, read at one moment so they always match.
    /// Works the merges of the first sheet out again on a copy (the long-session timing).
    #[cfg(test)]
    pub(crate) fn sync_settle_merges(&self) {
        let Some(st) = self.sync.as_ref() else { return };
        let (mut d, mut keys, mut an) = (self.clone(), st.keys.clone(), st.anchors.clone());
        d.sync = None;
        settle_kind(&mut d, &mut keys, &st.lids, &mut an, Some(&st.canchors), 0, ObjKind::Merge);
    }

    pub fn sync_snapshot(&self) -> Option<(Workbook, String, u64)> {
        let st = self.sync.as_ref()?;
        let wb = &st.confirmed.wb;
        let live = |s: SheetId| s != FALLBACK;
        let mut lids: Vec<(SheetId, bool, LineIds)> = st
            .clids
            .iter()
            .filter(|((s, r), l)| live(*s) && **l != LineIds::new(sync_ids::initial_id(*s, *r, 0)))
            .map(|((s, r), l)| (*s, *r, l.clone()))
            .collect();
        lids.sort_by_key(|x| (x.0, x.1));
        // The starting keys of a list are looked for up to twice as far as it is long.
        let mut upto: HashMap<(SheetId, ObjKind), usize> = HashMap::new();
        for (sk, n) in st.ckeys.iter().chain(&st.canchors.order).map(|(sk, l)| (*sk, l.len())).chain(st.canchors.recs.keys().map(|rk| ((rk.0, rk.1), 1))) {
            *upto.entry(sk).or_default() += n;
        }
        let starts: HashMap<(SheetId, ObjKind), pack::Start> =
            upto.into_iter().filter(|(sk, _)| live(sk.0)).map(|(sk, n)| (sk, pack::Start::new(sk.0, sk.1, 2 * n + 64))).collect();
        let by_kind = |m: &HashMap<(SheetId, ObjKind), Vec<u64>>| {
            let mut v: Vec<(SheetId, ObjKind, String)> =
                m.iter().filter(|((s, _), _)| live(*s)).map(|(sk, l)| (sk.0, sk.1, pack::Ids(l.clone()).pack(starts.get(sk)))).collect();
            v.sort_by_key(|x| (x.0, kind_rank(x.1)));
            v
        };
        let (mut ids, mut zs) = (Vec::new(), Vec::new());
        for sh in wb.sheets.iter().filter(|x| live(x.sync_id)) {
            for kind in sync_obj::ALL.into_iter().filter(|k| k.has_id()) {
                let items = kind.items(sh);
                if !items.is_empty() {
                    let l = pack::Ids(items.iter().map(|i| i.get("id").and_then(Json::as_u64).unwrap_or(0)).collect());
                    ids.push((sh.sync_id, kind, l.pack(None)));
                    if kind.stacked() {
                        let z = pack::Texts(items.iter().map(|i| i.get("z").and_then(Json::as_str).unwrap_or_default().to_string()).collect());
                        zs.push((sh.sync_id, kind, z.pack()));
                    }
                }
            }
        }
        let mut groups: HashMap<(SheetId, ObjKind), pack::Recs> = HashMap::new();
        for (rk, r) in st.canchors.recs.iter().filter(|(rk, _)| live(rk.0)) {
            groups.entry((rk.0, rk.1)).or_default().0.push((rk.2, r.clone()));
        }
        let mut recs: Vec<(SheetId, ObjKind, String)> = groups.iter().map(|(sk, g)| (sk.0, sk.1, g.pack(starts.get(sk)))).collect();
        recs.sort_by_key(|x| (x.0, kind_rank(x.1)));
        let meta = Meta {
            v: META_VERSION as u32,
            sheets: wb.sheets.iter().map(|x| x.sync_id).collect(),
            lids,
            keys: by_kind(&st.ckeys),
            ids,
            recs,
            order: by_kind(&st.canchors.order),
            zs,
        };
        Some(((**wb).clone(), serde_json::to_string(&meta).ok()?, st.client.rev()))
    }

    /// Starts simultaneous editing on a saved copy opened midway ([`Self::sync_snapshot`]):
    /// as [`Self::sync_enable`], with the line ids, object keys and anchors the others have.
    /// Errors (and stays off) when the meta doesn't fit the workbook: guessing would make the
    /// edits of others land on other lines and objects.
    pub fn sync_join(&mut self, meta: &str, lease: (u64, u64), rev: u64, last_seq: u64) -> Result<(), String> {
        // A meta turned down after the workbook was touched (a count, a stacking key, the objects
        // not where it has them) leaves the workbook as it was, and my undo history (turning
        // simultaneous editing on clears it; joined, it goes either way).
        let (wb, saved) = (self.wb.clone(), self.saved.clone());
        let (undo, redo) = (std::mem::take(&mut self.undo), std::mem::take(&mut self.redo));
        let r = self.join_meta(meta, lease, rev, last_seq);
        if r.is_err() {
            (self.wb, self.saved, self.sync) = (wb, saved, None);
            (self.undo, self.redo) = (undo, redo);
        }
        r
    }

    fn join_meta(&mut self, meta: &str, lease: (u64, u64), rev: u64, last_seq: u64) -> Result<(), String> {
        // (Version 1, made while this was being written, has the line ids unpacked: it is turned
        // down as any other version.)
        let m: Json = serde_json::from_str(meta).map_err(|e| format!("sync meta: {e}"))?;
        let v = m.get("v").and_then(Json::as_u64).unwrap_or(0);
        if v != META_VERSION {
            return Err(format!("sync meta: version {v}"));
        }
        let m: Meta = serde_json::from_value(m).map_err(|e| format!("sync meta: {e}"))?;
        // (Reading a list needs only its sheet and kind: the starting keys are worked out again.)
        // Everything is unpacked and checked before the workbook is touched.
        let unpack = |l: &[(SheetId, ObjKind, String)]| -> Result<Vec<((SheetId, ObjKind), Vec<u64>)>, String> {
            l.iter().map(|(s, k, t)| Ok(((*s, *k), pack::Ids::unpack(t, Some(&pack::Start::new(*s, *k, 0)))?.0))).collect()
        };
        let keys = unpack(&m.keys).map_err(|e| format!("sync meta: {e}"))?;
        let order = unpack(&m.order).map_err(|e| format!("sync meta: {e}"))?;
        let ids = unpack(&m.ids).map_err(|e| format!("sync meta: {e}"))?;
        let mut rec_list = Vec::new();
        for (s, k, t) in &m.recs {
            for (key, r) in pack::Recs::unpack(t, Some(&pack::Start::new(*s, *k, 0))).map_err(|e| format!("sync meta: {e}"))?.0 {
                rec_list.push((*s, *k, key, r));
            }
        }
        let zs_lists = m
            .zs
            .iter()
            .map(|(s, k, t)| Ok((*s, *k, pack::Texts::unpack(t)?.0)))
            .collect::<Result<Vec<_>, String>>()
            .map_err(|e| format!("sync meta: {e}"))?;
        let rec_refs: Vec<_> = rec_list.iter().map(|(s, k, key, r)| (*s, *k, *key, r)).collect();
        check_meta(&m, &[&keys, &ids, &order], &rec_refs).map_err(|e| format!("sync meta: {e}"))?;
        drop(rec_refs);
        let keys: Keys = keys.into_iter().collect();
        let recs: HashMap<_, _> = rec_list.into_iter().map(|(s, k, key, r)| ((s, k, key), r)).collect();
        if m.sheets.len() != self.wb.sheets.len() {
            return Err(format!("sync meta: {} sheets for {}", m.sheets.len(), self.wb.sheets.len()));
        }
        let clean = !self.is_dirty();
        let wb = Arc::make_mut(&mut self.wb);
        for ((s, kind), ids) in &ids {
            let si = m.sheets.iter().position(|x| x == s).ok_or("sync meta: an object on no sheet")?;
            let mut items = kind.items(&wb.sheets[si]);
            if items.len() != ids.len() {
                return Err(format!("sync meta: {} {kind:?} for {}", ids.len(), items.len()));
            }
            for (it, id) in items.iter_mut().zip(ids) {
                it["id"] = Json::from(*id);
            }
            if let Some(sh) = wb.sheet_mut(si) {
                kind.set_items(sh, items);
            }
        }
        // Every stacked list has its keys from the meta: keys made here from the order would
        // differ from the room's.
        let mut zs_seen = HashSet::new();
        for (s, kind, zs) in &zs_lists {
            let si = m.sheets.iter().position(|x| x == s).ok_or("sync meta: stacking keys on no sheet")?;
            let mut items = kind.items(&wb.sheets[si]);
            if !kind.stacked() || items.len() != zs.len() || !zs.iter().all(|z| crate::sync_frac::is_key(z)) {
                return Err(format!("sync meta: {} {kind:?} stacking keys for {}", zs.len(), items.len()));
            }
            if !zs_seen.insert((*s, *kind)) {
                return Err(format!("sync meta: {kind:?} stacking keys twice"));
            }
            for (it, z) in items.iter_mut().zip(zs) {
                it["z"] = Json::from(z.as_str());
            }
            if let Some(sh) = wb.sheet_mut(si) {
                kind.set_items(sh, items);
            }
        }
        for (sh, s) in wb.sheets.iter().zip(&m.sheets).filter(|(_, s)| **s != FALLBACK) {
            let missing = sync_obj::ALL.into_iter().any(|k| k.stacked() && k.count(sh) > 0 && !zs_seen.contains(&(*s, k)));
            if missing || !sync_obj::z_fits(sh) {
                return Err(format!("sync meta: stacking keys missing or out of order on sheet {s}"));
            }
        }
        if clean {
            self.saved = self.wb.clone();
        }
        self.sync_enable(&m.sheets, lease, rev, last_seq)?;
        let lids: Lids = m.lids.into_iter().map(|(s, r, l)| ((s, r), l)).collect();
        let an = Anchors { recs, order: order.into_iter().collect() };
        // A copy saved by 0.15 (the same meta version) has no reply lists: replies were part of
        // their comment then. Their keys are worked out from their place, alike for everyone who
        // opens that copy (as for a document that starts with them).
        let mut keys = keys;
        for sh in self.wb.sheets.iter().filter(|sh| sh.sync_id != FALLBACK) {
            let n = ObjKind::Reply.count(sh);
            if n > 0 && !keys.contains_key(&(sh.sync_id, ObjKind::Reply)) {
                sync_obj::keys_for(&mut keys, sh.sync_id, ObjKind::Reply, n);
            }
        }
        // Every list has its keys, and the anchors put the objects where the file has them.
        let mut fits = self.wb.sheets.iter().all(|sh| {
            sync_obj::ALL.into_iter().all(|kind| kind.count(sh) == keys.get(&(sh.sync_id, kind)).map_or(0, Vec::len))
        });
        let mut probe = self.wb.clone();
        let (mut pk, mut pa) = (keys.clone(), an.clone());
        for si in 0..probe.sheets.len() {
            for kind in sync_obj::ALL.into_iter().filter(|k| sync_anchor::is_range_kind(*k) || sync_anchor::is_float_kind(*k)) {
                fits &= !settle_kind_wb(&mut probe, &mut pk, &lids, &mut pa, Some(&an), si, kind);
            }
        }
        if !fits {
            self.sync = None;
            return Err("sync meta: the objects of the file are not where the meta has them".into());
        }
        let Some(st) = self.sync.as_mut() else { return Err("sync: not on".into()) };
        st.lids = lids.clone();
        st.clids = lids;
        st.keys = keys.clone();
        st.ckeys = keys;
        st.anchors = an.clone();
        st.canchors = an;
        Ok(())
    }

    /// The line ids of the local workbook and of the confirmed one, with the initial lists left
    /// out (a test compares them across clients).
    #[cfg(test)]
    pub(crate) fn sync_line_ids(&self) -> Option<(Lids, Lids)> {
        let st = self.sync.as_ref()?;
        let trim = |l: &Lids| -> Lids {
            l.iter()
                .filter(|((s, r), v)| *s != FALLBACK && **v != LineIds::new(sync_ids::initial_id(*s, *r, 0)))
                .map(|(k, v)| (*k, v.clone()))
                .collect()
        };
        Some((trim(&st.lids), trim(&st.clids)))
    }

    pub fn sync_active(&self) -> bool {
        self.sync.is_some()
    }

    /// Ids leased by the host (`collabIdLease` → `ids(from, count)`) for after the ones in use.
    /// Turned down (false) when the range starts at or below the ids already handed out or leased.
    pub fn sync_lease(&mut self, from: u64, count: u64) -> bool {
        let Some(st) = self.sync.as_mut().filter(|_| lease_fits(from, count)) else { return false };
        let added = st.next_id.add(from, count);
        if added {
            st.wanted = st.wanted.saturating_sub(count);
        }
        added
    }

    /// How many leased ids are left: the host asks for more before they run out.
    pub fn sync_ids_left(&self) -> u64 {
        self.sync.as_ref().map_or(0, |st| st.next_id.left())
    }

    /// A command just inserted or deleted lines (rows when `rows`): reported so the other clients
    /// replay it instead of seeing every moved cell. The stand-in sheet left when every sheet is
    /// deleted is not shared (nor are its cells).
    pub(crate) fn sync_log_lines(&mut self, sheet: usize, rows: bool, at: u32, count: u32, insert: bool) {
        let s = self.wb.sheets.get(sheet).map_or(0, |s| s.sync_id);
        if let Some(st) = self.sync.as_mut()
            && s != 0
            && s != FALLBACK
        {
            // The ids the edit carries, and the local list with them.
            // `n` counts up across all my edits (the id lease does), so it orders them.
            let (by, seen, n) = (st.by, st.client.rev(), st.next_id.peek());
            let l = lids_for(&mut st.lids, s, rows);
            let ids = if insert {
                let (base, before) = (new_line_base(&mut st.next_id), l.id_at(at).unwrap_or(0));
                let after = if at > 0 { l.id_at(at - 1).unwrap_or(0) } else { 0 };
                let ids = LineRef { base, before, after, del: Vec::new(), by, seen, n };
                l.insert((after != 0).then_some(after), at, base, count, ids.stamp(PENDING + n));
                ids
            } else {
                st.next_id.take();
                let del = l.ids_at(at, count);
                let ids = LineRef { base: 0, before: 0, after: 0, del, by, seen, n };
                l.delete_ids(&ids.del, ids.stamp(PENDING + n));
                ids
            };
            st.struct_log.push(Op::Lines { s, rows, at, count, insert, holes: Vec::new(), ids });
        }
    }

    /// Finds what the local edits changed since the last call. The result is a batch to send when
    /// none is on its way (else it waits, and goes out when the one on its way is ordered back).
    pub fn sync_take_local(&mut self) -> Vec<Batch<Op>> {
        self.sync_outside_command();
        self.sync_collect();
        let Some(st) = self.sync.as_mut() else { return Vec::new() };
        if st.resync.is_some() {
            return Vec::new();
        }
        // A command took ids past my leases (another client may have them): what waits does not
        // go out; the reset counts it lost (see `DocState::sync_take_unconfirmed`).
        if st.next_id.over {
            st.resync = Some("a command took more ids than were leased".to_string());
            return Vec::new();
        }
        // What goes out next is based at my revision now: held back so long that a line it names
        // may be gone from the others' lists, it can only go by a resync (which lays it again).
        // (Looked at again only when the revision or my edits changed, or my batch was taken
        // back: this runs every frame, and the unconfirmed edits are copied to be looked at.)
        let limit = st.client.rev().saturating_sub(st.gc_window);
        let looked = (limit, st.client.rev(), st.edits);
        if limit > 0 && st.old_looked != Some(looked) {
            st.old_looked = Some(looked);
            if st.client.resend().is_none() && st.client.pending().iter().any(|op| too_old(op, &st.lids, limit)) {
                st.resync = Some("an edit held back too long names lines the others may have dropped".to_string());
                return Vec::new();
            }
        }
        // (Under tests only: `resend` copies the batch, too dear for every send of a debug build.)
        #[cfg(test)]
        assert_eq!(st.out, st.client.resend().is_some(), "sync: the batch-out flag went astray");
        let (most, bytes) = st.send_cap;
        // (Nothing goes while a batch is on its way: the sizes below are not worked out for nothing
        // every frame.)
        if most == 0 || st.out {
            return Vec::new();
        }
        // As many ops from the front as fit (one at least): the rest go in the next batch.
        let mut n = 0;
        let mut size = 0;
        for op in st.client.buffered().iter().take(most) {
            size += serde_json::to_vec(op).map_or(0, |v| v.len()) + 1;
            #[cfg(test)]
            OPS_SIZED.with(|c| c.set(c.get() + 1));
            if n > 0 && size > bytes {
                break;
            }
            n += 1;
        }
        let b = st.client.next_send_upto(n);
        if b.is_some() {
            st.out = true;
            st.sent = st.edits;
            st.split = !st.client.buffered().is_empty();
        }
        b.into_iter().collect()
    }

    /// The most ops and JSON bytes (pictures counted whole) a batch of mine holds; `ops` 0 holds
    /// my edits back until it is set again. An edit larger than that goes in several batches.
    pub fn sync_set_send_cap(&mut self, ops: usize, bytes: usize) {
        if let Some(st) = self.sync.as_mut() {
            st.send_cap = (ops, bytes);
        }
    }

    /// Sets how far behind the floor the id lists keep dead lines (tests make it small).
    #[cfg(test)]
    pub(crate) fn sync_set_gc_window(&mut self, w: u64) {
        if let Some(st) = self.sync.as_mut() {
            st.gc_window = w;
        }
    }

    #[cfg(test)]
    pub(crate) fn sync_too_old(&self) -> Vec<String> {
        let Some(st) = self.sync.as_deref() else { return vec![] };
        let limit = st.client.rev().saturating_sub(st.gc_window);
        let old = |s: SheetId, rows: bool, id: u64| id > 1 && st.lids.get(&(s, rows)).and_then(|l| l.died_at(id)).is_some_and(|d| d <= limit);
        let mut out = Vec::new();
        for op in st.client.pending().iter().filter(|op| too_old(op, &st.lids, limit)) {
            if let Op::Obj { s, kind, edit: ObjEdit::Put { ends, sizes, .. }, .. } = op {
                put_ends_mut(*kind, *s, &mut ends.clone(), &mut |t, rows, id, e| {
                    if old(t, rows, *id) {
                        out.push(format!("end s{t} rows{rows} {id} is_end{e} died {:?}", st.lids.get(&(t, rows)).and_then(|l| l.died_at(*id))));
                    }
                });
                for &(id, _) in sizes {
                    if old(*s, true, id) || old(*s, false, id) {
                        out.push(format!("size {id}"));
                    }
                }
            } else {
                out.push(format!("limit {limit} {op:?}"));
            }
        }
        out
    }

    /// Why my edits wait for a resync (see [`Self::sync_take_local`]): the host asks for one.
    pub fn sync_take_resync(&mut self) -> Option<String> {
        self.sync.as_mut()?.resync.take()
    }

    /// [`sync_take_local`](Self::sync_take_local) without sending: the diff of what runs before
    /// and after every command.
    pub(crate) fn sync_collect(&mut self) {
        let Some(st) = self.sync.as_mut() else { return };
        if !st.struct_log.is_empty() {
            // A structural command ran: its effect is exactly these ops, not a diff.
            let ops = std::mem::take(&mut st.struct_log);
            let before = st.keys.clone();
            let then_keys = before.clone();
            // The objects the command left, from those of the last diff.
            let mut state: HashMap<(SheetId, ObjKind), Vec<(u64, Json)>> = HashMap::new();
            for op in &ops {
                let Op::Lines { s, rows, at, count, insert, .. } = op else { continue };
                for kind in sync_obj::ALL {
                    let cur = state.entry((*s, kind)).or_insert_with(|| {
                        let items = st.last.sheets.iter().find(|x| x.sync_id == *s).map(|sh| kind.items(sh)).unwrap_or_default();
                        let ks = sync_obj::keys_for(&mut st.keys, *s, kind, items.len()).clone();
                        ks.into_iter().zip(items).collect()
                    });
                    let now = std::mem::take(cur);
                    let shift =
                        |it: &Json| sync_obj::survivors(vec![(0, it.clone())], kind, *rows, *at, *count, *insert).into_iter().next().map(|x| x.1);
                    *cur = if (sync_anchor::is_range_kind(kind) || sync_anchor::is_float_kind(kind)) && st.anchors.any(*s, kind) {
                        sync_anchor::step(&mut st.anchors, *s, kind, now, &shift)
                    } else {
                        now.into_iter().filter_map(|(k, it)| shift(&it).map(|n| (k, n))).collect()
                    };
                }
            }
            let names = sheet_names(&self.wb);
            for ((s, kind), v) in state {
                let tracked = (sync_anchor::is_range_kind(kind) || sync_anchor::is_float_kind(kind)) && st.anchors.any(s, kind);
                if tracked && let Some(si) = self.wb.sheets.iter().position(|x| x.sync_id == s) {
                    // The command's own result stands (a table's new column is named by it, a chart
                    // has the size it gave it) when it kept the same objects; the ranges and the
                    // places of the ones with a dead end are the ones worked out from the ids.
                    let Some(sh) = Arc::make_mut(&mut self.wb).sheet_mut(si) else { continue };
                    let mine = kind.items(sh);
                    let cur: Vec<(u64, Json)> = if mine.len() == v.len() { v.iter().map(|x| x.0).zip(mine).collect() } else { v };
                    let done = if sync_anchor::is_float_kind(kind) {
                        sync_anchor::settle_floats(&st.anchors, s, kind, cur, &st.lids, sh, &names)
                    } else {
                        sync_anchor::settle(&mut st.anchors, Some(&st.canchors), s, kind, cur, &st.lids)
                    };
                    kind.set_items(sh, done.iter().map(|x| x.1.clone()).collect());
                    st.keys.insert((s, kind), done.into_iter().map(|(k, _)| k).collect());
                    continue;
                }
                let now = self.wb.sheets.iter().find(|x| x.sync_id == s).map_or(0, |sh| kind.count(sh));
                if now == v.len() {
                    st.keys.insert((s, kind), v.into_iter().map(|(k, _)| k).collect());
                }
            }
            let mut ops = ops;
            if self.wb.sheets.iter().any(|sh| sh.tables.iter().any(|t| t.header_row)) {
                // The command also renames table columns and writes their header cells, which the
                // replay does not: what is left after replaying the ops on the old state is sent
                // as ordinary changes.
                let mut probe = DocState::new((*st.last).clone(), None, String::new());
                let mut pk = before;
                apply_to_doc(
                    &mut probe,
                    &ops,
                    &mut pk,
                    None,
                    None,
                    &mut sync_obj::Gate::new(sync_obj::GateMode::Off, &Default::default(), None),
                    false,
                    0,
                );
                // The ranges of the objects that lost an end are the ones the ids give (the
                // replay here has no ids): they are not a change to send.
                for ((s, kind), _) in st.anchors.recs.keys().map(|rk| ((rk.0, rk.1), ())).collect::<HashMap<_, _>>() {
                    let Some(pi) = probe.wb.sheets.iter().position(|x| x.sync_id == s) else { continue };
                    let Some(now) = self.wb.sheets.iter().find(|x| x.sync_id == s) else { continue };
                    let (mut items, now_items) = (kind.items(&probe.wb.sheets[pi]), kind.items(now));
                    let (pks, nks) = (
                        sync_obj::keys_for(&mut pk, s, kind, items.len()).clone(),
                        sync_obj::keys_for(&mut st.keys, s, kind, now_items.len()).clone(),
                    );
                    for (it, k) in items.iter_mut().zip(&pks) {
                        if let Some(n) = nks.iter().position(|x| x == k) {
                            sync_anchor::copy_ranges(kind, it, &now_items[n]);
                        }
                    }
                    // An object that is back (its lines came back, the ids say so) is not in the
                    // replay, which has no ids: it is not a new object.
                    let mut pks = pks;
                    for (n, k) in nks.iter().enumerate() {
                        if !pks.contains(k) && st.anchors.recs.contains_key(&(s, kind, *k)) {
                            let at = n.min(items.len());
                            items.insert(at, now_items[n].clone());
                            pks.insert(at, *k);
                        }
                    }
                    pk.insert((s, kind), pks);
                    if let Some(sh) = Arc::make_mut(&mut probe.wb).sheet_mut(pi) {
                        kind.set_items(sh, items);
                    }
                }
                let mut renum = Vec::new();
                let fresh = st.next_id.peek();
                let mut extra = diff_objects(&probe.wb, &self.wb, &mut pk, &mut st.next_id, &mut renum);
                follow_keys(st, &extra, fresh);
                fill_ends(&mut extra, &st.lids, &self.wb);
                if !extra.is_empty() {
                    st.keys = pk;
                    note_local(&mut st.anchors, &extra);
                    ops.extend(extra);
                }
                // New objects take the numbers the others give them too.
                if !renum.is_empty() {
                    sync_obj::renumber(Arc::make_mut(&mut self.wb), &renum);
                }
            }
            let edited: Vec<SheetId> = ops.iter().filter_map(|o| if let Op::Lines { s, .. } = o { Some(*s) } else { None }).collect();
            settle_series(&mut self.wb, &mut st.keys, &st.lids, &mut st.anchors, Some(&st.canchors), &edited);
            for sh in self.wb.sheets.iter() {
                sync_anchor::ensure_sheet(&mut st.anchors, &self.wb, sh, &mut st.keys, &st.lids);
            }
            let inv = inverse_of(&self.wb, &ops, &st.last, &st.keys, &then_keys);
            Self::hand_over(st, ops);
            st.last = self.wb.clone();
            st.edits += 1;
            st.last_inv = Some(inv.then(st.last_inv.take()));
            return;
        }
        // Sheets without an id (new, or a copy: a copy is given id 0 by its command) get one.
        if self.wb.sheets.iter().any(|s| s.sync_id == 0) {
            let wb = Arc::make_mut(&mut self.wb);
            for sh in wb.sheets.iter_mut().filter(|s| s.sync_id == 0) {
                Arc::make_mut(sh).sync_id = st.next_id.take();
            }
        }
        if self.wb.sheets.len() > 1 && self.wb.sheets.iter().any(|s| s.sync_id == FALLBACK) {
            let wb = Arc::make_mut(&mut self.wb);
            keep_name_scopes(wb, drop_fallback);
            // A formula naming the stand-in names no sheet now.
            crate::cmd::recalc_all(&mut self.calc, wb);
        }
        if !Arc::ptr_eq(&st.last, &self.wb) {
            let before = st.last.clone();
            let mut renum = Vec::new();
            let fresh = st.next_id.peek();
            let then_keys = st.keys.clone();
            let mut ops = diff_objects(&st.last, &self.wb, &mut st.keys, &mut st.next_id, &mut renum);
            follow_keys(st, &ops, fresh);
            // An undo or redo just applied: the keys it gave objects are the ones this edit gives
            // them now (the steps below name them so).
            if let Some(applied) = st.applied.take() {
                let mut alias = HashMap::new();
                for (sk, ks) in &st.keys {
                    if let Some(a) = applied.get(sk).filter(|a| a.len() == ks.len()) {
                        alias.extend(a.iter().zip(ks).filter(|(a, k)| a != k).map(|(a, k)| ((sk.0, sk.1, *a), *k)));
                    }
                }
                rename_keys(st, &alias);
            }
            fill_ends(&mut ops, &st.lids, &self.wb);
            note_local(&mut st.anchors, &ops);
            let mut sized: Vec<SheetId> = ops.iter().filter_map(sized_sheet).collect();
            sized.dedup();
            refit_sheets(&self.wb, &sized, &mut st.anchors, &mut st.keys, &st.lids);
            if !renum.is_empty() {
                sync_obj::renumber(Arc::make_mut(&mut self.wb), &renum);
            }
            // My own deletion of a sheet leaves what names it dangling the same way the others'
            // replay of it does.
            for op in &ops {
                if let Op::SheetDelete { id } = op {
                    st.lids.retain(|(s, _), _| s != id);
                }
                if let Op::SheetDelete { id } = op
                    && let Some(gone) = st.last.sheets.iter().find(|x| x.sync_id == *id)
                {
                    let order: Vec<String> = st.last.sheets.iter().map(|x| x.name.clone()).collect();
                    sync_obj::sheet_deleted(Arc::make_mut(&mut self.wb), &gone.name, &order);
                }
            }
            for sh in self.wb.sheets.iter() {
                sync_anchor::ensure_sheet(&mut st.anchors, &self.wb, sh, &mut st.keys, &st.lids);
            }
            st.last = self.wb.clone();
            if !ops.is_empty() {
                let inv = inverse_of(&self.wb, &[], &before, &st.keys, &then_keys);
                st.edits += 1;
                st.last_inv = Some(inv.then(st.last_inv.take()));
            } else if st.last_inv.is_none() {
                // The command wrote what was there.
                st.last_inv = Some(Inverse::Ops(Vec::new()));
            }
            Self::hand_over(st, ops);
        }
    }

    /// After a command ran (and its edit was collected): an undoable one (`label`: its name) is a
    /// step of the undo history, an undo's or redo's edit a step of the other one; other edits are
    /// not recorded.
    ///
    /// Invariant: an edit left out of the history moves no line (the recorded steps are moved over
    /// the others' ops only, in the rebase, not over mine). Every command that inserts or deletes
    /// rows or columns is undoable; one that is not, and moved lines, would leave the steps before
    /// it pointing at the wrong places.
    pub(crate) fn sync_record(&mut self, label: Option<&str>) {
        let Some(st) = self.sync.as_mut() else { return };
        #[cfg(test)]
        if st.last_inv.is_some() && NO_INVERSE.with(|f| f.replace(false)) {
            st.last_inv = Some(Inverse::None);
        }
        let inv = st.last_inv.take();
        match (st.replaying.take(), inv) {
            // An edit that cannot be taken back: the steps before it go too.
            (_, Some(Inverse::None)) => {
                st.hist.clear();
                st.hist_redo.clear();
            }
            // (A step that changed nothing is a step too, as without others.)
            (Some((undo, label)), inv) => {
                let inv = if let Some(Inverse::Ops(inv)) = inv { inv } else { Vec::new() };
                let step = Arc::new(Step { quiet: inv.is_empty(), inv, edit: st.edits, label });
                if undo { st.hist_redo.push(step) } else { st.hist.push(step) }
            }
            (None, Some(Inverse::Ops(inv))) if label.is_some() => {
                st.hist.push(Arc::new(Step { quiet: inv.is_empty(), inv, edit: st.edits, label: label.unwrap_or_default().to_string() }));
                if st.hist.len() > crate::UNDO_LIMIT {
                    st.hist.remove(0);
                }
                st.hist_redo.clear();
            }
            _ => {}
        }
    }

    /// My side of the sync state as it is before a command, to put back if the command takes more
    /// ids than are leased (see [`Self::sync_back`]). While the command runs, the ops it makes
    /// are held back from the client ([`Self::sync_release`] hands them over once it stands), so
    /// the client (with its log of the room) is not copied, nor the confirmed copy and its ids,
    /// keys and anchors: a command leaves those alone (only what comes in and a reset change them).
    /// The steps are shared, not copied (a step the command changes is copied then).
    ///
    /// A command run by another (a script's steps, a wrapper's command) takes none: the outer
    /// command's point holds for it, its ops are held with the outer one's, and taking more ids
    /// than are leased turns the outer command down whole.
    ///
    /// The local `keys`, `lids` and `anchors` are copied whole, and a drag runs an edit command
    /// every frame: measured (12-07) at about 0.16 ms a command with 3,000 merged ranges, growing
    /// with the objects. If sheets with tens of thousands of objects make drags stutter, make
    /// the three shared (`Arc`) or rebuild them from the confirmed copy only on an overrun.
    pub(crate) fn sync_point(&mut self) -> Option<SyncPoint> {
        let st = self.sync.as_mut()?;
        if st.next_id.over || st.held.is_some() {
            return None;
        }
        st.held = Some(Vec::new());
        #[cfg(debug_assertions)]
        let mark = room_mark(st);
        // (Every field, so that a new one is thought about here: kept, or left out and why.)
        let SyncState {
            client: _,
            confirmed: _,
            ckeys: _,
            clids: _,
            canchors: _,
            held: _,
            by: _,
            last,
            struct_log,
            next_id,
            keys,
            lids,
            anchors,
            healed,
            old_looked,
            names_moved,
            notices,
            rejected,
            // (What the last apply did: not part of a point to go back to.)
            line_edits: _,
            line_rev: _,
            hist,
            hist_redo,
            last_inv,
            replaying,
            applied,
            edits,
            sent,
            acked,
            split,
            out,
            send_cap,
            floor,
            gc_window,
            gc_floor,
            resync,
            wanted,
        } = &**st;
        Some(SyncPoint(Box::new(Point {
            last: last.clone(),
            struct_log: struct_log.clone(),
            next_id: next_id.clone(),
            keys: keys.clone(),
            lids: lids.clone(),
            anchors: anchors.clone(),
            healed: healed.clone(),
            old_looked: *old_looked,
            names_moved: *names_moved,
            notices: notices.clone(),
            rejected: rejected.clone(),
            hist: hist.clone(),
            hist_redo: hist_redo.clone(),
            last_inv: last_inv.clone(),
            replaying: replaying.clone(),
            applied: applied.clone(),
            edits: *edits,
            sent: *sent,
            acked: *acked,
            split: *split,
            out: *out,
            send_cap: *send_cap,
            floor: *floor,
            gc_window: *gc_window,
            gc_floor: *gc_floor,
            resync: resync.clone(),
            wanted: *wanted,
            #[cfg(debug_assertions)]
            mark,
        })))
    }

    /// Whether the command since `point` took ids past my leases.
    pub(crate) fn sync_overran(&self, point: &SyncPoint) -> bool {
        #[cfg(debug_assertions)]
        if let Some(st) = &self.sync {
            debug_assert_eq!(room_mark(st), point.0.mark, "a command changed the room's side of the sync state, which its point does not keep");
        }
        self.sync.as_ref().is_some_and(|st| st.next_id.over && !point.0.next_id.over)
    }

    /// The room's side of the sync state (the client, the confirmed copy and its ids, keys and
    /// anchors) is changed only outside commands: a command's point does not keep it (see
    /// [`Self::sync_point`]). Called first by everything that changes it: [`Self::sync_apply`]
    /// (and the replay it runs), [`Self::sync_take_local`], [`Self::sync_gc`], and in
    /// collab_host `sync_requeue`, `sync_abandon`, `sync_set_floor`, `sync_welcome_floor` and
    /// `sync_reapply`. A new one calls it too: [`room_mark`] counts sizes only and misses a change
    /// of values alone.
    pub(crate) fn sync_outside_command(&self) {
        debug_assert!(self.sync.as_ref().is_none_or(|st| st.held.is_none()), "the room's side of the sync state changed inside a command");
    }

    /// Puts my side of the sync state back as it was at `point` (the command is not done: what it
    /// made has not gone out, and the ops held back go), and tells the person to try again once
    /// more ids came; the host asks for as many as the command needed past my leases. `false`
    /// when that is more than [`WANTED_MAX`]: none are asked for, the person is told it is too big.
    pub(crate) fn sync_back(&mut self, point: SyncPoint) -> bool {
        let Some(st) = self.sync.as_mut() else { return true };
        let short = st.next_id.past;
        let Point {
            last,
            struct_log,
            next_id,
            keys,
            lids,
            anchors,
            healed,
            old_looked,
            names_moved,
            notices,
            rejected,
            hist,
            hist_redo,
            last_inv,
            replaying,
            applied,
            edits,
            sent,
            acked,
            split,
            out,
            send_cap,
            floor,
            gc_window,
            gc_floor,
            resync,
            wanted,
            ..
        } = *point.0;
        (st.last, st.struct_log, st.next_id, st.keys, st.lids, st.anchors) = (last, struct_log, next_id, keys, lids, anchors);
        (st.healed, st.old_looked, st.names_moved, st.notices, st.rejected) = (healed, old_looked, names_moved, notices, rejected);
        (st.hist, st.hist_redo, st.last_inv, st.replaying, st.applied) = (hist, hist_redo, last_inv, replaying, applied);
        (st.edits, st.sent, st.acked, st.split, st.out, st.send_cap) = (edits, sent, acked, split, out, send_cap);
        (st.floor, st.gc_window, st.gc_floor, st.resync) = (floor, gc_window, gc_floor, resync);
        st.held = None;
        let fits = short <= WANTED_MAX;
        st.wanted = if fits { wanted.max(short) } else { wanted };
        st.notices.push(if fits { IDS_SHORT } else { IDS_TOO_MANY }.into());
        fits
    }

    /// The command stands: the ops it made go to the client, to go out.
    pub(crate) fn sync_release(&mut self) {
        let Some(st) = self.sync.as_mut() else { return };
        for ops in st.held.take().unwrap_or_default() {
            st.client.local_edit(ops);
        }
    }

    /// Hands my ops over to the client, or holds them back while a command runs (see
    /// [`Self::sync_point`]).
    fn hand_over(st: &mut SyncState, ops: Vec<Op>) {
        match &mut st.held {
            Some(held) => held.push(ops),
            None => st.client.local_edit(ops),
        }
    }

    /// How many more ids than are leased a command turned down for want of them needed (0 when
    /// none was): the host asks for at least as many.
    pub fn sync_ids_wanted(&self) -> u64 {
        self.sync.as_ref().map_or(0, |st| st.wanted)
    }

    /// A command panicked (its workbook was put back as it was before it): what it logged of
    /// itself (line edits, a step being taken back) goes, and the room is read again, since the
    /// line ids may have moved with lines the workbook no longer has.
    /// `release`: this command took the point (an inner one leaves the held ops to it).
    pub(crate) fn sync_command_failed(&mut self, release: bool) {
        if release {
            self.sync_release();
        }
        let Some(st) = self.sync.as_mut() else { return };
        st.struct_log.clear();
        st.replaying = None;
        st.last_inv = None;
        st.resync.get_or_insert_with(|| "a command failed part way".to_string());
    }

    /// Whether a command that took a point is running (its ops are held).
    pub(crate) fn sync_in_command(&self) -> bool {
        self.sync.as_ref().is_some_and(|st| st.held.is_some())
    }

    /// Whether there is an edit of mine to take back (or to make again).
    pub fn sync_can_undo(&self, redo: bool) -> bool {
        self.sync.as_ref().is_some_and(|st| !if redo { &st.hist_redo } else { &st.hist }.is_empty())
    }

    /// The ops that take back my last edit (`redo`: make the last one taken back again), as they
    /// apply now: they leave what others changed since as they left it (a cell or setting someone
    /// else wrote after me stays theirs). `None` when there is none; empty when nothing of it is
    /// left (the person is told). The command running them collects what they change as an edit
    /// of mine (see [`crate::cmd::sync_run_inverse`]).
    pub(crate) fn sync_undo_take(&mut self, redo: bool) -> Option<Arc<Step>> {
        let st = self.sync.as_mut()?;
        let step = if redo { st.hist_redo.pop() } else { st.hist.pop() }?;
        if step.inv.is_empty() && !step.quiet {
            st.notices.push(UNDO_NOTHING.into());
        }
        st.replaying = Some((!redo, step.label.clone()));
        Some(step)
    }

    /// The undo (`redo`: redo) of `step` failed: what it changed before it failed is a step of the
    /// other history. When it changed nothing (the protection refused it before it began), the
    /// step goes back where it was, to be taken back once it can be (review 12-04 core W1).
    pub(crate) fn sync_undo_failed(&mut self, redo: bool, step: Arc<Step>) {
        self.sync_collect();
        let Some(st) = self.sync.as_mut() else { return };
        if st.last_inv.is_none() {
            st.replaying = None;
            if redo { st.hist_redo.push(step) } else { st.hist.push(step) }
            return;
        }
        self.sync_record(None);
    }

    /// My steps to take back and to make again, as they are (ops and all).
    #[cfg(test)]
    pub(crate) fn sync_history_debug(&self) -> String {
        self.sync.as_ref().map_or(String::new(), |st| format!("{:?} | {:?}", st.hist, st.hist_redo))
    }

    /// The names of my steps to take back and to make again, newest first (what the undo list
    /// shows while editing with others). `None` when not syncing.
    pub fn sync_history_labels(&self) -> Option<(Vec<String>, Vec<String>)> {
        let st = self.sync.as_ref()?;
        let names = |v: &[Arc<Step>]| v.iter().rev().map(|s| s.label.clone()).collect();
        Some((names(&st.hist), names(&st.hist_redo)))
    }

    /// Makes my last two steps one when they have the same name (a drag that runs its command
    /// over and over is one step, as without others): taking it back takes back both, the newer
    /// first.
    pub fn sync_coalesce_last(&mut self) {
        let Some(st) = self.sync.as_mut() else { return };
        let [.., prev, last] = st.hist.as_slice() else { return };
        if prev.label != last.label {
            return;
        }
        let Some(last) = st.hist.pop() else { return };
        let last = Arc::unwrap_or_clone(last);
        let Some(prev) = st.hist.last_mut().map(Arc::make_mut) else { return };
        // (The older step's ops are in the places the newer one's leave.)
        let older = std::mem::replace(&mut prev.inv, last.inv);
        prev.inv.extend(older);
        prev.edit = last.edit;
        prev.quiet &= last.quiet;
    }

    /// Applies ops of an undo step that are not line edits (see [`Self::sync_undo_take`]).
    pub(crate) fn sync_apply_inverse(&mut self, ops: &[Op]) {
        let Some(st) = self.sync.take() else { return };
        let mut keys = st.keys.clone();
        // (A sheet that comes back starts with no objects: the keys left from the deleted one go.)
        keys.retain(|(s, _), _| !ops.iter().any(|o| matches!(o, Op::SheetAdd { id, .. } if id == s)));
        let none = HashSet::new();
        let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Off, &none, None);
        apply_to_doc(self, ops, &mut keys, None, None, &mut gate, true, 0);
        let mut st = st;
        // A sheet my delete took that comes back is a new sheet: its old id is gone for everyone
        // (as a line's is), so it takes a new one, which the steps that named the old one name now.
        for op in ops {
            let Op::SheetAdd { id, .. } = op else { continue };
            let Some(si) = self.wb.sheets.iter().position(|x| x.sync_id == *id) else { continue };
            let new = st.next_id.take();
            if let Some(sh) = Arc::make_mut(&mut self.wb).sheet_mut(si) {
                sh.sync_id = new;
            }
            keys = keys.into_iter().map(|((s, k), v)| ((if s == *id { new } else { s }, k), v)).collect();
            rename_sheet(&mut st, *id, new);
        }
        st.applied = Some(keys);
        self.sync = Some(st);
    }

    /// Forgets the undo history (the document was opened again under it).
    pub fn sync_clear_history(&mut self) {
        if let Some(st) = self.sync.as_mut() {
            st.hist.clear();
            st.hist_redo.clear();
        }
    }

    /// Takes my undo and redo steps out, with what they were made on, before the workbook is
    /// closed for a reset; [`Self::sync_restore_history`] puts them back on the reopened saved
    /// copy. `None` when not syncing.
    pub fn sync_take_history(&mut self) -> Option<SyncHistory> {
        self.sync_collect();
        let st = self.sync.as_mut()?;
        Some(SyncHistory {
            hist: std::mem::take(&mut st.hist),
            redo: std::mem::take(&mut st.hist_redo),
            wb: self.wb.clone(),
            lids: st.lids.clone(),
            keys: st.keys.clone(),
            acked: st.acked,
            sent: st.sent,
        })
    }

    /// After a reset (the saved copy joined with its meta, and my unconfirmed edits laid on it
    /// again): puts back the steps [`Self::sync_take_history`] took. What changed meanwhile (the
    /// edits of others, and mine that were lost) reaches them as an edit of others does: they
    /// move with its lines, and a cell or setting it wrote stays as it is now. `lost`: how many of
    /// my unconfirmed edits could not be laid again; `rejected`: the server turned my batch on its
    /// way down. The steps of my unconfirmed edits go when some were lost (the edits are not
    /// told apart once sent), else those of the batch turned down; the confirmed ones stay.
    /// (Without meta the lines and objects have other ids and keys: the history starts again.)
    pub fn sync_restore_history(&mut self, h: SyncHistory, lost: usize, rejected: bool) {
        let SyncHistory { mut hist, mut redo, wb, mut lids, mut keys, acked, sent } = h;
        let Some(mut st) = self.sync.take() else { return };
        let keep = |s: &Arc<Step>| s.edit <= acked || (lost == 0 && !(rejected && s.edit <= sent));
        hist.retain(keep);
        redo.retain(keep);
        // What takes the local model then to the one now, in its places then: the line edits
        // (by their ids), then the rest as a diff of the two once the lines match.
        let mut theirs = line_edits(&mut lids, &mut st.lids.clone());
        let calc = std::mem::replace(&mut self.calc, gridcraft_calc::Calc::new());
        let mut then = DocState { sync: None, ..self.clone() };
        self.calc = calc;
        then.wb = wb;
        let none = HashSet::new();
        let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Off, &none, None);
        apply_to_doc(&mut then, &theirs, &mut keys, None, None, &mut gate, false, 0);
        // (Objects others put in meanwhile take keys here that no step names.)
        let mut lease = Lease::new(UNDO_KEYS, u64::MAX >> 4);
        theirs.extend(diff_objects(&then.wb, &self.wb, &mut keys, &mut lease, &mut Vec::new()));
        rebase(&mut hist, &theirs, None, u64::MAX);
        rebase(&mut redo, &theirs, None, u64::MAX);
        // Counted as this state counts: the unconfirmed ones laid again go out with the next
        // batch (edit 1), the rest are confirmed (edit 0).
        for s in hist.iter_mut().chain(redo.iter_mut()) {
            Arc::make_mut(s).edit = u64::from(s.edit > acked);
        }
        if hist.iter().chain(&redo).any(|s| s.edit > 0) {
            st.edits = st.edits.max(1);
        }
        st.hist = hist;
        st.hist_redo = redo;
        self.sync = Some(st);
    }

    /// The edits of others turned down since the last call (`rev: why`), for the host's log (see
    /// [`crate::sync_check`]).
    pub fn sync_take_rejected(&mut self) -> Vec<String> {
        self.sync.as_mut().map(|st| std::mem::take(&mut st.rejected)).unwrap_or_default()
    }

    /// The line edits of others the last [`Self::sync_apply`] made here, in order: the sheet they
    /// were on (by its name then) and the edit as formulas see it. A formula still being typed
    /// follows them as the workbook's formulas did (see `gridcraft_formula::adjust::adjust`).
    pub fn sync_line_edits(&self) -> &[(String, Edit)] {
        self.sync.as_ref().map(|st| &st.line_edits[..]).unwrap_or_default()
    }

    /// The server order of the last row or column edit this side has, anyone's (for the ones made
    /// before it joined, the order it joined at). A place someone sends with a smaller one was
    /// taken before a line edit this side has: its coordinates may be off by it.
    pub fn sync_line_rev(&self) -> u64 {
        self.sync.as_ref().map_or(0, |st| st.line_rev)
    }

    /// The key of the comment thread at `cell` on sheet `si` while syncing: the thread keeps it when its row or
    /// column moves, and a new thread on the same cell gets another. `None` when not syncing.
    pub fn sync_comment_key(&self, si: usize, cell: CellRef) -> Option<(SheetId, u64)> {
        let st = self.sync.as_ref()?;
        let sh = self.wb.sheets.get(si)?;
        let i = sh.comments.keys().position(|c| *c == cell)?;
        let keys = st.keys.get(&(sh.sync_id, ObjKind::Comment)).filter(|k| k.len() == sh.comments.len())?;
        Some((sh.sync_id, keys[i]))
    }

    /// Whether the comment thread `key` is still on the sheet with sync id `sheet` (see [`Self::sync_comment_key`]).
    /// `None` when not syncing (a reloaded copy waiting to join): it can't be told yet.
    pub fn sync_has_comment(&self, sheet: SheetId, key: u64) -> Option<bool> {
        self.sync.as_ref().map(|st| st.keys.get(&(sheet, ObjKind::Comment)).is_some_and(|k| k.contains(&key)))
    }

    /// What the person should be told since the last call (the status bar shows it).
    pub fn sync_take_notices(&mut self) -> Vec<String> {
        self.sync.as_mut().map(|st| std::mem::take(&mut st.notices)).unwrap_or_default()
    }

    /// My merge was ordered after one it overlaps, so the server did not take it: it goes from the
    /// local sheet too, the person is told (unless it was the same area, which is merged anyway), and
    /// undo and redo must not bring it back: their snapshots lose the same area.
    fn merge_lost(&mut self, st: &mut SyncState, s: SheetId, key: u64) -> bool {
        let Some(si) = self.wb.sheets.iter().position(|x| x.sync_id == s) else { return false };
        let len = self.wb.sheets[si].merges.len();
        let ks = sync_obj::keys_for(&mut st.keys, s, ObjKind::Merge, len);
        let area = if let Some(p) = ks.iter().position(|k| *k == key) {
            ks.remove(p);
            let area = self.wb.sheets[si].merges[p];
            if let Some(sh) = Arc::make_mut(&mut self.wb).sheet_mut(si) {
                sh.merges.remove(p);
            }
            area
        } else {
            // Kept away by the one ordered before it: it is only in the anchors.
            let hidden = st.anchors.recs.get(&(s, ObjKind::Merge, key)).and_then(|r| r.hidden.clone());
            let Some(area) = hidden.and_then(|h| serde_json::from_value::<RangeRef>(h).ok()) else { return false };
            area
        };
        st.anchors.recs.remove(&(s, ObjKind::Merge, key));
        if let Some(si) = self.wb.sheets.iter().position(|x| x.sync_id == s) {
            settle_kind(self, &mut st.keys, &st.lids, &mut st.anchors, Some(&st.canchors), si, ObjKind::Merge);
        }
        let same = st.confirmed.wb.sheets.iter().any(|x| x.sync_id == s && x.merges.contains(&area));
        if !same {
            st.notices.push(MERGE_DROPPED.into());
            for h in self.undo.iter_mut().chain(self.redo.iter_mut()) {
                if let Some(i) = h.wb.sheets.iter().position(|x| x.sync_id == s && x.merges.contains(&area))
                    && let Some(sh) = Arc::make_mut(&mut h.wb).sheet_mut(i)
                {
                    sh.merges.retain(|m| *m != area);
                }
            }
        }
        true
    }

    /// Applies entries of the ordered stream (see [`SyncClient::receive`]): each goes to the
    /// confirmed model as the server ordered it and to the local one moved behind my unconfirmed
    /// edits. Local edits are diffed first, so none is lost under a remote op. The calculation
    /// runs once per entry. A document that was unchanged stays unchanged. Returns the batch to
    /// send next, if any.
    pub fn sync_apply(&mut self, incoming: &[Entry<Op>]) -> Result<Vec<Batch<Op>>, String> {
        self.sync_outside_command();
        self.sync_collect();
        let Some(mut st) = self.sync.take() else { return Err("simultaneous editing is not on".into()) };
        let clean = !self.is_dirty();
        let mut result = Ok(());
        let mut changed = false;
        let mut list_touched = false;
        st.line_edits.clear();
        for entry in incoming {
            // My unconfirmed edits before the entry and after (copied once each: a large paste
            // waiting to be confirmed is many cells).
            let before = st.client.pending();
            // My unconfirmed merges: the server may turn one down when it orders it.
            let mine: Vec<(SheetId, u64)> = before
                .iter()
                .filter_map(|o| {
                    if let Op::Obj { s, kind: ObjKind::Merge, key, edit: ObjEdit::Put { props: None, .. } } = o { Some((*s, *key)) } else { None }
                })
                .collect();
            // An entry with an op that fails the checks is taken in with none (every editor turns
            // the same ones down, so the room stays in step and goes on).
            let emptied;
            let entry = match crate::sync_check::check_ops(&entry.ops) {
                Ok(()) => entry,
                Err(e) => {
                    log::warn!("sync: an edit ordered {} was turned down: {e}", entry.rev);
                    st.rejected.push(format!("{}: {e}", entry.rev));
                    emptied = Entry { rev: entry.rev, base: entry.base, own: entry.own, ops: Vec::new() };
                    &emptied
                }
            };
            // The sheets my unconfirmed edits move floating objects or the print area on (before
            // the entry is transformed over them: one it drops still moved them here).
            let mut moved: Vec<(SheetId, u8)> = before.iter().filter_map(position_sheet).collect();
            drop(before);
            let got = match st.client.receive(entry) {
                Ok(g) => g,
                Err(e) => {
                    result = Err(e.to_string());
                    break;
                }
            };
            if got.old {
                continue;
            }
            let pend = st.client.pending();
            if got.own {
                st.out = false;
                // A batch that left part of my edits behind confirms them only with the last part.
                if !st.split {
                    st.acked = st.sent;
                }
            } else {
                let lines = pend.iter().any(|o| matches!(o, Op::Lines { .. }));
                for redo in [false, true] {
                    let stack = if redo { &mut st.hist_redo } else { &mut st.hist };
                    rebase(stack, &got.local, (!lines).then_some(&got.confirmed[..]), st.acked);
                }
            }
            let none = std::collections::HashSet::new();
            let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Confirmed, &none, None);
            apply_to_doc(&mut st.confirmed, &got.confirmed, &mut st.ckeys, Some(&mut st.clids), Some(&mut st.canchors), &mut gate, false, entry.rev);
            let own: std::collections::HashSet<u64> = pend
                .iter()
                .filter_map(|o| if let Op::Obj { key, edit: ObjEdit::Put { props: None, .. }, .. } = o { Some(*key) } else { None })
                .collect();
            if got.confirmed.iter().any(|o| matches!(o, Op::Lines { .. })) {
                st.line_rev = entry.rev;
            }
            for op in &got.local {
                if let Op::Lines { s, rows, at, count, insert, holes, .. } = op
                    && let Some(sh) = self.wb.sheets.iter().find(|x| x.sync_id == *s)
                {
                    let axis = if *rows { Axis::Rows } else { Axis::Cols };
                    let edit = match (*insert, holes.is_empty()) {
                        (true, _) => Edit::Insert { axis, at: *at, count: *count },
                        (false, true) => Edit::Delete { axis, at: *at, count: *count },
                        (false, false) => Edit::DeleteKeep { axis, at: *at, count: *count, keep: holes.clone() },
                    };
                    st.line_edits.push((sh.name.clone(), edit));
                }
            }
            let mut gate = sync_obj::Gate::new(sync_obj::GateMode::Local, &own, Some(&st.ckeys)).with_anchors(&st.canchors);
            if apply_to_doc(self, &got.local, &mut st.keys, Some(&mut st.lids), Some(&mut st.anchors), &mut gate, true, entry.rev) {
                changed = true;
            }
            if gate.pushed_off {
                st.notices.push(PUSHED_OFF.into());
            }
            // A table of mine stepped aside: my unconfirmed formulas that named it name it by its
            // new name now (the transform rewrote them), and the replay below sets them so here.
            let stepped = got.local.iter().any(|o| crate::sync_xform::step_aside(o).is_some());
            // An object of mine that the transform of my unconfirmed add dropped (its cell went with a
            // line the other side took) is gone here too, as it is in the confirmed model.
            for si in 0..self.wb.sheets.len() {
                let s = self.wb.sheets[si].sync_id;
                for kind in sync_obj::ALL.into_iter().filter(|k| k.cell_bound()) {
                    // Only a sheet whose local keys were ever edited can hold such an object.
                    let Some(lk) = st.keys.get(&(s, kind)) else { continue };
                    // The confirmed keys (none listed: the initial ones of the confirmed list).
                    let ck: Vec<u64> = match st.ckeys.get(&(s, kind)) {
                        Some(k) => k.clone(),
                        None => {
                            let n = st.confirmed.wb.sheets.iter().find(|x| x.sync_id == s).map_or(0, |c| kind.count(c));
                            sync_obj::keys_for(&mut st.ckeys, s, kind, n).clone()
                        }
                    };
                    if !lk.iter().any(|k| !ck.contains(k) && !own.contains(k)) {
                        continue;
                    }
                    let items = kind.items(&self.wb.sheets[si]);
                    let ks = sync_obj::keys_for(&mut st.keys, s, kind, items.len()).clone();
                    let (kk, ii): (Vec<u64>, Vec<Json>) = ks.into_iter().zip(items).filter(|(k, _)| ck.contains(k) || own.contains(k)).unzip();
                    if let Some(sh) = Arc::make_mut(&mut self.wb).sheet_mut(si) {
                        kind.set_items(sh, ii);
                    }
                    st.keys.insert((s, kind), kk);
                    changed = true;
                }
            }
            for op in &got.confirmed {
                if let Op::Obj { s, kind: ObjKind::Merge, key, edit: ObjEdit::Put { props: None, .. } } = op
                    && mine.contains(&(*s, *key))
                    && !st.ckeys.get(&(*s, ObjKind::Merge)).is_some_and(|k| k.contains(key))
                    && !st.canchors.recs.contains_key(&(*s, ObjKind::Merge, *key))
                    && self.merge_lost(&mut st, *s, *key)
                {
                    changed = true;
                }
            }
            // The local id lists are the confirmed ones with my unconfirmed line edits put on them
            // (nothing else): the order of the dead lines is then the same on every client, and
            // the objects stand where the ids put them.
            // (With no line edit of mine on its way the replayed lists are the confirmed ones.)
            let replays = pend.iter().any(|o| matches!(o, Op::Lines { .. } | Op::SheetDelete { .. }));
            let differ = if replays {
                let replayed = replay_lids(&st.clids, &pend);
                let differ = lids_differ(&replayed, &st.lids);
                st.lids = replayed;
                differ
            } else {
                let differ = lids_differ(&st.clids, &st.lids);
                copy_changed_lids(&mut st.lids, &st.clids);
                differ
            };
            // (Settling can put back a table the line edits hid, or move one: what refers to it is
            // worked out again below.)
            let tables = table_ranges(&self.wb);
            if !differ.is_empty() {
                if settle_sheets(self, &mut st.keys, &st.lids, &mut st.anchors, Some(&st.canchors), &differ) {
                    changed = true;
                    if !st.client.has_pending() {
                        RESOLVED_AGAIN.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                }
            } else {
                // The confirmed model lists its objects in the order the server ordered them.
                let mut on: Vec<SheetId> = got
                    .confirmed
                    .iter()
                    .filter_map(|o| match o {
                        Op::Lines { s, .. } => Some(*s),
                        Op::Obj { s, kind, .. } if sync_anchor::is_range_kind(*kind) || sync_anchor::is_float_kind(*kind) => Some(*s),
                        _ => None,
                    })
                    .collect();
                on.sort_unstable();
                on.dedup();
                if !on.is_empty() && settle_sheets(self, &mut st.keys, &st.lids, &mut st.anchors, Some(&st.canchors), &on) {
                    changed = true;
                }
            }
            if table_ranges(&self.wb) != tables {
                crate::cmd::recalc_all(&mut self.calc, Arc::make_mut(&mut self.wb));
            }
            // A floating object sized by its cells (a resize keeps its size and a line edit sizes it
            // from its far corner) and the print area (a range of positions) come out of crossed
            // edits by the order they are applied in. Locally they are the confirmed ones with my
            // unconfirmed edits replayed on them (as the server will order them).
            moved.extend(pend.iter().filter_map(position_sheet));
            if replay_positions(self, &mut st, &got.confirmed, moved, stepped) {
                changed = true;
            }
            let named = |o: &Op| matches!(o, Op::Prop { p: SheetProp::Name(_), .. } | Op::SheetAdd { .. });
            if (got.confirmed.iter().any(named) || pend.iter().any(named)) && replay_sheet_names(self, &st, &pend) {
                changed = true;
                st.names_moved = true;
            }
            list_touched |= got.local.iter().chain(&got.confirmed).any(Op::is_list);
            st.names_moved |=
                got.local.iter().chain(&got.confirmed).any(|o| o.is_list() || matches!(o, Op::Name { .. } | Op::Prop { p: SheetProp::Name(_), .. }));
        }
        if list_touched {
            // Two people adding after the same sheet: the order is the confirmed one with my
            // unconfirmed sheet ops replayed on it (and after my own batch is confirmed, it
            // is the confirmed one).
            let mut order = sheet_ids(&st.confirmed.wb);
            for op in st.client.pending().iter().filter(|o| o.is_list()) {
                order_apply(&mut order, op);
            }
            let active_id = self.wb.sheets.get(self.wb.active_sheet).map(|s| s.sync_id);
            if sheet_ids(&self.wb) != order {
                let wb = Arc::make_mut(&mut self.wb);
                keep_name_scopes(wb, |wb| reorder(wb, &order));
                if let Some(i) = active_id.and_then(|id| wb.sheets.iter().position(|s| s.sync_id == id)) {
                    wb.active_sheet = i;
                }
                // Cell dependencies are kept by sheet position.
                crate::cmd::recalc_all(&mut self.calc, wb);
                changed = true;
            }
        }
        if result.is_ok() && !st.client.has_pending() && !incoming.is_empty() {
            // Nothing pending: the lists of the lines that are gone stay as the confirmed ones are
            // (a sheet that is gone has none).
            let keys: Vec<_> = st.lids.keys().chain(st.clids.keys()).copied().collect();
            let live = |wb: &Workbook, id: SheetId| id != FALLBACK && wb.sheets.iter().any(|x| x.sync_id == id);
            for k in keys {
                if !live(&self.wb, k.0) || !live(&st.confirmed.wb, k.0) {
                    st.lids.remove(&k);
                    st.clids.remove(&k);
                }
            }
            // Nothing of mine is on its way: the workbook is what the server has. Edits that were
            // transformed over each other in a different order (the ranges of a formula after a
            // delete and an insert that crossed) can differ in their effect; the ordered result wins.
            let ops = diff(&self.wb, &st.confirmed.wb);
            let mut mended = !ops.is_empty();
            if mended
                && apply_to_doc(
                    self,
                    &ops,
                    &mut st.keys,
                    None,
                    None,
                    &mut sync_obj::Gate::new(sync_obj::GateMode::Off, &Default::default(), None),
                    true,
                    0,
                )
            {
                changed = true;
                for op in &ops {
                    count_heal_kind(match op {
                        Op::Cells { items, .. } if items.iter().any(|i| i.2.as_ref().is_some_and(|c| c.formula.is_some())) => {
                            "ops Cells(formula)".into()
                        }
                        Op::Cells { .. } => "ops Cells(other)".into(),
                        Op::Obj { kind, .. } => format!("ops Obj {kind:?}"),
                        other => format!("ops {}", format!("{other:?}").split(' ').next().unwrap_or("?")),
                    });
                }
                note_heal(&mut st.healed, || format!("ops {ops:?}"));
            }
            // The objects too: the ops alone make each list the server's. One that is not is
            // reported (the tests assert there is none) and left as it is: the person's view does
            // not jump to a copy of the server's list.
            for csh in st.confirmed.wb.sheets.iter() {
                if csh.sync_id == FALLBACK {
                    continue;
                }
                let Some(si) = self.wb.sheets.iter().position(|x| x.sync_id == csh.sync_id) else { continue };
                for kind in sync_obj::ALL {
                    let local_keys = st.keys.get(&(csh.sync_id, kind)).cloned();
                    if kind.same(&self.wb.sheets[si], csh) {
                        if let Some(k) = st.ckeys.get(&(csh.sync_id, kind)) {
                            st.keys.insert((csh.sync_id, kind), k.clone());
                        } else {
                            st.keys.remove(&(csh.sync_id, kind));
                        }
                    } else {
                        let mut align = false;
                        {
                            let (l, r) = (kind.items(&self.wb.sheets[si]), kind.items(csh));
                            // Pair by object key when both lists carry them (else by position), so a
                            // shifted list does not look like a field difference.
                            let ck = st.ckeys.get(&(csh.sync_id, kind));
                            let pairs: Vec<(String, Option<&Json>, Option<&Json>)> = match (&local_keys, ck) {
                                (Some(lk), Some(ck)) if lk.len() == l.len() && ck.len() == r.len() => {
                                    // (Places by key: a list of many objects is not searched once per key.)
                                    let place = |keys: &[u64]| -> HashMap<u64, usize> {
                                        let mut m = HashMap::with_capacity(keys.len());
                                        for (i, k) in keys.iter().enumerate() {
                                            m.entry(*k).or_insert(i);
                                        }
                                        m
                                    };
                                    let (lp, cp) = (place(lk), place(ck));
                                    let mut all: Vec<u64> = lk.clone();
                                    all.extend(ck.iter().filter(|k| !lp.contains_key(k)));
                                    all.iter()
                                        .map(|k| (format!("key{k}"), lp.get(k).and_then(|i| l.get(*i)), cp.get(k).and_then(|i| r.get(*i))))
                                        .collect()
                                }
                                _ => (0..l.len().max(r.len())).map(|i| (i.to_string(), l.get(i), r.get(i))).collect(),
                            };
                            let why: Vec<String> = pairs
                                .into_iter()
                                .filter(|(_, a, b)| a != b)
                                .map(|(i, a, b)| match (a, b) {
                                    (Some(a), Some(b)) => {
                                        fn leaves(path: String, a: &Json, b: &Json, out: &mut Vec<String>) {
                                            match (a, b) {
                                                (Json::Object(x), Json::Object(y)) => {
                                                    for k in x.keys().chain(y.keys()).collect::<std::collections::BTreeSet<_>>() {
                                                        leaves(
                                                            format!("{path}.{k}"),
                                                            x.get(k).unwrap_or(&Json::Null),
                                                            y.get(k).unwrap_or(&Json::Null),
                                                            out,
                                                        );
                                                    }
                                                }
                                                (Json::Array(x), Json::Array(y)) if x.len() == y.len() => {
                                                    for (i, (p, q)) in x.iter().zip(y).enumerate() {
                                                        leaves(format!("{path}[{i}]"), p, q, out);
                                                    }
                                                }
                                                _ if a != b => out.push(format!("{path}: {a} vs {b}")),
                                                _ => {}
                                            }
                                        }
                                        let mut fields = Vec::new();
                                        leaves(String::new(), a, b, &mut fields);
                                        format!("#{i} {}", fields.join("; "))
                                    }
                                    (Some(a), None) => format!("#{i} only local {a}"),
                                    (None, Some(b)) => format!("#{i} only server {b}"),
                                    _ => String::new(),
                                })
                                .collect();
                            if why.is_empty() {
                                // The same objects under the same keys, only listed in another order
                                // (one that came back goes last here, where the order of the others
                                // put it elsewhere): metadata, counted apart from the heals.
                                ORDER_ALIGNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            } else {
                                for k in heal_object_keys(kind, &why) {
                                    count_heal_kind(k);
                                }
                                note_heal(&mut st.healed, || {
                                    format!(
                                        "{kind:?} of sheet {} [local sheets {:?} / server sheets {:?}]: {}",
                                        csh.sync_id,
                                        self.wb.sheets.iter().map(|x| format!("{}={}", x.sync_id, x.name)).collect::<Vec<_>>(),
                                        st.confirmed.wb.sheets.iter().map(|x| format!("{}={}", x.sync_id, x.name)).collect::<Vec<_>>(),
                                        why.join(" | ")
                                    )
                                });
                                align = kind == ObjKind::Table && local_keys.is_some() && local_keys.as_ref() == st.ckeys.get(&(csh.sync_id, kind));
                            }
                        }
                        // A table's definition (its range and column names) the ops left otherwise
                        // here (seed 6824: a column name made up where edits met, see
                        // sim-impl-grid.md) is set to the server's, so formulas on its columns
                        // agree: the same tables under the same keys, only their fields differ.
                        if align && let Some(sh) = Arc::make_mut(&mut self.wb).sheet_mut(si) {
                            kind.set_items(sh, kind.items(csh));
                            mended = true;
                        }
                    }
                }
            }
            // Which sheet a name pointed at changed along the way (sheets added, moved, renamed,
            // names), so a value worked out in between can be stale although the formula is the
            // server's: all are worked out again. So they are when the resync had to change
            // something. Line edits alone worked every value out as they came (their commit).
            if std::mem::take(&mut st.names_moved) || mended {
                let values = |wb: &Workbook| -> Vec<Vec<Value>> { wb.sheets.iter().map(|s| s.cells.iter().map(|(_, c)| c.value.clone()).collect()).collect() };
                // (Values that were stale count as a heal; looked at in tests only.)
                let before = cfg!(test).then(|| values(&self.wb));
                crate::cmd::recalc_all(&mut self.calc, Arc::make_mut(&mut self.wb));
                if before.is_some_and(|b| b != values(&self.wb)) {
                    count_heal_kind("values".into());
                    note_heal(&mut st.healed, || "values".into());
                }
                changed = true;
            }
            share_same_bands(&mut st.confirmed.wb, &self.wb);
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

    /// The confirmed workbook as it is (no values): for checks that look at its shape.
    #[cfg(test)]
    pub(crate) fn sync_confirmed_shape(&self) -> Option<Arc<Workbook>> {
        Some(self.sync.as_ref()?.confirmed.wb.clone())
    }

    /// The confirmed workbook with its values calculated: what a saved copy is made from.
    pub fn sync_confirmed(&self) -> Option<Workbook> {
        let st = self.sync.as_ref()?;
        let mut wb = (*st.confirmed.wb).clone();
        let mut calc = gridcraft_calc::Calc::new();
        calc.recalc_all(&mut wb);
        Some(wb)
    }

    /// Ops not yet ordered back (the batch on its way, and what waits behind it).
    /// What the idle resync changed so far (empty when the ops alone made the documents equal).
    pub fn sync_healed(&self) -> Vec<String> {
        self.sync.as_ref().map(|s| s.healed.clone()).unwrap_or_default()
    }

    pub fn sync_pending(&self) -> usize {
        self.sync.as_ref().map_or(0, |s| s.client.pending().len())
    }

    /// The rev of the last entry applied.
    pub fn sync_rev(&self) -> u64 {
        self.sync.as_ref().map_or(0, |s| s.client.rev())
    }
}

impl crate::Session {
    /// A command inserted or deleted lines of sheet `sheet` of the active document.
    pub(crate) fn sync_log_lines(&mut self, sheet: usize, axis: Axis, at: u32, count: u32, insert: bool) {
        if let Ok(d) = self.doc_mut() {
            d.sync_log_lines(sheet, axis == Axis::Rows, at, count, insert);
        }
    }
}

/// The cells and line settings of the lines a delete leaves standing, by their place among them.
struct Stash {
    cells: Vec<(u32, u32, gridcraft_model::Cell)>,
    lines: Vec<(u32, gridcraft_model::LineInfo)>,
}

fn hole_lines(at: u32, holes: &[(u32, u32)]) -> Vec<u32> {
    holes.iter().flat_map(|(off, len)| (at + off)..(at + off + len)).collect()
}

/// How many cells [`stash_holes`] keeps aside (timing in tests).
#[cfg(test)]
pub(crate) fn stash_len(wb: &Workbook, si: usize, rows: bool, at: u32, holes: &[(u32, u32)]) -> usize {
    stash_holes(wb, si, rows, at, holes).cells.len()
}

fn stash_holes(wb: &Workbook, si: usize, rows: bool, at: u32, holes: &[(u32, u32)]) -> Stash {
    let mut stash = Stash { cells: Vec::new(), lines: Vec::new() };
    let Some(sh) = wb.sheets.get(si) else { return stash };
    let lines = hole_lines(at, holes);
    if rows {
        // A row's cells are looked up by row.
        for (k, &line) in lines.iter().enumerate() {
            stash.cells.extend(sh.cells.row(line, 0, MAX_COLS - 1).map(|(col, cell)| (k as u32, col, cell.clone())));
        }
    } else {
        // The columns' cells in one pass over the sheet.
        let at_k: HashMap<u32, u32> = lines.iter().enumerate().map(|(k, &l)| (l, k as u32)).collect();
        stash.cells.extend(sh.cells.iter().filter_map(|(c, cell)| at_k.get(&c.col).map(|&k| (k, c.row, cell.clone()))));
    }
    for (k, line) in lines.into_iter().enumerate() {
        if let Some(l) = if rows { sh.rows.get(&line) } else { sh.cols.get(&line) } {
            stash.lines.push((k as u32, *l));
        }
    }
    stash
}

/// Puts the stashed lines back at `at` (after the span `count` was deleted and `held` lines
/// inserted); their formulas are moved the way the span's delete and the insert move them.
fn restore_holes(cx: &mut crate::cmd::Ctx, si: usize, axis: Axis, at: u32, count: u32, holes: &[(u32, u32)], stash: &Stash) {
    let rows = axis == Axis::Rows;
    let name = cx.wb.sheet(si).map(|s| s.name.clone()).unwrap_or_default();
    let edit = Edit::DeleteKeep { axis, at, count, keep: holes.to_vec() };
    let Some(sh) = cx.wb.sheet_mut(si) else { return };
    for (k, other, cell) in &stash.cells {
        let mut cell = cell.clone();
        if let Some(e) = cell.formula.as_ref().and_then(|f| f.expr()) {
            let e = gridcraft_formula::adjust::adjust(e, &name, &name, &edit);
            cell.formula = Some(Arc::new(gridcraft_model::Formula::from_expr(e)));
        }
        let at = at + k;
        sh.cells.set(if rows { CellRef::new(at, *other) } else { CellRef::new(*other, at) }, cell);
    }
    for (k, l) in &stash.lines {
        if rows {
            sh.rows.insert(at + k, *l);
        } else {
            sh.cols.insert(at + k, *l);
        }
    }
}
