//! Where the other people of a shared workbook are: the sheet each one has open and the cells each
//! has selected, as the parent page sends them (`collab-cursors`). Drawn on the grid (an outline,
//! a light fill and a name tag on each range) and on the sheet tabs (a coloured dot per person).
//! Draw-only: nothing here takes input and nothing here touches the workbook, its history or its
//! unsaved-changes state.
//!
//! The parent supplies the name and colour (the same ones as its participant list); this side only
//! checks and draws them. A malformed entry is skipped, never an error.
//!
//! The place of this editor goes the other way (`collab-cursor`): the open sheet and the current
//! selected range, sent only when it changed. While a cell is being edited the place is that cell
//! (a merged cell whole) and `pos.text` carries what is typed so far: the others draw it over the
//! cell with a "typing" tag. It is never an edit (no value, no recalculation, no undo); Enter sends
//! the edit as usual and the place without the text, Esc only the place. The host sends the latest
//! place at most every 100 ms and the server every 50 ms, so each keystroke needs no spacing here.
//!
//! With the text goes `pos.lr`, the server order of the last row or column edit the sender had
//! (`DocState::sync_line_rev`). A place taken before a line edit this side already has can come in
//! after it; its coordinates may then name another cell, so its text is not drawn (its outline
//! is, as before) until the sender sends its place again, which it does once it has that edit. A
//! viewer (role `view`) cannot edit: text it sends is never drawn.

use egui::{Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Stroke, pos2, vec2};
use gridcraft_engine::Selection;
use gridcraft_engine::core::{CellRef, MAX_COLS, MAX_ROWS, RangeRef};
use gridcraft_engine::model::{Sheet, Workbook};
use serde_json::{Value, json};

use crate::grid::{Geo, outline_bands, range_in_pane};
use crate::theme;

/// Most people drawn: a longer list is cut (a hostile or broken parent can't make a frame slow).
pub const MAX_CURSORS: usize = 200;
/// Longest name drawn, in characters.
pub const MAX_NAME_CHARS: usize = 40;
/// Name tags stacked on one spot (or dots on one tab) before "+N".
const MAX_TAGS: usize = 4;
/// Grey for a colour that isn't `#rrggbb`.
const FALLBACK: [u8; 3] = [128, 128, 128];
/// Longest typed text sent, in UTF-16 units of its JSON string (what the server measures): with
/// the rest of `pos` it stays well under the server's 1024 (a longer `pos` is dropped whole, and
/// with it the place). Text read from the others is cut to as many characters.
pub const MAX_TYPING_UNITS: usize = 600;

/// One other connection's place in the workbook.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCursor {
    pub conn: u64,
    pub name: String,
    pub color: [u8; 3],
    /// Only looking (role `view`): its name tag has a dashed border.
    pub view: bool,
    /// The sheet's index in the workbook.
    pub sheet: usize,
    pub range: RangeRef,
    /// What it is typing in the cell at the start of `range`, while it edits that cell.
    pub typing: Option<String>,
    /// The sender's `pos.lr` (see the module doc), when it sent one.
    pub lines: Option<u64>,
}

/// This editor's place: the sheet's index, the range, and what is typed while a cell is edited
/// (as it is in the editor: [`typing_text`] makes what is sent, only when it changed).
pub type Place<'a> = (usize, RangeRef, Option<&'a str>);

/// A format character (Unicode `Cf`: direction marks and overrides, zero-width ones, and the
/// like): drawn as nothing or as reordering the text around it, so names and typed text drop them.
fn is_format(c: char) -> bool {
    matches!(
        c,
        '\u{AD}'
            | '\u{600}'..='\u{605}'
            | '\u{61C}'
            | '\u{6DD}'
            | '\u{70F}'
            | '\u{890}'..='\u{891}'
            | '\u{8E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}'
    )
}

/// What of a name is drawn: no control or format characters.
fn in_name(c: char) -> bool {
    !c.is_control() && !is_format(c)
}

/// What of typed text is drawn: as a name, and line breaks and tabs.
fn in_typing(c: char) -> bool {
    in_name(c) || matches!(c, '\n' | '\t')
}

/// Typed text as it is sent: control and format characters other than line breaks and tabs left
/// out, cut (at a character) so its JSON string is at most [`MAX_TYPING_UNITS`] UTF-16 units.
pub fn typing_text(s: &str) -> String {
    let mut units = 2; // The quotes.
    s.chars()
        .filter(|c| in_typing(*c))
        .take_while(|c| {
            units += match c {
                '"' | '\\' | '\n' | '\t' => 2,
                c => c.len_utf16(),
            };
            units <= MAX_TYPING_UNITS
        })
        .collect()
}

/// `#rrggbb` as bytes.
fn parse_color(s: &str) -> Option<[u8; 3]> {
    let h = s.strip_prefix('#')?;
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let n = u32::from_str_radix(h, 16).ok()?;
    Some([(n >> 16) as u8, (n >> 8) as u8, n as u8])
}

/// The place in a `collab-cursor` / `collab-cursors` entry: `sheet:<index>` and `{r1, c1, r2, c2}`.
/// `None` for another region, an unknown shape, a flipped range or one beyond the sheet's size.
pub fn parse_place(region: &str, pos: &Value) -> Option<(usize, RangeRef)> {
    let digits = region.strip_prefix("sheet:")?;
    if digits.is_empty() || digits.len() > 6 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let sheet = digits.parse::<usize>().ok()?;
    let n = |k: &str| pos.get(k)?.as_u64().and_then(|v| u32::try_from(v).ok());
    let (r1, c1, r2, c2) = (n("r1")?, n("c1")?, n("r2")?, n("c2")?);
    if r1 > r2 || c1 > c2 || r2 >= MAX_ROWS || c2 >= MAX_COLS {
        return None;
    }
    Some((sheet, RangeRef { start: CellRef::new(r1, c1), end: CellRef::new(r2, c2) }))
}

/// The people in a `collab-cursors` message that have a grid place, in order. Entries of another
/// region or with a place that can't be read are left out; the rest are kept.
pub fn parse(m: &Value) -> Vec<RemoteCursor> {
    let Some(list) = m.get("cursors").and_then(Value::as_array) else {
        return vec![];
    };
    list.iter().take(MAX_CURSORS).filter_map(parse_one).collect()
}

fn parse_one(c: &Value) -> Option<RemoteCursor> {
    let pos = c.get("pos")?;
    let (sheet, range) = parse_place(c.get("region")?.as_str()?, pos)?;
    let conn = c.get("conn")?.as_u64()?;
    let name: String = c.get("name").and_then(Value::as_str).unwrap_or_default().chars().filter(|ch| in_name(*ch)).take(MAX_NAME_CHARS).collect();
    let color = c.get("color").and_then(Value::as_str).and_then(parse_color).unwrap_or(FALLBACK);
    let view = c.get("role").and_then(Value::as_str) == Some("view");
    // A viewer cannot edit, so text it sends is not drawn (it could look like a cell's value).
    let typing =
        pos.get("text").and_then(Value::as_str).filter(|_| !view).map(|t| t.chars().filter(|ch| in_typing(*ch)).take(MAX_TYPING_UNITS).collect());
    let lines = pos.get("lr").and_then(Value::as_u64);
    Some(RemoteCursor { conn, name, color, view, sheet, range, typing, lines })
}

/// The shared-editing state of the app: whether it was opened with `cursors`, the others' places
/// and the place last sent.
#[derive(Clone, Debug)]
pub struct Remote {
    enabled: bool,
    /// The others (the parent sends the whole list each time).
    pub list: Vec<RemoteCursor>,
    /// What the parent last heard: `Some(None)` = nothing (cleared), `None` = not known (a new open).
    /// The text as it was in the editor, what was sent of it, and with it the `lr` sent.
    last: Option<Option<(usize, RangeRef, Option<(String, String, u64)>)>>,
    /// The server order of the last line edit this side has (`DocState::sync_line_rev`): sent
    /// with typed text, and what the others' `lr` is checked against when their list comes in.
    pub line_rev: u64,
    /// The others' ranges grown to the merges, for drawing (see [`Remote::grown`]).
    grown: std::cell::RefCell<Grown>,
    /// The cell being edited grown to its merge, and what it was worked out for (see
    /// [`Remote::edited_range`]).
    edited: Option<(EditedKey, CellRef, RangeRef)>,
}

/// What the edited cell's merge is worked out for: the document (`uid`), its `revision`, the
/// sheet's index and the sheet itself (its `Arc`'s address), as the page cache keys it.
pub type EditedKey = (u64, u64, usize, usize);

/// The others' ranges on sheet `si` (in list order) grown to the merged cells they touch, and
/// what they were grown from: kept while the list and the sheet's merges stay as they are, so a
/// sheet of thousands of merges is not gone through for every person in every pane every frame.
#[derive(Clone, Debug, Default)]
struct Grown {
    si: usize,
    merges: Vec<RangeRef>,
    from: Vec<RangeRef>,
    to: Vec<RangeRef>,
}

impl Default for Remote {
    fn default() -> Self {
        Self { enabled: false, list: vec![], last: Some(None), line_rev: 0, grown: Default::default(), edited: None }
    }
}

impl Remote {
    /// A host `open` was taken: with or without `cursors`. The others' places of the earlier
    /// workbook are dropped (the parent sends the new ones) and the next place is sent again.
    pub fn opened(&mut self, on: bool) {
        self.enabled = on;
        self.list.clear();
        if on {
            self.last = None;
        }
    }

    /// The list the parent sent; ignored unless the workbook was opened with `cursors`.
    pub fn receive(&mut self, m: &Value) {
        if self.enabled {
            self.list = parse(m);
            // Taken before a line edit this side has: the text may be over another cell now.
            for c in &mut self.list {
                if c.lines.is_some_and(|l| l < self.line_rev) {
                    c.typing = None;
                }
            }
        }
    }

    /// The `collab-cursor` body (`region`, and `pos` unless it is cleared) when the place (or what
    /// is typed) differs from the one last sent. Without `cursors` nothing is ever sent, except one
    /// clearing after an open turned it off.
    pub fn outgoing(&mut self, place: Option<Place<'_>>) -> Option<Value> {
        let want = if self.enabled { place } else { None };
        let lr = self.line_rev;
        // Compared as it is in the editor: nothing is made while nothing changed (every frame).
        let same = match (&self.last, want) {
            (Some(None), None) => true,
            (Some(Some((s, r, t))), Some((ws, wr, wt))) => {
                (*s, *r) == (ws, wr)
                    && match (t, wt) {
                        (None, None) => true,
                        (Some((t, _, l)), Some(w)) => t == w && *l == lr,
                        _ => false,
                    }
            }
            _ => false,
        };
        if same {
            return None;
        }
        let text = want.and_then(|(_, _, t)| t).map(typing_text);
        // Only the text changed, past what is sent of it (a long one is cut): nothing new to send.
        if let (Some(Some((s, r, Some((raw, sent, l))))), Some((ws, wr, Some(w))), Some(t)) = (&mut self.last, want, &text)
            && (*s, *r, *l) == (ws, wr, lr)
            && sent == t
        {
            *raw = w.to_string();
            return None;
        }
        let body = match want {
            Some((sheet, r, _)) => {
                let mut pos = json!({"r1": r.start.row, "c1": r.start.col, "r2": r.end.row, "c2": r.end.col});
                if let Some(t) = &text {
                    pos["text"] = Value::String(t.clone());
                    pos["lr"] = json!(lr);
                }
                json!({"region": format!("sheet:{sheet}"), "pos": pos})
            }
            None => json!({"region": null}),
        };
        self.last = Some(want.map(|(s, r, t)| (s, r, t.zip(text).map(|(t, sent)| (t.to_string(), sent, lr)))));
        Some(body)
    }

    /// The last place could not be sent: the next frame sends it again.
    pub fn forget_sent(&mut self) {
        self.last = None;
    }

    /// The others may have moved my place (with my change): the next frame sends it again. Only
    /// with `cursors`; without, nothing is sent.
    pub fn send_again(&mut self) {
        if self.enabled {
            self.last = None;
        }
    }

    /// The ranges of the people on sheet `si` (in list order) grown to the merged cells they touch,
    /// made again only when the list or the sheet's merges changed.
    fn grown(&self, sh: &Sheet, si: usize) -> std::cell::Ref<'_, [RangeRef]> {
        let fresh = {
            let g = self.grown.borrow();
            g.si == si && g.merges == sh.merges && g.from.iter().copied().eq(self.on_sheet(si).map(|c| c.range))
        };
        if !fresh {
            let from: Vec<RangeRef> = self.on_sheet(si).map(|c| c.range).collect();
            let to = from.iter().map(|r| with_merges(sh, *r)).collect();
            *self.grown.borrow_mut() = Grown { si, merges: sh.merges.clone(), from, to };
        }
        std::cell::Ref::map(self.grown.borrow(), |g| &g.to[..])
    }

    /// The cell being edited on `sh`, a merged cell whole: worked out again only when the cell or
    /// `key` changed (an edit or a move of the workbook changes the revision), not every frame.
    pub fn edited_range(&mut self, key: EditedKey, sh: &Sheet, cell: CellRef) -> RangeRef {
        match self.edited {
            Some((k, c, r)) if k == key && c == cell => r,
            _ => {
                let r = sh.merge_at(cell).unwrap_or(RangeRef::cell(cell));
                self.edited = Some((key, cell, r));
                r
            }
        }
    }

    /// Whether anyone is drawn on sheet `si`.
    fn draws_on(&self, si: usize) -> bool {
        self.enabled && self.on_sheet(si).next().is_some()
    }

    /// The people who have sheet `i` open (for its tab).
    fn on_sheet(&self, i: usize) -> impl Iterator<Item = &RemoteCursor> {
        self.list.iter().filter(move |c| c.sheet == i)
    }
}

fn color(c: &RemoteCursor, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.color[0], c.color[1], c.color[2], alpha)
}

/// Black or white, whichever reads on `c`.
fn on(c: [u8; 3]) -> Color32 {
    let l = 0.299 * c[0] as f32 + 0.587 * c[1] as f32 + 0.114 * c[2] as f32;
    if l > 150.0 { Color32::BLACK } else { Color32::WHITE }
}

fn label(c: &RemoteCursor) -> &str {
    if c.name.is_empty() { "?" } else { c.name.as_str() }
}

/// A name tag whose bottom-left corner is at `at`. `row` stacks tags that share a spot upward.
/// `typing` (the word, in the interface language) follows the name while the person types.
fn tag(p: &Painter, at: Pos2, c: &RemoteCursor, row: usize, typing: &str) {
    let text = if c.typing.is_some() { format!("{} · {typing}", label(c)) } else { label(c).to_string() };
    let galley = p.layout_no_wrap(text, theme::ui_font(11.0), on(c.color));
    let size = galley.size() + vec2(8.0, 4.0);
    let r = Rect::from_min_size(pos2(at.x, at.y - size.y * (row as f32 + 1.0)), size);
    p.rect_filled(r, CornerRadius::same(3), color(c, 255));
    if c.view {
        // A viewer's tag has a dashed border (no icon): it is told apart from an editor's by shape.
        let b = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
        p.extend(egui::Shape::dashed_line(&b, Stroke::new(1.0, on(c.color)), 3.0, 2.0));
    }
    p.galley(r.min + vec2(4.0, 2.0), galley, on(c.color));
}

/// `r` grown so the merged cells it touches are whole (as this side's own selection is): a place
/// on one cell of a merge covers the merge.
fn with_merges(sh: &Sheet, r: RangeRef) -> RangeRef {
    let mut s = Selection::range(r);
    s.expand_merges(sh);
    s.current()
}

/// What is typed, over the cell being edited (`rect`, a merged cell whole): on white in the cell's
/// font, cut at the cell's edges (a draw, not an editor).
fn preview(p: &Painter, geo: &Geo, wb: &Workbook, sh: &Sheet, cell: CellRef, rect: Rect, text: &str) {
    let st = wb.styles.get(sh.style_id(cell));
    let size = (st.font.size * 96.0 / 72.0 * geo.z).clamp(4.0, 200.0);
    let font = FontId::new(size, theme::cell_family(&st.font.name, st.font.bold, st.font.italic));
    let area = rect.intersect(p.clip_rect());
    p.rect_filled(area, 0.0, Color32::WHITE);
    let galley = p.layout(text.to_string(), font, Color32::BLACK, (rect.width() - 4.0).max(1.0));
    p.with_clip_rect(area).galley(rect.min + vec2(2.0, 1.0), galley, Color32::BLACK);
}

/// The others' ranges on sheet `si` in one pane of the grid (`rows`, `cols` and the painter's clip
/// are the pane's): a light fill, a 2px outline and, in the pane that has the range's first cell,
/// a name tag. A range is grown to the merged cells it touches. While someone types, what they
/// type is drawn over the cell and the tag says `typing`. Ranges that are off screen are skipped.
#[allow(clippy::too_many_arguments)]
pub(crate) fn paint(p: &Painter, geo: &Geo, wb: &Workbook, sh: &Sheet, si: usize, remote: &Remote, rows: (u32, u32), cols: (u32, u32), typing: &str) {
    // Nobody to draw (or the workbook wasn't opened with `cursors`): not even the merges are
    // looked at, so a sheet edited alone costs nothing here.
    if !remote.draws_on(si) {
        return;
    }
    let grown = remote.grown(sh, si);
    // Tags on the same first cell stack; how many each spot has so far.
    let mut stacked: Vec<(CellRef, usize)> = vec![];
    for (c, &range) in remote.on_sheet(si).zip(grown.iter()) {
        if !range_in_pane(range, rows, cols) {
            continue;
        }
        let clip = p.clip_rect();
        let rect = geo.range_rect(sh, range);
        if !rect.is_finite() || !rect.intersects(clip) {
            continue;
        }
        if let Some(text) = &c.typing {
            preview(p, geo, wb, sh, range.start, rect, text);
        }
        p.rect_filled(rect.intersect(clip), 0.0, color(c, 36));
        for side in outline_bands(rect.expand(0.5), 2.0, clip) {
            p.rect_filled(side, 0.0, color(c, 255));
        }
        if !range_in_pane(RangeRef::cell(range.start), rows, cols) {
            continue;
        }
        let n = match stacked.iter_mut().find(|(s, _)| *s == range.start) {
            Some(s) => {
                s.1 += 1;
                s.1 - 1
            }
            None => {
                stacked.push((range.start, 1));
                0
            }
        };
        // Above the range; on the first row (nothing above in this pane) inside its top edge.
        let above = rect.top() - clip.top() >= 18.0;
        let at = if above { pos2(rect.left(), rect.top()) } else { pos2(rect.left(), rect.top() + 18.0) };
        if n < MAX_TAGS {
            tag(p, at, c, n, typing);
        } else if n == MAX_TAGS {
            let extra = grown.iter().filter(|g| g.start == range.start).count().saturating_sub(MAX_TAGS);
            p.text(pos2(at.x, at.y - 18.0 * MAX_TAGS as f32), Align2::LEFT_BOTTOM, format!("+{extra}"), theme::ui_font(11.0), Color32::GRAY);
        }
    }
}

/// What a sheet tab shows of the others: a dot per person on it (at most [`MAX_TAGS`]) and the
/// names for its tooltip. `None` when nobody is there.
pub struct TabMark {
    pub dots: Vec<(Color32, bool)>,
    pub more: usize,
    pub names: String,
}

pub(crate) fn tab_mark(remote: &Remote, sheet: usize) -> Option<TabMark> {
    let here: Vec<&RemoteCursor> = remote.on_sheet(sheet).collect();
    if here.is_empty() {
        return None;
    }
    Some(TabMark {
        dots: here.iter().take(MAX_TAGS).map(|c| (color(c, 255), c.view)).collect(),
        more: here.len().saturating_sub(MAX_TAGS),
        names: here.iter().map(|c| label(c)).collect::<Vec<_>>().join(", "),
    })
}

/// The dots of `mark` along the top-right of the tab `r`.
pub(crate) fn paint_tab_mark(p: &Painter, r: Rect, mark: &TabMark) {
    for (i, (col, view)) in mark.dots.iter().enumerate() {
        let at = pos2(r.right() - 8.0 - 10.0 * i as f32, r.top() + 7.0);
        p.circle(at, 4.0, *col, Stroke::new(1.0, Color32::WHITE));
        if *view {
            p.circle_stroke(at, 5.5, Stroke::new(1.0, *col));
        }
    }
    if mark.more > 0 {
        p.text(
            pos2(r.right() - 8.0 - 10.0 * MAX_TAGS as f32, r.top() + 7.0),
            Align2::RIGHT_CENTER,
            format!("+{}", mark.more),
            theme::ui_font(10.0),
            Color32::GRAY,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(conn: u64, region: &str, pos: Value) -> Value {
        json!({"conn": conn, "user": "u", "name": "Kim", "color": "#ff8800", "role": "edit", "region": region, "pos": pos})
    }

    fn at(r1: u32, c1: u32, r2: u32, c2: u32) -> Value {
        json!({"r1": r1, "c1": c1, "r2": r2, "c2": c2})
    }

    fn rng(r1: u32, c1: u32, r2: u32, c2: u32) -> RangeRef {
        RangeRef { start: CellRef::new(r1, c1), end: CellRef::new(r2, c2) }
    }

    #[test]
    fn reads_grid_places_and_skips_the_rest() {
        let m = json!({"cursors": [
            entry(1, "sheet:2", at(1, 2, 3, 4)),
            entry(2, "doc", json!({})),
            entry(3, "sheet:x", at(0, 0, 0, 0)),
            entry(4, "sheet:0", json!({"r1": 0})),
            entry(5, "sheet:0", json!([1, 2])),
            json!({"conn": 6, "region": "sheet:0"}),
            json!("junk"),
        ]});
        let got = parse(&m);
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].conn, got[0].sheet, got[0].range), (1, 2, rng(1, 2, 3, 4)));
        assert_eq!(got[0].color, [255, 136, 0]);
        assert!(!got[0].view);
    }

    #[test]
    fn places_outside_the_sheet_or_flipped_are_not_drawn() {
        let bad = [
            at(5, 0, 4, 0),
            at(0, 5, 0, 4),
            at(0, 0, MAX_ROWS, 0),
            at(0, 0, 0, MAX_COLS),
            json!({"r1": -1, "c1": 0, "r2": 0, "c2": 0}),
            json!({"r1": 0.5, "c1": 0, "r2": 1, "c2": 0}),
            json!({"r1": 4294967296u64, "c1": 0, "r2": 4294967296u64, "c2": 0}),
        ];
        for pos in bad {
            assert!(parse_place("sheet:0", &pos).is_none(), "{pos}");
        }
        assert_eq!(parse_place("sheet:0", &at(0, 0, MAX_ROWS - 1, MAX_COLS - 1)), Some((0, rng(0, 0, MAX_ROWS - 1, MAX_COLS - 1))));
        for region in ["sheet:", "sheet:-1", "sheet:1.5", "sheet:99999999999", "Sheet:1", "sheet:1/x"] {
            assert!(parse_place(region, &at(0, 0, 0, 0)).is_none(), "{region}");
        }
    }

    #[test]
    fn guards_the_size_name_and_colour() {
        let many: Vec<Value> = (0..300).map(|i| entry(i, "sheet:0", at(0, 0, 0, 0))).collect();
        assert_eq!(parse(&json!({"cursors": many})).len(), MAX_CURSORS);
        let long = json!({"conn": 1, "name": "x".repeat(500), "color": "red", "role": "view", "region": "sheet:1", "pos": at(0, 0, 1, 1)});
        let got = parse(&json!({"cursors": [long]}));
        assert_eq!(got[0].name.chars().count(), MAX_NAME_CHARS);
        assert_eq!(got[0].color, FALLBACK);
        assert!(got[0].view);
        // Not a list: nothing, never a panic.
        assert!(parse(&json!({"cursors": 5})).is_empty());
        assert!(parse(&json!({})).is_empty());
        // Control characters can't ride in a name.
        let ctl = json!({"conn": 1, "name": "a\u{0}b\nc", "region": "sheet:0", "pos": at(0, 0, 0, 0)});
        assert_eq!(parse(&json!({"cursors": [ctl]}))[0].name, "abc");
    }

    #[test]
    fn colours_parse_only_as_hex() {
        assert_eq!(parse_color("#00ff7F"), Some([0, 255, 127]));
        for bad in ["00ff7f", "#fff", "#gggggg", "#00ff7f00", ""] {
            assert_eq!(parse_color(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_place_goes_out_once_per_change() {
        let mut r = Remote::default();
        r.opened(true);
        let a = Some((1, rng(2, 3, 4, 5), None));
        let m = r.outgoing(a).expect("the first place is sent");
        assert_eq!(m["region"], "sheet:1");
        assert_eq!(m["pos"], at(2, 3, 4, 5));
        assert!(r.outgoing(a).is_none(), "the same place isn't sent twice");
        assert!(r.outgoing(Some((1, rng(2, 3, 4, 6), None))).is_some());
        assert!(r.outgoing(Some((0, rng(2, 3, 4, 6), None))).is_some(), "another sheet is a change");
        let gone = r.outgoing(None).expect("the place is cleared");
        assert!(gone["region"].is_null() && gone.get("pos").is_none());
        assert!(r.outgoing(None).is_none());
        // A new open sends the place again even when it is the same.
        let b = Some((0, rng(0, 0, 0, 0), None));
        r.outgoing(b);
        r.opened(true);
        assert!(r.outgoing(b).is_some());
    }

    #[test]
    fn nothing_goes_out_or_comes_in_without_the_option() {
        let mut r = Remote::default();
        assert!(r.outgoing(Some((0, rng(0, 0, 0, 0), None))).is_none());
        assert!(r.outgoing(None).is_none());
        r.receive(&json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0))]}));
        assert!(r.list.is_empty(), "the others' places are ignored too");
        r.opened(false);
        r.receive(&json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0))]}));
        assert!(r.list.is_empty());
    }

    #[test]
    fn an_open_without_the_option_clears_a_place_sent_before() {
        let mut r = Remote::default();
        r.opened(true);
        r.outgoing(Some((0, rng(1, 1, 1, 1), None)));
        r.opened(false);
        assert!(r.outgoing(Some((0, rng(1, 1, 1, 1), None))).is_some_and(|m| m["region"].is_null()), "cleared once");
        assert!(r.outgoing(Some((0, rng(1, 1, 1, 1), None))).is_none());
    }

    /// A JSON value's length as the server measures it (`JSON.stringify(pos).length`: UTF-16 units).
    fn units(v: &Value) -> usize {
        v.to_string().encode_utf16().count()
    }

    #[test]
    fn what_is_typed_rides_with_the_place_and_goes_out_on_each_change() {
        let mut r = Remote::default();
        r.opened(true);
        let cell = rng(16, 3, 19, 3);
        let m = r.outgoing(Some((0, cell, Some("가")))).expect("typing starts");
        assert_eq!(m["pos"], json!({"r1": 16, "c1": 3, "r2": 19, "c2": 3, "text": "가", "lr": 0}));
        assert!(r.outgoing(Some((0, cell, Some("가")))).is_none(), "the same text isn't sent twice");
        assert_eq!(r.outgoing(Some((0, cell, Some("가나")))).expect("a change")["pos"]["text"], "가나");
        // Esc or Enter on the same cell: the place without the text, sent even though the range is the same.
        let done = r.outgoing(Some((0, cell, None))).expect("the preview is cleared");
        assert!(done["pos"].get("text").is_none());
        assert!(r.outgoing(Some((0, cell, None))).is_none());
        // An empty edit still says that the cell is being typed in.
        assert_eq!(r.outgoing(Some((0, cell, Some("")))).expect("typing")["pos"]["text"], "");
    }

    #[test]
    fn nothing_typed_goes_out_without_the_option() {
        let mut r = Remote::default();
        assert!(r.outgoing(Some((0, rng(0, 0, 0, 0), Some("x")))).is_none());
    }

    #[test]
    fn the_typed_text_is_cut_to_what_the_server_takes() {
        // The server drops a place whose `pos` is longer than 1024 units, and with it the whole update.
        for long in ["가".repeat(5000), "\"\\".repeat(3000), "😀".repeat(3000), format!("{}\n", "a".repeat(9)).repeat(500)] {
            let t = typing_text(&long);
            assert!(long.starts_with(&t), "cut at a char boundary from the start");
            let mut r = Remote::default();
            r.opened(true);
            r.line_rev = u64::MAX;
            let m = r.outgoing(Some((0, rng(MAX_ROWS - 1, MAX_COLS - 1, MAX_ROWS - 1, MAX_COLS - 1), Some(t.as_str())))).unwrap();
            assert!(units(&m["pos"]) <= 1000, "{} units", units(&m["pos"]));
            assert!(units(&m["pos"]) >= 600, "not cut more than needed: {}", units(&m["pos"]));
        }
        // Control characters other than line breaks and tabs are left out; short text is kept whole.
        assert_eq!(typing_text("a\u{0}b\nc\td\u{7f}"), "ab\nc\td");
        assert_eq!(typing_text("=SUM(A1:A3)"), "=SUM(A1:A3)");
    }

    #[test]
    fn typing_past_the_cut_sends_nothing_new() {
        let mut r = Remote::default();
        r.opened(true);
        let long = "a".repeat(2 * MAX_TYPING_UNITS);
        fn at(t: &str) -> Option<Place<'_>> {
            Some((0, rng(1, 1, 1, 1), Some(t)))
        }
        let first = r.outgoing(at(&long)).expect("sent");
        // More typed after the cut, or a format character: what is sent is the same.
        assert_eq!(r.outgoing(at(&format!("{long}b"))), None);
        assert_eq!(r.outgoing(at(&format!("{long}b\u{200b}"))), None);
        assert_eq!(r.outgoing(at(&format!("{long}b\u{200b}"))), None, "and nothing made again for it");
        // The front changed, or a line edit came in: sent again.
        let changed = r.outgoing(at(&format!("b{long}"))).expect("sent");
        assert_ne!(changed["pos"]["text"], first["pos"]["text"]);
        r.line_rev = 3;
        assert_eq!(r.outgoing(at(&format!("b{long}"))).expect("sent")["pos"]["lr"], 3);
        // Short text: every change goes.
        assert!(r.outgoing(at("x")).is_some() && r.outgoing(at("xy")).is_some());
    }

    #[test]
    fn the_typed_text_of_the_others_is_read_and_guarded() {
        let mut pos = at(16, 3, 19, 3);
        pos["text"] = json!("작성 중");
        let got = parse(&json!({"cursors": [entry(1, "sheet:0", pos)]}));
        assert_eq!(got[0].typing.as_deref(), Some("작성 중"));
        assert_eq!(parse(&json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0))]}))[0].typing, None);
        // Not a string: no preview, the place is still drawn.
        let mut odd = at(0, 0, 0, 0);
        odd["text"] = json!(5);
        let got = parse(&json!({"cursors": [entry(1, "sheet:0", odd)]}));
        assert_eq!((got.len(), got[0].typing.clone()), (1, None));
        // Long or with control characters: cut and cleaned as when sent.
        let mut big = at(0, 0, 0, 0);
        big["text"] = json!(format!("a\u{1}{}", "가".repeat(5000)));
        let t = parse(&json!({"cursors": [entry(1, "sheet:0", big)]}))[0].typing.clone().unwrap();
        assert!(t.starts_with("a가") && t.chars().count() <= MAX_TYPING_UNITS);
    }

    #[test]
    fn the_text_goes_with_the_last_line_edit_had_and_again_when_that_changes() {
        let mut r = Remote::default();
        r.opened(true);
        r.line_rev = 7;
        let cell = rng(1, 1, 1, 1);
        assert_eq!(r.outgoing(Some((0, cell, Some("a")))).expect("typing")["pos"]["lr"], 7);
        assert!(r.outgoing(Some((0, cell, Some("a")))).is_none());
        // A line edit came in (or mine was confirmed): sent again, so the others draw it again.
        r.line_rev = 9;
        assert_eq!(r.outgoing(Some((0, cell, Some("a")))).expect("again")["pos"]["lr"], 9);
        // Without text, the order is not sent and a line edit sends nothing.
        assert!(r.outgoing(Some((0, cell, None))).is_some_and(|m| m["pos"].get("lr").is_none()));
        r.line_rev = 11;
        assert!(r.outgoing(Some((0, cell, None))).is_none());
        // What goes out is cut and cleaned, while what is compared is the editor's text.
        assert_eq!(r.outgoing(Some((0, cell, Some("b\u{202E}c")))).expect("typed")["pos"]["text"], "bc");
        assert!(r.outgoing(Some((0, cell, Some("b\u{202E}c")))).is_none());
    }

    #[test]
    fn a_place_taken_before_a_line_edit_had_here_comes_without_its_text() {
        let typed = |conn, lr: Option<u64>| {
            let mut pos = at(4, 1, 4, 1);
            pos["text"] = json!("x");
            if let Some(lr) = lr {
                pos["lr"] = json!(lr);
            }
            entry(conn, "sheet:0", pos)
        };
        let mut r = Remote::default();
        r.opened(true);
        r.line_rev = 5;
        r.receive(&json!({"cursors": [typed(1, Some(4)), typed(2, Some(5)), typed(3, Some(6)), typed(4, None)]}));
        let t: Vec<_> = r.list.iter().map(|c| (c.range.start.row, c.typing.as_deref())).collect();
        // The place is still drawn; only the text that may be over another cell is not.
        assert_eq!(t, [(4, None), (4, Some("x")), (4, Some("x")), (4, Some("x"))]);
    }

    #[test]
    fn a_viewer_draws_no_text_and_format_characters_are_left_out() {
        let mut pos = at(5, 2, 5, 2);
        pos["text"] = json!("₩0");
        let mut v = entry(1, "sheet:0", pos.clone());
        v["role"] = json!("view");
        let got = parse(&json!({"cursors": [v, entry(2, "sheet:0", pos)]}));
        assert_eq!((got[0].typing.as_deref(), got[1].typing.as_deref()), (None, Some("₩0")));
        assert_eq!(got.len(), 2, "the viewer's place is still drawn");
        let mut pos = at(0, 0, 0, 0);
        pos["text"] = json!("a\u{202E}b\u{200B}c\u{2066}d\u{FEFF}\n");
        let mut e = entry(1, "sheet:0", pos);
        e["name"] = json!("\u{202E}evil\u{200F}nimda");
        let got = parse(&json!({"cursors": [e]}));
        assert_eq!((got[0].name.as_str(), got[0].typing.as_deref()), ("evilnimda", Some("abcd\n")));
        // Letters, Hangul and emoji stay.
        assert_eq!(typing_text("가a😀"), "가a😀");
    }

    #[test]
    fn the_ranges_grown_to_merges_are_made_again_only_when_something_changed() {
        let mut sh = Sheet::new("S");
        sh.merges = vec![rng(0, 0, 1, 1), rng(1, 1, 3, 1)];
        let mut r = Remote::default();
        r.opened(true);
        r.receive(
            &json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0)), entry(2, "sheet:1", at(0, 0, 0, 0)), entry(3, "sheet:0", at(5, 5, 5, 5))]}),
        );
        // A1 grows to A1:B2, which touches B2:B4: A1:B4. Only sheet 0's people, in list order.
        assert_eq!(&*r.grown(&sh, 0), [rng(0, 0, 3, 1), rng(5, 5, 5, 5)]);
        let made = r.grown.borrow().to.as_ptr();
        assert_eq!(r.grown(&sh, 0).as_ptr(), made, "kept while nothing changed");
        sh.merges.pop();
        assert_eq!(&*r.grown(&sh, 0), [rng(0, 0, 1, 1), rng(5, 5, 5, 5)], "a merge went");
        r.list[0].range = rng(5, 5, 5, 5);
        assert_eq!(&*r.grown(&sh, 0), [rng(5, 5, 5, 5), rng(5, 5, 5, 5)], "a place moved");
        assert_eq!(&*r.grown(&sh, 1), [rng(0, 0, 1, 1)], "another sheet");
    }

    #[test]
    fn nothing_is_drawn_on_a_sheet_nobody_has_or_with_cursors_off() {
        let mut r = Remote::default();
        assert!(!r.draws_on(0), "off");
        r.opened(true);
        assert!(!r.draws_on(0), "nobody");
        r.receive(&json!({"cursors": [entry(1, "sheet:1", at(0, 0, 0, 0))]}));
        assert!(!r.draws_on(0) && r.draws_on(1));
        r.opened(false);
        assert!(!r.draws_on(1), "turned off by an open without cursors");
    }

    #[test]
    fn the_edited_cells_merge_is_worked_out_again_only_for_another_cell_or_key() {
        let mut sh = Sheet::new("S");
        sh.merges = vec![rng(1, 1, 2, 3)];
        let mut r = Remote::default();
        let c = CellRef::new(2, 2);
        assert_eq!(r.edited_range((1, 1, 0, 9), &sh, c), rng(1, 1, 2, 3));
        // The same key: what was worked out is kept (the merges are not gone through again).
        sh.merges.clear();
        assert_eq!(r.edited_range((1, 1, 0, 9), &sh, c), rng(1, 1, 2, 3), "kept");
        assert_eq!(r.edited_range((1, 2, 0, 9), &sh, c), RangeRef::cell(c), "a new revision");
        sh.merges = vec![rng(0, 0, 0, 1)];
        assert_eq!(r.edited_range((1, 2, 0, 9), &sh, CellRef::new(0, 1)), rng(0, 0, 0, 1), "another cell");
    }

    #[test]
    fn the_others_are_taken_whole_and_cleared_by_an_open() {
        let mut r = Remote::default();
        r.opened(true);
        r.receive(
            &json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0)), entry(2, "sheet:1", at(1, 1, 2, 2)), entry(3, "sheet:1", at(3, 3, 3, 3))]}),
        );
        assert_eq!(r.list.len(), 3);
        assert_eq!(tab_mark(&r, 1).map(|m| m.dots.len()), Some(2));
        assert!(tab_mark(&r, 5).is_none());
        r.receive(&json!({"cursors": []}));
        assert!(r.list.is_empty(), "an empty list clears the others");
        r.receive(&json!({"cursors": [entry(1, "sheet:0", at(0, 0, 0, 0))]}));
        r.opened(true);
        assert!(r.list.is_empty(), "a new workbook starts without them");
    }
}
