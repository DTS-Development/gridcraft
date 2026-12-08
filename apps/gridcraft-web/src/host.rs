//! The `postMessage` bridge to a same-origin parent page (`?host=parent`), for pages that embed
//! GridCraft in an `<iframe>` (such as a Nextcloud app). Messages are plain objects with a `type`:
//!
//! - `gridcraft:ready` (to the parent): `{ version, openOptions }`, the app is listening; send a file now.
//!   `openOptions` lists the open options this build understands (`readOnly`, `chrome`, `zoomControls`);
//!   an older build has none and would open a workbook editable whatever it was asked for.
//! - `gridcraft:open` (from the parent): `{ name, bytes, policy, readOnly, chrome, zoomControls }`, bytes an
//!   `ArrayBuffer` or `Uint8Array`. It opens like a workbook picked with File › Open or dropped on the window.
//!   The three options belong to that workbook and are booleans (anything else counts as left out; an open
//!   without them is the plain editor): `readOnly` lets nothing edit it and nothing save it (the parent hears
//!   no `dirty`, and `request-bytes` with purpose `save` is answered `bytes-failed` with `read-only`);
//!   `chrome: false` hides the title bar, ribbon, formula bar, status bar and task panes and the ways to
//!   write comments and notes (the sheet tabs stay); `zoomControls` (default false) keeps the zoom buttons
//!   when the chrome is hidden. Each option takes effect with the file it came with, never on another.
//!   `policy` is `{ overrides: { "<command id>": true | false } }` with the commands that differ
//!   from their grade (see `commands.json`); in the PPM build `true` turns an off command on and
//!   `false` an on command off. A missing or malformed policy changes nothing; ids that are no
//!   command and values that are no boolean are ignored.
//! - `gridcraft:save` (to the parent): `{ name, bytes }` (a transferred `ArrayBuffer`) for every
//!   file GridCraft would otherwise download: Save and Save As (an .xlsx workbook) and Export
//!   as PDF. The parent stores it and reports failures itself.
//! - `gridcraft:dirty` (to the parent): `{ dirty }` whenever unsaved changes appear or go away.
//! - `gridcraft:edited` (to the parent): `{ rev }` after every pass in which the workbook has unsaved changes and its revision moved (sent as it happens, the parent spaces them out); only for a workbook opened with `live: true`. `dirty` only flips, so this is how the parent sees that editing goes on.
//! - `gridcraft:open` also takes `live` (send `edited`, default false) and `keepView` (the workbook replaces the open ones in place: its sheet, cell, zoom and scroll are put back on the new one as far as it has the places, default false; refused, with the open ones left as they are, while one of them has unsaved changes: the parent gets `gridcraft:failed` with `unsaved-changes: <reason>`).
//! - `gridcraft:open` also takes `cursors` (default false): the editor then sends where it is and draws where the others are. Without it nothing is sent and the others' places are ignored.
//! - `gridcraft:collab-cursor` (to the parent, with `cursors`): `{ region, pos? }`, the open sheet `sheet:<index>` (0-based) and the selected range `{ r1, c1, r2, c2 }` (0-based, `r1 <= r2`, `c1 <= c2`), only when it changed. While a cell is being edited the range is that cell (a merged cell whole, on the sheet of the edit) and `pos.text` is what is typed so far (a preview the others draw over the cell, never an edit; at most 600 UTF-16 units of JSON so `pos` stays under the server's 1024); Enter or Esc sends the place without it. `region: null` clears it (no workbook open). Read-only workbooks send it too.
//! - `gridcraft:collab-cursors` (from the parent, with `cursors`): `{ cursors: [{ conn, user, name, color, role, region, pos? }] }`, the other connections, replacing the last list, taken in order with the sync messages below (a change before it moves the places, one after it already counts). Each one with a `sheet:<index>` region and a readable `pos` is drawn on the grid (an outline, a light fill and a name tag in its colour, grown to the merged cells it touches; with `pos.text`, that text over its first cell and "typing" on the tag) and its sheet tab gets a dot; others are skipped. The list is dropped when a workbook is opened.
//! - `gridcraft:open` also takes `sync` (default false): the workbook takes part in simultaneous editing (see
//!   `gridcraft_ui_egui::host_sync`). It replaces the open workbooks (even with unsaved changes: a reload carries the
//!   room's state) and stays read-only until the first id lease (or for good with `readOnly`, joined without ids).
//!   Then, in order with the opens: from the parent `gridcraft:collab-sync-state`, `collab-apply`, `collab-ids`,
//!   `collab-reject`, `collab-blob`, `collab-blob-missing`, `collab-role` (`view`: the host stopped, or the member only
//!   views; the workbook stays read-only and a reset still waiting for its reopen is dropped; other roles change nothing); to the parent `gridcraft:collab-changed`
//!   `{ seq, region: "doc", kind: "ops", data: { v: 1, ops, blobs? }, baseRev }`, `collab-id-lease { n, minFrom }`,
//!   `collab-resync { reason }`, `collab-blob-out { hash, b64 }` (before the change naming it), `collab-need-blob { hash }`.
//!   `request-bytes` with `save` then answers with the workbook the server confirmed (values calculated) and
//!   `collab: { rev, meta }`, after a `collab-meta { meta }`; with `snapshot: true` (the server's own copy) the
//!   unsaved-changes state stays as it was (a view-only page gives it too: it holds the confirmed workbook as
//!   any other), else the workbook counts as saved once it is handed over. Without syncing, `snapshot: true`
//!   is only read, like `check`. With `local: true` (as wordcraft's)
//!   it is the workbook as shown, my unconfirmed edits included (to keep them when simultaneous editing stopped):
//!   only read, like `check`, the saved state stays, and a view-only page gives it too. Both flags at once fails
//!   with `invalid-argument`.
//! - `gridcraft:failed` (to the parent): `{ error }` when the app couldn't start, or when a `keepView` open was refused (`unsaved-changes: ...`).
//! - `gridcraft:export` (from the parent, PPM build opened with `&jsontools=1` only): `{ id }`, a
//!   request for the active workbook as GridCraft JSON, as it is now (unsaved edits included).
//!   Any other frame ignores it. In such a frame `gridcraft:open` also replaces the open
//!   workbooks instead of adding a tab.
//! - `gridcraft:exported` (to the parent): `{ id, name, bytes }` (a transferred `ArrayBuffer` of
//!   JSON text) answering `gridcraft:export`; or `gridcraft:export-failed`: `{ id, error }`.
//!   Neither counts as a save: the workbook stays as dirty as it was.
//! - `gridcraft:request-bytes` (from the parent): `{ id, purpose }`, `purpose` one of `save`, `check`,
//!   `preview`: the workbook as it is now (unsaved edits included), in the format Save writes.
//! - `gridcraft:bytes` (to the parent): `{ id, purpose, name, bytes }` (a transferred `ArrayBuffer` of
//!   .xlsx) answering it. With `save` the workbook counts as saved, as after `gridcraft:save`;
//!   `check` and `preview` change nothing. `gridcraft:bytes-failed`: `{ id, purpose, reason }`, with
//!   `reason` `not-ready` (no workbook was opened yet), `edit-pending` or an error text.
//! - `gridcraft:add-fonts` (from the parent): `{ id, fonts: [{ family, bytes, format }] }`, `format`
//!   `ttf` or `otf`. Each font joins the font list and the drawing at once, replacing an installed
//!   or embedded font of the same name; a family sent twice is kept once. At most
//!   [`crate::gate::MAX_FONTS_PER_MESSAGE`] fonts count, each up to [`crate::gate::MAX_FONT_BYTES`], and
//!   [`crate::gate::MAX_FONTS_TOTAL_BYTES`] together; a family already added (any case) is kept once.
//! - `gridcraft:fonts-added` (to the parent): `{ id, installed, failed }`, the family names.
//! - `gridcraft:goto` (from the parent): `{ id, location }`, `location` `{ kind: 'xlsx', sheet, cell }`: the
//!   sheet becomes the active one, `cell` (an A1 reference) is selected and scrolled into view.
//! - `gridcraft:goto-done` (to the parent): `{ id }`; or `gridcraft:goto-failed`: `{ id, reason }`, `reason`
//!   `not-found` (no such sheet or cell, or no workbook open yet), `unsupported` (another `kind`) or `error` (a malformed or too long `sheet`/`cell`, or
//!   more than [`crate::gate::MAX_PENDING_GOTOS`] requests waiting: the oldest is answered and dropped).
//!
//! Ctrl/Cmd+S inside the frame is GridCraft's Save (a `gridcraft:save`); the browser's own "save
//! page" never opens (see [`Bridge::listen`]).
//!
//! Only the parent window on the page's own origin is heard or answered. In host mode the page
//! starts with an empty workbook instead of a sample, and the parent guards leaving the page.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gridcraft_ui_egui::{Inbox, Services, SheetApp};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;
use wasm_bindgen::closure::Closure;

/// Saving one of these hands the whole workbook to the parent, which stores it: the workbook
/// counts as saved under that name, as it would after Save on the desktop.
const WORKBOOK_EXTS: &[&str] = &["xlsx"];

/// The longest user name taken from `?author=`.
const MAX_AUTHOR_CHARS: usize = 200;

#[derive(Clone)]
pub struct Bridge {
    window: web_sys::Window,
    parent: web_sys::Window,
    origin: String,
    /// Names of the files handed to the parent since the last frame.
    saved: Rc<RefCell<Vec<String>>>,
    /// The unsaved-changes state last reported to the parent.
    reported: Rc<Cell<Option<bool>>>,
    /// The last open message asked for `edited` events (`live`), and the revision last reported.
    live: Rc<Cell<bool>>,
    edited: Rc<Cell<Option<(u64, u64)>>>,
    /// The options of each `gridcraft:open` (one per file, in order), until the next frame hands them to the app.
    opens: Rc<RefCell<Vec<gridcraft_ui_egui::HostOpen>>>,
    /// A `gridcraft:open` has arrived, so there is a workbook to answer `gridcraft:request-bytes` with.
    opened: Rc<Cell<bool>>,
    /// `gridcraft:request-bytes` requests (id, purpose, `snapshot`, `local`) the next frame answers.
    byte_requests: Rc<RefCell<Vec<(String, &'static str, bool, bool)>>>,
    /// The simultaneous-editing messages from the parent and an `open` marker per `gridcraft:open`, in
    /// the order they came, until the next frame hands them to the app.
    sync_in: Rc<RefCell<Vec<serde_json::Value>>>,
    /// `gridcraft:goto` requests (id, sheet and cell, or the failure to answer with) the next frame carries out.
    gotos: Rc<RefCell<Vec<(String, Result<(String, String), &'static str>)>>>,
    /// Ids of `gridcraft:export` requests the next frame answers.
    #[cfg(feature = "ppm-host")]
    exports: Rc<RefCell<Vec<String>>>,
    /// Opened with `&jsontools=1` (see [`crate::gate::json_tools`]): answers `gridcraft:export`.
    #[cfg(feature = "ppm-host")]
    json_tools: bool,
    /// A `gridcraft:open` arrived in a `json_tools` frame: the next frame closes the open workbooks first.
    #[cfg(feature = "ppm-host")]
    replace: Rc<Cell<bool>>,
}

impl Bridge {
    /// `None` when the page isn't framed (there is no parent to talk to).
    pub fn new() -> Option<Self> {
        let window = web_sys::window()?;
        let parent = window.parent().ok().flatten()?;
        if js_sys::Object::is(&parent, &window) {
            return None;
        }
        let origin = window.location().origin().ok()?;
        // A parent on another origin refuses to tell its origin: it is no PPM page.
        if !crate::gate::same_origin(parent.location().origin().ok().as_deref(), &origin) {
            return None;
        }
        Some(Self {
            window,
            parent,
            origin,
            saved: Rc::default(),
            reported: Rc::default(),
            live: Rc::default(),
            edited: Rc::default(),
            opens: Rc::default(),
            opened: Rc::default(),
            byte_requests: Rc::default(),
            sync_in: Rc::default(),
            gotos: Rc::default(),
            #[cfg(feature = "ppm-host")]
            exports: Rc::default(),
            #[cfg(feature = "ppm-host")]
            json_tools: false,
            #[cfg(feature = "ppm-host")]
            replace: Rc::default(),
        })
    }

    /// Turns on the JSON tools of the `/alternate-spreadjs` page (export on request, open replaces).
    #[cfg(feature = "ppm-host")]
    pub fn with_json_tools(mut self, on: bool) -> Self {
        self.json_tools = on;
        self
    }

    /// Before the frame handles the files that arrived: in a `json_tools` frame a new workbook replaces the open ones.
    #[cfg(feature = "ppm-host")]
    pub fn replace_documents(&self, app: &mut SheetApp) {
        if self.replace.take() {
            while !app.session.documents().is_empty() {
                app.session.close_document(0);
            }
        }
    }

    /// Send saved and exported files to the parent instead of downloading them, and hear files
    /// from it.
    pub fn connect(&self, services: &mut Services, inbox: Inbox, ctx: egui::Context) {
        self.listen(inbox, ctx);
        let bridge = self.clone();
        services.download = Some(Box::new(move |name: &str, bytes: &[u8]| {
            if let Err(e) = bridge.post_save(name, bytes) {
                log::error!("couldn't hand {name} to the page: {e}");
            }
        }));
    }

    /// `?author=`: the host's name for the user signs new notes and comments.
    pub fn set_author(app: &mut SheetApp, author: &str) {
        let author: String = author.trim().chars().take(MAX_AUTHOR_CHARS).collect();
        if !author.is_empty() {
            app.session.prefs.user_name = author;
        }
    }

    pub fn post_ready(&self) {
        // The open options this build understands: a host that asks for one that is missing here (an
        // older build) is turned away instead of getting a workbook it can still edit.
        let options: js_sys::Array = crate::gate::OPEN_OPTIONS.iter().map(|f| JsValue::from_str(f)).collect();
        self.send(&[("type", "gridcraft:ready".into()), ("version", env!("CARGO_PKG_VERSION").into()), ("openOptions", options.into())]);
    }

    pub fn post_failed(&self, error: &str) {
        self.send(&[("type", "gridcraft:failed".into()), ("error", error.into())]);
    }

    /// After each frame: a workbook handed to the parent this frame counts as saved under the
    /// name it was saved as, and the parent hears when unsaved changes appear or go away.
    pub fn sync(&self, app: &mut SheetApp) {
        // Simultaneous editing: the parent's messages are taken in and this pass's edits go out,
        // before a save request is answered (it saves what the server has confirmed by now).
        app.pump_sync();
        for m in std::mem::take(&mut app.host_sync.outbox) {
            let sent = self.parent.post_message(&json_to_js(&m), &self.origin).is_ok();
            if !sent {
                log::error!("couldn't send {} to the page", m["type"]);
                app.sync_not_sent(&m);
            }
        }
        // First, so a `save` request counts as saved in this very pass.
        self.answer_byte_requests(app);
        let saved = std::mem::take(&mut *self.saved.borrow_mut());
        if let Some(name) = saved.iter().rev().find(|name| is_workbook(name))
            && let Some(doc) = app.session.active_mut()
        {
            doc.saved = doc.wb.clone();
            if doc.path.is_none() {
                doc.title = name.clone();
            }
        }
        #[cfg(feature = "ppm-host")]
        self.answer_exports(app);
        let dirty = app.session.documents().iter().any(|d| d.is_dirty());
        self.report_edited(app);
        self.report_cursor(app);
        // An open turned away is a failed open for the host (its `open()` ends in failure).
        for reason in std::mem::take(&mut app.open_refused) {
            self.post_failed(&reason);
        }
        if self.reported.get() != Some(dirty) && self.send(&[("type", "gridcraft:dirty".into()), ("dirty", dirty.into())]) {
            self.reported.set(Some(dirty));
        }
    }

    /// With `live`, the parent also hears that editing goes on (`dirty` only flips; the parent, not this side, spaces the events out): the revision of the
    /// active workbook, when it has unsaved changes and the revision (or the workbook) moved.
    fn report_edited(&self, app: &SheetApp) {
        let Some(d) = app.session.active().filter(|d| self.live.get() && d.is_dirty()) else { return };
        let key = (d.uid, d.revision);
        if self.edited.get() != Some(key) && self.send(&[("type", "gridcraft:edited".into()), ("rev", (d.revision as f64).into())]) {
            self.edited.set(Some(key));
        }
    }

    /// With `cursors`, the parent hears where this editor is (sheet and selected range) when that
    /// changed. A send that fails is tried again next frame.
    fn report_cursor(&self, app: &mut SheetApp) {
        let Some(body) = app.cursor_message() else { return };
        let region = body.get("region").and_then(|r| r.as_str()).map_or(JsValue::NULL, JsValue::from);
        let mut fields = vec![("type", "gridcraft:collab-cursor".into()), ("region", region)];
        if let Some(pos) = body.get("pos").and_then(|p| js_sys::JSON::parse(&p.to_string()).ok()) {
            fields.push(("pos", pos));
        }
        if !self.send(&fields) {
            app.remote.forget_sent();
        }
    }

    /// Before the frame draws: carries out the pending `gridcraft:goto` requests, so the grid scrolls in this very frame.
    pub fn apply_gotos(&self, app: &mut SheetApp) {
        let gotos = std::mem::take(&mut *self.gotos.borrow_mut());
        for (id, target) in gotos {
            let result = target.and_then(|(sheet, cell)| crate::gate::goto_xlsx(app, &sheet, &cell));
            let sent = match result {
                Ok(()) => self.send(&[("type", "gridcraft:goto-done".into()), ("id", id.as_str().into())]),
                Err(reason) => self.send(&[("type", "gridcraft:goto-failed".into()), ("id", id.as_str().into()), ("reason", reason.into())]),
            };
            if !sent {
                log::error!("couldn't answer the goto request {id}");
            }
        }
    }

    /// Answers the pending `gridcraft:request-bytes` requests with the active workbook as .xlsx.
    fn answer_byte_requests(&self, app: &mut SheetApp) {
        let requests = std::mem::take(&mut *self.byte_requests.borrow_mut());
        for (id, purpose, snapshot, local) in requests {
            let made = crate::gate::HostSave::from_flags(snapshot, local).map_err(str::to_string).and_then(|kind| self.workbook_bytes(app, purpose, kind));
            let sent = match made {
                Ok((name, bytes, collab)) => {
                    let buffer = js_sys::Uint8Array::from(bytes.as_slice()).buffer();
                    let mut fields = vec![
                        ("type", "gridcraft:bytes".into()),
                        ("id", id.as_str().into()),
                        ("purpose", purpose.into()),
                        ("name", name.as_str().into()),
                        ("bytes", buffer.clone().into()),
                    ];
                    if let Some((meta, rev)) = &collab {
                        // The meta goes with the bytes and on its own, as word's does.
                        let meta = js_sys::JSON::parse(&meta.to_string()).unwrap_or(JsValue::NULL);
                        self.send(&[("type", "gridcraft:collab-meta".into()), ("meta", meta.clone())]);
                        let c = js_sys::Object::new();
                        let ok = js_sys::Reflect::set(&c, &"rev".into(), &(*rev as f64).into()).is_ok() && js_sys::Reflect::set(&c, &"meta".into(), &meta).is_ok();
                        if ok {
                            fields.push(("collab", c.into()));
                        }
                    }
                    let sent = message(&fields).is_some_and(|m| self.parent.post_message_with_transfer(&m, &self.origin, &js_sys::Array::of1(&buffer)).is_ok());
                    // Handed over for storing: it counts as saved under that name (see `sync`); the
                    // server's own copy (`snapshot`) and the copy as shown (`local`) do not.
                    if sent && purpose == "save" && !local && !snapshot {
                        self.saved.borrow_mut().push(name);
                    }
                    sent
                }
                Err(reason) => self.send(&[
                    ("type", "gridcraft:bytes-failed".into()),
                    ("id", id.as_str().into()),
                    ("purpose", purpose.into()),
                    ("reason", reason.as_str().into()),
                ]),
            };
            if !sent {
                log::error!("couldn't answer the bytes request {id}");
            }
        }
    }

    /// The active workbook's bytes for a request (see [`crate::gate::workbook_bytes`]), once a
    /// `gridcraft:open` has arrived.
    fn workbook_bytes(&self, app: &mut SheetApp, purpose: &str, kind: crate::gate::HostSave) -> Result<(String, Vec<u8>, Option<(serde_json::Value, u64)>), String> {
        if !self.opened.get() {
            return Err("not-ready".into());
        }
        crate::gate::workbook_bytes(app, purpose, kind)
    }

    /// Answers the pending `gridcraft:export` requests with the active workbook as JSON.
    #[cfg(feature = "ppm-host")]
    fn answer_exports(&self, app: &SheetApp) {
        let ids = std::mem::take(&mut *self.exports.borrow_mut());
        for id in ids {
            let json = app.session.active().ok_or_else(|| "no open workbook".to_string()).and_then(|doc| crate::gate::workbook_json(&doc.wb));
            let sent = match json {
                Ok(json) => {
                    let buffer = js_sys::Uint8Array::from(json.as_slice()).buffer();
                    message(&[
                        ("type", "gridcraft:exported".into()),
                        ("id", id.as_str().into()),
                        ("name", "workbook.json".into()),
                        ("bytes", buffer.clone().into()),
                    ])
                    .is_some_and(|m| self.parent.post_message_with_transfer(&m, &self.origin, &js_sys::Array::of1(&buffer)).is_ok())
                }
                Err(error) => self.send(&[("type", "gridcraft:export-failed".into()), ("id", id.as_str().into()), ("error", error.as_str().into())]),
            };
            if !sent {
                log::error!("couldn't answer the export request {id}");
            }
        }
    }

    fn post_save(&self, path: &str, bytes: &[u8]) -> Result<(), String> {
        let name = std::path::Path::new(path).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.to_string());
        let buffer = js_sys::Uint8Array::from(bytes).buffer();
        let message = message(&[("type", "gridcraft:save".into()), ("name", name.as_str().into()), ("bytes", buffer.clone().into())])
            .ok_or_else(|| "couldn't build the message".to_string())?;
        self.parent
            .post_message_with_transfer(&message, &self.origin, &js_sys::Array::of1(&buffer))
            .map_err(|e| e.as_string().unwrap_or_else(|| format!("{e:?}")))?;
        self.saved.borrow_mut().push(name);
        Ok(())
    }

    /// Before each pass: the options that came with the files are queued in the app, which sets each
    /// file's options just before it opens that file (so a later open cannot change an earlier one's).
    pub fn apply_opens(&self, app: &mut SheetApp) {
        app.open_queue.extend(std::mem::take(&mut *self.opens.borrow_mut()));
        app.host_sync.inbox.extend(std::mem::take(&mut *self.sync_in.borrow_mut()));
    }

    fn listen(&self, inbox: Inbox, ctx: egui::Context) {
        let parent = self.parent.clone();
        let opens = self.opens.clone();
        let opened = self.opened.clone();
        let byte_requests = self.byte_requests.clone();
        let sync_in = self.sync_in.clone();
        let gotos = self.gotos.clone();
        #[cfg(feature = "ppm-host")]
        let exports = self.exports.clone();
        #[cfg(feature = "ppm-host")]
        let json_tools = self.json_tools;
        #[cfg(feature = "ppm-host")]
        let replace = self.replace.clone();
        let live = self.live.clone();
        let edited = self.edited.clone();
        let origin = self.origin.clone();
        let on_message = Closure::<dyn FnMut(web_sys::MessageEvent)>::new(move |event: web_sys::MessageEvent| {
            if event.origin() != origin || !event.source().is_some_and(|s| js_sys::Object::is(&s, &parent)) {
                return;
            }
            let data = event.data();
            #[cfg(feature = "ppm-host")]
            if string(&data, "type").as_deref() == Some("gridcraft:export") {
                if !json_tools {
                    return;
                }
                if let Some(id) = string(&data, "id").and_then(|id| crate::gate::export_id(&id)) {
                    exports.borrow_mut().push(id);
                    ctx.request_repaint();
                }
                return;
            }
            match string(&data, "type").as_deref() {
                Some("gridcraft:request-bytes") => {
                    if let Some(id) = string(&data, "id").and_then(|id| crate::gate::export_id(&id)) {
                        match string(&data, "purpose").as_deref().and_then(crate::gate::bytes_purpose) {
                            Some(purpose) => {
                                let flag = |k: &str| boolean(&data, k) == Some(true);
                                byte_requests.borrow_mut().push((id, purpose, flag("snapshot"), flag("local")));
                                ctx.request_repaint();
                            }
                            None => {
                                let purpose = crate::gate::echo_purpose(&string(&data, "purpose").unwrap_or_default());
                                let fields = [
                                    ("type", "gridcraft:bytes-failed".into()),
                                    ("id", id.as_str().into()),
                                    ("purpose", purpose.as_str().into()),
                                    ("reason", "bad-purpose".into()),
                                ];
                                if !post_to(&parent, &origin, &fields) {
                                    log::error!("couldn't answer the bytes request {id}");
                                }
                            }
                        }
                    }
                    return;
                }
                Some("gridcraft:goto") => {
                    if let Some(id) = string(&data, "id").and_then(|id| crate::gate::export_id(&id)) {
                        // Full: the oldest waiting request is answered `error` and dropped.
                        let dropped = {
                            let mut queue = gotos.borrow_mut();
                            let dropped = (queue.len() >= crate::gate::MAX_PENDING_GOTOS).then(|| queue.remove(0).0);
                            queue.push((id, goto_target(&data)));
                            dropped
                        };
                        if let Some(old) = dropped
                            && !post_to(&parent, &origin, &[("type", "gridcraft:goto-failed".into()), ("id", old.as_str().into()), ("reason", "error".into())])
                        {
                            log::error!("couldn't answer the goto request {old}");
                        }
                        ctx.request_repaint();
                    }
                    return;
                }
                Some("gridcraft:add-fonts") => {
                    if let Some(id) = string(&data, "id").and_then(|id| crate::gate::export_id(&id)) {
                        let (installed, failed) = add_fonts(&data);
                        log::info!("add-fonts {id}: installed {installed:?}, failed {failed:?}");
                        let to_array = |names: Vec<String>| names.iter().map(|n| JsValue::from_str(n)).collect::<js_sys::Array>();
                        let fields = [
                            ("type", "gridcraft:fonts-added".into()),
                            ("id", id.as_str().into()),
                            ("installed", to_array(installed).into()),
                            ("failed", to_array(failed).into()),
                        ];
                        if !post_to(&parent, &origin, &fields) {
                            log::error!("couldn't answer the add-fonts request {id}");
                        }
                        // The app builds its font set again with them (see `SheetApp::logic`).
                        ctx.request_repaint();
                    }
                    return;
                }
                Some("gridcraft:collab-cursors") => {
                    // Plain JSON by the wire contract; anything else (or too big) is dropped. Only the latest list matters.
                    let list = js_sys::JSON::stringify(&data)
                        .ok()
                        .and_then(|s| s.as_string())
                        .filter(|s| s.len() <= crate::gate::MAX_CURSORS_JSON)
                        .and_then(|s| serde_json::from_str(&s).ok());
                    // In line with the sync messages (a change before or after it moves the places, or
                    // already has): the app keeps only the latest of those waiting.
                    if let Some(list) = list {
                        sync_in.borrow_mut().push(list);
                        ctx.request_repaint();
                    }
                    return;
                }
                Some(
                    "gridcraft:collab-sync-state"
                    | "gridcraft:collab-apply"
                    | "gridcraft:collab-ids"
                    | "gridcraft:collab-reject"
                    | "gridcraft:collab-blob"
                    | "gridcraft:collab-blob-missing"
                    | "gridcraft:collab-role",
                ) => {
                    // Plain JSON by the wire contract; anything else is dropped.
                    let mut deep = false;
                    match js_to_json(&data, 0, &mut deep) {
                        Some(mut m) => {
                            // (Not dropped: a gap in the revisions would be caught up on with the
                            // same message again and again.)
                            if deep {
                                log::warn!("sync: a message nested too deep; its changes with such parts are taken in with no ops");
                                crate::gate::turn_down_too_deep(&mut m);
                            }
                            sync_in.borrow_mut().push(m);
                            ctx.request_repaint();
                        }
                        None => log::error!("couldn't read a simultaneous-editing message"),
                    }
                    return;
                }
                Some("gridcraft:open") => {}
                _ => return,
            }
            let name = string(&data, "name").filter(|n| !n.trim().is_empty()).unwrap_or_else(|| "Book.xlsx".to_string());
            let Some(bytes) = bytes(&data) else { return };
            live.set(boolean(&data, "live") == Some(true));
            edited.set(None);
            let sync = boolean(&data, "sync") == Some(true);
            // In line with the sync messages: those after it are for this workbook.
            sync_in.borrow_mut().push(serde_json::json!({ "type": "open", "sync": sync }));
            opens.borrow_mut().push(gridcraft_ui_egui::HostOpen {
                overrides: policy_overrides(&data),
                view: crate::gate::view_options(boolean(&data, "readOnly"), boolean(&data, "chrome"), boolean(&data, "zoomControls")),
                keep_view: boolean(&data, "keepView") == Some(true),
                cursors: boolean(&data, "cursors") == Some(true),
                sync,
            });
            #[cfg(feature = "ppm-host")]
            if json_tools {
                replace.set(true);
            }
            inbox.lock().unwrap_or_else(|e| e.into_inner()).push((name, bytes));
            opened.set(true);
            ctx.request_repaint();
        });
        // Ctrl/Cmd+S is GridCraft's Save, never the browser's "save page". eframe already stops
        // it while the canvas has the keyboard; this covers the moments it doesn't (such as just
        // after the frame loads). It only cancels the default: the key still reaches GridCraft.
        let on_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(|event: web_sys::KeyboardEvent| {
            if (event.ctrl_key() || event.meta_key()) && (event.code() == "KeyS" || event.key().eq_ignore_ascii_case("s")) {
                event.prevent_default();
            }
        });
        if self.window.add_event_listener_with_callback("keydown", on_key.as_ref().unchecked_ref()).is_ok() {
            on_key.forget();
        }
        #[cfg(feature = "ppm-host")]
        {
            // Ctrl/Cmd+F, G and H are the editor's find, go-to and replace; the browser's find bar (and
            // history) must not open on top. Capture phase, so it holds even if something below stops
            // the event; it only cancels the default and never stops the event, so the app gets the key.
            let on_find_key = Closure::<dyn FnMut(web_sys::KeyboardEvent)>::new(|event: web_sys::KeyboardEvent| {
                if crate::gate::blocks_page_default(event.ctrl_key(), event.meta_key(), event.alt_key(), &event.key(), &event.code()) {
                    event.prevent_default();
                }
            });
            if self.window.add_event_listener_with_callback_and_bool("keydown", on_find_key.as_ref().unchecked_ref(), true).is_ok() {
                on_find_key.forget();
            }
        }
        if self.window.add_event_listener_with_callback("message", on_message.as_ref().unchecked_ref()).is_ok() {
            // The listener lives as long as the page.
            on_message.forget();
        }
    }

    /// Post a message to the parent; false if it couldn't be sent.
    fn send(&self, fields: &[(&str, JsValue)]) -> bool {
        post_to(&self.parent, &self.origin, fields)
    }
}

/// Post a message to `parent`; false if it couldn't be sent.
fn post_to(parent: &web_sys::Window, origin: &str, fields: &[(&str, JsValue)]) -> bool {
    message(fields).is_some_and(|m| parent.post_message(&m, origin).is_ok())
}

/// The sheet and cell of a `gridcraft:goto` message, or the reason it can't be carried out: a location of
/// another `kind` is `unsupported`, one without a sheet and a cell is an `error`.
fn goto_target(data: &JsValue) -> Result<(String, String), &'static str> {
    let location = js_sys::Reflect::get(data, &JsValue::from_str("location")).map_err(|_| "error")?;
    if !location.is_object() {
        return Err("error");
    }
    if string(&location, "kind").as_deref() != Some("xlsx") {
        return Err("unsupported");
    }
    // Too long is refused before it is copied.
    let short = |key: &str, max: u32| {
        js_sys::Reflect::get(&location, &JsValue::from_str(key)).ok().and_then(|v| v.dyn_into::<js_sys::JsString>().ok()).filter(|s| s.length() <= max).and_then(|s| s.as_string())
    };
    match (short("sheet", crate::gate::MAX_GOTO_SHEET_LEN), short("cell", crate::gate::MAX_GOTO_CELL_LEN)) {
        (Some(sheet), Some(cell)) => Ok((sheet, cell)),
        _ => Err("error"),
    }
}

/// Installs the fonts of a `gridcraft:add-fonts` message; returns the families installed (a family
/// already there counts) and the ones that failed (no name, wrong format, too big, not a font).
fn add_fonts(data: &JsValue) -> (Vec<String>, Vec<String>) {
    let (mut installed, mut failed) = (Vec::new(), Vec::new());
    let Some(list) = js_sys::Reflect::get(data, &JsValue::from_str("fonts")).ok().filter(js_sys::Array::is_array) else {
        return (installed, failed);
    };
    // Bytes taken so far in this message: the whole message is capped, not only each file.
    let mut taken = 0usize;
    for (i, item) in js_sys::Array::from(&list).iter().enumerate() {
        let family = string(&item, "family").unwrap_or_default();
        if i >= crate::gate::MAX_FONTS_PER_MESSAGE || !string(&item, "format").is_some_and(|f| crate::gate::font_format_ok(&f)) {
            failed.push(family);
        } else if gridcraft_ui_egui::fonts::has_uploaded(&family) {
            // Already there: nothing to copy.
            installed.push(family);
        } else {
            // The size is read off the JS buffer, so a too-big font is never copied into the app.
            let len = byte_len(&item).filter(|len| *len <= crate::gate::MAX_FONT_BYTES && taken + len <= crate::gate::MAX_FONTS_TOTAL_BYTES);
            match len.and_then(|len| bytes(&item).map(|b| (len, b))) {
                Some((len, b)) => match gridcraft_ui_egui::fonts::add_uploaded(&family, b) {
                    Ok(()) => {
                        taken += len;
                        installed.push(family);
                    }
                    Err(e) => {
                        log::warn!("font {family:?} refused: {e}");
                        failed.push(family);
                    }
                },
                None => failed.push(family),
            }
        }
    }
    (installed, failed)
}

/// The length of `bytes` (an `ArrayBuffer` or `Uint8Array`) without copying it.
fn byte_len(data: &JsValue) -> Option<usize> {
    let bytes = js_sys::Reflect::get(data, &JsValue::from_str("bytes")).ok()?;
    if let Some(array) = bytes.dyn_ref::<js_sys::Uint8Array>() {
        Some(array.length() as usize)
    } else {
        bytes.dyn_ref::<js_sys::ArrayBuffer>().map(|b| b.byte_length() as usize)
    }
}

fn is_workbook(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| WORKBOOK_EXTS.iter().any(|e| ext.eq_ignore_ascii_case(e)))
}

fn message(fields: &[(&str, JsValue)]) -> Option<js_sys::Object> {
    let m = js_sys::Object::new();
    for (key, value) in fields {
        js_sys::Reflect::set(&m, &JsValue::from_str(key), value).ok()?;
    }
    Some(m)
}

/// `policy.overrides` as `(command id, on)` pairs (see [`crate::gate::policy_overrides`]).
fn policy_overrides(data: &JsValue) -> Vec<(String, bool)> {
    let text = js_sys::Reflect::get(data, &JsValue::from_str("policy"))
        .ok()
        .and_then(|policy| js_sys::JSON::stringify(&policy).ok())
        .and_then(|text| text.as_string());
    text.map(|text| crate::gate::policy_overrides(&text)).unwrap_or_default()
}

/// A field that is a boolean; anything else counts as not given.
fn boolean(data: &JsValue, key: &str) -> Option<bool> {
    js_sys::Reflect::get(data, &JsValue::from_str(key)).ok()?.as_bool()
}

fn string(data: &JsValue, key: &str) -> Option<String> {
    js_sys::Reflect::get(data, &JsValue::from_str(key)).ok()?.as_string()
}

/// `bytes` as an `ArrayBuffer` or `Uint8Array`.
fn bytes(data: &JsValue) -> Option<Vec<u8>> {
    let bytes = js_sys::Reflect::get(data, &JsValue::from_str("bytes")).ok()?;
    if let Some(array) = bytes.dyn_ref::<js_sys::Uint8Array>() {
        Some(array.to_vec())
    } else if bytes.is_instance_of::<js_sys::ArrayBuffer>() {
        Some(js_sys::Uint8Array::new(&bytes).to_vec())
    } else {
        None
    }
}

/// A JSON value as a JS one, built directly: the sync messages (a picture's base64 can be megabytes)
/// are not written out as text and parsed again.
fn json_to_js(v: &serde_json::Value) -> JsValue {
    use serde_json::Value as J;
    match v {
        J::Null => JsValue::NULL,
        J::Bool(b) => JsValue::from_bool(*b),
        J::Number(n) => n.as_f64().map_or(JsValue::NULL, JsValue::from_f64),
        J::String(s) => JsValue::from_str(s),
        J::Array(a) => a.iter().map(json_to_js).collect::<js_sys::Array>().into(),
        J::Object(o) => {
            let m = js_sys::Object::new();
            for (k, x) in o {
                let _ = js_sys::Reflect::set(&m, &JsValue::from_str(k), &json_to_js(x));
            }
            m.into()
        }
    }
}

/// A plain JS value (what `JSON.stringify` would write) as JSON, read directly; `None` for anything
/// else (a function, a symbol). Whole numbers come back as integers, as parsed text gives them, so
/// `as_u64` reads them. What is nested past [`crate::gate::MAX_JSON_DEPTH`] (a cycle too) reads as
/// [`crate::gate::TOO_DEEP`], and `deep` is set.
fn js_to_json(v: &JsValue, depth: u32, deep: &mut bool) -> Option<serde_json::Value> {
    use serde_json::Value as J;
    if depth > crate::gate::MAX_JSON_DEPTH {
        *deep = true;
        return Some(J::String(crate::gate::TOO_DEEP.into()));
    }
    if v.is_null() || v.is_undefined() {
        return Some(J::Null);
    }
    if let Some(b) = v.as_bool() {
        return Some(J::Bool(b));
    }
    if let Some(f) = v.as_f64() {
        return Some(crate::gate::json_number(f));
    }
    if let Some(s) = v.as_string() {
        return Some(J::String(s));
    }
    if js_sys::Array::is_array(v) {
        let a: &js_sys::Array = v.unchecked_ref();
        return a.iter().map(|x| js_to_json(&x, depth + 1, deep)).collect::<Option<Vec<_>>>().map(J::Array);
    }
    if v.is_object() && !v.is_function() {
        let mut o = serde_json::Map::new();
        for e in js_sys::Object::entries(v.unchecked_ref()).iter() {
            let pair: &js_sys::Array = e.unchecked_ref();
            let (Some(k), x) = (pair.get(0).as_string(), pair.get(1)) else { return None };
            // (`JSON.stringify` leaves out what has no JSON form.)
            if x.is_undefined() || x.is_function() || x.is_symbol() {
                continue;
            }
            o.insert(k, js_to_json(&x, depth + 1, deep)?);
        }
        return Some(J::Object(o));
    }
    None
}
