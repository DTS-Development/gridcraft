//! The others' places on the grid while they type (`collab-cursors` with `pos.text`): the place covers
//! a merged cell whole, and what is being typed is drawn over the cell with a "typing" tag. Draw-only:
//! the workbook, its history and its unsaved-changes state stay as they were.

use egui::{Color32, Rect, Shape};
use gridcraft_engine::Session;
use gridcraft_engine::core::RangeRef;
use gridcraft_ui_egui::{HostOpen, Inbox, Services, SheetApp};
use serde_json::{Value, json};

type Harness = egui_kittest::Harness<'static, SheetApp>;

/// A workbook with B3:B5 merged.
fn xlsx() -> Vec<u8> {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("cell.set", json!({"cell": "B3", "input": "old"})).unwrap();
    s.execute("home.mergeCells", json!({"range": "B3:B5"})).unwrap();
    let b64 = s.execute("file.saveBytes", json!({})).unwrap()["base64"].as_str().unwrap().to_string();
    gridcraft_engine::io::base64_decode(&b64).unwrap()
}

/// Opened by the host with `cursors`.
fn harness() -> Harness {
    let inbox = Inbox::default();
    let services = Services { inbox: Some(inbox.clone()), ..Default::default() };
    let mut session = Session::new();
    session.lock_host();
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1800.0, 800.0)).build_ui_state(
        |ui, app: &mut SheetApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        SheetApp::new(session, services),
    );
    h.run_steps(4);
    h.state_mut().open_queue.push_back(HostOpen { cursors: true, ..Default::default() });
    inbox.lock().unwrap().push(("book.xlsx".into(), xlsx()));
    h.run_steps(4);
    h
}

fn other(pos: Value) -> Value {
    json!({"cursors": [{"conn": 1, "user": "u", "name": "Kim", "color": "#ff8800", "role": "edit", "region": "sheet:0", "pos": pos}]})
}

fn merge_rect(h: &Harness) -> Rect {
    let app = h.state();
    let sh = app.session.active().unwrap().wb.active().unwrap();
    app.grid.geo.as_ref().unwrap().range_rect(sh, RangeRef::parse("B3:B5").unwrap())
}

/// The light fills drawn in the other's colour.
fn fills(h: &Harness) -> Vec<Rect> {
    let tint = Color32::from_rgba_unmultiplied(255, 136, 0, 36);
    h.output()
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            Shape::Rect(r) if r.fill == tint => Some(r.rect),
            _ => None,
        })
        .collect()
}

fn text(h: &Harness, pred: impl Fn(&str) -> bool) -> Option<Rect> {
    h.output().shapes.iter().find_map(|s| match &s.shape {
        Shape::Text(t) if pred(&t.galley.job.text) => Some(t.visual_bounding_rect()),
        _ => None,
    })
}

fn near(a: Rect, b: Rect) -> bool {
    (a.min - b.min).length() < 1.5 && (a.max - b.max).length() < 1.5
}

/// One cell of a merge (an older editor sends the cell it was on, D20 in the issue) is drawn over
/// the whole merge, as this side draws its own selection.
#[test]
fn a_place_on_one_cell_of_a_merge_covers_the_merge() {
    let mut h = harness();
    h.state_mut().remote.receive(&other(json!({"r1": 4, "c1": 1, "r2": 4, "c2": 1})));
    h.run_steps(2);
    let merge = merge_rect(&h);
    assert!(fills(&h).iter().any(|r| near(*r, merge)), "fills {:?}, merge {merge:?}", fills(&h));
    // The name tag sits at the merge's first cell (above it), not at B5.
    let tag = text(&h, |t| t == "Kim").expect("the name tag is drawn");
    assert!(tag.bottom() <= merge.top() + 1.0, "tag {tag:?}, merge {merge:?}");
}

/// What the other types is drawn in the merged cell with a "typing" tag, and nothing changes in the
/// workbook: no edit, no undo step, not dirty. Without the text the preview is gone.
#[test]
fn what_the_other_types_is_drawn_over_the_cell_and_changes_nothing() {
    let mut h = harness();
    let (rev, dirty) = {
        let d = h.state().session.active().unwrap();
        (d.revision, d.is_dirty())
    };
    h.state_mut().remote.receive(&other(json!({"r1": 2, "c1": 1, "r2": 4, "c2": 1, "text": "새 특기사항"})));
    h.run_steps(2);
    let merge = merge_rect(&h);
    let preview = text(&h, |t| t == "새 특기사항").expect("the typed text is drawn");
    assert!(merge.expand(1.0).contains(preview.left_top()), "preview {preview:?}, merge {merge:?}");
    assert!(text(&h, |t| t.starts_with("Kim") && t.contains("typing")).is_some(), "the tag says the other is typing");
    let d = h.state().session.active().unwrap();
    assert_eq!((d.revision, d.is_dirty()), (rev, dirty));
    assert!(d.undo.is_empty());
    let wb = &d.wb;
    assert_eq!(gridcraft_engine::display::cell_text(wb, &wb.sheets[0], gridcraft_engine::core::CellRef::parse("B3").unwrap()), "old");
    // Done (Enter or Esc): the place comes without the text.
    h.state_mut().remote.receive(&other(json!({"r1": 2, "c1": 1, "r2": 4, "c2": 1})));
    h.run_steps(2);
    assert!(text(&h, |t| t == "새 특기사항").is_none());
    assert!(text(&h, |t| t.contains("typing")).is_none());
}
