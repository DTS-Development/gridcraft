//! Whether the page starts GridCraft. The PPM build (`ppm-host` feature) works only inside a
//! same-origin parent page that talks to it; opened directly it shows a notice and nothing else.

use gridcraft_ui_egui::i18n::Language;

/// Shown in place of the app when a PPM build is not framed by the PPM page.
pub const OPEN_FROM_PPM: &str = "<p>PPM에서 열어 주세요</p>";

#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    Run,
    OpenFromPpm,
}

/// `host_build`: made with the `ppm-host` feature. `host_param`: the page's `?host=` value.
/// `has_bridge`: a same-origin parent page was found.
pub fn decide(host_build: bool, host_param: Option<&str>, has_bridge: bool) -> Start {
    if host_build && !(host_param == Some("parent") && has_bridge) { Start::OpenFromPpm } else { Start::Run }
}

/// The interface language the page starts in. The PPM build (`host_build`) always starts in Korean:
/// it embeds a Korean font and ignores the browser's language. The upstream build follows the
/// browser, except a CJK one, since it bundles no CJK font and that interface would render as tofu.
pub fn start_language(host_build: bool, browser: Language) -> Language {
    if host_build {
        Language::Ko
    } else if matches!(browser, Language::Zh | Language::Ja | Language::Ko) {
        Language::default()
    } else {
        browser
    }
}

/// Is the parent on the page's own origin? `parent` is what the page could read of the parent's
/// origin: `None` when the browser refused (a page from another origin).
pub fn same_origin(parent: Option<&str>, own: &str) -> bool {
    parent == Some(own)
}

/// The command overrides in the `policy` of a parent's open message, given as the JSON text of
/// `policy`: `{ "overrides": { "<command id>": true | false } }`. Anything else (not an object,
/// no `overrides`, an array, values that are no boolean) is left out, so a malformed policy changes
/// nothing. There is no cap here: the server limits the count.
pub fn policy_overrides(policy_json: &str) -> Vec<(String, bool)> {
    let Ok(serde_json::Value::Object(policy)) = serde_json::from_str::<serde_json::Value>(policy_json) else { return Vec::new() };
    let Some(serde_json::Value::Object(overrides)) = policy.get("overrides") else { return Vec::new() };
    overrides.iter().filter_map(|(id, on)| Some((id.clone(), on.as_bool()?))).collect()
}

/// Do the JSON tools of `/alternate-spreadjs` (answering `gridcraft:export`, open replacing the open
/// workbooks) run in this frame? Only in a PPM build whose page asked with `?jsontools=1`; every other
/// frame, `/alternate-builder-excel` included, behaves as before.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub fn json_tools(host_build: bool, param: Option<&str>) -> bool {
    host_build && param == Some("1")
}

/// The longest `id` of a `gridcraft:export` request.
pub const EXPORT_ID_MAX: usize = 128;

/// The id of an export request when it is usable: not empty and at most [`EXPORT_ID_MAX`] characters.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub fn export_id(id: &str) -> Option<String> {
    (!id.is_empty() && id.chars().count() <= EXPORT_ID_MAX).then(|| id.to_string())
}

/// The workbook as GridCraft JSON text (the `.json` file format), for `gridcraft:exported`.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub fn workbook_json(wb: &gridcraft_engine::model::Workbook) -> Result<Vec<u8>, String> {
    gridcraft_engine::io::save_bytes_as(wb, "workbook.json", gridcraft_engine::io::FileKind::Json).map_err(|e| e.to_string())
}

/// The open options of the host's `gridcraft:open` this build understands (sent with `gridcraft:ready`).
pub const OPEN_OPTIONS: &[&str] = &["readOnly", "chrome", "zoomControls", "live", "keepView", "cursors", "sync"];

/// The longest `collab-cursors` message taken, in characters of its JSON: 200 people with a name, a colour and a
/// place of at most 1 KiB each fit; a longer one is dropped.
pub const MAX_CURSORS_JSON: usize = 512 * 1024;

/// How a workbook is shown, from the booleans of the host's open message (`readOnly`, `chrome`,
/// `zoomControls`). One that is not given keeps today's behaviour: editable, with the chrome and zoom.
pub fn view_options(read_only: Option<bool>, chrome: Option<bool>, zoom_controls: Option<bool>) -> gridcraft_engine::ViewOptions {
    let plain = gridcraft_engine::ViewOptions::default();
    gridcraft_engine::ViewOptions {
        read_only: read_only.unwrap_or(plain.read_only),
        chrome: chrome.unwrap_or(plain.chrome),
        zoom_controls: zoom_controls.unwrap_or(plain.zoom_controls),
    }
}

/// Why a `gridcraft:request-bytes` is asked: `save` stores the workbook (it counts as saved), `check`
/// and `preview` only read it. Anything else is no purpose.
pub fn bytes_purpose(purpose: &str) -> Option<&'static str> {
    ["save", "check", "preview"].into_iter().find(|p| *p == purpose)
}

/// Whose bytes a `request-bytes` asks for (its `snapshot` and `local` flags, as wordcraft's).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostSave {
    /// The user's save: while syncing the confirmed workbook, and it counts as saved.
    User,
    /// The server's own copy (`snapshot`): the confirmed workbook, the saved state stays.
    Snapshot,
    /// The workbook as shown, my unconfirmed edits included (`local`: kept when simultaneous
    /// editing stopped); only read, like `check`, so a view-only page gives it too.
    Local,
}

impl HostSave {
    /// Both flags at once is `invalid-argument`.
    pub fn from_flags(snapshot: bool, local: bool) -> Result<Self, &'static str> {
        match (snapshot, local) {
            (true, true) => Err("invalid-argument"),
            (true, false) => Ok(Self::Snapshot),
            (false, true) => Ok(Self::Local),
            (false, false) => Ok(Self::User),
        }
    }
}

/// The active workbook as .xlsx and the name Save gives it. `save` first takes in a cell still
/// being edited and the view (as Save does); `check` and `preview` leave the app untouched but
/// still count that cell. While syncing, `save` is the workbook the server confirmed, with its
/// `(meta, rev)`: nothing of the app is touched (see [`gridcraft_ui_egui::SheetApp::sync_save`]); the
/// bridge counts it as saved once handed over. `local`, and `snapshot` without syncing, are read
/// as `check` is: the workbook as shown.
pub fn workbook_bytes(app: &mut gridcraft_ui_egui::SheetApp, purpose: &str, kind: HostSave) -> Result<(String, Vec<u8>, Option<(serde_json::Value, u64)>), String> {
    if app.session.active().is_none() {
        return Err("not-ready".into());
    }
    let only_read = kind == HostSave::Local || (kind == HostSave::Snapshot && !app.host_sync.on());
    let purpose = if only_read { "check" } else { purpose };
    let snapshot = kind == HostSave::Snapshot;
    if purpose == "save" && app.host_sync.on() {
        if !snapshot && app.host_sync.watching() {
            return Err("read-only".into());
        }
        return match app.sync_save() {
            Some(made) => made.map(|(name, bytes, meta, rev)| (name, bytes, Some((meta, rev)))),
            None => Err("not-ready".into()),
        };
    }
    if purpose == "save" {
        // A read-only document is never stored: no save, and nothing counts as saved.
        if app.session.read_only() {
            return Err("read-only".into());
        }
        if !app.commit_edit(0, 0, false, false) {
            return Err("edit-pending".into());
        }
        app.store_view_state();
    }
    // The same encoding and name as `file.saveBytes`, without its base64 round trip. A cell
    // still being edited is counted in (a copy takes it, the app doesn't move).
    app.xlsx_bytes_with_pending_edit().unwrap_or_else(|| Err("not-ready".into())).map(|(name, bytes)| (name, bytes, None))
}

/// The most `gridcraft:goto` requests waiting for the next frame; a newer one pushes out the oldest.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub const MAX_PENDING_GOTOS: usize = 16;

/// The longest sheet name (Excel's limit) and cell reference (`XFD1048576` is 10) a goto takes, in UTF-16 units.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub const MAX_GOTO_SHEET_LEN: u32 = 31;
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub const MAX_GOTO_CELL_LEN: u32 = 16;

/// Selects `cell` on `sheet` and asks the grid to scroll it into view (`gridcraft:goto`, an `xlsx`
/// location). The `Err` is the `reason` of `gridcraft:goto-failed`: a sheet or cell that is not there is
/// `not-found`. The sheet is checked and the cell parsed first, so a miss leaves the view where it was.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub fn goto_xlsx(app: &mut gridcraft_ui_egui::SheetApp, sheet: &str, cell: &str) -> Result<(), &'static str> {
    let has_sheet = app.session.active().is_some_and(|d| d.wb.sheet_index(sheet).is_some());
    if !has_sheet || gridcraft_engine::core::CellRef::parse(cell).is_none() {
        return Err("not-found");
    }
    // The sheet goes in its own parameter, so a name holding `'` or `!` needs no quoting.
    app.run("selection.set", serde_json::json!({"sheet": sheet, "range": cell})).map_err(|_| "error")?;
    app.grid.ensure_visible = true;
    Ok(())
}

/// The most fonts one `gridcraft:add-fonts` takes; the rest are reported as failed.
pub const MAX_FONTS_PER_MESSAGE: usize = 64;

/// The most font bytes one `gridcraft:add-fonts` takes in all (as in WordCraft).
pub const MAX_FONTS_TOTAL_BYTES: usize = 200 << 20;

/// `purpose` cut to the longest an answer repeats, so an odd request can't make a big reply.
pub fn echo_purpose(purpose: &str) -> String {
    purpose.chars().take(200).collect()
}

/// The longest font file taken (bigger ones are reported as failed).
pub const MAX_FONT_BYTES: usize = 32 << 20;

/// Is `format` one `gridcraft:add-fonts` knows? (`ttf` and `otf`: one face per file.)
pub fn font_format_ok(format: &str) -> bool {
    matches!(format, "ttf" | "otf")
}

/// Letters whose Ctrl/Cmd shortcut GridCraft runs itself and the browser would also act on (find,
/// find next, history for replace). Only the PPM host page cancels the browser's side of them.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
const BROWSER_CLASHING_LETTERS: [char; 3] = ['f', 'g', 'h'];

/// Whether a key press is one of those shortcuts: Ctrl or Cmd held (not both), no Alt, and one of the letters
/// above (Shift allowed: Shift+G is find previous). `code` is the physical key, for layouts whose
/// `key` is not a Latin letter. Plain typing and the clipboard keys (C, V, X) are never matched.
#[cfg_attr(not(feature = "ppm-host"), allow(dead_code))]
pub fn blocks_page_default(ctrl: bool, meta: bool, alt: bool, key: &str, code: &str) -> bool {
    // Ctrl and Cmd together is the Mac's full-screen (Ctrl+Cmd+F), not a shortcut of the editor.
    if ctrl == meta || alt {
        return false;
    }
    let by_key = key.chars().count() == 1 && key.chars().next().is_some_and(|c| BROWSER_CLASHING_LETTERS.contains(&c.to_ascii_lowercase()));
    let by_code = code
        .strip_prefix("Key")
        .is_some_and(|l| l.chars().count() == 1 && l.chars().next().is_some_and(|c| BROWSER_CLASHING_LETTERS.contains(&c.to_ascii_lowercase())));
    by_key || by_code
}

/// How deep a simultaneous-editing message is read (as `serde_json` reads text).
pub const MAX_JSON_DEPTH: u32 = 128;

/// What stands in a message for a part nested past [`MAX_JSON_DEPTH`] (no op or meta field reads
/// it as theirs).
pub const TOO_DEEP: &str = "\u{0}too-deep";

/// A `collab-apply` with parts nested too deep (see [`TOO_DEEP`]): the changes with such parts
/// are taken in with no ops, as one that cannot be read is (every editor reads them the same, so
/// the revisions stay in a row). Other messages are left: a meta with such a part fails to read
/// where the part is read (the join is turned down), and is fine where it is not.
pub fn turn_down_too_deep(m: &mut serde_json::Value) {
    fn has(v: &serde_json::Value) -> bool {
        match v {
            serde_json::Value::String(s) => s == TOO_DEEP,
            serde_json::Value::Array(a) => a.iter().any(has),
            serde_json::Value::Object(o) => o.values().any(has),
            _ => false,
        }
    }
    if m.get("type").and_then(serde_json::Value::as_str) != Some("gridcraft:collab-apply") {
        return;
    }
    let Some(changes) = m.get_mut("changes").and_then(serde_json::Value::as_array_mut) else { return };
    for c in changes.iter_mut().filter(|c| has(c)) {
        if let Some(data) = c.get_mut("data").and_then(serde_json::Value::as_object_mut) {
            data.insert("ops".into(), serde_json::Value::Null);
        }
    }
}

/// A JS number as JSON: a whole one in the range of `u64` (`i64` below zero) is an integer, as
/// `JSON.parse` of the text gave before; ids above 2^53 come rounded either way (a JS number holds
/// no more), but an op naming one still reads.
pub fn json_number(f: f64) -> serde_json::Value {
    if !f.is_finite() {
        return serde_json::Value::Null;
    }
    // (2^64 is exact as a double; `as` would cap it to `u64::MAX`.)
    if f.fract() == 0.0 && (0.0..18_446_744_073_709_551_616.0).contains(&f) {
        return serde_json::Value::from(f as u64);
    }
    if f.fract() == 0.0 && (-9_223_372_036_854_775_808.0..0.0).contains(&f) {
        return serde_json::Value::from(f as i64);
    }
    serde_json::Number::from_f64(f).map_or(serde_json::Value::Null, serde_json::Value::Number)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app_with_sheets(names: &[&str]) -> gridcraft_ui_egui::SheetApp {
        let mut s = gridcraft_engine::Session::new();
        s.new_workbook();
        for _ in 1..names.len() {
            s.run("home.insertSheet", serde_json::json!({})).unwrap();
        }
        for (i, name) in names.iter().enumerate() {
            s.run("sheet.rename", serde_json::json!({"sheet": i, "name": name})).unwrap();
        }
        s.run("sheet.activate", serde_json::json!({"sheet": 0})).unwrap();
        gridcraft_ui_egui::SheetApp::new(s, Default::default())
    }

    fn selected(app: &gridcraft_ui_egui::SheetApp) -> (usize, String) {
        let d = app.session.active().unwrap();
        (d.wb.active_sheet, d.selection.active.a1())
    }

    #[test]
    fn goto_switches_sheet_selects_the_cell_and_scrolls() {
        let mut app = app_with_sheets(&["Sheet1", "Sheet2"]);
        assert_eq!(goto_xlsx(&mut app, "Sheet2", "B7"), Ok(()));
        assert_eq!(selected(&app), (1, "B7".into()));
        assert!(app.grid.ensure_visible);
        assert_eq!(goto_xlsx(&mut app, "Sheet1", "C3"), Ok(()));
        assert_eq!(selected(&app), (0, "C3".into()));
    }

    #[test]
    fn goto_before_a_workbook_is_open_is_not_found() {
        let mut app = gridcraft_ui_egui::SheetApp::new(gridcraft_engine::Session::new(), Default::default());
        assert_eq!(goto_xlsx(&mut app, "Sheet1", "A1"), Err("not-found"));
    }

    #[test]
    fn goto_handles_sheet_names_with_spaces_quotes_and_bangs() {
        let mut app = app_with_sheets(&["Sheet1", "My Sheet", "Bob's", "a!b"]);
        for (sheet, i) in [("My Sheet", 1), ("Bob's", 2), ("a!b", 3)] {
            assert_eq!(goto_xlsx(&mut app, sheet, "D12"), Ok(()), "{sheet}");
            assert_eq!(selected(&app), (i, "D12".into()));
        }
    }

    #[test]
    fn goto_a_missing_sheet_or_bad_cell_is_not_found_and_leaves_the_view() {
        let mut app = app_with_sheets(&["Sheet1", "Sheet2"]);
        app.grid.ensure_visible = false;
        for (sheet, cell) in [("Nope", "A1"), ("Sheet2", "B"), ("Sheet2", ""), ("Sheet2", "A1:B2"), ("Sheet2", "XFE1"), ("Sheet2", "A0")] {
            assert_eq!(goto_xlsx(&mut app, sheet, cell), Err("not-found"), "{sheet}!{cell}");
        }
        assert_eq!(selected(&app), (0, "A1".into()));
        assert!(!app.grid.ensure_visible);
    }

    /// The shared tag-check fixture: every xlsx probe location must select the cell holding the tag.
    #[test]
    fn goto_probes_of_the_shared_fixture_select_the_tagged_cells() {
        let (wb, _) = gridcraft_engine::io::open_bytes("jump.xlsx", include_bytes!("../tests/fixtures/jump.xlsx")).unwrap();
        let expected: serde_json::Value = serde_json::from_str(include_str!("../tests/fixtures/expected.json")).unwrap();
        let mut s = gridcraft_engine::Session::new();
        s.add_document(gridcraft_engine::DocState::new(wb, None, "jump.xlsx".into()));
        let mut app = gridcraft_ui_egui::SheetApp::new(s, Default::default());
        let probes = expected["xlsx"]["probes"].as_array().unwrap();
        assert!(!probes.is_empty());
        // Every error and warning location of the fixture must be reachable too.
        let mut locations: Vec<&serde_json::Value> = probes.iter().map(|p| &p["location"]).collect();
        locations.extend(["errors", "warnings"].iter().flat_map(|k| expected["xlsx"][k].as_array().unwrap()).map(|e| &e["location"]));
        for loc in locations {
            let (sheet, cell) = (loc["sheet"].as_str().unwrap(), loc["cell"].as_str().unwrap());
            assert_eq!(goto_xlsx(&mut app, sheet, cell), Ok(()), "{sheet}!{cell}");
            let d = app.session.active().unwrap();
            assert_eq!(d.wb.active().unwrap().name, sheet);
            assert_eq!(d.selection.active.a1(), cell);
        }
        for p in probes {
            let (sheet, cell) = (p["location"]["sheet"].as_str().unwrap(), p["location"]["cell"].as_str().unwrap());
            goto_xlsx(&mut app, sheet, cell).unwrap();
            let d = app.session.active().unwrap();
            let at = d.selection.active;
            let text = d.wb.active().unwrap().value(at).display();
            assert_eq!(text, p["cell"].as_str().unwrap(), "{sheet}!{cell}");
        }
    }

    #[test]
    fn a_ppm_build_without_the_parent_page_opens_nothing() {
        assert_eq!(decide(true, None, false), Start::OpenFromPpm, "opened directly");
        assert_eq!(decide(true, Some("parent"), false), Start::OpenFromPpm, "no same-origin parent");
        assert_eq!(decide(true, None, true), Start::OpenFromPpm, "framed but not asked for host mode");
        assert_eq!(decide(true, Some("other"), true), Start::OpenFromPpm);
        assert_eq!(decide(true, Some("parent"), true), Start::Run);
    }

    #[test]
    fn the_upstream_build_is_unchanged() {
        for (param, bridge) in [(None, false), (Some("parent"), false), (Some("parent"), true), (None, true)] {
            assert_eq!(decide(false, param, bridge), Start::Run);
        }
    }

    #[test]
    fn the_ppm_build_starts_in_korean_whatever_the_browser_says() {
        for browser in Language::ALL {
            assert_eq!(start_language(true, browser), Language::Ko);
        }
    }

    #[test]
    fn the_upstream_build_follows_the_browser_except_cjk() {
        assert_eq!(start_language(false, Language::De), Language::De);
        assert_eq!(start_language(false, Language::En), Language::En);
        for cjk in [Language::Ko, Language::Ja, Language::Zh] {
            assert_eq!(start_language(false, cjk), Language::En, "no CJK font in the upstream web build");
        }
    }

    #[test]
    fn only_a_parent_on_the_same_origin_counts() {
        assert!(same_origin(Some("https://ppm.example"), "https://ppm.example"));
        assert!(!same_origin(Some("https://evil.example"), "https://ppm.example"));
        assert!(!same_origin(None, "https://ppm.example"), "the browser refused to say");
    }

    #[test]
    fn view_options_default_to_the_plain_editor_and_take_only_what_is_given() {
        use gridcraft_engine::ViewOptions;
        assert_eq!(view_options(None, None, None), ViewOptions::default());
        // `sync` only: `collab` is deck's locking mode, which this editor does not have.
        assert_eq!(OPEN_OPTIONS, ["readOnly", "chrome", "zoomControls", "live", "keepView", "cursors", "sync"], "the names the host's open message uses");
        assert_eq!(view_options(None, None, None), ViewOptions { read_only: false, chrome: true, zoom_controls: false });
        assert_eq!(view_options(Some(true), None, None), ViewOptions { read_only: true, chrome: true, zoom_controls: false });
        assert_eq!(view_options(Some(true), Some(false), Some(false)), ViewOptions { read_only: true, chrome: false, zoom_controls: false });
    }

    #[test]
    fn overrides_keep_only_boolean_values_under_a_well_formed_policy() {
        let mut got = policy_overrides(r#"{"overrides": {"file.print": true, "home.bold": false, "a": "yes", "b": 1, "c": null, "d": {}}}"#);
        got.sort();
        assert_eq!(got, vec![("file.print".to_string(), true), ("home.bold".to_string(), false)]);
        for bad in
            ["", "null", "[]", "5", "{}", r#"{"overrides": null}"#, r#"{"overrides": []}"#, r#"{"overrides": "x"}"#, r#"{"other": {"a": true}}"#, "{"]
        {
            assert!(policy_overrides(bad).is_empty(), "{bad}");
        }
    }

    #[test]
    fn four_thousand_overrides_are_all_taken() {
        let body: Vec<String> = (0..4000).map(|i| format!("\"cmd.{i}\": true")).collect();
        assert_eq!(policy_overrides(&format!("{{\"overrides\": {{{}}}}}", body.join(","))).len(), 4000);
    }

    #[test]
    fn the_json_tools_need_the_ppm_build_and_the_explicit_flag() {
        assert!(json_tools(true, Some("1")));
        for (host_build, param) in [(true, None), (true, Some("0")), (true, Some("")), (true, Some("true")), (false, Some("1")), (false, None)] {
            assert!(!json_tools(host_build, param), "{host_build} {param:?}");
        }
    }

    #[test]
    fn an_export_id_is_one_to_128_characters() {
        assert_eq!(export_id("a"), Some("a".to_string()));
        assert_eq!(export_id(&"가".repeat(EXPORT_ID_MAX)).map(|s| s.chars().count()), Some(EXPORT_ID_MAX));
        assert_eq!(export_id(""), None);
        assert_eq!(export_id(&"a".repeat(EXPORT_ID_MAX + 1)), None);
    }

    #[test]
    fn the_exported_workbook_loads_again() {
        let mut wb = gridcraft_engine::model::Workbook::new();
        wb.sheets[0] = std::sync::Arc::new({
            let mut sh = (*wb.sheets[0]).clone();
            sh.cells
                .set(gridcraft_engine::core::CellRef::new(0, 0), gridcraft_engine::model::Cell::value(gridcraft_engine::core::Value::Number(3.5)));
            sh
        });
        let json = workbook_json(&wb).expect("json");
        let (back, _) = gridcraft_engine::io::open_bytes("x.json", &json).expect("open");
        assert_eq!(
            back.sheets[0].cells.get(gridcraft_engine::core::CellRef::new(0, 0)).map(|c| c.value.clone()),
            Some(gridcraft_engine::core::Value::Number(3.5))
        );
    }

    #[test]
    fn only_save_check_and_preview_are_purposes() {
        for p in ["save", "check", "preview"] {
            assert_eq!(bytes_purpose(p), Some(p));
        }
        for p in ["", "Save", "export", "save ", "check\0"] {
            assert_eq!(bytes_purpose(p), None, "{p:?}");
        }
    }

    #[test]
    fn snapshot_and_local_are_not_asked_for_together() {
        assert_eq!(HostSave::from_flags(false, false), Ok(HostSave::User));
        assert_eq!(HostSave::from_flags(true, false), Ok(HostSave::Snapshot));
        assert_eq!(HostSave::from_flags(false, true), Ok(HostSave::Local));
        assert_eq!(HostSave::from_flags(true, true), Err("invalid-argument"));
    }

    /// A page opened by the host with `sync` (`read_only`: a view-only member, no ids), joined
    /// at revision 0, with one unconfirmed cell on an editing page.
    fn syncing_page(read_only: bool) -> gridcraft_ui_egui::SheetApp {
        let mut s = gridcraft_engine::Session::new();
        s.new_workbook();
        let book = gridcraft_engine::io::save_bytes(&s.active().unwrap().wb, "x.xlsx").unwrap();
        let services = gridcraft_ui_egui::Services { inbox: Some(Default::default()), ..Default::default() };
        let mut app = gridcraft_ui_egui::SheetApp::new(gridcraft_engine::Session::new(), services);
        let view = gridcraft_engine::ViewOptions { read_only, ..Default::default() };
        app.open_queue.push_back(gridcraft_ui_egui::HostOpen { view, sync: true, ..Default::default() });
        app.services.inbox.as_ref().unwrap().lock().unwrap().push(("Book.xlsx".into(), book));
        app.host_sync.inbox.push_back(serde_json::json!({ "type": "open", "sync": true }));
        app.logic(&egui::Context::default());
        app.pump_sync();
        app.host_sync.inbox.push_back(serde_json::json!({ "type": "gridcraft:collab-sync-state", "rev": 0, "reset": false, "floor": 0 }));
        app.pump_sync();
        if !read_only {
            app.host_sync.inbox.push_back(serde_json::json!({ "type": "gridcraft:collab-ids", "from": 1000, "count": 100_000 }));
            app.pump_sync();
            app.run("cell.set", serde_json::json!({ "cell": "A1", "input": "unconfirmed" })).unwrap();
            app.pump_sync();
        }
        assert!(app.host_sync.on());
        app
    }

    fn a1(name: &str, bytes: &[u8]) -> String {
        let (wb, _) = gridcraft_engine::io::open_bytes(name, bytes).unwrap();
        gridcraft_engine::display::cell_text(&wb, &wb.sheets[0], gridcraft_engine::core::CellRef::parse("A1").unwrap())
    }

    /// `request-bytes` `save` with `local`: while syncing, the workbook as shown (my unconfirmed
    /// edit in it), no collab meta, the unsaved-changes state kept; a view-only page gives it too.
    #[test]
    fn a_local_save_gives_the_workbook_as_shown() {
        let mut app = syncing_page(false);
        let (name, bytes, collab) = workbook_bytes(&mut app, "save", HostSave::from_flags(false, true).unwrap()).unwrap();
        assert_eq!((a1(&name, &bytes).as_str(), collab.is_none()), ("unconfirmed", true));
        assert!(app.session.active().unwrap().is_dirty());
        let (name, bytes, collab) = workbook_bytes(&mut app, "save", HostSave::Snapshot).unwrap();
        assert_eq!((a1(&name, &bytes).as_str(), collab.is_some()), ("", true), "the server's copy is the confirmed one");

        let mut view = syncing_page(true);
        assert!(view.host_sync.watching());
        assert_eq!(workbook_bytes(&mut view, "save", HostSave::User).unwrap_err(), "read-only");
        assert!(workbook_bytes(&mut view, "save", HostSave::Local).is_ok_and(|(_, _, collab)| collab.is_none()));
    }

    /// `snapshot` on a page that does not sync is only read (as wordcraft's): the cell being
    /// edited and the unsaved-changes state stay, and a read-only page gives it too (review 12-04
    /// core B W3).
    #[test]
    fn a_snapshot_without_syncing_is_only_read() {
        let mut s = gridcraft_engine::Session::new();
        s.new_workbook();
        let mut app = gridcraft_ui_egui::SheetApp::new(s, Default::default());
        app.run("cell.set", serde_json::json!({ "cell": "A1", "input": "mine" })).unwrap();
        assert!(app.session.active().unwrap().is_dirty());
        let (name, bytes, collab) = workbook_bytes(&mut app, "save", HostSave::Snapshot).unwrap();
        assert_eq!((a1(&name, &bytes).as_str(), collab.is_none()), ("mine", true));
        assert!(app.session.active().unwrap().is_dirty(), "no save");
        app.session.active_mut().unwrap().view.read_only = true;
        assert!(workbook_bytes(&mut app, "save", HostSave::Snapshot).is_ok());
        assert_eq!(workbook_bytes(&mut app, "save", HostSave::User).unwrap_err(), "read-only");
    }

    #[test]
    fn an_odd_purpose_is_echoed_at_200_characters_at_most() {
        assert_eq!(echo_purpose("save"), "save");
        assert_eq!(echo_purpose(&"가".repeat(500)).chars().count(), 200);
    }

    #[test]
    fn only_ttf_and_otf_are_font_formats() {
        assert!(font_format_ok("ttf") && font_format_ok("otf"));
        for f in ["", "TTF", "ttc", "woff", "woff2"] {
            assert!(!font_format_ok(f), "{f:?}");
        }
    }

    #[test]
    fn the_notice_says_to_open_from_ppm() {
        assert!(OPEN_FROM_PPM.contains("PPM에서 열어 주세요"));
    }

    #[test]
    fn find_keys_lose_the_browsers_default() {
        for l in ['f', 'g', 'h'].iter().map(|c: &char| c.to_string()) {
            let up = l.to_uppercase();
            let code = format!("Key{up}");
            assert!(blocks_page_default(false, true, false, &l, &code), "Cmd+{l}");
            assert!(blocks_page_default(true, false, false, &l, &code), "Ctrl+{l}");
            assert!(blocks_page_default(false, true, false, &up, &code), "Cmd+Shift+{l}");
        }
        assert!(blocks_page_default(true, false, false, "ㄹ", "KeyF"), "Korean layout, by the physical key");
    }

    #[test]
    fn typing_the_clipboard_and_other_shortcuts_are_left_alone() {
        assert!(!blocks_page_default(false, false, false, "f", "KeyF"), "plain typing");
        assert!(!blocks_page_default(false, false, false, "G", "KeyG"), "Shift only");
        assert!(!blocks_page_default(true, false, true, "f", "KeyF"), "Ctrl+Alt+F");
        assert!(!blocks_page_default(true, true, false, "f", "KeyF"), "Ctrl+Cmd+F is full screen on a Mac");
        for (k, c) in [("c", "KeyC"), ("v", "KeyV"), ("x", "KeyX"), ("a", "KeyA"), ("z", "KeyZ"), ("Enter", "Enter"), ("Control", "ControlLeft")] {
            assert!(!blocks_page_default(true, false, false, k, c), "Ctrl+{k}");
            assert!(!blocks_page_default(false, true, false, k, c), "Cmd+{k}");
        }
    }

    /// A change nested too deep is taken in with no ops, the others of its message as they are
    /// (security review C2: the message was dropped, and the gap was caught up on again and again).
    #[test]
    fn a_change_nested_too_deep_is_taken_in_with_no_ops() {
        use serde_json::json;
        let deep = json!([{"k": "Obj", "s": 1, "kind": "Chart", "key": 5, "edit": {"Put": {"item": {"x": [[TOO_DEEP]]}}}}]);
        let fine = json!([{"k": "Cells", "s": 1, "items": [[0, 0, null]]}]);
        let mut m = json!({"type": "gridcraft:collab-apply", "changes": [
            {"rev": 2, "baseRev": 1, "data": {"v": 1, "ops": deep}},
            {"rev": 3, "baseRev": 2, "data": {"v": 1, "ops": fine.clone()}},
        ]});
        turn_down_too_deep(&mut m);
        assert_eq!(m["changes"][0]["data"]["ops"], serde_json::Value::Null);
        assert_eq!((m["changes"][0]["rev"].as_u64(), m["changes"][0]["baseRev"].as_u64()), (Some(2), Some(1)));
        assert_eq!(m["changes"][1]["data"]["ops"], fine);
        // Other messages stay as read.
        let mut state = json!({"type": "gridcraft:collab-sync-state", "rev": 4, "meta": {"x": TOO_DEEP}});
        let before = state.clone();
        turn_down_too_deep(&mut state);
        assert_eq!(state, before);
    }

    /// A whole number past 2^53 (the line ids a sheet starts with) comes in as an integer: an op
    /// naming one reads (it was taken as a float, and the whole change in with no ops).
    #[test]
    fn a_large_whole_number_is_an_integer() {
        use serde_json::json;
        let id = ((1u64 << 62) | (7 << 22) | 5) as f64;
        let ids = json!({"base": 0, "before": json_number(id), "after": 0, "del": [[json_number(id), 1]]});
        let op = json!([{"k": "Lines", "s": 1, "rows": true, "at": 3, "count": 1, "insert": false, "holes": [], "ids": ids}]);
        assert!(serde_json::from_value::<Vec<gridcraft_engine::sync::Op>>(op.clone()).is_ok());
        // (As a float, as it came before, the op does not read.)
        let float = serde_json::Value::Number(serde_json::Number::from_f64(id).unwrap());
        let mut was = op;
        was[0]["ids"]["before"] = float;
        assert!(serde_json::from_value::<Vec<gridcraft_engine::sync::Op>>(was).is_err());
        assert_eq!(json_number((1u64 << 63) as f64), json!(1u64 << 63));
        assert_eq!(json_number(-((1u64 << 60) as f64)), json!(-(1i64 << 60)));
        assert_eq!(json_number(3.0), json!(3));
        assert_eq!(json_number(-2.0), json!(-2));
        assert_eq!(json_number(0.5), json!(0.5));
        assert_eq!(json_number(18_446_744_073_709_551_616.0), json!(18_446_744_073_709_551_616.0));
        assert_eq!(json_number(f64::NAN), serde_json::Value::Null);
    }
}
