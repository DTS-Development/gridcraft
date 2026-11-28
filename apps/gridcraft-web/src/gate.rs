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

/// The interface language the page starts in. The PPM build (`host_build`) starts in the language
/// the framing page asked for (`requested`: its `?lang=` value, when it names a language GridCraft
/// has), else Korean: it embeds Korean and Japanese fonts and ignores the browser's language. The
/// upstream build follows the browser, except a CJK one, since it bundles no CJK font and that
/// interface would render as tofu.
pub fn start_language(host_build: bool, browser: Language, requested: Option<&str>) -> Language {
    if host_build {
        requested.and_then(Language::parse).unwrap_or(Language::Ko)
    } else if matches!(browser, Language::Zh | Language::Ja | Language::Ko) {
        Language::default()
    } else {
        browser
    }
}

/// Whether the page leaves the About dialog out. Only the PPM build (`host_build`) listens, and only
/// to `?about=off` (also `0`, `false`, `no`): the framing page shows the open-source notices itself
/// and wants no version / contributors / community dialog on its screen. Anything else keeps it.
pub fn about_hidden(host_build: bool, requested: Option<&str>) -> bool {
    host_build && requested.is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "off" | "0" | "false" | "no"))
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
pub const OPEN_OPTIONS: &[&str] = &["readOnly", "chrome", "zoomControls"];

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
            assert_eq!(start_language(true, browser, None), Language::Ko);
        }
    }

    #[test]
    fn only_the_ppm_build_leaves_about_out_and_only_when_asked() {
        for off in ["off", "OFF", "0", "false", "no", " off "] {
            assert!(about_hidden(true, Some(off)), "{off:?}");
            assert!(!about_hidden(false, Some(off)), "the upstream build keeps About: {off:?}");
        }
        for keep in [None, Some(""), Some("on"), Some("1"), Some("true"), Some("yes"), Some("hide")] {
            assert!(!about_hidden(true, keep), "{keep:?}");
        }
    }

    #[test]
    fn the_ppm_build_starts_in_the_language_the_page_asked_for() {
        for browser in Language::ALL {
            assert_eq!(start_language(true, browser, Some("ja")), Language::Ja);
            assert_eq!(start_language(true, browser, Some("en")), Language::En);
            assert_eq!(start_language(true, browser, Some("en-US")), Language::En);
            // A code GridCraft has no catalog for, or no code at all, keeps Korean.
            for unknown in ["", "xx", "klingon", "../ja"] {
                assert_eq!(start_language(true, browser, Some(unknown)), Language::Ko, "{unknown:?}");
            }
        }
    }

    #[test]
    fn the_upstream_build_follows_the_browser_except_cjk() {
        assert_eq!(start_language(false, Language::De, None), Language::De);
        assert_eq!(start_language(false, Language::En, None), Language::En);
        for cjk in [Language::Ko, Language::Ja, Language::Zh] {
            assert_eq!(start_language(false, cjk, None), Language::En, "no CJK font in the upstream web build");
        }
        // `?lang=` is the PPM page's option: the upstream build has no font for a CJK interface.
        assert_eq!(start_language(false, Language::De, Some("ja")), Language::De);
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
        assert_eq!(OPEN_OPTIONS, ["readOnly", "chrome", "zoomControls"], "the names the host's open message uses");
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
}
