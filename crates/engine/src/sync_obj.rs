//! Simultaneous editing of a sheet's objects: merged areas, conditional formats, validations,
//! tables, charts, images, shapes, sparklines, slicers, the filter and pivot tables (whose source
//! text travels as it is and which no line edit moves, as in a plain sheet).
//!
//! An object is a JSON value that lives under a key in its sheet's list of that kind. The key is
//! a room-wide id: a client gives a new object one from its leased range, and the objects a
//! document starts with get keys worked out from their place (every client agrees on them).
//! The keys are kept apart from the model, in [`Keys`], parallel to each list.
//!
//! * `Put` with no property list adds the object (a merged area already there is not added twice).
//! * `Put` with a property list changes those top-level properties of the object that has the
//!   key: of two writes of one property the later wins, writes of other properties both stay.
//! * `Del` removes the object; a change to an object that is gone is dropped.
//!
//! A line edit moves the ranges of every object the way the command does (`shift_sheet_features`
//! runs on a one-object sheet), also for an op that is still on its way.

use std::collections::HashMap;

use gridcraft_formula::adjust::{Axis, Edit};
use gridcraft_model::{Sheet, Workbook};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use crate::sync::{SheetId, from_wire_text, host_name, to_wire_text};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ObjKind {
    Merge,
    CondFormat,
    Validation,
    Table,
    Chart,
    Image,
    Shape,
    Sparkline,
    Slicer,
    Filter,
    Comment,
    Link,
    EditRange,
    Picture,
    Pivot,
    /// A reply of a comment (one object per reply, listed in the comments' cell order and then in
    /// thread order): two people replying at once both keep their reply. Last in the
    /// list, so that the comment it hangs on is in place first and the tags of the kinds before
    /// it (see [`initial_key`]) stay as they were.
    ///
    /// A reply is only added or deleted: no command changes one in place. [`diff`] knows a reply
    /// only by what it is, so a change would go as a delete and a new reply, which the others put
    /// after the cell's replies, not where it was. A command that edits a reply needs a key match
    /// for replies first.
    Reply,
}

pub const ALL: [ObjKind; 16] = [
    ObjKind::Merge,
    ObjKind::CondFormat,
    ObjKind::Validation,
    ObjKind::Table,
    ObjKind::Chart,
    ObjKind::Image,
    ObjKind::Shape,
    ObjKind::Sparkline,
    ObjKind::Slicer,
    ObjKind::Filter,
    ObjKind::Comment,
    ObjKind::Link,
    ObjKind::EditRange,
    ObjKind::Picture,
    ObjKind::Pivot,
    ObjKind::Reply,
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ObjEdit {
    /// `props: None` adds the object; `Some` changes those properties of it.
    Put {
        item: Json,
        props: Option<Vec<String>>,
        /// The ids of the lines the object's range ends stand on (4 per range: row start, row
        /// end, column start, column end; 0 = unknown), for the kinds whose ends are ids.
        #[serde(default, skip_serializing_if = "Vec::is_empty", with = "crate::sync_wire::ids")]
        ends: Vec<u64>,
        /// A floating object sized by its cells: the sizes (`f32` bits) its author saw of the
        /// lines under it, by line id. A receiver that has other sizes for some of them (a resize
        /// the author had not seen) keeps the author's size of the object, as the grid keeps it
        /// when a line under it is resized; lines the author had not seen add theirs.
        #[serde(default, skip_serializing_if = "Vec::is_empty", with = "crate::sync_wire::id_pairs")]
        sizes: Vec<(u64, u32)>,
    },
    Del,
}

/// The keys of the objects of every sheet, parallel to the lists.
pub type Keys = HashMap<(SheetId, ObjKind), Vec<u64>>;

#[cfg(test)]
thread_local! {
    /// Object lists turned into JSON on this thread (tests count what an edit costs).
    /// Key lists of a kind given out afresh because they had another length than its objects.
    pub(crate) static KEYS_REDONE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(crate) static ITEMS_MADE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl ObjKind {
    fn tag(self) -> u64 {
        ALL.iter().position(|k| *k == self).unwrap_or(0) as u64
    }

    /// Whether the list of this kind is the same on both sheets.
    pub fn same(self, a: &Sheet, b: &Sheet) -> bool {
        match self {
            ObjKind::Merge => a.merges == b.merges,
            ObjKind::CondFormat => a.cond_formats == b.cond_formats,
            ObjKind::Validation => a.validations == b.validations,
            ObjKind::Table => a.tables == b.tables,
            ObjKind::Chart => a.charts == b.charts && self.z_of(a).eq(self.z_of(b)),
            ObjKind::Image => a.images == b.images && self.z_of(a).eq(self.z_of(b)),
            ObjKind::Shape => a.shapes == b.shapes && self.z_of(a).eq(self.z_of(b)),
            ObjKind::Sparkline => a.sparklines == b.sparklines,
            ObjKind::Slicer => a.slicers == b.slicers,
            ObjKind::Filter => a.autofilter == b.autofilter,
            ObjKind::Comment => a.comments == b.comments,
            ObjKind::Link => a.hyperlinks == b.hyperlinks,
            ObjKind::EditRange => a.edit_ranges == b.edit_ranges,
            ObjKind::Picture => a.cell_pictures == b.cell_pictures,
            ObjKind::Pivot => a.pivots == b.pivots,
            ObjKind::Reply => a.comments == b.comments,
        }
    }

    /// How many objects of this kind the sheet has (what [`ObjKind::items`] lists, unmade).
    pub fn count(self, sh: &Sheet) -> usize {
        match self {
            ObjKind::Merge => sh.merges.len(),
            ObjKind::CondFormat => sh.cond_formats.len(),
            ObjKind::Validation => sh.validations.len(),
            ObjKind::Table => sh.tables.len(),
            ObjKind::Chart => sh.charts.len(),
            ObjKind::Image => sh.images.len(),
            ObjKind::Shape => sh.shapes.len(),
            ObjKind::Sparkline => sh.sparklines.len(),
            ObjKind::Slicer => sh.slicers.len(),
            ObjKind::Filter => usize::from(sh.autofilter.is_some()),
            ObjKind::Comment => sh.comments.len(),
            ObjKind::Link => sh.hyperlinks.len(),
            ObjKind::EditRange => sh.edit_ranges.len(),
            ObjKind::Picture => sh.cell_pictures.len(),
            ObjKind::Pivot => sh.pivots.len(),
            ObjKind::Reply => sh.comments.values().map(|c| c.replies.len()).sum(),
        }
    }

    pub fn items(self, sh: &Sheet) -> Vec<Json> {
        #[cfg(test)]
        ITEMS_MADE.with(|c| c.set(c.get() + 1));
        fn json<T: Serialize>(l: &[T]) -> Vec<Json> {
            l.iter().filter_map(|x| serde_json::to_value(x).ok()).collect()
        }
        let mut items = match self {
            ObjKind::Merge => json(&sh.merges),
            ObjKind::CondFormat => json(&sh.cond_formats),
            ObjKind::Validation => json(&sh.validations),
            ObjKind::Table => json(&sh.tables),
            ObjKind::Chart => json(&sh.charts),
            ObjKind::Image => json(&sh.images),
            ObjKind::Shape => json(&sh.shapes),
            ObjKind::Sparkline => json(&sh.sparklines),
            ObjKind::Slicer => json(&sh.slicers),
            ObjKind::Filter => json(sh.autofilter.as_slice()),
            ObjKind::Comment => comment_items(sh),
            ObjKind::Link => at_items(&sh.hyperlinks),
            ObjKind::EditRange => json(&sh.edit_ranges),
            ObjKind::Picture => at_items(&sh.cell_pictures),
            ObjKind::Pivot => json(&sh.pivots),
            ObjKind::Reply => reply_items(sh),
        };
        if self.stacked() && !sh.obj_z.is_empty() {
            for it in &mut items {
                if let Some(z) = it.get("id").and_then(Json::as_u64).and_then(|id| sh.obj_z.get(&self.z_name(id))) {
                    it["z"] = Json::from(z.as_str());
                }
            }
        }
        items
    }

    pub fn set_items(self, sh: &mut Sheet, items: Vec<Json>) {
        fn parse<T: serde::de::DeserializeOwned>(items: Vec<Json>) -> Vec<T> {
            items.into_iter().filter_map(|v| serde_json::from_value(v).ok()).collect()
        }
        if self.stacked() {
            let prefix = self.z_prefix();
            sh.obj_z.retain(|k, _| !k.starts_with(prefix));
            for it in &items {
                if let (Some(id), Some(z)) = (it.get("id").and_then(Json::as_u64), it.get("z").and_then(Json::as_str)) {
                    sh.obj_z.insert(self.z_name(id), z.to_string());
                }
            }
        }
        match self {
            ObjKind::Merge => sh.merges = parse(items),
            ObjKind::CondFormat => sh.cond_formats = parse(items),
            ObjKind::Validation => sh.validations = parse(items),
            ObjKind::Table => sh.tables = parse(items),
            ObjKind::Chart => sh.charts = parse(items),
            ObjKind::Image => sh.images = parse(items),
            ObjKind::Shape => sh.shapes = parse(items),
            ObjKind::Sparkline => sh.sparklines = parse(items),
            ObjKind::Slicer => sh.slicers = parse(items),
            ObjKind::Filter => sh.autofilter = parse(items).into_iter().next(),
            ObjKind::Comment => set_comments(sh, &items),
            ObjKind::Link => sh.hyperlinks = at_map(items),
            ObjKind::EditRange => sh.edit_ranges = parse(items),
            ObjKind::Picture => sh.cell_pictures = at_map(items),
            ObjKind::Pivot => sh.pivots = parse(items),
            ObjKind::Reply => set_replies(sh, &items),
        }
    }

    /// Objects of these kinds stand in a stacking order that travels as a key per object (`z`,
    /// kept in [`Sheet::obj_z`]): every client lists them by (key, id).
    pub fn stacked(self) -> bool {
        matches!(self, ObjKind::Chart | ObjKind::Image | ObjKind::Shape)
    }

    /// The names of this kind's keys in [`Sheet::obj_z`] start so; the object's id follows.
    fn z_prefix(self) -> &'static str {
        match self {
            ObjKind::Chart => "chart:",
            ObjKind::Image => "image:",
            _ => "shape:",
        }
    }

    fn z_name(self, id: u64) -> String {
        format!("{}{id}", self.z_prefix())
    }

    /// The keys of this kind on the sheet.
    fn z_of(self, sh: &Sheet) -> impl Iterator<Item = (&String, &String)> {
        sh.obj_z.iter().filter(move |(k, _)| k.starts_with(self.z_prefix()))
    }

    /// Objects of these kinds are one per cell: a second one at the cell is the same object.
    pub fn at_keyed(self) -> bool {
        matches!(self, ObjKind::Comment | ObjKind::Link | ObjKind::Picture)
    }

    /// Objects of these kinds stand on one cell (`at`) and go where it goes; a reply is one of
    /// many on its comment's cell.
    pub fn cell_bound(self) -> bool {
        self.at_keyed() || self == ObjKind::Reply
    }

    /// Objects of these kinds carry an `id` of their own: a change to one is a change of the
    /// same object, not a new one.
    pub(crate) fn has_id(self) -> bool {
        matches!(self, ObjKind::Table | ObjKind::Chart | ObjKind::Image | ObjKind::Shape | ObjKind::Slicer | ObjKind::Pivot)
    }
}

/// The objects of a per-cell map, as `{"at": cell, "v": value}`.
fn at_items<T: Serialize>(m: &std::collections::BTreeMap<gridcraft_core::CellRef, T>) -> Vec<Json> {
    m.iter().filter_map(|(at, v)| Some(serde_json::json!({"at": serde_json::to_value(at).ok()?, "v": serde_json::to_value(v).ok()?}))).collect()
}

fn at_map<T: serde::de::DeserializeOwned>(items: Vec<Json>) -> std::collections::BTreeMap<gridcraft_core::CellRef, T> {
    items
        .into_iter()
        .filter_map(|i| Some((serde_json::from_value(i.get("at")?.clone()).ok()?, serde_json::from_value(i.get("v")?.clone()).ok()?)))
        .collect()
}

/// The thread's first comment or a note, one per cell, each property of its own (so that a reply,
/// a resolve and a change of the text made at once all stay): `{"at", "author", "text",
/// "threaded", "resolved", "visible", "date"?}`. Its replies are [`ObjKind::Reply`] objects.
fn comment_items(sh: &Sheet) -> Vec<Json> {
    sh.comments
        .iter()
        .filter_map(|(at, c)| {
            let mut it = serde_json::json!({
                "at": serde_json::to_value(at).ok()?,
                "author": c.author,
                "text": c.text,
                "threaded": c.threaded,
                "resolved": c.resolved,
                "visible": c.visible,
            });
            if let Some(d) = c.dates.first() {
                it["date"] = Json::from(d.as_str());
            }
            Some(it)
        })
        .collect()
}

/// Each reply as `{"at", "author", "text", "date"?}`, by cell and then in thread order.
fn reply_items(sh: &Sheet) -> Vec<Json> {
    let mut out = Vec::new();
    for (at, c) in &sh.comments {
        let Ok(cell) = serde_json::to_value(at) else { continue };
        for (i, (who, text)) in c.replies.iter().enumerate() {
            let mut it = serde_json::json!({"at": cell, "author": who, "text": text});
            if let Some(d) = c.dates.get(i + 1) {
                it["date"] = Json::from(d.as_str());
            }
            out.push(it);
        }
    }
    out
}

fn text_of(item: &Json, key: &str) -> String {
    item.get(key).and_then(Json::as_str).unwrap_or_default().to_string()
}

/// A comment's `dates` from its first comment's and its replies' (each there or not): as long as
/// the last one there, the ones missing before it empty (as a file read leaves them).
fn join_dates(head: Option<String>, replies: &[Option<String>]) -> Vec<String> {
    let len = match replies.iter().rposition(Option::is_some) {
        Some(i) => i + 2,
        None => usize::from(head.is_some()),
    };
    std::iter::once(head).chain(replies.iter().cloned()).take(len).map(Option::unwrap_or_default).collect()
}

/// The comments from their items; a cell that keeps its comment keeps its replies (the ones taken
/// away go as [`ObjKind::Reply`] deletes).
fn set_comments(sh: &mut Sheet, items: &[Json]) {
    let mut old = std::mem::take(&mut sh.comments);
    for it in items {
        let Some(at) = at_cell(it) else { continue };
        let threaded = it.get("threaded").and_then(Json::as_bool).unwrap_or(false);
        let flag = |k: &str| it.get(k).and_then(Json::as_bool).unwrap_or(false);
        let (replies, dates) = match old.remove(&at) {
            Some(c) => (c.replies, c.dates.iter().skip(1).cloned().map(Some).collect::<Vec<_>>()),
            None => (Vec::new(), Vec::new()),
        };
        let head = it.get("date").and_then(Json::as_str).map(String::from);
        let comment = gridcraft_model::Comment {
            author: text_of(it, "author"),
            text: text_of(it, "text"),
            dates: join_dates(head, &dates),
            replies,
            threaded,
            resolved: flag("resolved"),
            visible: flag("visible"),
        };
        sh.comments.insert(at, comment);
    }
}

/// The replies from their items, in their order, each on the comment of its cell (one whose cell
/// has no comment is dropped: its thread was deleted).
fn set_replies(sh: &mut Sheet, items: &[Json]) {
    let mut dates: HashMap<gridcraft_core::CellRef, (Option<String>, Vec<Option<String>>)> = HashMap::new();
    for (at, c) in sh.comments.iter_mut() {
        dates.insert(*at, (c.dates.first().cloned(), Vec::new()));
        c.replies.clear();
    }
    for it in items {
        let Some(at) = at_cell(it) else { continue };
        let Some(c) = sh.comments.get_mut(&at) else { continue };
        c.replies.push((text_of(it, "author"), text_of(it, "text")));
        if let Some(d) = dates.get_mut(&at) {
            d.1.push(it.get("date").and_then(Json::as_str).map(String::from));
        }
    }
    for (at, c) in sh.comments.iter_mut() {
        if let Some((head, rs)) = dates.remove(at) {
            c.dates = join_dates(head, &rs);
        }
    }
}

// Comments and replies are applied on the model itself, not on the lists of all of them as JSON:
// an op costs one comment, not the whole sheet's (a paste of many comments came to many lists).
// What one op does is what [`ObjKind::items`] / [`ObjKind::set_items`] would do with the lists.

/// The place of the first reply on `cell` in the list of the sheet's replies (by cell, then in
/// thread order).
fn replies_before(sh: &Sheet, cell: gridcraft_core::CellRef) -> usize {
    sh.comments.range(..cell).map(|(_, c)| c.replies.len()).sum()
}

/// The cell and the place in its thread of the reply at `p` in the list of the sheet's replies.
fn reply_at(sh: &Sheet, p: usize) -> Option<(gridcraft_core::CellRef, usize)> {
    let mut base = 0;
    for (at, c) in &sh.comments {
        if p < base + c.replies.len() {
            return Some((*at, p - base));
        }
        base += c.replies.len();
    }
    None
}

/// A comment's dates split as its items carry them: its first comment's, then each reply's (how
/// [`reply_date`] is checked).
#[cfg(test)]
fn split_dates(c: &gridcraft_model::Comment) -> (Option<String>, Vec<Option<String>>) {
    (c.dates.first().cloned(), (0..c.replies.len()).map(|i| c.dates.get(i + 1).cloned()).collect())
}

/// How a reply's date changes (see [`reply_date`]).
enum DateEdit {
    Insert(Option<String>),
    Remove,
    Set(Option<String>),
}

/// Changes the date of reply `j` of `c` in place, as splitting the dates, changing that one and
/// joining them again would ([`join_dates`]): the dates there count as given, even empty ones.
/// `c.replies` is as it was before the change.
fn reply_date(c: &mut gridcraft_model::Comment, j: usize, edit: DateEdit) {
    let d = &mut c.dates;
    d.truncate(c.replies.len() + 1);
    let at = j + 1;
    // Empty dates up to `at` (the first comment's too), so one there can go at `at`.
    let pad = |d: &mut Vec<String>| {
        if d.len() < at {
            d.resize(at, String::new());
        }
    };
    match edit {
        DateEdit::Insert(Some(v)) => {
            pad(d);
            d.insert(at, v);
        }
        DateEdit::Insert(None) if at < d.len() => d.insert(at, String::new()),
        DateEdit::Remove if at < d.len() => {
            d.remove(at);
        }
        DateEdit::Set(Some(v)) => {
            pad(d);
            if at < d.len() {
                d[at] = v;
            } else {
                d.push(v);
            }
        }
        // The last one taken away is not left empty; one before others is.
        DateEdit::Set(None) if at + 1 == d.len() => {
            d.pop();
        }
        DateEdit::Set(None) if at < d.len() => d[at] = String::new(),
        DateEdit::Insert(None) | DateEdit::Remove | DateEdit::Set(None) => {}
    }
}

/// The comment an item makes, keeping `replies` and their dates (`dates`: the comment's that had
/// them, the first one's replaced with the item's).
fn comment_of(it: &Json, replies: Vec<(String, String)>, mut dates: Vec<String>) -> gridcraft_model::Comment {
    let flag = |k: &str| it.get(k).and_then(Json::as_bool).unwrap_or(false);
    let head = it.get("date").and_then(Json::as_str).map(String::from);
    dates.truncate(replies.len() + 1);
    if dates.len() <= 1 {
        dates = head.into_iter().collect();
    } else {
        dates[0] = head.unwrap_or_default();
    }
    gridcraft_model::Comment {
        author: text_of(it, "author"),
        text: text_of(it, "text"),
        dates,
        replies,
        threaded: flag("threaded"),
        resolved: flag("resolved"),
        visible: flag("visible"),
    }
}

/// The item of one comment (as [`comment_items`] makes it).
fn comment_item(at: gridcraft_core::CellRef, c: &gridcraft_model::Comment) -> Json {
    let mut it = serde_json::json!({
        "at": {"row": at.row, "col": at.col},
        "author": c.author,
        "text": c.text,
        "threaded": c.threaded,
        "resolved": c.resolved,
        "visible": c.visible,
    });
    if let Some(d) = c.dates.first() {
        it["date"] = Json::from(d.as_str());
    }
    it
}

/// The cell of an item, ordered as the model's maps order them (row, then column).
fn cell_order(x: &Json) -> (u64, u64) {
    (x["at"]["row"].as_u64().unwrap_or(0), x["at"]["col"].as_u64().unwrap_or(0))
}

/// Takes the comment on `cell` away with its replies and their keys (`rks`).
fn drop_comment(sh: &mut Sheet, rks: &mut Vec<u64>, cell: gridcraft_core::CellRef) {
    let base = replies_before(sh, cell);
    if let Some(c) = sh.comments.remove(&cell) {
        rks.drain(base..(base + c.replies.len()).min(rks.len()));
    }
}

/// Puts a reply (`key`) on the thread of its cell; none there: nothing (the thread was deleted).
/// A new one goes after the replies on the cell, but before the ones of mine the server has not
/// ordered yet (`own`): it was ordered before them.
fn put_reply(wb: &mut Workbook, keys: &mut Keys, s: SheetId, key: u64, item: &Json, own: &std::collections::HashSet<u64>) -> bool {
    let Some(si) = wb.sheets.iter().position(|x| x.sync_id == s) else { return false };
    let Some(cell) = at_cell(item) else { return false };
    if !wb.sheets[si].comments.contains_key(&cell) {
        return false;
    }
    let n = ObjKind::Reply.count(&wb.sheets[si]);
    if let Some(p) = keys_for(keys, s, ObjKind::Reply, n).iter().position(|k| *k == key) {
        // Put again: the same reply. (One on another cell than it was moves there.)
        if reply_at(&wb.sheets[si], p).is_some_and(|(at, _)| at == cell) {
            return edit_reply(wb, keys, si, key, &ObjEdit::Put { item: item.clone(), props: None, ends: Vec::new(), sizes: Vec::new() });
        }
        edit_reply(wb, keys, si, key, &ObjEdit::Del);
    }
    let Some(sh) = wb.sheet_mut(si) else { return false };
    let base = replies_before(sh, cell);
    let n = ObjKind::Reply.count(sh);
    let ks = keys_for(keys, s, ObjKind::Reply, n);
    let Some(c) = sh.comments.get_mut(&cell) else { return false };
    let j = (0..c.replies.len()).find(|j| ks.get(base + j).is_some_and(|k| own.contains(k))).unwrap_or(c.replies.len());
    reply_date(c, j, DateEdit::Insert(item.get("date").and_then(Json::as_str).map(String::from)));
    c.replies.insert(j, (text_of(item, "author"), text_of(item, "text")));
    ks.insert(base + j, key);
    true
}

/// The key an object a document starts with has: the same on every client.
pub fn initial_key(sheet: SheetId, kind: ObjKind, index: usize) -> u64 {
    // FNV-1a; the top bit keeps these apart from the keys handed out from leased ranges.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in sheet.to_le_bytes().into_iter().chain(kind.tag().to_le_bytes()).chain((index as u64).to_le_bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3);
    }
    h | (1 << 63)
}

/// Gives the objects of `sh` their starting keys.
pub fn assign_initial(keys: &mut Keys, sh: &Sheet) {
    for kind in ALL {
        let n = kind.count(sh);
        if n > 0 {
            keys.insert((sh.sync_id, kind), (0..n).map(|i| initial_key(sh.sync_id, kind, i)).collect());
        }
    }
}

/// The sheet names inside the formulas of an object travel as room ids like a cell's do.
fn map_texts(kind: ObjKind, item: &mut Json, f: &dyn Fn(&str) -> String) {
    let fix = |v: &mut Json| {
        if let Some(t) = v.as_str().map(f) {
            *v = Json::String(t);
        }
    };
    match kind {
        ObjKind::Chart => {
            if let Some(series) = item.get_mut("series").and_then(Json::as_array_mut) {
                for se in series {
                    for field in ["values", "categories", "name", "bubble_sizes"] {
                        if let Some(v) = se.get_mut(field) {
                            fix(v);
                        }
                    }
                }
            }
        }
        ObjKind::Sparkline => {
            if let Some(v) = item.get_mut("source") {
                fix(v);
            }
        }
        _ => {}
    }
}

pub fn to_wire(kind: ObjKind, item: &mut Json, ids: &HashMap<String, SheetId>) {
    map_texts(kind, item, &|t| to_wire_text(t, ids));
}

/// Changes the formulas of an object as they travel (sheets named by id) with `f`.
pub(crate) fn map_wire_texts(kind: ObjKind, item: &mut Json, f: &dyn Fn(&str) -> String) {
    map_texts(kind, item, f);
}

pub fn from_wire(kind: ObjKind, item: &mut Json, wb: &Workbook) {
    map_texts(kind, item, &|t| from_wire_text(t, wb));
}

fn axis_edit(rows: bool, at: u32, count: u32, insert: bool) -> (Axis, Edit) {
    let axis = if rows { Axis::Rows } else { Axis::Cols };
    (axis, if insert { Edit::Insert { axis, at, count } } else { Edit::Delete { axis, at, count } })
}

fn floats(kind: ObjKind) -> bool {
    matches!(kind, ObjKind::Chart | ObjKind::Image | ObjKind::Shape)
}

/// A floating object travels with its far corner as a cell and offset, measured on the sender's
/// sheet, so that the line edits in flight move two cells and the receiver works the size out
/// from its own grid (as replaying the edit does).
pub fn add_far(sh: &Sheet, kind: ObjKind, item: &mut Json) {
    if !floats(kind) {
        return;
    }
    let Some(a) = item.get("anchor").and_then(|a| serde_json::from_value::<gridcraft_model::Anchor>(a.clone()).ok()) else { return };
    if a.mode == gridcraft_model::AnchorMode::MoveAndSize {
        let (c, r, dx, dy) = crate::cmd::sheet::anchor_corner(sh, &a);
        item["far"] = serde_json::json!({"col": c, "row": r, "dx": dx, "dy": dy});
    }
}

/// The reverse: size from the far corner on `sh`'s grid.
pub fn fit_far(sh: &Sheet, kind: ObjKind, item: &mut Json) {
    if !floats(kind) {
        return;
    }
    let far = item.as_object_mut().and_then(|o| o.remove("far"));
    let (Some(far), Some(a)) = (far, item.get("anchor").and_then(|a| serde_json::from_value::<gridcraft_model::Anchor>(a.clone()).ok())) else {
        return;
    };
    let g = |k: &str| far.get(k).and_then(Json::as_f64).unwrap_or(0.0);
    let x1 = sh.col_left(a.cell.col) + a.dx as f64;
    let y1 = sh.row_top(a.cell.row) + a.dy as f64;
    let xn = sh.col_left(g("col") as u32) + g("dx");
    let yn = sh.row_top(g("row") as u32) + g("dy");
    item["anchor"]["width"] = Json::from((xn - x1).max(0.0) as f32);
    item["anchor"]["height"] = Json::from((yn - y1).max(0.0) as f32);
}

/// A floating object's anchor cell (and far corner) after a line edit; absolute ones stay.
fn shift_float(item: &Json, rows: bool, at: u32, count: u32, insert: bool) -> Json {
    let mut item = item.clone();
    let map_line = |v: u32| -> Option<u32> {
        if insert {
            if v >= at { v.checked_add(count) } else { Some(v) }
        } else if v < at {
            Some(v)
        } else if v >= at + count {
            Some(v - count)
        } else {
            None
        }
    };
    let mode = item["anchor"].get("mode").cloned().unwrap_or(Json::Null);
    if mode == "Absolute" {
        return item;
    }
    let key = if rows { "row" } else { "col" };
    let main = item["anchor"]["cell"][key].as_u64().unwrap_or(0) as u32;
    let nmain = map_line(main).unwrap_or(at);
    item["anchor"]["cell"][key] = Json::from(nmain);
    if let Some(far) = item.get_mut("far") {
        let f = far[key].as_u64().unwrap_or(0) as u32;
        far[key] = Json::from(map_line(f).unwrap_or(nmain));
    }
    item
}

/// `item` after a line edit of its sheet (`None` = gone), moved the way the command moves it.
pub fn shift_item(kind: ObjKind, item: &Json, rows: bool, at: u32, count: u32, insert: bool) -> Option<Json> {
    if floats(kind) && item.get("anchor").is_some() {
        return Some(shift_float(item, rows, at, count, insert));
    }
    if kind == ObjKind::Reply {
        // A reply goes where its cell goes (the command moves its comment so).
        if insert {
            let field = if rows { "row" } else { "col" };
            let mut item = item.clone();
            if let Some(v) = item.get("at").and_then(|a| a.get(field)).and_then(Json::as_u64)
                && v >= u64::from(at)
            {
                item["at"][field] = Json::from(v + u64::from(count));
            }
            return Some(item);
        }
        return keep_at_item(item, rows, at, count, &[]);
    }
    let mut sh = Sheet::new("");
    kind.set_items(&mut sh, vec![item.clone()]);
    if kind.items(&sh).is_empty() {
        return Some(item.clone());
    }
    let (axis, _) = axis_edit(rows, at, count, insert);
    crate::cmd::sheet::shift_sheet_features(&mut sh, axis, at, count, insert);
    kind.items(&sh).into_iter().next()
}

/// `item` after the span `at..at + count` is deleted but for the lines `holes` (which stand at
/// `at`), as the replay moves it: the whole span goes, then the lines that stand are put in
/// again at its start. A table's columns are lines of their own: those that stand keep their
/// names, so for them only the lines that go are deleted (the later run first).
pub fn shift_item_keep(kind: ObjKind, item: &Json, rows: bool, at: u32, count: u32, holes: &[(u32, u32)]) -> Option<Json> {
    if kind == ObjKind::Table && !rows {
        let mut item = item.clone();
        for (a, n) in crate::sync_xform::deleted_runs(at, count, holes).into_iter().rev() {
            item = shift_item(kind, &item, rows, a, n, false)?;
        }
        return Some(item);
    }
    let held: u32 = holes.iter().map(|h| h.1).sum();
    shift_item(kind, item, rows, at, count, false).and_then(|m| shift_item(kind, &m, rows, at, held, true))
}

/// The cell of a per-cell object (see [`ObjKind::at_keyed`]), in the order its map keeps them.
pub fn at_cell(item: &Json) -> Option<gridcraft_core::CellRef> {
    serde_json::from_value(item.get("at")?.clone()).ok()
}

/// A per-cell object (see [`ObjKind::at_keyed`]) after the span `at..at + count` is deleted but
/// for the lines `holes` (which stand at `at`); `None` when its cell's line goes.
pub fn keep_at_item(item: &Json, rows: bool, at: u32, count: u32, holes: &[(u32, u32)]) -> Option<Json> {
    let field = if rows { "row" } else { "col" };
    let Some(v) = item.get("at").and_then(|a| a.get(field)).and_then(Json::as_u64) else { return Some(item.clone()) };
    let v = gridcraft_formula::adjust::map_index_keep(u32::try_from(v).ok()?, at, count, holes)?;
    let mut item = item.clone();
    item["at"][field] = Json::from(v);
    Some(item)
}

/// Formulas of an object on sheet `host` after a line edit of sheet `target` (room ids).
pub fn adjust_texts(kind: ObjKind, item: &mut Json, host: SheetId, target: SheetId, rows: bool, at: u32, count: u32, insert: bool) {
    let (_, edit) = axis_edit(rows, at, count, insert);
    adjust_texts_by(kind, item, host, target, &edit);
}

/// [`adjust_texts`] for any edit.
pub fn adjust_texts_by(kind: ObjKind, item: &mut Json, host: SheetId, target: SheetId, edit: &Edit) {
    map_texts(kind, item, &|t| match gridcraft_formula::parse(t) {
        Ok(e) => gridcraft_formula::print(&gridcraft_formula::adjust::adjust(e, &host_name(host), &host_name(target), edit)),
        Err(_) => t.to_string(),
    });
}

/// The keys of a sheet's `kind` objects, padded or cut to the list's length (a list changed
/// outside the sync code would otherwise leave them short).
pub fn keys_for(keys: &mut Keys, sheet: SheetId, kind: ObjKind, len: usize) -> &mut Vec<u64> {
    let ks = keys.entry((sheet, kind)).or_default();
    if ks.len() != len {
        // Keys that no longer fit the objects: nothing should leave them so (counted in tests).
        #[cfg(test)]
        if !ks.is_empty() {
            KEYS_REDONE.with(|c| c.set(c.get() + 1));
        }
        *ks = (0..len).map(|i| initial_key(sheet, kind, i)).collect();
    }
    ks
}

/// After a line edit: which of the objects (and under which keys) are left.
pub fn survivors(items: Vec<(u64, Json)>, kind: ObjKind, rows: bool, at: u32, count: u32, insert: bool) -> Vec<(u64, Json)> {
    items.into_iter().filter_map(|(k, it)| shift_item(kind, &it, rows, at, count, insert).map(|n| (k, n))).collect()
}

/// How a merge that lands is checked (see [`merge_gate`]).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GateMode {
    /// No check: the ops are corrections that already follow a confirmed state.
    Off,
    /// The confirmed model: the first merge the server ordered wins; a later one that overlaps it is a no-op.
    Confirmed,
    /// The local model: what the confirmed one decided stands; my unconfirmed merges lose to it.
    Local,
}

/// The merge check's inputs.
pub struct Gate<'a> {
    pub mode: GateMode,
    /// Keys of my unconfirmed adds.
    pub own: &'a std::collections::HashSet<u64>,
    /// The confirmed model's keys (after the same entry), for [`GateMode::Local`].
    pub confirmed: Option<&'a Keys>,
    /// The confirmed model's hidden objects, for the same.
    pub confirmed_anchors: Option<&'a crate::sync_anchor::Anchors>,
    /// Set when a line insert pushed cells with something in them off the sheet (local model).
    pub pushed_off: bool,
}

impl<'a> Gate<'a> {
    pub fn with_anchors(mut self, d: &'a crate::sync_anchor::Anchors) -> Self {
        self.confirmed_anchors = Some(d);
        self
    }
    pub fn new(mode: GateMode, own: &'a std::collections::HashSet<u64>, confirmed: Option<&'a Keys>) -> Self {
        Gate { mode, own, confirmed, confirmed_anchors: None, pushed_off: false }
    }
}

/// After a merge was put: two merges never overlap (Excel refuses such a file). The decision rests on
/// the confirmed order and state alone, so every client reaches the same one. Returns whether the
/// merge itself lost (it was taken out again).
pub fn merge_gate(wb: &mut Workbook, keys: &mut Keys, s: SheetId, key: u64, gate: &Gate, later: &[u64]) -> bool {
    if gate.mode == GateMode::Off {
        return false;
    }
    let Some(si) = wb.sheets.iter().position(|x| x.sync_id == s) else { return false };
    let len = wb.sheets[si].merges.len();
    let ks = keys_for(keys, s, ObjKind::Merge, len);
    let Some(p) = ks.iter().position(|k| *k == key) else { return false };
    let Some(sh) = wb.sheet_mut(si) else { return false };
    let merges = &mut sh.merges;
    let area = merges[p];
    let lost = match gate.mode {
        GateMode::Local => {
            !gate.confirmed.and_then(|c| c.get(&(s, ObjKind::Merge))).is_some_and(|c| c.contains(&key))
                && !gate.confirmed_anchors.is_some_and(|c| c.recs.contains_key(&(s, ObjKind::Merge, key)))
        }
        _ => (0..merges.len()).any(|i| i != p && !later.contains(&ks[i]) && merges[i].intersects(&area)),
    };
    if lost {
        merges.remove(p);
        ks.remove(p);
        return true;
    }
    false
}

/// Applies an object op to the sheet it names.
/// `own` are the keys of objects this client has added and the server has not ordered yet: an
/// object another person added goes before them, where the server puts it.
pub fn apply(wb: &mut Workbook, keys: &mut Keys, s: SheetId, kind: ObjKind, key: u64, edit: &ObjEdit, own: &std::collections::HashSet<u64>) -> bool {
    let Some(si) = wb.sheets.iter().position(|x| x.sync_id == s) else { return false };
    if kind == ObjKind::Reply {
        return match edit {
            ObjEdit::Put { item, props: None, .. } => put_reply(wb, keys, s, key, item, own),
            _ => edit_reply(wb, keys, si, key, edit),
        };
    }
    if kind == ObjKind::Comment {
        return apply_comment(wb, keys, si, key, edit, own);
    }
    let Some(sh) = wb.sheets.get(si) else { return false };
    let mut items = kind.items(sh);
    let ks = keys_for(keys, s, kind, items.len());
    let at = ks.iter().position(|k| *k == key);
    match edit {
        ObjEdit::Del => {
            let Some(p) = at else { return false };
            items.remove(p);
            ks.remove(p);
        }
        ObjEdit::Put { item, props: None, .. } => {
            let mut item = item.clone();
            from_wire(kind, &mut item, wb);
            fit_far(sh, kind, &mut item);
            let same_cell = if kind.at_keyed() { items.iter().position(|x| x.get("at") == item.get("at")) } else { None };
            match at.or(same_cell) {
                Some(p) => {
                    items[p] = item;
                    ks[p] = key;
                }
                // A merged area that is there already is the same area.
                None => {
                    // The filter is one per sheet.
                    if kind == ObjKind::Filter {
                        items.clear();
                        ks.clear();
                    }
                    let at = ks.iter().position(|k| own.contains(k)).unwrap_or(items.len());
                    items.insert(at, item);
                    ks.insert(at, key);
                }
            }
        }
        ObjEdit::Put { item, props: Some(props), .. } => {
            let Some(p) = at else { return false };
            let mut item = item.clone();
            from_wire(kind, &mut item, wb);
            if let (Some(dst), Some(src)) = (items[p].as_object_mut(), item.as_object()) {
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
            fit_far(sh, kind, &mut items[p]);
        }
    }
    if kind.stacked() {
        // Listed by key, then id (two put in the same gap at once).
        let mut both: Vec<(Json, u64)> = items.into_iter().zip(ks.iter().copied()).collect();
        both.sort_by(|(a, _), (b, _)| z_order(a).cmp(&z_order(b)));
        items = both.iter().map(|(x, _)| x.clone()).collect();
        *ks = both.iter().map(|(_, k)| *k).collect();
    }
    if kind.cell_bound() {
        // These lists are kept in cell order by the model; the keys follow.
        let mut both: Vec<(Json, u64)> = items.into_iter().zip(ks.iter().copied()).collect();
        both.sort_by_key(|(x, _)| cell_order(x));
        items = both.iter().map(|(x, _)| x.clone()).collect();
        *ks = both.iter().map(|(_, k)| *k).collect();
    }
    if let Some(sh) = wb.sheet_mut(si) {
        kind.set_items(sh, items);
    }
    true
}

/// [`apply`] for a thread's first comment or a note. A cell has one thread (as in Excel): of two
/// threads (or a thread and a note) started on one cell at once the later joins the earlier as a
/// reply. The transform turns
/// the later into a [`ObjKind::Reply`] op; here, on the client whose thread (not ordered yet) is
/// the later, that thread steps down to be the first of its replies there. Otherwise a new comment
/// on a cell takes it (a note written twice: the later stays). Replies whose thread goes, go with
/// it (a delete wins over a reply made at once).
fn apply_comment(wb: &mut Workbook, keys: &mut Keys, si: usize, key: u64, edit: &ObjEdit, own: &std::collections::HashSet<u64>) -> bool {
    let s = wb.sheets[si].sync_id;
    let (n, r) = (ObjKind::Comment.count(&wb.sheets[si]), ObjKind::Reply.count(&wb.sheets[si]));
    let at = keys_for(keys, s, ObjKind::Comment, n).iter().position(|k| *k == key);
    if at.is_none() && keys_for(keys, s, ObjKind::Reply, r).contains(&key) {
        return edit_reply(wb, keys, si, key, edit);
    }
    let Some(sh) = wb.sheet_mut(si) else { return false };
    // The two key lists, apart (the map holds them under other keys).
    let mut cks = keys.remove(&(s, ObjKind::Comment)).unwrap_or_default();
    let mut rks = keys.remove(&(s, ObjKind::Reply)).unwrap_or_default();
    let cell_of = |sh: &Sheet, p: usize| sh.comments.keys().nth(p).copied();
    let mut stepped_down = None;
    let done = match edit {
        ObjEdit::Del => match at.and_then(|p| Some((p, cell_of(sh, p)?))) {
            Some((p, cell)) => {
                drop_comment(sh, &mut rks, cell);
                cks.remove(p);
                true
            }
            None => false,
        },
        ObjEdit::Put { item, props: None, .. } => match at_cell(item) {
            Some(cell) => {
                // Put again on another cell than it was on (not made here): it leaves that one.
                if let Some(p) = at
                    && let Some(was) = cell_of(sh, p)
                    && was != cell
                {
                    drop_comment(sh, &mut rks, was);
                    cks.remove(p);
                }
                let p = sh.comments.range(..cell).count();
                match sh.comments.get(&cell).map(|c| (cks[p], c)) {
                    // (Decided by whose the comment there is, not by what it is now: a change of
                    // mine to it not ordered yet is not what the transform saw.)
                    Some((mine, _)) if mine != key && own.contains(&mine) => {
                        let Some(c) = sh.comments.remove(&cell) else { return false };
                        let mut reply = serde_json::json!({"at": {"row": cell.row, "col": cell.col}, "author": c.author, "text": c.text});
                        if let Some(d) = c.dates.first() {
                            reply["date"] = Json::from(d.as_str());
                        }
                        stepped_down = Some((mine, reply));
                        sh.comments.insert(cell, comment_of(item, c.replies, c.dates));
                        cks[p] = key;
                    }
                    // A comment that takes a cell from another: the other's replies go with it.
                    Some((other, _)) if other != key => {
                        drop_comment(sh, &mut rks, cell);
                        sh.comments.insert(cell, comment_of(item, Vec::new(), Vec::new()));
                        cks[p] = key;
                    }
                    Some(_) => {
                        let Some(c) = sh.comments.remove(&cell) else { return false };
                        sh.comments.insert(cell, comment_of(item, c.replies, c.dates));
                    }
                    None => {
                        sh.comments.insert(cell, comment_of(item, Vec::new(), Vec::new()));
                        cks.insert(p, key);
                    }
                }
                true
            }
            None => false,
        },
        ObjEdit::Put { item, props: Some(props), .. } => match at.and_then(|p| cell_of(sh, p)).and_then(|at| Some((at, sh.comments.remove(&at)?))) {
            Some((cell, c)) => {
                let mut it = comment_item(cell, &c);
                if let (Some(dst), Some(src)) = (it.as_object_mut(), item.as_object()) {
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
                sh.comments.insert(cell, comment_of(&it, c.replies, c.dates));
                true
            }
            None => false,
        },
    };
    keys.insert((s, ObjKind::Comment), cks);
    keys.insert((s, ObjKind::Reply), rks);
    if let Some((mine, reply)) = stepped_down {
        return put_reply(wb, keys, s, mine, &reply, own);
    }
    done
}

/// A change to a reply, or to a thread that joined another as a reply (see [`apply_comment`]) made
/// by one who had it as a thread: it changes or deletes that reply (what a reply has: its author,
/// text, date).
fn edit_reply(wb: &mut Workbook, keys: &mut Keys, si: usize, key: u64, edit: &ObjEdit) -> bool {
    let s = wb.sheets[si].sync_id;
    let n = ObjKind::Reply.count(&wb.sheets[si]);
    let ks = keys_for(keys, s, ObjKind::Reply, n);
    let Some(p) = ks.iter().position(|k| *k == key) else { return false };
    let Some((cell, j)) = reply_at(&wb.sheets[si], p) else { return false };
    let Some(c) = wb.sheet_mut(si).and_then(|sh| sh.comments.get_mut(&cell)) else { return false };
    match edit {
        ObjEdit::Del => {
            reply_date(c, j, DateEdit::Remove);
            c.replies.remove(j);
            ks.remove(p);
        }
        ObjEdit::Put { item, props, .. } => {
            // (Dates past the replies go, as when the date is changed.)
            c.dates.truncate(c.replies.len() + 1);
            let given = |name: &str| props.as_ref().is_none_or(|ps| ps.iter().any(|x| x == name));
            if given("author") {
                c.replies[j].0 = text_of(item, "author");
            }
            if given("text") {
                c.replies[j].1 = text_of(item, "text");
            }
            if given("date") {
                reply_date(c, j, DateEdit::Set(item.get("date").and_then(Json::as_str).map(String::from)));
            }
        }
    }
    true
}

/// Where a stacked object stands: by its key, then its id.
fn z_order(x: &Json) -> (&str, u64) {
    (x.get("z").and_then(Json::as_str).unwrap_or(""), x.get("id").and_then(Json::as_u64).unwrap_or(0))
}

/// After the object at `j` of a stacked list moved there (Bring Forward and the like): in a room
/// it gets a key between its new neighbours', so the move travels as that object's key only.
pub fn z_moved(sh: &mut Sheet, kind: ObjKind, j: usize) {
    let mut items = kind.items(sh);
    if !kind.stacked() || j >= items.len() || !kind_z_fits_but(&items, j) {
        return;
    }
    let z = |i: usize| items.get(i).and_then(|x| x.get("z")).and_then(Json::as_str).map(String::from);
    let (a, b) = (j.checked_sub(1).and_then(z), z(j + 1));
    if let (Some(a), Some(b)) = (&a, &b)
        && a >= b
    {
        // Between two with the same key: the diff gives keys around them.
        return;
    }
    let Some(k) = crate::sync_frac::spread(a.as_deref(), b.as_deref(), 1).pop() else { return };
    items[j]["z"] = Json::from(k);
    kind.set_items(sh, items);
}

/// Whether the others than `j` have keys in order (a list in a room).
fn kind_z_fits_but(items: &[Json], j: usize) -> bool {
    let rest: Vec<Json> = items.iter().enumerate().filter(|(i, _)| *i != j).map(|(_, x)| x.clone()).collect();
    !rest.is_empty() && kind_z_fits(&rest)
}

/// Whether every stacked object of the sheet has a key, in list order.
pub fn z_fits(sh: &Sheet) -> bool {
    ALL.into_iter().filter(|k| k.stacked() && k.count(sh) > 0).all(|k| kind_z_fits(&k.items(sh)))
}

fn kind_z_fits(items: &[Json]) -> bool {
    // (Two with the same key, put in the same gap at once, stand in the order of their ids.)
    items.iter().all(|i| i.get("z").and_then(Json::as_str).is_some_and(crate::sync_frac::is_key))
        && items.windows(2).all(|w| z_order(&w[0]) < z_order(&w[1]))
}

/// Gives the stacked objects of a sheet that has none (or keys out of order) keys from their
/// order: the same on every client that has the same list.
pub fn ensure_z(sh: &mut Sheet) {
    for kind in ALL.into_iter().filter(|k| k.stacked()) {
        let mut items = kind.items(sh);
        if kind_z_fits(&items) {
            continue;
        }
        for (i, it) in items.iter_mut().enumerate() {
            it["z"] = Json::from(crate::sync_frac::initial(i));
        }
        kind.set_items(sh, items);
    }
}

/// The ops that turn `o`'s objects into `sh`'s, and the keys of `sh`'s objects. `keys` holds
/// `o`'s on the way in.
/// What a diff changes in the objects' own list: an `id` rewritten to the one its key gives
/// (sheet, kind, old id, new id), or the order.
#[derive(Debug, Clone)]
pub enum Renum {
    Id(SheetId, ObjKind, u64, u64),
    /// The list in this order: the objects kept, then the new ones (where the others put them).
    Order(SheetId, ObjKind, Vec<usize>),
    /// The stacking keys of the list, in its order.
    Z(SheetId, ObjKind, Vec<String>),
}

/// The `id` a new object gets: the same on every client (the key is the room's), clear of the
/// small numbers a document's own commands hand out.
fn id_of_key(key: u64) -> u64 {
    0x8000_0000 | (key & 0x7fff_ffff)
}

pub fn diff(
    sid: SheetId,
    o: &Sheet,
    sh: &Sheet,
    old_ids: &HashMap<String, SheetId>,
    ids: &HashMap<String, SheetId>,
    keys: &mut Keys,
    next: &mut crate::sync::Lease,
    renum: &mut Vec<Renum>,
) -> Vec<crate::sync::Op> {
    use crate::sync::Op;
    let mut ops = Vec::new();
    for kind in ALL {
        // (A chart or sparkline may name a sheet that has just been given the name it uses.)
        if kind.same(o, sh) && (old_ids == ids || !matches!(kind, ObjKind::Chart | ObjKind::Sparkline)) {
            continue;
        }
        // Compared as they travel: a renamed sheet is not a change of the formulas that name it.
        let mut olds = kind.items(o);
        olds.iter_mut().for_each(|i| to_wire(kind, i, old_ids));
        let mut news = kind.items(sh);
        news.iter_mut().for_each(|i| to_wire(kind, i, ids));
        if olds == news {
            continue;
        }
        let okeys = keys_for(keys, sid, kind, olds.len()).clone();
        let mut used = vec![false; olds.len()];
        let mut new_keys: Vec<Option<u64>> = vec![None; news.len()];
        // Same content: the same object.
        for (j, n) in news.iter().enumerate() {
            if let Some(i) = (0..olds.len()).find(|i| !used[*i] && olds[*i] == *n) {
                used[i] = true;
                new_keys[j] = Some(okeys[i]);
            }
        }
        // Same id, other content: the object was changed.
        for (j, n) in news.iter().enumerate() {
            if new_keys[j].is_some() {
                continue;
            }
            let found = if kind.at_keyed() {
                (0..olds.len()).find(|i| !used[*i] && olds[*i].get("at") == n.get("at"))
            } else if kind.has_id() {
                (0..olds.len()).find(|i| !used[*i] && olds[*i].get("id").is_some() && olds[*i].get("id") == n.get("id"))
            } else if kind == ObjKind::Filter {
                (0..olds.len()).find(|i| !used[*i])
            } else {
                None
            };
            if let Some(i) = found {
                used[i] = true;
                new_keys[j] = Some(okeys[i]);
                let changed: Vec<String> = match (olds[i].as_object(), n.as_object()) {
                    (Some(a), Some(b)) => a
                        .keys()
                        .chain(b.keys())
                        .filter(|k| a.get(*k) != b.get(*k))
                        .cloned()
                        .collect::<std::collections::BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                    _ => vec![],
                };
                let mut changed = changed;
                let mut item = n.clone();
                if changed.iter().any(|c| c == "anchor") {
                    add_far(sh, kind, &mut item);
                    changed.push("far".into());
                }
                ops.push(Op::Obj { s: sid, kind, key: okeys[i], edit: ObjEdit::Put { item, props: Some(changed), ends: Vec::new(), sizes: Vec::new() } });
            }
        }
        // The stacking order: kept objects out of order (moved) and new ones get keys between
        // their neighbours, each a change of that object's `z` only.
        let zs: Option<Vec<String>> = kind.stacked().then(|| {
            let cur: Vec<Option<String>> = news.iter().map(|n| n.get("z").and_then(Json::as_str).map(String::from)).collect();
            let free: Vec<bool> = new_keys.iter().map(Option::is_none).collect();
            crate::sync_frac::fit(&cur, &free)
        });
        for (i, u) in used.iter().enumerate() {
            if !u {
                ops.push(Op::Obj { s: sid, kind, key: okeys[i], edit: ObjEdit::Del });
            }
        }
        let mut final_keys = Vec::with_capacity(news.len());
        for (j, n) in news.iter().enumerate() {
            let key = match new_keys[j] {
                Some(k) => k,
                None => {
                    let k = next.take();
                    let mut item = n.clone();
                    // Two people adding a chart at once would both take the next number.
                    if kind.has_id()
                        && let Some(old) = item.get("id").and_then(Json::as_u64)
                    {
                        let new = id_of_key(k);
                        item["id"] = Json::from(new);
                        renum.push(Renum::Id(sid, kind, old, new));
                    }
                    if let Some(zs) = &zs {
                        item["z"] = Json::from(zs[j].as_str());
                    }
                    add_far(sh, kind, &mut item);
                    if kind == ObjKind::Reply
                        && let Some(t) = thread_key(sh, keys, sid, &item)
                    {
                        // The thread it answers: a delete of that thread at the same time drops it.
                        item["t"] = Json::from(t);
                    }
                    ops.push(Op::Obj { s: sid, kind, key: k, edit: ObjEdit::Put { item, props: None, ends: Vec::new(), sizes: Vec::new() } });
                    k
                }
            };
            if let (Some(zs), Some(_)) = (&zs, new_keys[j])
                && n.get("z").and_then(Json::as_str) != Some(zs[j].as_str())
            {
                let mut item = n.clone();
                item["z"] = Json::from(zs[j].as_str());
                ops.push(Op::Obj {
                    s: sid,
                    kind,
                    key,
                    edit: ObjEdit::Put { item, props: Some(vec!["z".into()]), ends: Vec::new(), sizes: Vec::new() },
                });
            }
            final_keys.push(key);
        }
        if let Some(zs) = zs {
            // The list here keeps its order (the keys follow it): the others sort by them.
            // (Also when keys of objects gone are left: a delete does not drop them.)
            if news.iter().zip(&zs).any(|(n, z)| n.get("z").and_then(Json::as_str) != Some(z.as_str())) || kind.z_of(sh).count() != news.len() {
                renum.push(Renum::Z(sid, kind, zs));
            }
            keys.insert((sid, kind), final_keys);
            continue;
        }
        // Others add what is new at the end of their list: so does the list here.
        let order: Vec<usize> =
            (0..news.len()).filter(|j| new_keys[*j].is_some()).chain((0..news.len()).filter(|j| new_keys[*j].is_none())).collect();
        if order.iter().enumerate().any(|(a, b)| a != *b) && !kind.cell_bound() {
            final_keys = order.iter().map(|j| final_keys[*j]).collect();
            renum.push(Renum::Order(sid, kind, order));
        }
        keys.insert((sid, kind), final_keys);
    }
    ops
}

/// The key of the thread a reply item is on (the comment of its cell), as `keys` have it.
fn thread_key(sh: &Sheet, keys: &mut Keys, sid: SheetId, item: &Json) -> Option<u64> {
    let cell = at_cell(item)?;
    let i = sh.comments.keys().position(|c| *c == cell)?;
    keys_for(keys, sid, ObjKind::Comment, sh.comments.len()).get(i).copied()
}

/// The thread a reply answers (see [`thread_key`]).
pub fn reply_thread(item: &Json) -> Option<u64> {
    item.get("t").and_then(Json::as_u64)
}

/// Gives the new objects of `wb` the ids [`diff`] chose for them.
pub fn renumber(wb: &mut Workbook, renum: &[Renum]) {
    for fix in renum {
        let (sid, kind) = match fix {
            Renum::Id(s, k, ..) | Renum::Order(s, k, _) | Renum::Z(s, k, _) => (s, k),
        };
        let Some(si) = wb.sheets.iter().position(|x| x.sync_id == *sid) else { continue };
        let mut items = kind.items(&wb.sheets[si]);
        match fix {
            Renum::Id(_, _, old, new) => {
                let Some(it) = items.iter_mut().find(|i| i.get("id").and_then(Json::as_u64) == Some(*old)) else { continue };
                it["id"] = Json::from(*new);
            }
            Renum::Order(_, _, order) => {
                if order.len() != items.len() {
                    continue;
                }
                items = order.iter().filter_map(|j| items.get(*j).cloned()).collect();
            }
            Renum::Z(_, _, zs) => {
                if zs.len() != items.len() {
                    continue;
                }
                for (it, z) in items.iter_mut().zip(zs) {
                    it["z"] = Json::from(z.as_str());
                }
            }
        }
        if let Some(sh) = wb.sheet_mut(si) {
            kind.set_items(sh, items);
        }
    }
}

/// The formulas of charts and sparklines that name a deleted sheet become `#REF!`, on every
/// client alike (the sheet's name can differ between them by then).
pub fn sheet_deleted(wb: &mut Workbook, name: &str, order: &[String]) {
    let fix = |t: &str| -> String {
        match gridcraft_formula::parse(t) {
            Ok(e) => gridcraft_formula::print(&gridcraft_formula::adjust::delete_sheet(e, name, order)),
            Err(_) => t.to_string(),
        }
    };
    for si in 0..wb.sheets.len() {
        let Some(sh) = wb.sheet_mut(si) else { continue };
        for ch in sh.charts.iter_mut() {
            for se in ch.series.iter_mut() {
                se.values = fix(&se.values);
                se.categories = se.categories.as_deref().map(fix);
                se.name = se.name.as_deref().map(fix);
            }
        }
        for sp in sh.sparklines.iter_mut() {
            sp.source = fix(&sp.source);
        }
    }
}

#[cfg(test)]
mod date_tests {
    use super::*;

    /// Every short list of dates (empty ones too, and more than the replies have) for 0 to 3
    /// replies: a reply's date changed in place is what splitting, changing and joining made.
    #[test]
    fn a_reply_date_changed_in_place_is_what_splitting_and_joining_made() {
        let vals = [None, Some(String::new()), Some("d".to_string())];
        // Every list of up to 5 dates, each empty or not ("1", "2"…: where it stood).
        let mut lists: Vec<Vec<String>> = vec![vec![]];
        for len in 1..=5 {
            for bits in 0..1u32 << len {
                lists.push((0..len).map(|i| if bits >> i & 1 == 1 { (i + 1).to_string() } else { String::new() }).collect());
            }
        }
        let mut checked = 0;
        for dates in &lists {
            for n in 0..=3usize {
                let c0 = gridcraft_model::Comment {
                    author: String::new(),
                    text: String::new(),
                    dates: dates.clone(),
                    replies: vec![(String::new(), String::new()); n],
                    threaded: true,
                    resolved: false,
                    visible: false,
                };
                for v in &vals {
                    // Insert (j up to n), remove and set (j below n).
                    for j in 0..=n {
                        let mut want = c0.clone();
                        let (head, mut ds) = split_dates(&want);
                        ds.insert(j, v.clone());
                        want.dates = join_dates(head, &ds);
                        let mut got = c0.clone();
                        reply_date(&mut got, j, DateEdit::Insert(v.clone()));
                        assert_eq!(got.dates, want.dates, "insert {v:?} at {j} into {dates:?} ({n})");
                        checked += 1;
                        if j == n {
                            continue;
                        }
                        let (head, mut ds) = split_dates(&c0);
                        ds.remove(j);
                        let mut got = c0.clone();
                        reply_date(&mut got, j, DateEdit::Remove);
                        assert_eq!(got.dates, join_dates(head, &ds), "remove {j} from {dates:?} ({n})");
                        let (head, mut ds) = split_dates(&c0);
                        ds[j] = v.clone();
                        let mut got = c0.clone();
                        reply_date(&mut got, j, DateEdit::Set(v.clone()));
                        assert_eq!(got.dates, join_dates(head, &ds), "set {v:?} at {j} in {dates:?} ({n})");
                    }
                }
                // A comment made again keeps the replies' dates, the first one's from the item.
                for head in [None, Some("h")] {
                    let mut it = serde_json::json!({"author": "a", "text": "t"});
                    if let Some(h) = head {
                        it["date"] = Json::from(h);
                    }
                    let (_, ds) = split_dates(&c0);
                    let want = join_dates(head.map(String::from), &ds);
                    assert_eq!(comment_of(&it, c0.replies.clone(), c0.dates.clone()).dates, want, "{head:?} on {dates:?} ({n})");
                }
            }
        }
        assert!(checked > 1000, "{checked}");
    }
}
