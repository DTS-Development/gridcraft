//! PPM host lock: a command the parent's policy switched off is left out of the ribbon, the menus and the
//! cell menu (not drawn dimmed), together with the separators it leaves empty. Shortcuts that reach it are
//! still refused.

use egui_kittest::kittest::Queryable as _;
use gridcraft_engine::Session;
use gridcraft_ui_egui::{Services, SheetApp};
use serde_json::json;

type Harness = egui_kittest::Harness<'static, SheetApp>;

/// A harness whose parent turned `overrides` on (`true`) or off (`false`); `locked` false is the upstream app.
fn harness(locked: bool, overrides: &[(&str, bool)]) -> Harness {
    let mut session = Session::new();
    if locked {
        session.lock_host();
        session.set_policy(&overrides.iter().map(|(id, on)| (id.to_string(), *on)).collect::<Vec<_>>());
    }
    session.new_workbook();
    let mut h = egui_kittest::Harness::builder().with_size(egui::vec2(1600.0, 800.0)).build_ui_state(
        |ui, app: &mut SheetApp| {
            let ctx = ui.ctx().clone();
            app.logic(&ctx);
            app.ui(ui);
        },
        SheetApp::new(session, Services::default()),
    );
    h.run_steps(4);
    h
}

fn tab(h: &mut Harness, name: &str) {
    h.state_mut().ui.ribbon_tab = name.into();
    h.run_steps(3);
}

/// The separators of the Insert tab: PivotTable and Table make up its first group.
fn insert_separators(h: &mut Harness) -> Vec<f32> {
    tab(h, "Insert");
    h.state().ribbon_separators.iter().map(|r| r.left()).collect()
}

#[test]
fn a_switched_off_command_has_no_ribbon_control() {
    let full = insert_separators(&mut harness(true, &[]));
    let one = insert_separators(&mut harness(true, &[("insert.pivotTable", false)]));
    let both = insert_separators(&mut harness(true, &[("insert.pivotTable", false), ("insert.table", false)]));
    // The gap a dimmed control would leave is closed: the group is narrower, and so is everything after it.
    // (The full ribbon ends in a separator; once something is left out the trailing one is not drawn.)
    assert_eq!(one.len() + 1, full.len(), "{one:?} vs {full:?}");
    assert!(one[0] < full[0] - 30.0, "PivotTable's button is not drawn, so the group is narrower ({one:?} vs {full:?})");
    // With both gone the group is empty: its separator goes with it and the next group leads.
    assert_eq!(both.len() + 1, one.len(), "{both:?} vs {one:?}");
    assert!(both[0] < one[1], "the groups after it move left ({both:?} vs {one:?})");
    let mut h = harness(true, &[("insert.pivotTable", false)]);
    tab(&mut h, "Insert");
    assert!(h.state().policy_hidden("insert.pivotTable") && !h.state().policy_hidden("insert.table"));
    assert!(h.query_by_label("Pictures").is_some(), "the other groups stay");
}

#[test]
fn the_upstream_app_hides_nothing() {
    let h = harness(false, &[("insert.pivotTable", false)]);
    assert!(!h.state().policy_hidden("insert.pivotTable") && !h.state().entry_hidden("insert.pivotTable"));
}

#[test]
fn the_cell_menu_leaves_out_a_switched_off_item_and_the_separators_it_empties() {
    let items = |h: &mut Harness| {
        h.state_mut().grid.context_menu = Some(egui::pos2(300.0, 300.0));
        h.run_steps(3);
        ["Sort A to Z", "Sort Z to A", "Format Cells…", "Filter by Selected Cell's Value"].map(|l| h.query_all_by_label(l).next().is_some())
    };
    assert_eq!(items(&mut harness(true, &[])), [true, true, true, true]);
    assert_eq!(items(&mut harness(true, &[("data.sortAscending", false)])), [false, true, true, true]);
    // The `ui:` items follow the command their dialog runs.
    assert_eq!(items(&mut harness(true, &[("home.formatCells", false), ("data.filterBy", false)])), [true, true, false, false]);
}

#[test]
fn a_drop_down_leaves_out_a_switched_off_entry() {
    let entries = |overrides: &[(&str, bool)]| {
        let mut h = harness(true, overrides);
        tab(&mut h, "Home");
        h.get_all_by_label("Paste").next().expect("the Paste button").click_secondary();
        h.run_steps(3);
        ["Paste", "Paste Values", "Paste Link", "Paste Special…"].map(|l| h.query_all_by_label(l).next().is_some())
    };
    assert_eq!(entries(&[]), [true, true, true, true]);
    // Paste Values, Paste Link and the rest run edit.pasteSpecial; the dialog entry has no switch of its own.
    assert_eq!(entries(&[("edit.pasteSpecial", false)]), [true, false, false, true]);
}

/// Where the ribbon draws its separators with everything the policy can switch off turned off, tab by tab:
/// none leads, none doubles, and the tab still draws what no policy reaches.
#[test]
fn an_emptied_group_leaves_no_separator_behind() {
    let off: Vec<(&str, bool)> = gridcraft_engine::hostlock::ALLOWED.iter().map(|id| (*id, false)).collect();
    for name in ["Home", "Insert", "Draw", "Page Layout", "Formulas", "Data", "Review", "View", "Automate"] {
        let mut full = harness(true, &[]);
        tab(&mut full, name);
        let mut bare = harness(true, &off);
        tab(&mut bare, name);
        let (full, bare) = (full.state().ribbon_separators.clone(), bare.state().ribbon_separators.clone());
        assert!(bare.len() <= full.len(), "{name}: switching commands off adds no separator ({} vs {})", bare.len(), full.len());
        for w in bare.windows(2) {
            // A group between two separators is at least one button wide (13 for the separator itself).
            assert!(w[1].left() - w[0].right() >= 20.0, "{name}: two separators with nothing between them: {:?}", w);
        }
    }
}

#[test]
fn keys_and_scripts_that_reach_a_hidden_command_are_still_refused() {
    let mut h = harness(true, &[("home.bold", false)]);
    assert!(h.state_mut().run("home.bold", json!({})).is_err());
    assert!(h.state_mut().run("home.italic", json!({})).is_ok());
}

#[test]
fn a_policy_change_is_seen_through_the_memo() {
    let h = harness(true, &[("insert.pivotTable", false)]);
    // Asked twice (the second answer comes from the memo), then the parent sends a new policy.
    assert!(h.state().policy_hidden("insert.pivotTable") && h.state().policy_hidden("insert.pivotTable"));
    assert!(h.state().switched_off("insert.pivotTable"));
    h.state().session.set_policy(&[("insert.table".to_string(), false)]);
    assert!(!h.state().policy_hidden("insert.pivotTable") && !h.state().switched_off("insert.pivotTable"));
    assert!(h.state().policy_hidden("insert.table") && h.state().switched_off("insert.table"));
}
