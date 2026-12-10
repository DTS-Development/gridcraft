//! Simultaneous editing on the host bridge (open option `sync`): the messages between the page
//! and the host, in order, drive the open workbook's sync state ([`gridcraft_engine::sync`]).
//!
//! From the host (kept in order; an `open` marker the bridge adds for each `gridcraft:open`,
//! `{ type: "open", sync }`, waits until that file has opened): `collab-sync-state`
//! `{ rev, reset, floor?, meta? }`, `collab-apply` `{ changes: [{ rev, baseRev, own?, data: { v, ops, blobs? } }], floor? }`,
//! `collab-ids` `{ from, count, error?, code? }`, `collab-reject` `{ seq, reason, hashes? }`,
//! `collab-blob` `{ hash, b64 }`, `collab-blob-missing` `{ hash }`. To the host: `collab-changed`,
//! `collab-id-lease`, `collab-resync`, `collab-blob-out`, `collab-need-blob`.
//!
//! The engine starts syncing with the first id lease in hand (its edits are signed with it), so the
//! workbook stays read-only from the open until the lease arrives. A view-only page (or one the
//! server gives no ids) syncs with an empty lease and stays read-only: it still takes the others' edits.
//!
//! Pictures above [`BLOB_INLINE_MAX`] travel on the blob channel: in the ops their `data` is
//! `blob:<sha256>` and the change lists the hashes in `data.blobs`.
//!
//! Undo: while syncing, `edit.undo`/`edit.redo` take back only my own edits (the engine's sync
//! history); an undo is an edit like any other and leaves through [`SheetApp::pump_sync`]. What
//! could not be taken back comes as a notice. A reset clears that history.

use std::collections::{HashMap, HashSet, VecDeque};

use craft_collab_ot::client::{Batch, Entry};
use gridcraft_engine::core::RangeRef;
use gridcraft_engine::sync::Op;
use serde_json::{Value as Json, json};

use crate::SheetApp;

/// Ids asked for per lease; another is asked for when a quarter of it is left.
const LEASE: u64 = 4096;

/// The most ids asked for at once (the server's default `maxLeaseCount`; it gives no more anyway).
const LEASE_MAX: u64 = 65_536;

/// With fewer ids than this left and none coming, the workbook is read-only: a command that
/// needs more ids than it has would hand out ids another page owns.
const STARVED: u64 = 256;

/// Wait before asking again after a temporary refusal (`rate`, `store`).
const LEASE_RETRY_MS: f64 = 3000.0;

/// Ops in one batch at most (the server takes 2,000; as wordcraft).
const MAX_BATCH_OPS: usize = 1_000;

/// A batch's ops in JSON at most (the server refuses a change over 1 MiB; pictures are counted
/// whole, though big ones travel on the blob channel).
const MAX_BATCH_BYTES: usize = 960 * 1024;

/// Wait before sending again after an `invalid`/`limit` refusal.
const REFUSED_RETRY_MS: f64 = 5000.0;

/// Asks again this many times when a grant starts at or below the ids the workbook uses.
const LOW_GRANT_RETRIES: u8 = 2;

/// Picture bytes above this travel on the blob channel instead of inside the change.
pub const BLOB_INLINE_MAX: usize = 256 * 1024;

/// The `data` of a picture whose bytes travel on the blob channel: this, then the hash.
const BLOB_REF: &str = "blob:";

/// How long a change waits for picture bytes asked for before the page resyncs. The host answers
/// within 60 s (`collab-blob-missing` when it gives up); this is for a host that never does.
const BLOB_WAIT_MS: f64 = 90_000.0;

/// The saved revision the workbook starts syncing at (`collab-sync-state`).
struct Start {
    rev: u64,
    floor: Option<u64>,
    /// The `meta` the saved copy was stored with (lines, object keys): joined midway. `None`: a
    /// fresh workbook, its sheets numbered from 1.
    meta: Option<String>,
}

#[derive(Default)]
pub struct HostSync {
    /// Messages from the host not yet handled (the bridge pushes, [`SheetApp::pump_sync`] pops).
    pub inbox: VecDeque<Json>,
    /// Messages for the host (the bridge posts them after each pass).
    pub outbox: Vec<Json>,
    /// How each host open ended, in order: the opened workbook's uid, or `None` (refused, failed,
    /// behind a password prompt). An `open` marker waits for its entry.
    pub opened: VecDeque<Option<u64>>,
    /// The workbook in the room (its uid), while the last open asked for `sync`.
    doc: Option<u64>,
    /// The open asked for `readOnly`: the page only watches (no ids, nothing sent).
    host_read_only: bool,
    /// The sync state came; the workbook waits for its first lease to start.
    start: Option<Start>,
    /// A reset came: it applies to the workbook the host opens next.
    reset_pending: Option<Start>,
    /// The host stopped simultaneous editing (`collab-role` `view` in line with the sync
    /// messages): the workbook stays read-only until the next open.
    stopped: bool,
    /// The others' places changed after this pass was drawn: the page draws again.
    redraw: bool,
    /// Edits that could not be carried over the last reload (shown once it is in step again).
    lost: usize,
    /// My unconfirmed edits of the workbook a reset reloads: laid on the saved copy once it syncs.
    carry: Option<gridcraft_engine::collab_host::Unconfirmed>,
    /// My batch the server turned down for good, taken off before the resync: not laid again.
    turned_down: Option<gridcraft_engine::collab_host::Unconfirmed>,
    /// My undo steps of the workbook a reset reloads: put back once it syncs (with meta).
    history: Option<gridcraft_engine::sync::SyncHistory>,
    /// Syncing: changes may go out.
    ready: bool,
    lease_out: bool,
    /// The server gave no more ids (permanently): why.
    lease_denied: Option<String>,
    /// A refusal that may pass (`rate`, `store`): when to ask again.
    lease_retry_at: Option<f64>,
    lease_retried: bool,
    /// Such refusals in a row: each pause is twice the last (up to a minute).
    lease_tries: u32,
    low_grants: u8,
    /// Past the last id granted: the largest id this page can have handed out, plus one.
    granted_top: u64,
    /// `collab-resync` went out: nothing is applied or sent until the reset.
    resyncing: bool,
    /// The revision a `stale` refusal was last answered at; again at the same one, the page resyncs.
    stale_at: Option<u64>,
    /// The change whose ops could not be read was last caught up from at this revision: read so
    /// again after that, it is taken in with none (see [`SheetApp::apply_changes`]).
    unread_at: Option<u64>,
    /// Ops per batch after `invalid`/`limit` refusals (half the refused batch each time); `None` is
    /// [`MAX_BATCH_OPS`]. Back to it when my batch is ordered and none of my edits wait.
    ops_cap: Option<usize>,
    /// After such a refusal nothing goes out until this time (ms).
    hold_until: Option<f64>,
    /// Picture bytes by hash (base64), sent or received.
    blobs: HashMap<String, String>,
    /// Hashes sent with `collab-blob-out` (the host keeps them uploaded).
    uploaded: HashSet<String>,
    /// Hashes asked for with `collab-need-blob`, not answered yet (the inbox waits).
    asked: HashSet<String>,
    /// Since when a change has waited for picture bytes (see [`BLOB_WAIT_MS`]).
    blob_wait_since: Option<f64>,
}

impl HostSync {
    /// Whether the workbook takes part in simultaneous editing (from its open to the next one).
    pub fn on(&self) -> bool {
        self.doc.is_some()
    }

    /// How soon a pass is due with no input: a lease asked for again, or the end of a wait for
    /// picture bytes. The page repaints then, so an idle page does not wait for good.
    pub fn wake_in(&self) -> Option<std::time::Duration> {
        let blob_end = self.blob_wait_since.map(|t| t + BLOB_WAIT_MS);
        let at = [self.lease_retry_at, self.hold_until, blob_end].into_iter().flatten().reduce(f64::min)?;
        Some(std::time::Duration::from_millis((at - crate::now_ms()).max(0.0) as u64))
    }

    /// The open asked for `readOnly`: the page only watches the room.
    pub fn watching(&self) -> bool {
        self.host_read_only
    }

    /// Whether the last pass changed what is drawn after the frame was drawn (the bridge pumps
    /// after the frame): the page then draws once more. Cleared by asking.
    pub fn take_redraw(&mut self) -> bool {
        std::mem::take(&mut self.redraw)
    }
}

impl SheetApp {
    /// Handle the host's sync messages, then queue what goes out. Cheap when sync is not in use.
    pub fn pump_sync(&mut self) {
        self.take_blobs();
        // Only the latest list of the others' places matters: older ones waiting behind a held
        // change are dropped (so the inbox does not grow by them).
        if let Some(last) = self.host_sync.inbox.iter().rposition(|m| m["type"] == "gridcraft:collab-cursors") {
            let mut i = 0;
            self.host_sync.inbox.retain(|m| {
                i += 1;
                i - 1 == last || m["type"] != "gridcraft:collab-cursors"
            });
        }
        while let Some(mut m) = self.host_sync.inbox.pop_front() {
            self.join_applies(&mut m);
            if !self.handle_sync(&m) {
                self.host_sync.inbox.push_front(m);
                break;
            }
        }
        self.flush_sync();
    }

    /// Bytes the host fetched are taken at once, out of order, up to the next open: a change waiting
    /// for them may be ahead in the inbox. Id leases too (as pdf's page): a change waiting for bytes
    /// does not hold up the ids, and the workbook is not left read-only meanwhile.
    fn take_blobs(&mut self) {
        let hs = &mut self.host_sync;
        let end = hs.inbox.iter().position(|m| m["type"] == "open").unwrap_or(hs.inbox.len());
        let mut i = 0;
        let mut end = end;
        while i < end {
            // (Looked at without a copy: this runs every frame over what waits.)
            let t = hs.inbox[i]["type"].as_str().unwrap_or("");
            let ids = t == "gridcraft:collab-ids" && hs.lease_out;
            if t != "gridcraft:collab-blob" && t != "gridcraft:collab-blob-missing" && !ids {
                i += 1;
                continue;
            }
            let m = hs.inbox.remove(i).unwrap_or_default();
            end -= 1;
            let t = m["type"].as_str().unwrap_or("");
            if t == "gridcraft:collab-ids" {
                // (Only the answer to a lease asked for: a first one waits behind its sync state.)
                if self.host_sync.on() {
                    self.on_ids(&m);
                }
                return self.take_blobs();
            }
            let Some(hash) = m["hash"].as_str().map(str::to_string) else { continue };
            hs.asked.remove(&hash);
            if hs.asked.is_empty() {
                hs.blob_wait_since = None;
            }
            if t == "gridcraft:collab-blob" {
                // Kept only when the bytes are the ones the hash names.
                if let Some(b64) = m["b64"].as_str()
                    && gridcraft_engine::io::base64_decode(b64).is_some_and(|bytes| sha256_hex(&bytes) == hash)
                {
                    hs.blobs.insert(hash, b64.to_string());
                    continue;
                }
                log::warn!("sync: the bytes for picture {hash} did not match it");
            }
            // Missing on the server: the picture comes without its bytes.
            hs.blobs.insert(hash, String::new());
            let lang = self.ui.language;
            self.toast = Some((lang.tr("A picture could not be fetched from the server.").to_string(), crate::now_ms()));
        }
    }

    /// Handles one message; `false` leaves it at the head of the inbox (its open has not happened
    /// yet, or it waits for picture bytes).
    fn handle_sync(&mut self, m: &Json) -> bool {
        let num = |k: &str| m.get(k).and_then(Json::as_u64);
        let on = self.host_sync.on();
        match m.get("type").and_then(Json::as_str) {
            Some("open") => {
                let Some(uid) = self.host_sync.opened.pop_front() else { return false };
                self.sync_opened(m.get("sync").and_then(Json::as_bool) == Some(true), uid);
            }
            Some("gridcraft:collab-sync-state") if on => {
                let Some(rev) = num("rev") else { return true };
                let is_reset = m.get("reset").and_then(Json::as_bool) == Some(true);
                if self.host_sync.resyncing && !is_reset {
                    return true;
                }
                let meta = m.get("meta").filter(|x| x.is_object()).map(Json::to_string);
                let start = Start { rev, floor: num("floor"), meta };
                let syncing = self.sync_doc().is_some_and(|d| d.sync.is_some());
                if is_reset {
                    // Drafts of threads this page deleted itself go quietly now, while the old workbook still syncs;
                    // the rest are judged once the reloaded copy has caught up (see `apply_changes`).
                    crate::panes::drop_orphan_replies(self);
                    self.replies_after_reset = true;
                    // The host always reopens the saved copy after a reset (collab-client.ts: the
                    // sync state, then `reload`, in one queue), and its open comes after this
                    // message: the reset is for that workbook. Also on a first welcome that resets,
                    // so no lease is asked for the workbook shown while the copy downloads.
                    self.host_sync.resyncing = false;
                    self.host_sync.ready = false;
                    self.host_sync.start = None;
                    self.host_sync.reset_pending = Some(start);
                } else if !syncing {
                    self.begin_sync(start);
                } else if let (Some(f), Some(d)) = (start.floor, self.sync_doc_mut()) {
                    d.sync_welcome_floor(f);
                }
            }
            Some("gridcraft:collab-apply") if on => {
                // The host forwards the changes since the opened revision right after the sync
                // state, before the first lease starts syncing: they wait for it (the lease is taken
                // past them, see take_blobs). One with an open or a reset sync state anywhere behind
                // it (the reset alone too: its open is on the way) is for a workbook about to be
                // replaced and is dropped, so it never holds those up. While held, later applies
                // join it (join_applies), so the inbox does not grow by messages; each pass looks
                // over the waiting ones once. The wait ends with the lease: a refusal that may pass
                // is asked again (at most a minute apart), any other starts syncing without ids.
                if self.host_sync.start.is_some() {
                    let superseded = self
                        .host_sync
                        .inbox
                        .iter()
                        .any(|x| x["type"] == "open" || (x["type"] == "gridcraft:collab-sync-state" && x["reset"] == true));
                    return superseded;
                }
                if !self.host_sync.resyncing {
                    return self.apply_changes(m);
                }
            }
            Some("gridcraft:collab-reject") if on => {
                let reason = m.get("reason").and_then(Json::as_str).unwrap_or("unknown");
                match reason {
                    "stale" => self.on_stale(num("seq")),
                    "missing-blob" => self.on_missing_blob(num("seq"), m.get("hashes")),
                    "invalid" | "limit" => self.on_refused(num("seq"), reason),
                    // Any other refused change will never be confirmed: it is taken off (laid again
                    // after the reset it would be turned down again) and the page catches up.
                    _ => self.turned_down(num("seq"), &format!("the server refused a change ({reason})")),
                }
            }
            Some("gridcraft:collab-ids") if on => self.on_ids(m),
            // In line with the changes: a list the server sent before a change is moved by it, one
            // sent after it already counts it. One with an open behind it is for the workbook
            // before (the open drops the places).
            Some("gridcraft:collab-cursors") => {
                if !self.host_sync.inbox.iter().any(|x| x["type"] == "open") {
                    self.remote.receive(m);
                    self.host_sync.redraw = true;
                }
            }
            // The host stopped (`syncStopped`: its reload failed, too many resyncs): no open is on
            // the way for a reset that came, and nothing more is synced.
            Some("gridcraft:collab-role") if on && m["role"] == "view" => {
                self.host_sync.reset_pending = None;
                self.host_sync.stopped = true;
                self.relock();
            }
            _ => {}
        }
        true
    }

    /// A host open has happened (`uid` of the workbook, or `None` when it did not open). With
    /// `sync` the workbook joins the room once the host's sync state and the first lease arrive;
    /// without it nothing is synced.
    fn sync_opened(&mut self, sync: bool, uid: Option<u64>) {
        let reset = self.host_sync.reset_pending.take();
        // Another workbook: its threads are numbered afresh, so no draft carries over.
        if reset.is_none() {
            self.reply_drafts.clear();
            self.replies_after_reset = false;
        }
        let mut hs = std::mem::take(&mut self.host_sync);
        // The messages, the open results and the picture bytes outlive the open. Only the bytes the
        // waiting messages name are kept: the opened workbook has the others' pictures in it, and
        // they would stay twice for the whole session (another change naming one fetches it again).
        let named: HashSet<&str> = hs
            .inbox
            .iter()
            .filter_map(|m| m.get("changes").and_then(Json::as_array))
            .flatten()
            .filter_map(|c| c.pointer("/data/blobs").and_then(Json::as_array))
            .flatten()
            .filter_map(Json::as_str)
            .collect();
        hs.blobs.retain(|h, _| named.contains(h.as_str()));
        self.host_sync = HostSync {
            inbox: hs.inbox,
            outbox: hs.outbox,
            opened: hs.opened,
            blobs: hs.blobs,
            uploaded: hs.uploaded,
            lost: hs.lost + if reset.is_some() { 0 } else { hs.carry.as_ref().map_or(0, |c| c.len()) },
            // Laid again only on the saved copy a reset reloads (another workbook has other lines).
            carry: if reset.is_some() { hs.carry } else { None },
            history: if reset.is_some() { hs.history } else { None },
            unread_at: if reset.is_some() { hs.unread_at } else { None },
            ..HostSync::default()
        };
        if !sync {
            return;
        }
        let Some(uid) = uid else {
            return self.sync_failed("the workbook did not open");
        };
        self.host_sync.doc = Some(uid);
        self.host_sync.host_read_only = self.sync_doc().is_some_and(|d| d.view.read_only);
        self.relock();
        if let Some(r) = reset {
            self.begin_sync(r);
        }
    }

    /// The workbook is the saved copy at `s.rev`: start syncing, at once when the page only
    /// watches, else when the first lease arrives.
    fn begin_sync(&mut self, s: Start) {
        if self.host_sync.host_read_only || self.host_sync.lease_denied.is_some() {
            return self.enable_sync(s, (0, 0));
        }
        let min_from = self.start_max_id(&s);
        self.host_sync.start = Some(s);
        if !self.host_sync.lease_out {
            self.ask_lease(min_from);
        }
    }

    /// The largest id the saved copy uses (`minFrom` of the first lease).
    fn start_max_id(&self, s: &Start) -> u64 {
        gridcraft_engine::DocState::sync_max_id(s.meta.as_deref(), self.sync_doc().map_or(0, |d| d.wb.sheets.len()))
    }

    fn enable_sync(&mut self, s: Start, lease: (u64, u64)) {
        let Some(d) = self.sync_doc_mut() else { return };
        let result = match &s.meta {
            Some(meta) => d.sync_join(meta, lease, s.rev, 0),
            None => {
                // A fresh workbook: every page numbers its sheets the same way.
                let ids: Vec<u64> = (1..=d.wb.sheets.len() as u64).collect();
                d.sync_enable(&ids, lease, s.rev, 0)
            }
        };
        match result {
            Ok(()) => {
                if let Some(f) = s.floor {
                    d.sync_welcome_floor(f);
                }
                // After a reset: my edits the server had not confirmed go on the saved copy (and out),
                // all but a batch it turned down.
                let (mut lost, mut rejected) = (0, 0);
                // (Not on a page that may not edit: nothing it makes goes out, so they are lost.)
                if let Some(carry) = self.host_sync.carry.take() {
                    rejected = carry.turned_down();
                    let n = carry.len() - rejected;
                    match self.sync_doc_mut().filter(|_| lease.1 > 0).map(|d| d.sync_reapply(carry)) {
                        Some(Ok(k)) => lost += k,
                        Some(Err(e)) => {
                            log::warn!("sync reset: the unconfirmed edits could not be laid again: {e}");
                            lost += n;
                        }
                        None => lost += n,
                    }
                }
                // My undo steps follow what changed meanwhile (on the same ids: only with meta).
                if let Some(h) = self.host_sync.history.take()
                    && s.meta.is_some()
                    && let Some(d) = self.sync_doc_mut()
                {
                    d.sync_restore_history(h, lost, rejected > 0);
                }
                let lost = lost + rejected;
                let hs = &mut self.host_sync;
                hs.granted_top = hs.granted_top.max(lease.0.saturating_add(lease.1));
                hs.stale_at = None;
                hs.ready = true;
                let lost = lost + std::mem::take(&mut hs.lost);
                if lost > 0 {
                    log::warn!("sync reset: {lost} unconfirmed edit(s) could not be kept");
                    let lang = self.ui.language;
                    let text = lang.tr("{n} edit(s) not yet confirmed by the server could not be kept.").replace("{n}", &lost.to_string());
                    self.toast = Some((text, crate::now_ms()));
                }
                self.relock();
            }
            Err(e) => self.sync_failed(&e),
        }
    }

    fn on_ids(&mut self, m: &Json) {
        let num = |k: &str| m.get(k).and_then(Json::as_u64);
        let count = num("count").unwrap_or(0);
        self.host_sync.lease_out = false;
        if count == 0 {
            let code = m.get("code").and_then(Json::as_str).unwrap_or("unknown");
            let lang = self.ui.language;
            let why = match code {
                "exhausted" => lang.tr("the document has no more ids to give out").to_string(),
                "user-cap" => lang.tr("you have used up your share of ids in this document").to_string(),
                "view-role" => lang.tr("this page is view-only").to_string(),
                "min-from" => lang.tr("the document's ids are too far ahead for the server to give out more").to_string(),
                _ => m.get("error").and_then(Json::as_str).unwrap_or("the server gave no ids").to_string(),
            };
            if matches!(code, "rate" | "store") {
                // It may pass: asked again after a pause that grows, never given up (the first
                // lease too: the page stays read-only until it comes).
                let hs = &mut self.host_sync;
                let pause = (LEASE_RETRY_MS * f64::from(1u32 << hs.lease_tries.min(5))).min(60_000.0);
                hs.lease_tries += 1;
                hs.lease_retried = true;
                hs.lease_retry_at = Some(crate::now_ms() + pause);
                self.relock();
                return;
            }
            self.ids_denied(why);
            return;
        }
        let Some(from) = num("from") else { return };
        if let Some(s) = self.host_sync.start.take() {
            // The first lease: it must start above every id the saved copy uses.
            let largest = self.start_max_id(&s);
            if from <= largest {
                return self.low_grant(Some(s), largest);
            }
            self.host_sync.low_grants = 0;
            self.host_sync.lease_retried = false;
            self.host_sync.lease_tries = 0;
            return self.enable_sync(s, (from, count));
        }
        let Some(d) = self.sync_doc_mut() else { return };
        // A range at or below the ids handed out is turned down by the engine.
        if !d.sync_lease(from, count) {
            let largest = self.host_sync.granted_top.saturating_sub(1);
            return self.low_grant(None, largest);
        }
        let hs = &mut self.host_sync;
        hs.granted_top = hs.granted_top.max(from.saturating_add(count));
        hs.low_grants = 0;
        hs.lease_denied = None;
        hs.lease_retried = false;
        hs.lease_tries = 0;
        hs.lease_retry_at = None;
        self.relock();
    }

    /// A grant began at or below an id the workbook already uses: asked for again (twice at most).
    fn low_grant(&mut self, start: Option<Start>, largest: u64) {
        self.host_sync.low_grants += 1;
        if self.host_sync.low_grants <= LOW_GRANT_RETRIES {
            self.host_sync.start = start;
            return self.ask_lease(largest);
        }
        self.host_sync.start = start;
        let why = self.ui.language.tr("the server gave ids that the document already uses").to_string();
        self.ids_denied(why);
    }

    /// No more ids: the workbook stays read-only (it still takes the others' edits) and says why.
    fn ids_denied(&mut self, why: String) {
        let lang = self.ui.language;
        let text = lang.tr("Editing is paused: {why}.").replace("{why}", &why);
        self.host_sync.lease_denied = Some(why);
        self.host_sync.lease_retry_at = None;
        if let Some(s) = self.host_sync.start.take() {
            self.enable_sync(s, (0, 0));
        }
        self.notice = Some(crate::Notice { text, kind: crate::NoticeKind::Warning, action: None });
        self.relock();
    }

    /// My batch was refused as `stale`: it goes out again at once on the revision the page has
    /// now; refused so again at the same revision, the page resyncs. A refusal naming a batch no
    /// longer on its way is ignored.
    fn on_stale(&mut self, seq: Option<u64>) {
        if self.host_sync.resyncing {
            return;
        }
        if !self.refused_is_inflight(seq) {
            return;
        }
        let at = self.sync_doc().map_or(0, |d| d.sync_rev());
        if self.host_sync.stale_at == Some(at) {
            self.host_sync.stale_at = None;
            return self.resync("the server refused a change as stale twice at the same revision");
        }
        if let Some(d) = self.sync_doc_mut() {
            d.sync_requeue();
        }
        self.host_sync.stale_at = Some(at);
        log::info!("sync: a change was sent too late and is sent again");
    }

    /// A refused batch will never be confirmed: it is taken off (laid again after the reset it
    /// would be turned down again) and the page catches up.
    fn turned_down(&mut self, seq: Option<u64>, why: &str) {
        if self.refused_is_inflight(seq) {
            let t = self.sync_doc_mut().and_then(|d| d.sync_abandon());
            self.host_sync.turned_down = self.host_sync.turned_down.take().or(t);
        }
        self.resync(why)
    }

    /// My batch was refused as `invalid` (too many ops) or `limit` (too large): the same batch
    /// would be refused again, so after a pause the edits go out in batches half the size. A
    /// single op refused again is turned down (see [`Self::turned_down`]). A refusal naming a
    /// batch no longer on its way is ignored.
    fn on_refused(&mut self, seq: Option<u64>, reason: &str) {
        if self.host_sync.resyncing || !self.refused_is_inflight(seq) {
            return;
        }
        let Some(n) = self.sync_doc().and_then(|d| d.sync_inflight_len()) else { return };
        // Halved from the refused batch's size (it may be far below the most allowed), so one op
        // alone is reached soon.
        let cap = self.host_sync.ops_cap.unwrap_or(MAX_BATCH_OPS).min(n);
        let lang = self.ui.language;
        let text = if reason == "limit" { "A change was too large to share; it is tried again shortly." } else { "A change couldn't be shared; it is tried again shortly." };
        if cap <= 1 {
            return self.turned_down(seq, &format!("the server refused a change whatever its size ({reason})"));
        }
        if let Some(d) = self.sync_doc_mut() {
            d.sync_requeue();
        }
        self.host_sync.ops_cap = Some(cap / 2);
        self.host_sync.hold_until = Some(crate::now_ms() + REFUSED_RETRY_MS);
        self.toast = Some((lang.tr(text).to_string(), crate::now_ms()));
    }

    /// A message to the host could not be handed over. A lost change would keep the batch on its
    /// way waiting for good (and every edit after it): the page catches up instead.
    pub fn sync_not_sent(&mut self, m: &Json) {
        if self.host_sync.on() && m["type"] == "gridcraft:collab-changed" {
            self.resync("a change could not be handed to the page");
        }
    }

    /// Tells the engine how large my next batch may be: nothing while a refusal is waited out.
    fn set_send_cap(&mut self) {
        let hs = &mut self.host_sync;
        if hs.hold_until.is_some_and(|t| crate::now_ms() < t) {
            if let Some(d) = self.sync_doc_mut() {
                d.sync_set_send_cap(0, MAX_BATCH_BYTES);
            }
            return;
        }
        hs.hold_until = None;
        let ops = hs.ops_cap.unwrap_or(MAX_BATCH_OPS);
        if let Some(d) = self.sync_doc_mut() {
            d.sync_set_send_cap(ops, MAX_BATCH_BYTES);
        }
    }

    /// My batch names pictures the server does not have (cleaned up meanwhile): they go up again,
    /// then the batch.
    fn on_missing_blob(&mut self, seq: Option<u64>, hashes: Option<&Json>) {
        if self.host_sync.resyncing {
            return;
        }
        if !self.refused_is_inflight(seq) {
            return;
        }
        let hashes: Vec<String> = hashes.and_then(Json::as_array).map(|a| a.iter().filter_map(|h| h.as_str().map(str::to_string)).collect()).unwrap_or_default();
        if hashes.iter().any(|h| !self.host_sync.blobs.contains_key(h)) {
            return self.resync("the server lacks a picture this page no longer has");
        }
        if let Some(d) = self.sync_doc_mut() {
            d.sync_requeue();
        }
        for h in &hashes {
            self.host_sync.uploaded.remove(h);
        }
    }

    /// A refusal names my batch on its way (or no batch at all); one for a batch already sent again is stale news.
    fn refused_is_inflight(&self, seq: Option<u64>) -> bool {
        let Some(out) = self.sync_doc().and_then(|d| d.sync_inflight_seq()) else { return false };
        seq.is_none_or(|s| s == out)
    }

    /// The pictures of a `collab-apply` this page has not seen. (Only what a hash looks like:
    /// anything else names no bytes, and its picture comes without them.)
    fn missing_blobs(&self, m: &Json) -> Vec<String> {
        m.get("changes")
            .and_then(Json::as_array)
            .into_iter()
            .flatten()
            .filter_map(|c| c.pointer("/data/blobs").and_then(Json::as_array))
            .flatten()
            .filter_map(Json::as_str)
            .filter(|h| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')))
            .filter(|h| !self.host_sync.blobs.contains_key(*h))
            .map(str::to_string)
            .collect()
    }

    /// `collab-apply` messages waiting one after another are taken in as one (their changes in
    /// order, the last floor): the work after the entries (places, the resync check, the sheet
    /// order) is done once, not once a message, which matters when a tab comes back with many.
    /// Only ones that need no picture bytes join, so none holds up another.
    fn join_applies(&mut self, m: &mut Json) {
        let apply = |x: &Json| x.get("type").and_then(Json::as_str) == Some("gridcraft:collab-apply") && x.get("changes").is_some_and(Json::is_array);
        if !apply(m) || !self.host_sync.on() || self.host_sync.resyncing || !self.missing_blobs(m).is_empty() {
            return;
        }
        while let Some(next) = self.host_sync.inbox.front() {
            if !apply(next) || !self.missing_blobs(next).is_empty() {
                break;
            }
            let Some(mut next) = self.host_sync.inbox.pop_front() else { break };
            if let (Some(all), Some(more)) = (m.get_mut("changes").and_then(Json::as_array_mut), next.get_mut("changes").and_then(Json::as_array_mut)) {
                all.append(more);
            }
            let floor = [m.get("floor"), next.get("floor")].into_iter().flatten().filter_map(Json::as_u64).max();
            if let (Some(f), Some(o)) = (floor, m.as_object_mut()) {
                o.insert("floor".into(), json!(f));
            }
        }
    }

    /// Takes in a `collab-apply`; `false` when it waits for picture bytes (asked for).
    fn apply_changes(&mut self, m: &Json) -> bool {
        let Some(changes) = m.get("changes").and_then(Json::as_array) else { return true };
        // Pictures this page has not seen: asked for, and the message waits for them.
        let missing = self.missing_blobs(m);
        if !missing.is_empty() {
            for h in missing {
                if self.host_sync.asked.insert(h.clone()) {
                    self.host_sync.outbox.push(json!({ "type": "gridcraft:collab-need-blob", "hash": h }));
                }
            }
            let now = crate::now_ms();
            let since = *self.host_sync.blob_wait_since.get_or_insert(now);
            if now - since < BLOB_WAIT_MS {
                return false;
            }
            // The bytes never came: catch up from the saved copy instead (the change is dropped with the rest).
            self.host_sync.asked.clear();
            self.host_sync.blob_wait_since = None;
            self.resync("picture bytes did not arrive from the server");
            return true;
        }
        let mut entries = Vec::with_capacity(changes.len());
        for c in changes {
            let rev = c.get("rev").and_then(Json::as_u64);
            // The rewrite marker (`ops: []`, `rewrite: true`) only moves the revision on.
            let ops = c.pointer("/data/ops").cloned().map(|mut v| {
                restore_blobs(&mut v, &self.host_sync.blobs);
                v
            });
            // (Without its base a change would be moved over every one before it.)
            let base = c.get("baseRev").and_then(Json::as_u64);
            let (Some(rev), Some(base)) = (rev, base) else {
                self.resync("a change from the host could not be read");
                return true;
            };
            // Ops no editor sends (none, or nested too deep: see the web gate) are taken in as
            // none, as ops that fail the checks are (every editor reads them the same way, so the
            // room stays in step). Ops of the right form this page cannot read (a number of
            // another type) may be its own fault: it catches up once from the saved copy; the
            // same change unread again after that is taken in with none (no catching up for good).
            let ops = match ops.filter(Json::is_array).map(serde_json::from_value::<Vec<Op>>) {
                Some(Ok(ops)) => ops,
                Some(Err(e)) if self.host_sync.unread_at != Some(rev) => {
                    self.host_sync.unread_at = Some(rev);
                    self.resync(&format!("an edit ordered {rev} could not be read: {e}"));
                    return true;
                }
                Some(Err(e)) => {
                    log::warn!("sync: an edit ordered {rev} could not be read again and was turned down: {e}");
                    Vec::new()
                }
                None => {
                    log::warn!("sync: an edit ordered {rev} came without a list of ops and was turned down");
                    Vec::new()
                }
            };
            entries.push(Entry { rev, base, own: c.get("own").and_then(Json::as_bool) == Some(true), ops });
        }
        let own = entries.iter().any(|e| e.own);
        // A draft whose thread this page deleted itself goes quietly; only the ones these changes orphan are told.
        // (Not on the first changes after a reset: the reloaded copy may miss threads they bring back.)
        if !self.replies_after_reset {
            crate::panes::drop_orphan_replies(self);
        }
        // My selection, the cell I am editing and the others' places move with the edits (as
        // word's carets do): held by line ids. Mine first: the active cell, the anchor, the areas,
        // then the cell being edited.
        let mut places: Vec<_> = self.remote.list.iter().map(|c| (c.sheet, c.range)).collect();
        let editing = self.editor.as_ref().map(|ed| (ed.sheet, RangeRef::cell(ed.cell)));
        let Some(d) = self.sync_doc_mut() else { return true };
        let (sel, sheet) = (d.selection.clone(), d.wb.active_sheet);
        // (The sheets the formula being typed and point mode's cursor are on, by their names now.)
        let name = |i: usize| d.wb.sheets.get(i).map(|s| s.name.clone()).unwrap_or_default();
        let formula_on = editing.map(|(i, _)| (name(i), name(sheet)));
        let mine: Vec<_> = [RangeRef::cell(sel.active), RangeRef::cell(sel.anchor)].into_iter().chain(sel.ranges.iter().copied()).map(|r| (sheet, r)).collect();
        let n = mine.len();
        places.splice(0..0, mine.into_iter().chain(editing));
        let held = d.sync_hold_places(&places);
        self.set_send_cap();
        let Some(d) = self.sync_doc_mut() else { return true };
        let applied = d.sync_apply(&entries);
        // (A list of places that comes in after this is checked against it: see `remote_cursors`.)
        let line_rev = d.sync_line_rev();
        if let Some(held) = held {
            let mut now = d.sync_find_places_alive(held).into_iter();
            let mine: Vec<_> = now.by_ref().take(n).collect();
            // Unless the sheet went (the engine picks the one shown then).
            if let Some(mine) = mine.into_iter().collect::<Option<Vec<_>>>()
                && mine.iter().all(|(i, ..)| *i == d.wb.active_sheet)
            {
                d.selection.active = mine[0].1.start;
                d.selection.anchor = mine[1].1.start;
                d.selection.ranges = mine[2..].iter().map(|p| p.1).collect();
            }
            if editing.is_some() {
                match now.next().flatten() {
                    Some((sheet, range, true)) => {
                        let edits = d.sync_line_edits().to_vec();
                        if let Some(ed) = self.editor.as_mut() {
                            (ed.sheet, ed.cell) = (sheet, range.start);
                            // Its references follow the line edits too (as the sheet's formulas did).
                            if let Some((host, shown)) = &formula_on {
                                ed.follow_line_edits(host, shown, &edits);
                            }
                        }
                    }
                    // Its row, column or sheet was deleted: the edit ends unwritten, as an
                    // unconfirmed value there is dropped.
                    _ => {
                        self.cancel_edit();
                        let lang = self.ui.language;
                        self.toast = Some((
                            lang.tr("Someone else deleted the cell you were editing; what you typed was not entered.").to_string(),
                            crate::now_ms(),
                        ));
                    }
                }
            }
            // (One whose sheet is gone is dropped until the parent sends the list again; what one
            // types goes with its cell's row or column.)
            self.remote.list.retain_mut(|c| match now.next().flatten() {
                Some((sheet, range, alive)) => {
                    (c.sheet, c.range) = (sheet, range);
                    if !alive {
                        c.typing = None;
                    }
                    true
                }
                None => false,
            });
        }
        self.remote.line_rev = line_rev;
        // A reply being written to a thread someone else deleted can't be posted: it goes, and the person is told.
        self.replies_after_reset = false;
        if crate::panes::drop_orphan_replies(self) {
            let lang = self.ui.language;
            self.toast = Some((lang.tr("Someone else deleted the comment, so the reply you were writing could not be saved.").to_string(), crate::now_ms()));
        }
        let Some(d) = self.sync_doc_mut() else { return true };
        match applied {
            Ok(next) => {
                if let Some(f) = m.get("floor").and_then(Json::as_u64) {
                    d.sync_set_floor(f);
                }
                let waiting = d.sync_pending() > 0;
                if own {
                    self.host_sync.stale_at = None;
                    // The others moved my place with my change (a row put in above it shifts it)
                    // while my selection stayed: send it again, behind the change.
                    self.remote.send_again();
                    // (Kept down while my edits wait: the rest of a command refused at the full
                    // size would be refused again, and waited out again.)
                    if !waiting {
                        self.host_sync.ops_cap = None;
                    }
                }
                self.send_batches(next);
            }
            Err(e) => self.resync(&e),
        }
        true
    }

    /// The pages fell out of step: ask the host to reload the workbook from the server and stop
    /// until its reset. Typing goes on; the unconfirmed edits are kept until then.
    fn resync(&mut self, why: &str) {
        if self.host_sync.resyncing {
            return;
        }
        log::warn!("simultaneous editing out of step: {why}");
        let hs = &mut self.host_sync;
        hs.resyncing = true;
        hs.ready = false;
        hs.outbox.push(json!({ "type": "gridcraft:collab-resync", "reason": why }));
        let lang = self.ui.language;
        self.toast = Some((lang.tr("Simultaneous editing is catching up with the server.").to_string(), crate::now_ms()));
    }

    /// Ask the host for ids above `min_from` (the largest id the workbook uses): a lease, or as
    /// many as a command turned down for want of them needed past my leases and a quarter of a
    /// lease more (asked again while they are not all here: the server may give fewer).
    fn ask_lease(&mut self, min_from: u64) {
        let wanted = self.sync_doc().map_or(0, |d| d.sync_ids_wanted());
        let n = LEASE.max(wanted.saturating_add(LEASE / 4)).min(LEASE_MAX);
        self.host_sync.lease_out = true;
        self.host_sync.outbox.push(json!({ "type": "gridcraft:collab-id-lease", "n": n, "minFrom": min_from.min(u64::from(u32::MAX)) }));
    }

    /// The workbook can no longer be kept in step: it stops syncing and stays read-only.
    fn sync_failed(&mut self, why: &str) {
        log::error!("simultaneous editing stopped: {why}");
        if let Some(d) = self.sync_doc_mut() {
            d.sync = None;
        }
        self.host_sync.ready = false;
        self.host_sync.start = None;
        let lang = self.ui.language;
        let text = lang.tr("Simultaneous editing stopped: {why}. Reopen the document.").replace("{why}", why);
        self.notice = Some(crate::Notice { text, kind: crate::NoticeKind::Warning, action: None });
        self.relock();
    }

    /// The workbook in the room, when it is the active one (a sync open leaves no other).
    fn sync_doc(&self) -> Option<&gridcraft_engine::DocState> {
        let uid = self.host_sync.doc?;
        self.session.active().filter(|d| d.uid == uid)
    }

    fn sync_doc_mut(&mut self) -> Option<&mut gridcraft_engine::DocState> {
        let uid = self.host_sync.doc?;
        self.session.active_mut().filter(|d| d.uid == uid)
    }

    /// Read-only while the workbook may not make edits: before syncing starts, and with too few
    /// ids left and none coming. The host's own `readOnly` always holds.
    fn relock(&mut self) {
        let hs = &self.host_sync;
        // (A refusal that may pass leaves it waiting too, until the ids come.)
        let (host_ro, waiting, on) =
            (hs.host_read_only || hs.stopped, hs.lease_denied.is_some() || hs.lease_out || hs.lease_retry_at.is_some(), hs.on());
        let Some(d) = self.sync_doc_mut() else { return };
        let syncing = d.sync.is_some();
        let starved = syncing && d.sync_ids_left() < STARVED && waiting;
        // Not syncing (yet, or any more after a failure): nothing it edits would reach the others.
        let lock = on && !host_ro && (!syncing || starved);
        d.view.read_only = host_ro || lock;
    }

    /// Queue the changes made since the last pass and an id lease request, if due.
    fn flush_sync(&mut self) {
        if !self.host_sync.on() {
            return;
        }
        // The first lease, refused for now: asked again once the pause is over (`ready` waits for it).
        if self.host_sync.start.is_some()
            && !self.host_sync.lease_out
            && self.host_sync.lease_retry_at.is_some_and(|t| crate::now_ms() >= t)
        {
            self.host_sync.lease_retry_at = None;
            let min_from = self.host_sync.start.as_ref().map_or(0, |s| self.start_max_id(s));
            self.ask_lease(min_from);
        }
        if self.host_sync.ready && !self.host_sync.resyncing && !self.host_sync.host_read_only {
            let (left, wanted) = self.sync_doc().map_or((LEASE, 0), |d| (d.sync_ids_left(), d.sync_ids_wanted()));
            let hs = &mut self.host_sync;
            let retry_due = hs.lease_retry_at.is_some_and(|t| crate::now_ms() >= t);
            if retry_due {
                hs.lease_retry_at = None;
            }
            if !hs.lease_out && hs.lease_denied.is_none() && hs.lease_retry_at.is_none() && (retry_due || ((left < LEASE / 4 || wanted > 0) && !hs.lease_retried)) {
                let top = hs.granted_top.saturating_sub(1);
                self.ask_lease(top);
            }
            self.set_send_cap();
            let batches = self.sync_doc_mut().map(|d| d.sync_take_local()).unwrap_or_default();
            self.send_batches(batches);
            // My edits waited so long that the lines they name may be gone from the others' lists.
            if let Some(why) = self.sync_doc_mut().and_then(|d| d.sync_take_resync()) {
                self.resync(&why);
            }
        }
        if let Some(d) = self.sync_doc_mut() {
            for r in d.sync_take_rejected() {
                log::warn!("sync: an edit of someone else was turned down: {r}");
            }
            let notices = d.sync_take_notices();
            // Each says what became of an edit of mine (a merge that lost, a change pushed off).
            if let Some(n) = notices.last() {
                self.toast = Some((self.ui.language.tr_exact(notice_text(n)).to_string(), crate::now_ms()));
            }
        }
        self.relock();
    }

    /// Queue my batches: the pictures they need first (`collab-blob-out`), then `collab-changed`.
    fn send_batches(&mut self, batches: Vec<Batch<Op>>) {
        if self.host_sync.host_read_only {
            return;
        }
        for b in batches {
            let mut ops = serde_json::to_value(&b.ops).unwrap_or(Json::Array(Vec::new()));
            let mut big = Vec::new();
            strip_blobs(&mut ops, &mut big);
            let mut hashes = Vec::new();
            for (hash, b64) in big {
                if self.host_sync.uploaded.insert(hash.clone()) {
                    self.host_sync.outbox.push(json!({ "type": "gridcraft:collab-blob-out", "hash": hash, "b64": b64 }));
                }
                self.host_sync.blobs.insert(hash.clone(), b64);
                if !hashes.contains(&hash) {
                    hashes.push(hash);
                }
            }
            let mut data = json!({ "v": 1, "ops": ops });
            if !hashes.is_empty() {
                data["blobs"] = json!(hashes);
            }
            self.host_sync.outbox.push(json!({
                "type": "gridcraft:collab-changed",
                "seq": b.seq,
                "region": "doc",
                "kind": "ops",
                "data": data,
                "baseRev": b.base,
            }));
        }
    }

    /// A save the host asked for while syncing: the confirmed workbook (values calculated) and the
    /// `meta` stored beside it, with its revision. The unsaved-changes state is left alone: the
    /// bridge counts the user's save as saved once it is handed over (the server's own request,
    /// `snapshot`, never). `None` when the workbook is not syncing.
    pub fn sync_save(&mut self) -> Option<Result<(String, Vec<u8>, Json, u64), String>> {
        let d = self.sync_doc_mut()?;
        let (mut wb, meta, rev) = d.sync_snapshot()?;
        // The confirmed model keeps no values: the saved copy has them, as Save writes them.
        gridcraft_engine::calc::Calc::new().recalc_all(&mut wb);
        let stem = std::path::Path::new(&d.display_title()).file_stem().and_then(|x| x.to_str()).unwrap_or("Book").to_string();
        let made = (|| {
            let meta: Json = serde_json::from_str(&meta).map_err(|e| e.to_string())?;
            let bytes = gridcraft_engine::io::save_bytes(&wb, "x.xlsx").map_err(|e| e.to_string())?;
            Ok((format!("{stem}.xlsx"), bytes, meta, rev))
        })();
        Some(made)
    }

    /// Before a host open replaces the workbooks: a sync open closes every other one. The edits
    /// the server had not confirmed of the workbook in the room are kept, to go on the saved copy
    /// a reset reloads (see [`Self::enable_sync`]); any other workbook's are counted as lost.
    pub(crate) fn host_opened(&mut self, sync: bool, uid: Option<u64>) {
        if sync && let Some(uid) = uid {
            let room = self.host_sync.doc.filter(|d| *d != uid);
            let shown = self.session.active_index();
            for i in 0..self.session.documents().len() {
                self.session.set_active(i);
                let Some(d) = self.session.active_mut().filter(|d| d.uid != uid) else { continue };
                let from_room = Some(d.uid) == room;
                let turned_down = if from_room { self.host_sync.turned_down.take() } else { None };
                if from_room {
                    self.host_sync.history = d.sync_take_history();
                }
                let c = match (turned_down, d.sync_take_unconfirmed()) {
                    (Some(t), Some(c)) => Some(t.after_turned_down(c)),
                    (t, c) => c.or(t),
                };
                match c {
                    Some(c) if from_room && !c.is_empty() => self.host_sync.carry = Some(c),
                    Some(c) => self.host_sync.lost += c.len(),
                    None => {}
                }
            }
            self.session.set_active(shown);
            while let Some(i) = self.session.documents().iter().position(|d| d.uid != uid) {
                self.session.close_document(i);
            }
        }
        self.host_sync.opened.push_back(uid);
    }
}

/// The interface text of an engine notice: the engine writes them in Korean, the notice is known
/// by that text (its constant) and shown in the interface language. One it does not know yet
/// comes as the engine wrote it.
fn notice_text(n: &str) -> &str {
    use gridcraft_engine::sync::{IDS_SHORT, IDS_TOO_MANY, MERGE_DROPPED, PUSHED_OFF, UNDO_NOTHING};
    match n {
        UNDO_NOTHING => "Not undone: someone else has already changed that edit.",
        MERGE_DROPPED => "Not merged: it overlaps an area someone else merged first.",
        PUSHED_OFF => "Someone else inserted lines at the same time: values at the end of the sheet were pushed off it.",
        IDS_SHORT => "Not done: more edit numbers are still coming. Try again in a moment.",
        IDS_TOO_MANY => "Not done: the edit is too big. Do it in smaller parts.",
        other => other,
    }
}

/// SHA-256 of `bytes`, lower-case hex (the blob channel's hash).
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    sha2::Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

/// Every picture (an object with `data` and `mime`) whose bytes are above [`BLOB_INLINE_MAX`]:
/// its `data` becomes `blob:<hash>`, and `(hash, base64)` is noted.
fn strip_blobs(v: &mut Json, out: &mut Vec<(String, String)>) {
    match v {
        Json::Array(a) => a.iter_mut().for_each(|x| strip_blobs(x, out)),
        Json::Object(o) => {
            let picture = o.get("mime").is_some_and(Json::is_string)
                && o.get("data").and_then(Json::as_str).is_some_and(|d| d.len() / 4 * 3 > BLOB_INLINE_MAX);
            if picture
                && let Some(Json::String(b64)) = o.get("data")
                && let Some(bytes) = gridcraft_engine::io::base64_decode(b64).filter(|b| b.len() > BLOB_INLINE_MAX)
            {
                let hash = sha256_hex(&bytes);
                out.push((hash.clone(), b64.clone()));
                o.insert("data".into(), Json::String(format!("{BLOB_REF}{hash}")));
            }
            o.values_mut().for_each(|x| strip_blobs(x, out));
        }
        _ => {}
    }
}

/// Puts the bytes back for every `blob:<hash>` picture (empty when the server had none).
fn restore_blobs(v: &mut Json, blobs: &HashMap<String, String>) {
    match v {
        Json::Array(a) => a.iter_mut().for_each(|x| restore_blobs(x, blobs)),
        Json::Object(o) => {
            if o.get("mime").is_some_and(Json::is_string)
                && let Some(hash) = o.get("data").and_then(Json::as_str).and_then(|d| d.strip_prefix(BLOB_REF))
            {
                let b64 = blobs.get(hash).cloned().unwrap_or_default();
                o.insert("data".into(), Json::String(b64));
            }
            o.values_mut().for_each(|x| restore_blobs(x, blobs));
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gridcraft_engine::Session;
    use gridcraft_engine::core::CellRef;

    fn book() -> Vec<u8> {
        let mut s = Session::new();
        s.new_workbook();
        gridcraft_engine::io::save_bytes(&s.active().unwrap().wb, "x.xlsx").unwrap()
    }

    fn page() -> SheetApp {
        let services = crate::Services { inbox: Some(Default::default()), ..Default::default() };
        SheetApp::new(Session::new(), services)
    }

    /// What the bridge does for a host's `gridcraft:open`: the options are queued, the file comes
    /// through the inbox, the open marker goes in line with the sync messages; then a pass.
    fn host_open(x: &mut SheetApp, bytes: &[u8], sync: bool, read_only: bool) {
        let view = gridcraft_engine::ViewOptions { read_only, ..Default::default() };
        x.open_queue.push_back(crate::HostOpen { view, sync, ..Default::default() });
        x.services.inbox.as_ref().unwrap().lock().unwrap().push(("Book.xlsx".into(), bytes.to_vec()));
        x.host_sync.inbox.push_back(json!({ "type": "open", "sync": sync }));
        x.logic(&egui::Context::default());
        x.pump_sync();
    }

    fn state(rev: u64, reset: bool, meta: Option<&Json>) -> Json {
        let mut m = json!({ "type": "gridcraft:collab-sync-state", "rev": rev, "reset": reset, "floor": 0 });
        if let Some(meta) = meta {
            m["meta"] = meta.clone();
        }
        m
    }

    fn ids(from: u64) -> Json {
        json!({ "type": "gridcraft:collab-ids", "from": from, "count": LEASE })
    }

    fn sent(x: &mut SheetApp, kind: &str) -> Vec<Json> {
        let t = format!("gridcraft:{kind}");
        let (out, keep): (Vec<Json>, Vec<Json>) = x.host_sync.outbox.drain(..).partition(|m| m["type"] == t.as_str());
        x.host_sync.outbox = keep;
        out
    }

    /// A page that opened a fresh workbook with `sync` and got its first lease (from `from`).
    fn joined(from: u64) -> SheetApp {
        let mut x = page();
        host_open(&mut x, &book(), true, false);
        x.host_sync.inbox.push_back(state(0, false, None));
        x.pump_sync();
        x.host_sync.inbox.push_back(ids(from));
        x.pump_sync();
        x.host_sync.outbox.clear();
        x
    }

    fn set(x: &mut SheetApp, cell: &str, input: &str) {
        x.run("cell.set", json!({ "cell": cell, "input": input })).unwrap();
        x.pump_sync();
    }

    fn shown(x: &SheetApp, cell: &str) -> String {
        let wb = &x.session.active().unwrap().wb;
        gridcraft_engine::display::cell_text(wb, &wb.sheets[0], CellRef::parse(cell).unwrap())
    }

    fn apply(rev: u64, m: &Json, own: bool) -> Json {
        json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": rev, "baseRev": m["baseRev"], "own": own, "seq": m["seq"], "data": m["data"] }], "floor": 0 })
    }

    fn stale(m: &Json) -> Json {
        json!({ "type": "gridcraft:collab-reject", "seq": m["seq"], "region": "doc", "reason": "stale" })
    }

    fn rev_of(x: &SheetApp) -> u64 {
        x.session.active().unwrap().sync_rev()
    }

    /// Two pages on one workbook: the open is read-only until the first lease, then what A types
    /// reaches B through the messages the host forwards, and A's change is confirmed.
    #[test]
    fn two_pages_exchange_changes_through_host_messages() {
        let mut a = page();
        host_open(&mut a, &book(), true, false);
        a.host_sync.inbox.push_back(state(0, false, None));
        a.pump_sync();
        assert!(a.session.read_only(), "no edits before the first lease");
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 1);
        assert_eq!(ask[0]["minFrom"], 1, "the fresh workbook's one sheet");
        a.host_sync.inbox.push_back(ids(1000));
        a.pump_sync();
        assert!(!a.session.read_only() && a.session.active().unwrap().sync_active());
        let mut b = joined(100_000);
        set(&mut a, "A1", "hello");
        let out = sent(&mut a, "collab-changed");
        assert_eq!(out.len(), 1);
        let m = &out[0];
        // The keys the bridge reads (messages.ts `collab-changed`): the payload kind is `kind`.
        let keys: Vec<&str> = m.as_object().unwrap().keys().map(String::as_str).collect();
        assert_eq!(keys, ["baseRev", "data", "kind", "region", "seq", "type"]);
        assert_eq!((m["kind"].as_str(), m["region"].as_str(), m["data"]["v"].as_u64()), (Some("ops"), Some("doc"), Some(1)));
        assert!(m["data"].get("blobs").is_none(), "no pictures, no blob list");
        b.host_sync.inbox.push_back(apply(1, m, false));
        b.pump_sync();
        assert_eq!(shown(&b, "A1"), "hello");
        assert!(!b.session.active().unwrap().is_dirty(), "the others' edit leaves b clean");
        a.host_sync.inbox.push_back(apply(1, m, true));
        a.pump_sync();
        assert_eq!(a.session.active().unwrap().sync_pending(), 0, "a's change is confirmed");
        assert_eq!(rev_of(&a), 1);
        // A refused change (other than stale, missing-blob, invalid, limit) asks for a resync.
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-reject", "seq": 1, "region": "doc", "reason": "forbidden" }));
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-resync").len(), 1);
    }

    /// A reset reloads an older saved copy and catches up from it: the drafts of threads that are still there (one
    /// made after the copy comes back with the changes since) survive the reload and the wait for the lease, and a
    /// thread someone else deleted meanwhile takes its draft with the notice, once.
    #[test]
    fn reply_drafts_outlive_a_reset_and_go_with_the_threads_it_deletes() {
        let (mut a, mut b) = (joined(1000), joined(100_000));
        let mut rev = 0;
        let mut send = |a: &mut SheetApp, b: Option<&mut SheetApp>| {
            a.pump_sync();
            let m = sent(a, "collab-changed").remove(0);
            rev += 1;
            a.host_sync.inbox.push_back(apply(rev, &m, true));
            a.pump_sync();
            if let Some(b) = b {
                b.host_sync.inbox.push_back(apply(rev, &m, false));
                b.pump_sync();
            }
            (rev, m)
        };
        let at = |x: &SheetApp, cell: &str| crate::panes::ReplyThread::of(x.session.active().unwrap(), 0, CellRef::parse(cell).unwrap());
        a.run("review.newComment", json!({"cell": "A1", "text": "one"})).unwrap();
        send(&mut a, Some(&mut b));
        let (_, bytes, meta, saved) = a.sync_save().unwrap().unwrap();
        a.run("review.newComment", json!({"cell": "C3", "text": "two"})).unwrap();
        let two = send(&mut a, Some(&mut b));
        let (t1, t2) = (at(&b, "A1"), at(&b, "C3"));
        b.reply_drafts.insert(t1, "to one".into());
        b.reply_drafts.insert(t2, "to two".into());
        // a deletes the first thread; b falls out of step before it hears of it.
        a.run("review.deleteComment", json!({"cell": "A1"})).unwrap();
        let three = send(&mut a, None);
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": 9, "baseRev": 8, "data": { "v": 1, "ops": [] } }] }));
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-resync").len(), 1);
        b.toast = None;
        // The host's order: the reset state, the reopened saved copy, the changes since it, then (later) the lease.
        // The Comments pane prunes on every frame in between.
        let frame = |b: &mut SheetApp| crate::panes::drop_local_orphan_replies(b);
        b.host_sync.inbox.push_back(state(saved, true, Some(&meta)));
        b.pump_sync();
        frame(&mut b);
        host_open(&mut b, &bytes, true, false);
        frame(&mut b);
        b.host_sync.inbox.push_back(apply(two.0, &two.1, false));
        b.host_sync.inbox.push_back(apply(three.0, &three.1, false));
        b.pump_sync();
        frame(&mut b);
        assert_eq!(b.reply_drafts.len(), 2, "kept while the reloaded copy waits: {:?}", b.reply_drafts);
        assert!(b.toast.is_none());
        b.host_sync.inbox.push_back(ids(300_000));
        b.pump_sync();
        frame(&mut b);
        assert_eq!(at(&b, "C3"), t2, "the thread keeps its key through the reload");
        assert_eq!(b.reply_drafts.get(&t2).map(String::as_str), Some("to two"));
        assert!(!b.reply_drafts.contains_key(&t1), "the deleted thread's draft went");
        assert_eq!(b.toast.take().map(|t| t.0).as_deref(), Some("Someone else deleted the comment, so the reply you were writing could not be saved."));
        b.pump_sync();
        frame(&mut b);
        assert!(b.toast.is_none(), "told once");
    }

    /// A reply being written to a thread someone else deletes goes with a notice, and a new thread on the same cell
    /// starts with an empty reply field: drafts belong to the thread, not the cell.
    #[test]
    fn a_reply_draft_goes_with_its_deleted_thread() {
        let (mut a, mut b) = (joined(1000), joined(100_000));
        let mut rev = 0;
        let mut relay = |a: &mut SheetApp, b: &mut SheetApp| {
            a.pump_sync();
            for m in sent(a, "collab-changed") {
                rev += 1;
                a.host_sync.inbox.push_back(apply(rev, &m, true));
                b.host_sync.inbox.push_back(apply(rev, &m, false));
                a.pump_sync();
                b.pump_sync();
            }
        };
        let a1 = CellRef::parse("A1").unwrap();
        let thread = |x: &SheetApp| crate::panes::ReplyThread::of(x.session.active().unwrap(), 0, a1);
        a.run("review.newComment", json!({"cell": "A1", "text": "first"})).unwrap();
        relay(&mut a, &mut b);
        let first = thread(&b);
        assert!(matches!(first, crate::panes::ReplyThread::Synced { .. }), "{first:?}");
        b.reply_drafts.insert(first, "half a reply".into());
        a.run("review.deleteComment", json!({"cell": "A1"})).unwrap();
        relay(&mut a, &mut b);
        assert!(b.reply_drafts.is_empty(), "the draft goes with its thread");
        let told = b.toast.take().map(|t| t.0).unwrap_or_default();
        assert_eq!(told, "Someone else deleted the comment, so the reply you were writing could not be saved.");
        // A new thread on the same cell is another thread.
        b.reply_drafts.insert(first, "typed again".into());
        a.run("review.newComment", json!({"cell": "A1", "text": "second"})).unwrap();
        relay(&mut a, &mut b);
        assert_ne!(thread(&b), first);
        assert!(!b.reply_drafts.contains_key(&thread(&b)), "the new thread's field starts empty");
        // An empty draft goes without a word.
        let second = thread(&b);
        b.reply_drafts.insert(second, " ".into());
        b.toast = None;
        a.run("review.deleteComment", json!({"cell": "A1"})).unwrap();
        relay(&mut a, &mut b);
        assert!(b.reply_drafts.is_empty() && b.toast.is_none());
        // A thread b deletes itself takes b's draft quietly, also when b's deletion comes back confirmed.
        a.run("review.newComment", json!({"cell": "A1", "text": "third"})).unwrap();
        relay(&mut a, &mut b);
        b.reply_drafts.insert(thread(&b), "never mind".into());
        b.run("review.deleteComment", json!({"cell": "A1"})).unwrap();
        relay(&mut b, &mut a);
        assert!(b.reply_drafts.is_empty() && b.toast.is_none());
        assert!(a.session.active().unwrap().wb.sheets[0].comments.is_empty());
        // b's own new threads around one with a draft, before and after they are confirmed, leave it alone.
        let b2 = CellRef::parse("B2").unwrap();
        let at_b2 = |x: &SheetApp| crate::panes::ReplyThread::of(x.session.active().unwrap(), 0, b2);
        a.run("review.newComment", json!({"cell": "B2", "text": "fourth"})).unwrap();
        relay(&mut a, &mut b);
        let fourth = at_b2(&b);
        assert!(matches!(fourth, crate::panes::ReplyThread::Synced { .. }), "{fourth:?}");
        b.reply_drafts.insert(fourth, "still typing".into());
        b.run("review.newComment", json!({"cell": "A1", "text": "before"})).unwrap();
        b.run("review.newComment", json!({"cell": "C3", "text": "after"})).unwrap();
        b.pump_sync();
        crate::panes::drop_orphan_replies(&mut b);
        assert_eq!(at_b2(&b), fourth, "unconfirmed");
        assert_eq!(b.reply_drafts.get(&fourth).map(String::as_str), Some("still typing"));
        relay(&mut b, &mut a);
        assert_eq!(at_b2(&b), fourth, "confirmed");
        assert_eq!(b.reply_drafts.get(&fourth).map(String::as_str), Some("still typing"));
        assert!(b.toast.is_none());
    }

    /// The host's order on joining (collab-client.ts): the sync state, then at once a `collab-apply`
    /// with the changes since the opened revision (none: `changes: []`) and the floor, and only later
    /// the first lease. The applies wait for the lease (syncing starts then) instead of failing as
    /// "not on" and asking for a resync, which the host answered the same way until the limit.
    #[test]
    fn applies_before_the_first_lease_wait_for_it() {
        let mut a = joined(1000);
        set(&mut a, "A1", "early");
        let m = sent(&mut a, "collab-changed").remove(0);
        let mut b = page();
        host_open(&mut b, &book(), true, false);
        b.host_sync.inbox.push_back(state(0, false, None));
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [], "floor": 0 }));
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        assert!(sent(&mut b, "collab-resync").is_empty(), "no resync before the lease");
        assert_eq!(sent(&mut b, "collab-id-lease").len(), 1);
        assert!(b.session.read_only(), "read-only until the lease");
        b.host_sync.inbox.push_back(ids(100_000));
        b.pump_sync();
        assert!(sent(&mut b, "collab-resync").is_empty());
        assert!(!b.session.read_only() && b.session.active().unwrap().sync_active());
        assert_eq!(shown(&b, "A1"), "early", "the waiting change is taken in once syncing");
        assert_eq!(rev_of(&b), 1);
        set(&mut b, "B1", "late");
        assert_eq!(sent(&mut b, "collab-changed").len(), 1, "b edits and sends once synced");
    }

    /// An apply waiting for the first lease does not hold up a reset and the reopen behind it: it
    /// is dropped, while the one the host forwards after the reopen (the changes since the saved
    /// copy) is kept and waits for the reopened workbook's own lease.
    #[test]
    fn an_apply_waiting_for_the_lease_gives_way_to_a_reset() {
        let mut a = joined(1000);
        set(&mut a, "A1", "early");
        let m = sent(&mut a, "collab-changed").remove(0);
        let mut b = page();
        host_open(&mut b, &book(), true, false);
        b.host_sync.inbox.push_back(state(0, false, None));
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-id-lease").len(), 1);
        // The host's order: the reset, the reopen of the saved copy, then the changes since it.
        b.host_sync.inbox.push_back(state(0, true, None));
        b.open_queue.push_back(crate::HostOpen { sync: true, ..Default::default() });
        b.services.inbox.as_ref().unwrap().lock().unwrap().push(("Book.xlsx".into(), book()));
        b.host_sync.inbox.push_back(json!({ "type": "open", "sync": true }));
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.logic(&egui::Context::default());
        b.pump_sync();
        assert_eq!(b.host_sync.inbox.len(), 1, "only the new apply waits");
        assert!(sent(&mut b, "collab-resync").is_empty());
        assert_eq!(sent(&mut b, "collab-id-lease").len(), 1, "the reopened workbook asks for its lease");
        b.host_sync.inbox.push_back(ids(100_000));
        b.pump_sync();
        assert!(!b.session.read_only() && b.session.active().unwrap().sync_active());
        assert_eq!(shown(&b, "A1"), "early");
        assert_eq!(rev_of(&b), 1, "taken in once, on the saved copy");
    }

    /// A first lease refused for now (`rate`): the applies keep waiting while it is asked again,
    /// and are taken in once it comes.
    #[test]
    fn an_apply_waits_through_a_lease_refused_for_now() {
        let mut a = joined(1000);
        set(&mut a, "A1", "early");
        let m = sent(&mut a, "collab-changed").remove(0);
        let mut b = page();
        host_open(&mut b, &book(), true, false);
        b.host_sync.inbox.push_back(state(0, false, None));
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-id-lease").len(), 1);
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "error": "slow down", "code": "rate" }));
        b.pump_sync();
        assert_eq!(b.host_sync.inbox.len(), 1, "the apply still waits");
        assert!(sent(&mut b, "collab-id-lease").is_empty(), "asked again only after the pause");
        b.host_sync.lease_retry_at = Some(0.0);
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-id-lease").len(), 1, "asked again");
        b.host_sync.inbox.push_back(ids(100_000));
        b.pump_sync();
        assert!(sent(&mut b, "collab-resync").is_empty());
        assert!(!b.session.read_only() && b.session.active().unwrap().sync_active());
        assert_eq!(shown(&b, "A1"), "early");
    }

    /// The first welcome is a reset (the room's log no longer reaches the opened revision): the
    /// host sends the reset, fetches the saved copy, reopens it, then forwards the changes since.
    /// The reset is for the reopened workbook, not the one shown while the copy downloads.
    #[test]
    fn a_first_welcome_that_resets_syncs_the_reopened_copy() {
        let mut a = joined(1000);
        set(&mut a, "B2", "saved");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        let (_, bytes, meta, rev) = a.sync_save().unwrap().unwrap();
        let mut c = page();
        host_open(&mut c, &book(), true, false);
        c.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        c.pump_sync();
        assert!(sent(&mut c, "collab-id-lease").is_empty(), "no lease for the workbook about to go");
        host_open(&mut c, &bytes, true, false);
        c.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [], "floor": 0 }));
        c.pump_sync();
        let ask = sent(&mut c, "collab-id-lease");
        assert_eq!(ask.len(), 1, "the reopened copy asks for its lease");
        c.host_sync.inbox.push_back(ids(ask[0]["minFrom"].as_u64().unwrap() + 50_000));
        c.pump_sync();
        assert!(sent(&mut c, "collab-resync").is_empty());
        assert!(c.session.active().unwrap().sync_active() && !c.session.read_only());
        assert_eq!(shown(&c, "B2"), "saved");
        assert_eq!(rev_of(&c), rev);
    }

    /// The order the browser check recorded for a page joining a room with edits and no saved copy
    /// (eval-grid-015): open, a reset to revision 0 (floor 1), the reopen of the same file, the
    /// change since (rev 1), then the lease. The page syncs, shows the change and takes the next
    /// one; nothing asks for a resync.
    #[test]
    fn a_late_page_reset_to_the_first_revision_takes_the_changes() {
        let mut a = joined(1000);
        set(&mut a, "D2", "Q");
        let q = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &q, true));
        a.pump_sync();
        let mut b = page();
        host_open(&mut b, &book(), true, false);
        let mut reset = state(0, true, None);
        reset["floor"] = json!(1);
        b.host_sync.inbox.push_back(reset);
        b.pump_sync();
        host_open(&mut b, &book(), true, false);
        b.host_sync.inbox.push_back(apply(1, &q, false));
        b.pump_sync();
        let ask = sent(&mut b, "collab-id-lease");
        assert_eq!(ask.len(), 1);
        b.host_sync.inbox.push_back(ids(100_000));
        b.pump_sync();
        assert!(sent(&mut b, "collab-resync").is_empty());
        assert!(b.session.active().unwrap().sync_active() && !b.session.read_only());
        assert_eq!(shown(&b, "D2"), "Q");
        set(&mut a, "E3", "W");
        let w = sent(&mut a, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(apply(2, &w, false));
        b.pump_sync();
        a.host_sync.inbox.push_back(apply(2, &w, true));
        a.pump_sync();
        assert_eq!(shown(&b, "E3"), "W");
        set(&mut b, "F9", "Y");
        let y = sent(&mut b, "collab-changed").remove(0);
        assert_eq!(y["baseRev"], 2);
        a.host_sync.inbox.push_back(apply(3, &y, false));
        a.pump_sync();
        assert_eq!(shown(&a, "F9"), "Y");
        assert!(sent(&mut b, "collab-resync").is_empty());
    }

    /// The others move my place with my row insert when it reaches them, while my selection stays
    /// on the row I put in: once my change is confirmed my place is sent again (it reaches them
    /// after the change, on the same connection), so they draw it where it is.
    #[test]
    fn my_place_is_sent_again_once_my_change_is_confirmed() {
        let mut a = joined(1000);
        a.remote.opened(true);
        assert!(a.cursor_message().is_some());
        a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        a.pump_sync();
        assert!(a.cursor_message().is_none(), "my selection did not move");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        let again = a.cursor_message().expect("sent again after the confirmation");
        assert_eq!(again["pos"]["r1"], 0);
        assert!(a.cursor_message().is_none());
    }

    /// Opened without `cursors`: my confirmed changes send no place (not even a clearing one).
    #[test]
    fn no_place_is_sent_for_my_changes_without_cursors() {
        let mut a = joined(1000);
        assert!(a.cursor_message().is_none());
        set(&mut a, "B2", "x");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        assert!(a.cursor_message().is_none());
    }

    /// The others' places come in line with the changes: a list the server sent before a row
    /// insert is moved by it, one sent after it is taken as it is; a list for the workbook before
    /// an open is dropped. Taken after the frame, the page is asked to draw again.
    #[test]
    fn the_others_places_are_taken_in_order_with_the_changes() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        a.remote.opened(true);
        let list = |r: &str| json!({ "type": "gridcraft:collab-cursors", "cursors": [{ "conn": 7, "user": "b", "name": "B", "color": "#00aa00", "role": "edit", "region": "sheet:0", "pos": { "r1": r.parse::<u32>().unwrap(), "c1": 0, "r2": r.parse::<u32>().unwrap(), "c2": 0 } }] });
        let row = |x: &SheetApp| x.remote.list.iter().map(|c| c.range.start.row).collect::<Vec<_>>();
        b.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        // Before the change: moved by it.
        a.host_sync.inbox.push_back(list("3"));
        a.host_sync.inbox.push_back(apply(1, &m, false));
        a.pump_sync();
        assert_eq!(row(&a), [4]);
        assert!(a.host_sync.take_redraw() && !a.host_sync.take_redraw());
        b.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        b.host_sync.inbox.push_back(apply(1, &m, true));
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        // After the change: as it is; of two waiting, the later one.
        a.host_sync.inbox.push_back(apply(2, &m, false));
        a.host_sync.inbox.push_back(list("9"));
        a.host_sync.inbox.push_back(list("5"));
        a.pump_sync();
        assert_eq!(row(&a), [5]);
        // For the workbook before an open: dropped.
        a.host_sync.inbox.push_back(list("2"));
        host_open(&mut a, &book(), true, false);
        assert!(a.remote.list.is_empty());
    }

    /// The host stopped (its reload failed) between a reset and the reopen that never comes:
    /// the reset is dropped and the workbook stays read-only. The next sync open starts with its
    /// own sync state, not the dropped reset.
    #[test]
    fn a_stop_drops_the_reset_waiting_for_its_reopen() {
        let mut a = joined(1000);
        a.host_sync.inbox.push_back(state(5, true, None));
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-role", "role": "view" }));
        a.pump_sync();
        assert!(a.host_sync.reset_pending.is_none());
        assert!(a.session.read_only());
        host_open(&mut a, &book(), true, false);
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "no lease for a reset that was dropped");
        a.host_sync.inbox.push_back(state(0, false, None));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-id-lease").len(), 1);
        a.host_sync.inbox.push_back(ids(200_000));
        a.pump_sync();
        assert!(a.session.active().unwrap().sync_active() && !a.session.read_only());
        assert_eq!(rev_of(&a), 0);
    }

    /// A view-only member joining late: its welcome's role (`view`) comes after the reopen (the
    /// host queues it behind `reload`), so the reset is not dropped and the reopened copy syncs.
    #[test]
    fn a_view_role_after_the_reopen_keeps_the_reset() {
        let mut a = page();
        host_open(&mut a, &book(), true, true);
        a.host_sync.inbox.push_back(state(0, true, None));
        a.pump_sync();
        host_open(&mut a, &book(), true, true);
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-role", "role": "view" }));
        a.pump_sync();
        assert!(a.session.active().unwrap().sync_active() && a.session.read_only());
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "a viewer asks for no ids");
    }

    /// The first lease turned down for good: syncing starts without ids (read-only), and the changes
    /// that waited for it are taken in.
    #[test]
    fn an_apply_waiting_for_a_lease_turned_down_is_taken_in() {
        let mut a = joined(1000);
        set(&mut a, "A1", "early");
        let m = sent(&mut a, "collab-changed").remove(0);
        let mut b = page();
        host_open(&mut b, &book(), true, false);
        b.host_sync.inbox.push_back(state(0, false, None));
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "error": "no", "code": "exhausted" }));
        b.pump_sync();
        assert!(b.host_sync.inbox.is_empty());
        assert!(sent(&mut b, "collab-resync").is_empty());
        assert!(b.session.read_only() && b.session.active().unwrap().sync_active());
        assert_eq!(shown(&b, "A1"), "early");
    }

    /// `collab-apply` messages waiting together are taken in with one engine call (their changes in
    /// order, the last floor); one waiting for picture bytes stays a message of its own.
    #[test]
    fn waiting_changes_are_taken_in_together() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        let mut msgs = Vec::new();
        for (k, cell) in ["A1", "A2", "A3"].into_iter().enumerate() {
            set(&mut a, cell, &format!("{k}"));
            let m = sent(&mut a, "collab-changed").remove(0);
            a.host_sync.inbox.push_back(apply(k as u64 + 1, &m, true));
            a.pump_sync();
            let mut x = apply(k as u64 + 1, &m, false);
            x["floor"] = json!(k);
            msgs.push(x);
        }
        let mut blob = msgs[2].clone();
        blob["changes"][0]["data"]["blobs"] = json!(["0".repeat(64)]);
        b.host_sync.inbox.extend([msgs[1].clone(), msgs[2].clone(), blob]);
        let mut first = msgs[0].clone();
        b.join_applies(&mut first);
        assert_eq!(first["changes"].as_array().map(Vec::len), Some(3), "the next two joined");
        assert_eq!(first["floor"], 2, "the last floor");
        assert_eq!(b.host_sync.inbox.len(), 1, "the one waiting for bytes did not join");
        b.host_sync.inbox.clear();
        b.host_sync.inbox.extend(msgs);
        b.pump_sync();
        assert_eq!((shown(&b, "A1"), shown(&b, "A2"), shown(&b, "A3")), ("0".into(), "1".into(), "2".into()));
        assert_eq!(rev_of(&b), 3);
        assert!(b.host_sync.inbox.is_empty());
    }

    /// Messages after an open wait for that file; an open without `sync` turns syncing off.
    #[test]
    fn messages_wait_for_their_open_and_a_plain_open_is_not_synced() {
        let mut a = page();
        a.host_sync.inbox.push_back(json!({ "type": "open", "sync": true }));
        a.host_sync.inbox.push_back(state(0, false, None));
        a.pump_sync();
        assert_eq!(a.host_sync.inbox.len(), 2, "the open has not happened yet");
        a.host_sync.inbox.clear();
        host_open(&mut a, &book(), true, false);
        a.host_sync.inbox.push_back(state(0, false, None));
        a.pump_sync();
        assert!(a.host_sync.on());
        host_open(&mut a, &book(), false, false);
        assert!(!a.host_sync.on());
        a.host_sync.inbox.push_back(ids(1000));
        a.pump_sync();
        set(&mut a, "A1", "x");
        assert!(sent(&mut a, "collab-changed").is_empty(), "nothing is synced");
    }

    /// The rewrite marker (`ops: []`, `rewrite: true`) only moves the revision on.
    #[test]
    fn the_rewrite_marker_only_moves_the_revision() {
        let mut a = joined(1000);
        set(&mut a, "A1", "1");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        let before = a.session.active().unwrap().wb.clone();
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": 2, "baseRev": 1, "data": { "ops": [], "rewrite": true } }] }));
        a.pump_sync();
        assert_eq!(rev_of(&a), 2);
        assert_eq!(*a.session.active().unwrap().wb, *before, "the workbook is as it was");
        assert!(sent(&mut a, "collab-resync").is_empty());
    }

    /// A change with an op this page cannot read (a number past u32, a kind it does not know)
    /// catches up once from the saved copy; read so again after that, it is taken in with no ops,
    /// as one that fails the checks (no catching up again and again). Ops that are no list or none
    /// are taken in so at once. The revision moves on and the next change is taken in.
    #[test]
    fn a_change_that_cannot_be_read_is_taken_with_no_ops() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        let send = |x: &mut SheetApp, rev: u64, ops: Json| {
            x.host_sync
                .inbox
                .push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": rev, "baseRev": rev - 1, "data": { "ops": ops } }] }));
            x.pump_sync();
        };
        // Ops of the right form that do not read: the page catches up once.
        let unread = json!([{ "k": "Cells", "s": 1, "items": [[4_294_967_296u64, 0, null]] }]);
        send(&mut a, 1, unread.clone());
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        assert_eq!(rev_of(&a), 0);
        let (_, bytes, meta, rev) = b.sync_save().unwrap().unwrap();
        a.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        a.pump_sync();
        host_open(&mut a, &bytes, true, false);
        a.host_sync.inbox.push_back(ids(200_000));
        a.pump_sync();
        assert!(a.session.active().unwrap().sync_active());
        // The same change after that is taken in with none (no catching up again and again).
        send(&mut a, 1, unread);
        assert_eq!(rev_of(&a), 1);
        // No list, or none (nested too deep: see the web gate): taken in with none at once.
        for (rev, ops) in [(2, json!("no list")), (3, Json::Null)] {
            send(&mut a, rev, ops);
            assert_eq!(rev_of(&a), rev);
        }
        assert!(sent(&mut a, "collab-resync").is_empty());
        set(&mut b, "B1", "theirs");
        let theirs = sent(&mut b, "collab-changed").remove(0);
        let mut next = apply(4, &theirs, false);
        next["changes"][0]["baseRev"] = json!(3);
        a.host_sync.inbox.push_back(next);
        a.pump_sync();
        assert_eq!(rev_of(&a), 4);
        assert_eq!(shown(&a, "B1"), "theirs");
        // Another change that does not read catches up again.
        send(&mut a, 5, json!([{ "k": "Nothing" }]));
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        assert_eq!(rev_of(&a), 4);
    }

    /// Only what looks like a picture's hash is asked for: anything else names no bytes.
    #[test]
    fn only_picture_hashes_are_asked_for() {
        let mut a = joined(1000);
        let good = "ab".repeat(32);
        let blobs = json!(["x", "../etc", "AB".repeat(32), "a".repeat(65), good]);
        a.host_sync
            .inbox
            .push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": 1, "baseRev": 0, "data": { "ops": [], "blobs": blobs } }] }));
        a.pump_sync();
        let asked: Vec<Json> = sent(&mut a, "collab-need-blob").into_iter().map(|m| m["hash"].clone()).collect();
        assert_eq!(asked, vec![json!(good)]);
    }

    /// A batch refused as `stale` goes out again at once from the current revision, with no
    /// resync; both pages end the same. Refused so again at the same revision, the page resyncs.
    #[test]
    fn a_stale_batch_is_sent_again_and_a_second_stale_resyncs() {
        let (mut a, mut b) = (joined(1000), joined(100_000));
        set(&mut a, "A1", "mine");
        let first = sent(&mut a, "collab-changed").remove(0);
        assert_eq!(first["baseRev"], 0);
        set(&mut b, "B1", "theirs");
        let theirs = sent(&mut b, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &theirs, false));
        b.host_sync.inbox.push_back(apply(1, &theirs, true));
        a.host_sync.inbox.push_back(stale(&first));
        a.pump_sync();
        b.pump_sync();
        assert!(sent(&mut a, "collab-resync").is_empty(), "a stale refusal does not resync");
        let again = sent(&mut a, "collab-changed").remove(0);
        assert_eq!(again["baseRev"], 1, "from the revision the page has now");
        assert!(again["seq"].as_u64() > first["seq"].as_u64(), "as a new batch");
        // A late refusal naming the old batch does nothing.
        a.host_sync.inbox.push_back(stale(&first));
        a.pump_sync();
        assert!(sent(&mut a, "collab-changed").is_empty() && sent(&mut a, "collab-resync").is_empty());
        a.host_sync.inbox.push_back(apply(2, &again, true));
        b.host_sync.inbox.push_back(apply(2, &again, false));
        a.pump_sync();
        b.pump_sync();
        for x in [&a, &b] {
            assert_eq!((shown(x, "A1"), shown(x, "B1")), ("mine".to_string(), "theirs".to_string()));
            assert_eq!(x.session.active().unwrap().sync_pending(), 0);
        }
        // Two refusals at one revision: the second resyncs and nothing more goes out.
        set(&mut a, "C1", "more");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(stale(&m));
        a.pump_sync();
        let m2 = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(stale(&m2));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        assert!(sent(&mut a, "collab-changed").is_empty());
        assert_eq!(shown(&a, "C1"), "more", "the edit stays for the reset");
    }

    /// The saved copy is the confirmed workbook with its values, and names its revision and meta.
    /// The server's snapshot leaves the unsaved-changes state; the user's save counts as saved.
    #[test]
    fn saved_copies_hold_the_confirmed_workbook_and_only_the_users_save_counts() {
        let mut a = joined(1000);
        a.run("cell.set", json!({ "cell": "A1", "input": "2" })).unwrap();
        set(&mut a, "A2", "=A1*21");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        set(&mut a, "A3", "unconfirmed");
        assert!(a.session.active().unwrap().is_dirty());
        let (name, bytes, meta, rev) = a.sync_save().expect("syncing").expect("a snapshot");
        assert_eq!((name.as_str(), rev), ("Book.xlsx", 1));
        assert!(meta.is_object() && meta.get("sheets").is_some(), "{meta}");
        assert!(a.session.active().unwrap().is_dirty(), "the server's snapshot is no save");
        let (wb, _) = gridcraft_engine::io::open_bytes(&name, &bytes).unwrap();
        let text = |c: &str| gridcraft_engine::display::cell_text(&wb, &wb.sheets[0], CellRef::parse(c).unwrap());
        assert_eq!(text("A2"), "42", "formulas carry their values");
        assert_eq!(text("A3"), "", "only confirmed edits are saved");
        a.sync_save().expect("syncing").expect("a save");
        assert!(a.session.active().unwrap().is_dirty(), "counted as saved by the bridge once handed over");
    }

    /// The host's `local` copy (when simultaneous editing stopped) is the workbook as shown, my
    /// unconfirmed edits included, and it leaves the unsaved-changes state alone.
    #[test]
    fn the_local_copy_holds_the_unconfirmed_edits() {
        let mut a = joined(1000);
        set(&mut a, "A1", "confirmed");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        set(&mut a, "A2", "unconfirmed");
        let (name, bytes) = a.xlsx_bytes_with_pending_edit().expect("a workbook").expect("its bytes");
        assert!(a.session.active().unwrap().is_dirty(), "a local copy is no save");
        let (wb, _) = gridcraft_engine::io::open_bytes(&name, &bytes).unwrap();
        let text = |c: &str| gridcraft_engine::display::cell_text(&wb, &wb.sheets[0], CellRef::parse(c).unwrap());
        assert_eq!((text("A1").as_str(), text("A2").as_str()), ("confirmed", "unconfirmed"));
        let (_, confirmed, _, _) = a.sync_save().unwrap().unwrap();
        let (wb, _) = gridcraft_engine::io::open_bytes(&name, &confirmed).unwrap();
        assert_eq!(gridcraft_engine::display::cell_text(&wb, &wb.sheets[0], CellRef::parse("A2").unwrap()), "", "the confirmed copy has not got it");
    }

    /// A page that opens the saved copy midway joins with its meta and keeps up with the others.
    #[test]
    fn a_late_page_joins_from_the_saved_copy() {
        let mut a = joined(1000);
        a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        set(&mut a, "B2", "first");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        let (_, bytes, meta, rev) = a.sync_save().unwrap().unwrap();
        let mut c = page();
        host_open(&mut c, &bytes, true, false);
        c.host_sync.inbox.push_back(state(rev, false, Some(&meta)));
        c.pump_sync();
        let ask = sent(&mut c, "collab-id-lease").remove(0);
        c.host_sync.inbox.push_back(ids(ask["minFrom"].as_u64().unwrap() + 50_000));
        c.pump_sync();
        assert!(c.session.active().unwrap().sync_active() && !c.session.read_only());
        assert_eq!(shown(&c, "B2"), "first");
        set(&mut a, "B3", "second");
        let m = sent(&mut a, "collab-changed").remove(0);
        c.host_sync.inbox.push_back(apply(2, &m, false));
        c.pump_sync();
        a.host_sync.inbox.push_back(apply(2, &m, true));
        assert_eq!(shown(&c, "B3"), "second");
        set(&mut c, "B4", "late");
        let m = sent(&mut c, "collab-changed").remove(0);
        assert_eq!(m["baseRev"], 2);
        a.host_sync.inbox.push_back(apply(3, &m, false));
        a.pump_sync();
        assert_eq!(shown(&a, "B4"), "late");
    }

    /// Leases: asked for under a quarter left; a grant at or below the ids in use is asked for
    /// again; a temporary refusal is asked again once after a pause; a permanent one says why and,
    /// once few ids are left, leaves the workbook read-only until ids come after all.
    #[test]
    fn id_leases_and_refusals() {
        let mut a = page();
        host_open(&mut a, &book(), true, false);
        a.host_sync.inbox.push_back(state(0, false, None));
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 1000, "count": 300 }));
        a.pump_sync();
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 2, "the first lease, then at once another: under a quarter left");
        assert_eq!(ask[1]["minFrom"], 1299, "above every id granted");
        a.host_sync.inbox.push_back(ids(10));
        a.pump_sync();
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 1, "a grant below the ids in use is asked for again");
        assert_eq!(a.session.active().unwrap().sync_ids_left(), 300, "and not taken");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "code": "rate", "error": "slow down" }));
        a.pump_sync();
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "not at once");
        a.host_sync.lease_retry_at = Some(0.0);
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-id-lease").len(), 1, "asked again after the pause");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "code": "user-cap", "error": "cap" }));
        a.pump_sync();
        assert!(a.notice.as_ref().is_some_and(|n| n.text.contains("your share")), "{:?}", a.notice);
        assert!(!a.session.read_only(), "ids are left: editing goes on");
        while !a.session.read_only() {
            a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
            a.pump_sync();
        }
        assert!(a.session.active().unwrap().sync_ids_left() < STARVED, "read-only once few ids are left");
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "no more asking");
        a.host_sync.inbox.push_back(ids(900_000));
        a.pump_sync();
        assert!(!a.session.read_only(), "ids after all: editing goes on");
    }

    /// A command that needs more ids than a lease holds is turned down, and the page asks for as
    /// many as it needed (more than once when the server gives fewer); then it goes (review 12-07
    /// security S1).
    #[test]
    fn a_command_needing_more_ids_than_a_lease_gets_them() {
        let mut a = page();
        host_open(&mut a, &book(), true, false);
        a.host_sync.inbox.push_back(state(0, false, None));
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 1000, "count": 300 }));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-id-lease").len(), 2, "the first, then another (under a quarter left)");
        let left = |a: &SheetApp| a.session.active().unwrap().sync_ids_left();
        let merge = json!({ "range": "A1:B12000" });
        assert!(a.run("home.mergeAcross", merge.clone()).is_err(), "more than are leased");
        let wanted = a.session.active().unwrap().sync_ids_wanted();
        assert!(wanted > 2 * LEASE, "{wanted}");
        // Tried again before the ids come, and no answer for a while: the one ask stands, no other.
        assert!(a.run("home.mergeAcross", merge.clone()).is_err());
        assert_eq!(a.session.active().unwrap().sync_ids_wanted(), wanted, "the same shortfall, not twice");
        for _ in 0..5 {
            a.pump_sync();
        }
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "waits for the answer");
        // The lease asked for before comes: a lease, fewer than wanted; the rest is asked for.
        let before = left(&a);
        a.host_sync.inbox.push_back(ids(900_000));
        a.pump_sync();
        assert_eq!(left(&a), before + LEASE, "the ranges add up");
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 1);
        assert_eq!(ask[0]["n"], wanted - LEASE + LEASE / 4);
        // The server gives fewer again (its cap): the rest is asked for once more.
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 1_000_000, "count": 5000 }));
        a.pump_sync();
        assert_eq!(left(&a), before + LEASE + 5000);
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 1);
        // (A lease at least.)
        let n = (wanted - LEASE - 5000 + LEASE / 4).max(LEASE);
        assert_eq!(ask[0]["n"], n);
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 2_000_000, "count": n }));
        a.pump_sync();
        assert_eq!(a.session.active().unwrap().sync_ids_wanted(), 0);
        assert!(left(&a) >= wanted + LEASE / 4);
        a.run("home.mergeAcross", merge).expect("enough ids now");
        assert!(sent(&mut a, "collab-id-lease").is_empty(), "a quarter of a lease is left over");
    }

    /// The first lease refused for now (`rate`, as after a reset when every page asks at once):
    /// asked again after the pause, again and again, read-only meanwhile, editing once it comes
    /// (review 12-04 core B C1, W1).
    #[test]
    fn a_first_lease_refused_for_now_is_asked_again_until_it_comes() {
        let rate = json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "code": "rate", "error": "slow down" });
        let mut a = page();
        host_open(&mut a, &book(), true, false);
        a.host_sync.inbox.push_back(state(0, false, None));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-id-lease").len(), 1);
        for _ in 0..3 {
            a.host_sync.inbox.push_back(rate.clone());
            a.pump_sync();
            assert!(sent(&mut a, "collab-id-lease").is_empty(), "not at once");
            assert!(a.session.read_only() && a.host_sync.lease_denied.is_none());
            a.host_sync.lease_retry_at = Some(0.0);
            a.pump_sync();
            assert_eq!(sent(&mut a, "collab-id-lease").len(), 1, "asked again after the pause");
        }
        a.host_sync.inbox.push_back(ids(1000));
        a.pump_sync();
        assert!(a.session.active().unwrap().sync_active() && !a.session.read_only(), "editing once the ids come");
    }

    /// Few ids left while a refusal that may pass waits out its pause: read-only until ids come,
    /// so no id past the lease is handed out (review 12-04 core B W2).
    #[test]
    fn few_ids_left_while_waiting_out_a_refusal_is_read_only() {
        let mut a = joined(1000);
        while a.session.active().unwrap().sync_ids_left() >= STARVED {
            a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        }
        a.pump_sync();
        sent(&mut a, "collab-id-lease");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "code": "store", "error": "busy" }));
        a.pump_sync();
        assert!(a.session.read_only(), "waiting for ids with few left");
        a.host_sync.lease_retry_at = Some(0.0);
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-id-lease").len(), 1);
        a.host_sync.inbox.push_back(ids(900_000));
        a.pump_sync();
        assert!(!a.session.read_only());
    }

    /// An edit larger than a batch goes in several, each within the cap; a batch refused as
    /// `invalid`/`limit` goes again after a pause in batches half its size, a single op refused
    /// again is turned down and the page resyncs (no loop); my batch ordered lets batches grow
    /// back (review 12-04 core B C2).
    #[test]
    fn a_refused_batch_goes_again_in_smaller_batches() {
        let reject = |m: &Json, reason: &str| json!({ "type": "gridcraft:collab-reject", "seq": m["seq"], "region": "doc", "reason": reason });
        let mut a = joined(1000);
        a.run("home.rowHeight", json!({ "rows": "1:1500", "height": 30 })).unwrap();
        a.pump_sync();
        let first = sent(&mut a, "collab-changed").remove(0);
        assert_eq!(first["data"]["ops"].as_array().unwrap().len(), MAX_BATCH_OPS, "one command, cut at the cap");
        a.host_sync.inbox.push_back(apply(1, &first, true));
        a.pump_sync();
        let rest = sent(&mut a, "collab-changed").remove(0);
        assert_eq!(rest["data"]["ops"].as_array().unwrap().len(), 500, "the rest once the first is ordered");
        a.host_sync.inbox.push_back(apply(2, &rest, true));
        a.pump_sync();
        a.run("home.rowHeight", json!({ "rows": "1:6", "height": 50 })).unwrap();
        a.pump_sync();
        let mut m = sent(&mut a, "collab-changed").remove(0);
        let total = m["data"]["ops"].as_array().unwrap().len();
        let mut sizes = vec![];
        for round in 0.. {
            assert!(round <= 4, "never turned down: {sizes:?}");
            a.host_sync.inbox.push_back(reject(&m, if round % 2 == 0 { "limit" } else { "invalid" }));
            a.pump_sync();
            if !sent(&mut a, "collab-resync").is_empty() {
                break;
            }
            assert!(a.toast.as_ref().is_some_and(|t| t.0.contains("too large") || t.0.contains("shared")), "{:?}", a.toast);
            assert!(sent(&mut a, "collab-changed").is_empty(), "not at once");
            a.host_sync.inbox.push_back(reject(&m, "invalid"));
            a.host_sync.hold_until = Some(0.0);
            a.pump_sync();
            m = sent(&mut a, "collab-changed").pop().expect("sent again after the pause");
            sizes.push(m["data"]["ops"].as_array().unwrap().len());
        }
        assert!(sizes[0] <= total / 2 && sizes.last() == Some(&1), "{total} -> {sizes:?}");
        assert!(a.host_sync.turned_down.is_some(), "the single op is not laid again after the reset");
        let mut b = joined(5000);
        b.run("home.rowHeight", json!({ "rows": "1:4", "height": 50 })).unwrap();
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(reject(&m, "limit"));
        b.pump_sync();
        assert_eq!(b.host_sync.ops_cap, Some(m["data"]["ops"].as_array().unwrap().len() / 2));
        b.host_sync.hold_until = Some(0.0);
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(apply(1, &m, true));
        b.pump_sync();
        // The rest of the command goes at the size that passed, then the cap is lifted.
        let cap = b.host_sync.ops_cap;
        assert_eq!(cap, Some(m["data"]["ops"].as_array().unwrap().len()), "kept while the rest waits");
        let m = sent(&mut b, "collab-changed").remove(0);
        assert!(m["data"]["ops"].as_array().unwrap().len() <= cap.unwrap());
        b.host_sync.inbox.push_back(apply(2, &m, true));
        b.pump_sync();
        assert!(sent(&mut b, "collab-changed").is_empty());
        assert_eq!(b.host_sync.ops_cap, None);
    }

    /// A view-only page joins without ids (the server gives it none) and takes the others' edits.
    #[test]
    fn a_view_only_page_syncs_without_ids() {
        let mut a = joined(1000);
        let mut v = page();
        host_open(&mut v, &book(), true, true);
        v.host_sync.inbox.push_back(state(0, false, None));
        v.pump_sync();
        assert!(sent(&mut v, "collab-id-lease").is_empty());
        assert!(v.session.active().unwrap().sync_active() && v.session.read_only());
        set(&mut a, "A1", "seen");
        let m = sent(&mut a, "collab-changed").remove(0);
        v.host_sync.inbox.push_back(apply(1, &m, false));
        v.pump_sync();
        assert_eq!(shown(&v, "A1"), "seen");
        assert!(v.host_sync.outbox.is_empty());
        let (_, _, _, rev) = v.sync_save().unwrap().unwrap();
        assert_eq!(rev, 1);
    }

    /// A big picture goes out on the blob channel before the change naming it; a page without the
    /// bytes asks for them and takes the change once they come.
    #[test]
    fn big_pictures_travel_on_the_blob_channel() {
        let (mut a, mut b) = (joined(1000), joined(100_000));
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.resize(BLOB_INLINE_MAX + 10, 7);
        let b64 = gridcraft_engine::io::base64_encode(&png);
        a.run("insert.picture", json!({ "base64": b64, "at": "C3" })).unwrap();
        a.pump_sync();
        let types: Vec<String> = a.host_sync.outbox.iter().map(|m| m["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(types, ["gridcraft:collab-blob-out", "gridcraft:collab-changed"], "the bytes go first");
        let up = sent(&mut a, "collab-blob-out").remove(0);
        let m = sent(&mut a, "collab-changed").remove(0);
        let hash = sha256_hex(&png);
        assert_eq!(up["hash"], hash.as_str());
        assert_eq!(m["data"]["blobs"], json!([hash]));
        assert!(!m["data"]["ops"].to_string().contains(&b64[..64]), "the change does not carry the bytes");
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        assert_eq!(sent(&mut b, "collab-need-blob"), [json!({ "type": "gridcraft:collab-need-blob", "hash": hash })]);
        assert_eq!(rev_of(&b), 0, "the change waits for the bytes");
        b.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-blob", "hash": hash, "b64": up["b64"] }));
        b.pump_sync();
        assert_eq!(rev_of(&b), 1);
        let img = &b.session.active().unwrap().wb.sheets[0].images;
        assert_eq!(img.len(), 1);
        assert_eq!(img[0].data, png, "the picture has its bytes");
        // Refused for a picture the server lost: it goes up again, then the change.
        a.host_sync.inbox.push_back(apply(1, &m, true));
        let m2 = {
            a.run("insert.picture", json!({ "base64": b64, "at": "E5" })).unwrap();
            a.pump_sync();
            sent(&mut a, "collab-changed").remove(0)
        };
        assert!(sent(&mut a, "collab-blob-out").is_empty(), "already up");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-reject", "seq": m2["seq"], "reason": "missing-blob", "hashes": [hash] }));
        a.pump_sync();
        let types: Vec<String> = a.host_sync.outbox.iter().map(|m| m["type"].as_str().unwrap().to_string()).collect();
        assert_eq!(types, ["gridcraft:collab-blob-out", "gridcraft:collab-changed"]);
    }

    /// Out of step: one `collab-resync`, nothing applied or sent until the reset; the reset is for
    /// the workbook the host reopens, which joins at the reset's revision with a new lease.
    #[test]
    fn a_resync_waits_for_the_reset_and_the_reload_joins_again() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut b, "D4", "server");
        let theirs = sent(&mut b, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(apply(1, &theirs, true));
        b.pump_sync();
        set(&mut a, "A1", "mine");
        sent(&mut a, "collab-changed");
        // Revision 5 with nothing before it.
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": 5, "baseRev": 4, "data": { "v": 1, "ops": [] } }] }));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        a.host_sync.inbox.push_back(apply(1, &theirs, false));
        set(&mut a, "A2", "typed meanwhile");
        assert!(sent(&mut a, "collab-changed").is_empty() && sent(&mut a, "collab-resync").is_empty(), "nothing goes out");
        assert_eq!(shown(&a, "A2"), "typed meanwhile", "typing goes on");
        let (_, bytes, meta, rev) = b.sync_save().unwrap().unwrap();
        a.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        a.pump_sync();
        assert!(a.host_sync.reset_pending.is_some(), "the reset waits for the reload");
        host_open(&mut a, &bytes, true, false);
        let ask = sent(&mut a, "collab-id-lease");
        assert_eq!(ask.len(), 1, "the reloaded workbook asks for its lease");
        a.host_sync.inbox.push_back(ids(200_000));
        a.pump_sync();
        assert_eq!(a.session.documents().len(), 1, "the reload replaced the workbook");
        assert!(a.session.active().unwrap().sync_active() && !a.session.read_only());
        assert_eq!((rev_of(&a), shown(&a, "D4")), (1, "server".to_string()));
        set(&mut a, "E5", "after");
        assert_eq!(sent(&mut a, "collab-changed").remove(0)["baseRev"], 1);
    }

    /// The edits the server had not confirmed are laid on the reloaded workbook where their rows
    /// went (a row the others put in on top moves them down) and sent; an edit on a row the others
    /// deleted is lost and counted.
    #[test]
    fn a_reset_lays_the_unconfirmed_edits_on_the_reloaded_workbook() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut a, "A1", "mine");
        set(&mut a, "A3", "on a deleted row");
        // Out of step (revision 5 with nothing before it).
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [{ "rev": 5, "baseRev": 4, "data": { "v": 1, "ops": [] } }] }));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        sent(&mut a, "collab-changed");
        b.run("home.deleteRows", json!({ "rows": "3:3" })).unwrap();
        b.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        b.pump_sync();
        let theirs = sent(&mut b, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(apply(1, &theirs, true));
        b.pump_sync();
        let (_, bytes, meta, rev) = b.sync_save().unwrap().unwrap();
        a.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        host_open(&mut a, &bytes, true, false);
        a.host_sync.inbox.push_back(ids(200_000));
        a.pump_sync();
        assert_eq!((shown(&a, "A1"), shown(&a, "A2")), (String::new(), "mine".to_string()));
        let out = sent(&mut a, "collab-changed");
        assert_eq!((out.len(), out[0]["baseRev"].as_u64()), (1, Some(1)), "sent on the saved copy's revision");
        let toast = a.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains('1'), "one edit lost: {toast}");
        // The others get it where it belongs.
        b.host_sync.inbox.push_back(apply(2, &out[0], false));
        b.pump_sync();
        assert_eq!(shown(&b, "A2"), "mine");
    }

    /// A batch the server turned down (not as stale) is not laid again after the reset (it would
    /// be turned down again, and the page would resync in a loop); the edits after it are, and my
    /// undo steps of those stay while the turned-down one's go.
    #[test]
    fn a_turned_down_batch_is_not_laid_again_after_the_reset() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut a, "A1", "turned down");
        let first = sent(&mut a, "collab-changed").remove(0);
        set(&mut a, "B2", "after it");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-reject", "seq": first["seq"], "region": "doc", "reason": "invalid" }));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        let (_, bytes, meta, rev) = b.sync_save().unwrap().unwrap();
        a.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        host_open(&mut a, &bytes, true, false);
        a.host_sync.inbox.push_back(ids(200_000));
        a.pump_sync();
        assert_eq!((shown(&a, "A1"), shown(&a, "B2")), (String::new(), "after it".to_string()));
        let out = sent(&mut a, "collab-changed");
        assert_eq!(out.len(), 1);
        assert!(!out[0]["data"].to_string().contains("turned down"), "the turned-down edit does not go out again");
        let toast = a.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert_eq!(toast, "1 edit(s) not yet confirmed by the server could not be kept.", "the turned-down edit is told");
        // Confirmed this time: no resync follows.
        a.host_sync.inbox.push_back(apply(rev + 1, &out[0], true));
        a.pump_sync();
        assert!(sent(&mut a, "collab-resync").is_empty() && a.host_sync.ready);
        // The step of the edit kept takes it back; none is left for the turned-down one.
        a.run("edit.undo", json!({})).unwrap();
        assert_eq!(shown(&a, "B2"), "");
        assert!(!crate::ribbon::undo_redo_enabled(&a.session).0, "no step left for the turned-down edit");
    }

    /// Reloaded view-only, the page cannot send the edits it held: they are counted, not laid.
    #[test]
    fn a_reset_onto_a_view_only_reload_counts_the_unconfirmed_edits() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut a, "A1", "mine");
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-reject", "seq": 1, "region": "doc", "reason": "invalid" }));
        a.pump_sync();
        sent(&mut a, "collab-changed");
        let (_, bytes, meta, rev) = b.sync_save().unwrap().unwrap();
        a.host_sync.inbox.push_back(state(rev, true, Some(&meta)));
        host_open(&mut a, &bytes, true, true);
        assert_eq!(shown(&a, "A1"), "");
        assert!(a.session.active().is_some_and(|d| !d.is_dirty() && d.sync_pending() == 0));
        assert!(sent(&mut a, "collab-changed").is_empty());
        let toast = a.toast.as_ref().map(|t| t.0.clone()).unwrap_or_default();
        assert!(toast.contains('1'), "{toast}");
    }

    /// My selection and the others' places move with the rows and columns the edits put in or
    /// delete, as word's carets move with text: a range below a row put in goes down, one on deleted rows shrinks
    /// to the row after them, one on a deleted sheet is dropped.
    #[test]
    fn the_others_places_follow_line_edits() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        let at = |sheet: usize, r: &str| crate::remote_cursors::RemoteCursor {
            conn: sheet as u64,
            name: "Kim".into(),
            color: [1, 2, 3],
            view: false,
            sheet,
            range: gridcraft_engine::core::RangeRef::parse(r).unwrap(),
            typing: None,
            lines: None,
        };
        b.run("home.insertSheet", json!({})).unwrap();
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, false));
        a.pump_sync();
        b.host_sync.inbox.push_back(apply(1, &m, true));
        b.pump_sync();
        for x in [&mut a, &mut b] {
            std::sync::Arc::make_mut(&mut x.session.active_mut().unwrap().wb).active_sheet = 0;
        }
        a.remote.list = vec![at(0, "B3:C4"), at(0, "A6:A7"), at(1, "A1")];
        a.session.active_mut().unwrap().selection = gridcraft_engine::selection::Selection::at(CellRef::parse("D3").unwrap());
        b.run("home.insertRows", json!({ "rows": "1:2" })).unwrap();
        b.run("home.insertColumns", json!({ "cols": "A:A" })).unwrap();
        b.run("home.deleteRows", json!({ "rows": "8:9" })).unwrap();
        b.run("home.deleteSheet", json!({ "sheet": 1 })).unwrap();
        b.pump_sync();
        let m = sent(&mut b, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(2, &m, false));
        a.pump_sync();
        let places: Vec<String> = a.remote.list.iter().map(|c| format!("{}:{}", c.sheet, c.range.a1())).collect();
        assert_eq!(places, ["0:C5:D6", "0:B8"]);
        // Mine too.
        assert_eq!(a.session.active().unwrap().selection.a1(), "E5");
    }

    /// The others' change on its way to `a`, as the host forwards it.
    fn from_b(a: &mut SheetApp, b: &mut SheetApp, rev: u64, command: &str, params: Json) {
        b.run(command, params).unwrap();
        b.pump_sync();
        let m = sent(b, "collab-changed").remove(0);
        b.host_sync.inbox.push_back(apply(rev, &m, true));
        b.pump_sync();
        a.host_sync.inbox.push_back(apply(rev, &m, false));
        a.pump_sync();
    }

    fn select(x: &mut SheetApp, cell: &str) {
        x.session.active_mut().unwrap().selection = gridcraft_engine::selection::Selection::at(CellRef::parse(cell).unwrap());
    }

    /// Editing a merged cell (selected at D20 of D17:D20, as in the issue) sends the whole merge
    /// with what is typed, on each change; Esc and Enter send the place without it. The text is
    /// not an edit: only Enter sends one.
    #[test]
    fn what_i_type_goes_with_my_place_over_the_whole_merge() {
        let mut a = joined(1000);
        a.remote.opened(true);
        a.run("home.mergeCells", json!({ "range": "D17:D20" })).unwrap();
        a.pump_sync();
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        a.pump_sync();
        select(&mut a, "D20");
        a.cursor_message();
        a.host_sync.outbox.clear();
        a.begin_edit(Some("가".into()), false);
        let m = a.cursor_message().expect("typing is sent");
        assert_eq!(m["pos"], json!({ "r1": 16, "c1": 3, "r2": 19, "c2": 3, "text": "가", "lr": 0 }));
        assert!(a.cursor_message().is_none());
        a.editor.as_mut().unwrap().text.push('나');
        assert_eq!(a.cursor_message().expect("a change")["pos"]["text"], "가나");
        a.pump_sync();
        assert!(sent(&mut a, "collab-changed").is_empty(), "what is typed is no edit");
        a.cancel_edit();
        let m = a.cursor_message().expect("Esc clears it");
        assert!(m["pos"].get("text").is_none());
        a.begin_edit(Some("x".into()), false);
        assert!(a.cursor_message().is_some());
        assert!(a.commit_edit(0, 0, false, false));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-changed").len(), 1, "Enter sends the edit");
        let m = a.cursor_message().expect("Enter clears it");
        assert!(m["pos"].get("text").is_none());
    }

    /// Opened without `cursors`: nothing typed is sent.
    #[test]
    fn nothing_typed_is_sent_without_cursors() {
        let mut a = joined(1000);
        a.begin_edit(Some("x".into()), false);
        assert!(a.cursor_message().is_none());
    }

    fn typing_at(r: &str, text: &str) -> crate::remote_cursors::RemoteCursor {
        crate::remote_cursors::RemoteCursor {
            conn: 7,
            name: "Kim".into(),
            color: [1, 2, 3],
            view: false,
            sheet: 0,
            range: gridcraft_engine::core::RangeRef::parse(r).unwrap(),
            typing: Some(text.into()),
            lines: None,
        }
    }

    /// The other's preview moves with the rows put in above it, and is dropped (the place stays)
    /// when its row is deleted: the cell it was for is gone.
    #[test]
    fn the_others_preview_follows_line_edits_and_goes_with_its_row() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        a.remote.opened(true);
        a.remote.list = vec![typing_at("B3", "x")];
        from_b(&mut a, &mut b, 1, "home.insertRows", json!({ "rows": "1:2" }));
        assert_eq!(a.remote.list[0].range.a1(), "B5");
        assert_eq!(a.remote.list[0].typing.as_deref(), Some("x"));
        from_b(&mut a, &mut b, 2, "home.deleteRows", json!({ "rows": "5:5" }));
        assert_eq!(a.remote.list.len(), 1, "the place stays");
        assert_eq!(a.remote.list[0].typing, None, "its preview goes");
        // A row deleted elsewhere leaves it.
        a.remote.list = vec![typing_at("B3", "x")];
        from_b(&mut a, &mut b, 3, "home.deleteRows", json!({ "rows": "9:9" }));
        assert_eq!(a.remote.list[0].typing.as_deref(), Some("x"));
    }

    /// B's place sent while typing at B3 reaches A after C put rows in above it, an edit B had not
    /// had yet: A does not draw the text over B3 (another row's cell by then). Once B has the edit
    /// it sends its place again (moved, with the edit's order), and A draws the text there.
    #[test]
    fn a_typed_place_sent_before_a_line_edit_had_here_is_drawn_without_its_text() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        let mut c = joined(200_000);
        a.remote.opened(true);
        b.remote.opened(true);
        let list = |m: &Json| json!({ "type": "gridcraft:collab-cursors", "cursors": [{ "conn": 7, "user": "b", "name": "B", "color": "#00aa00", "role": "edit", "region": m["region"], "pos": m["pos"] }] });
        let shown = |x: &SheetApp| x.remote.list.iter().map(|c| (c.range.a1(), c.typing.clone())).collect::<Vec<_>>();
        select(&mut b, "B3");
        b.begin_edit(Some("x".into()), false);
        let before = b.cursor_message().expect("typing at B3");
        c.run("home.insertRows", json!({ "rows": "1:2" })).unwrap();
        c.pump_sync();
        let m = sent(&mut c, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, false));
        a.host_sync.inbox.push_back(list(&before));
        a.pump_sync();
        assert_eq!(shown(&a), [("B3".to_string(), None)], "the outline only");
        // B gets the edit: its place goes out again, at B5 and with the order of the edit.
        b.host_sync.inbox.push_back(apply(1, &m, false));
        b.pump_sync();
        let after = b.cursor_message().expect("sent again");
        a.host_sync.inbox.push_back(list(&after));
        a.pump_sync();
        assert_eq!(shown(&a), [("B5".to_string(), Some("x".to_string()))]);
        // A list A holds when a line edit comes is moved with it, text and all.
        c.host_sync.inbox.push_back(apply(1, &m, true));
        c.pump_sync();
        c.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        c.pump_sync();
        let m = sent(&mut c, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(2, &m, false));
        a.pump_sync();
        assert_eq!(shown(&a), [("B6".to_string(), Some("x".to_string()))]);
    }

    /// My edit moves with the rows the others put in above it (the place sent and the cell the text
    /// goes to on Enter both follow); when its row is deleted the edit ends without writing, as an
    /// unconfirmed value in a deleted row does, and a notice says so.
    #[test]
    fn my_edit_follows_line_edits_and_ends_with_its_row() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        a.remote.opened(true);
        select(&mut a, "B3");
        a.begin_edit(Some("x".into()), false);
        a.cursor_message();
        from_b(&mut a, &mut b, 1, "home.insertRows", json!({ "rows": "1:2" }));
        assert_eq!(a.editor.as_ref().map(|e| e.cell), CellRef::parse("B5"));
        let m = a.cursor_message().expect("the moved place is sent");
        assert_eq!((m["pos"]["r1"].as_u64(), m["pos"]["text"].as_str()), (Some(4), Some("x")));
        assert!(a.commit_edit(0, 0, false, false));
        a.pump_sync();
        assert_eq!(shown(&a, "B5"), "x");
        assert_eq!(shown(&a, "B3"), "");
        // Deleted under it: the edit ends, nothing is written.
        select(&mut a, "C3");
        a.begin_edit(Some("y".into()), false);
        a.toast = None;
        from_b(&mut a, &mut b, 2, "home.deleteRows", json!({ "rows": "3:3" }));
        assert!(a.editor.is_none(), "the edit ended");
        assert!(a.toast.is_some(), "a notice says why");
        assert_eq!(shown(&a, "C3"), "");
        assert!(a.cursor_message().is_some_and(|m| m["pos"].get("text").is_none()));
    }

    /// A formula I am typing follows the rows the others put in, as the sheet's formulas do: on
    /// Enter it names the cells its data moved to, not the old addresses.
    #[test]
    fn the_formula_i_type_follows_the_others_line_edits() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        select(&mut a, "B5");
        a.begin_edit(Some("=SUM(A1:A3)+A4".into()), false);
        from_b(&mut a, &mut b, 1, "home.insertRows", json!({ "rows": "1:2" }));
        assert_eq!(a.editor.as_ref().map(|e| e.text.as_str()), Some("=SUM(A3:A5)+A6"));
        assert!(a.commit_edit(0, 0, false, false));
        let d = a.session.active().expect("doc");
        let f = d.wb.active().and_then(|s| s.cells.get(CellRef::parse("B7").expect("ref")).and_then(|c| c.formula.as_ref().map(|f| f.text.clone())));
        assert_eq!(f.as_deref(), Some("SUM(A3:A5)+A6"));
    }

    /// Undo takes back my edit and sends that like any edit; the others' edits stay.
    #[test]
    fn undo_takes_back_only_my_edit_and_sends_it() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut a, "A1", "mine");
        let m = sent(&mut a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(1, &m, true));
        set(&mut b, "B1", "theirs");
        let t = sent(&mut b, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(2, &t, false));
        a.pump_sync();
        a.run("edit.undo", json!({})).unwrap();
        a.pump_sync();
        assert_eq!((shown(&a, "A1"), shown(&a, "B1")), (String::new(), "theirs".to_string()));
        assert_eq!(sent(&mut a, "collab-changed").len(), 1);
    }

    /// Passes A's next change to both pages as the host would (confirmed as `rev`).
    fn exchange(a: &mut SheetApp, b: &mut SheetApp, rev: u64) {
        a.pump_sync();
        let m = sent(a, "collab-changed").remove(0);
        a.host_sync.inbox.push_back(apply(rev, &m, true));
        b.host_sync.inbox.push_back(apply(rev, &m, false));
        a.pump_sync();
        b.pump_sync();
    }

    /// Undo and redo of a row I put in take it out and put it back for the others too, and the
    /// buttons follow my own edits (not the workbook's history, which undo does not take back).
    #[test]
    fn undoing_a_row_i_put_in_takes_it_out_for_the_others_too() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut b, "A1", "theirs");
        exchange(&mut b, &mut a, 1);
        a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        exchange(&mut a, &mut b, 2);
        assert_eq!(shown(&b, "A2"), "theirs");
        a.run("edit.undo", json!({})).unwrap();
        exchange(&mut a, &mut b, 3);
        assert_eq!((shown(&a, "A1"), shown(&b, "A1")), ("theirs".to_string(), "theirs".to_string()));
        assert_eq!(crate::ribbon::undo_redo_enabled(&a.session), (false, true));
        a.run("edit.redo", json!({})).unwrap();
        exchange(&mut a, &mut b, 4);
        assert_eq!((shown(&a, "A2"), shown(&b, "A2")), ("theirs".to_string(), "theirs".to_string()));
        assert_eq!(crate::ribbon::undo_redo_enabled(&a.session), (true, false));
    }

    /// While editing with others the workbook keeps no history of its own (a copy per edit, which
    /// would bring the others' edits back once syncing stops): undo is the sync history.
    #[test]
    fn editing_with_others_keeps_no_workbook_history() {
        let mut a = joined(1000);
        set(&mut a, "A1", "mine");
        a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        a.run("edit.undo", json!({})).unwrap();
        let d = a.session.active().unwrap();
        assert!(d.undo.is_empty() && d.redo.is_empty());
        assert_eq!(crate::ribbon::undo_redo_enabled(&a.session), (true, true));
    }

    /// The undo list names my own steps while editing with others, and a drag that runs its
    /// command over and over is one step there too.
    #[test]
    fn the_undo_list_names_my_steps_and_a_drag_is_one() {
        let mut a = joined(1000);
        let en = crate::i18n::Language::En;
        a.run("home.insertRows", json!({ "rows": "1:1" })).unwrap();
        set(&mut a, "A1", "one");
        set(&mut a, "A1", "two");
        let labels = crate::ribbon::undo_labels(&a.session, en);
        assert_eq!(labels.len(), 3, "{labels:?}");
        assert_eq!(labels[0], labels[1]);
        assert_ne!(labels[1], labels[2]);
        crate::grid::coalesce_last_undo(&mut a);
        assert_eq!(crate::ribbon::undo_labels(&a.session, en).len(), 2);
        a.run("edit.undo", json!({})).unwrap();
        assert_eq!(shown(&a, "A1"), "", "both writes go back as one step");
        assert_eq!(crate::ribbon::undo_labels(&a.session, en).len(), 1);
    }

    /// Undo of a cell someone else wrote after me leaves theirs, sends nothing and says why.
    #[test]
    fn undo_of_a_cell_someone_wrote_over_says_so() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        set(&mut a, "A1", "mine");
        exchange(&mut a, &mut b, 1);
        set(&mut b, "A1", "theirs");
        exchange(&mut b, &mut a, 2);
        a.toast = None;
        a.run("edit.undo", json!({})).unwrap();
        a.pump_sync();
        assert_eq!(shown(&a, "A1"), "theirs");
        assert!(sent(&mut a, "collab-changed").is_empty());
        assert_eq!(a.toast.map(|t| t.0).as_deref(), Some(notice_text(gridcraft_engine::sync::UNDO_NOTHING)));
    }

    /// What the engine tells about an edit of mine (here a merge that lost to an overlapping one
    /// ordered first; a change pushed off comes the same way) is shown.
    #[test]
    fn the_engines_notices_are_shown() {
        let mut a = joined(1000);
        let mut b = joined(100_000);
        a.run("home.mergeCells", json!({ "range": "A1:B2" })).unwrap();
        b.run("home.mergeCells", json!({ "range": "B2:C3" })).unwrap();
        a.pump_sync();
        b.pump_sync();
        let (first, second) = (sent(&mut a, "collab-changed").remove(0), sent(&mut b, "collab-changed").remove(0));
        b.host_sync.inbox.push_back(apply(1, &first, false));
        b.host_sync.inbox.push_back(apply(2, &second, true));
        b.toast = None;
        b.pump_sync();
        let toast = b.toast.as_ref().map(|t| t.0.clone());
        assert_eq!(toast.as_deref(), Some("Not merged: it overlaps an area someone else merged first."), "in the interface language");
        // In Korean: the engine's own words. Each notice the engine has is known here.
        assert_eq!(crate::i18n::Language::Ko.tr_exact(notice_text(gridcraft_engine::sync::MERGE_DROPPED)), gridcraft_engine::sync::MERGE_DROPPED);
        for n in [gridcraft_engine::sync::UNDO_NOTHING, gridcraft_engine::sync::MERGE_DROPPED, gridcraft_engine::sync::PUSHED_OFF] {
            assert_ne!(notice_text(n), n);
            assert_eq!(crate::i18n::Language::Ko.tr_exact(notice_text(n)), n);
        }
    }

    /// A change that waits for picture bytes the host never sends: past [`BLOB_WAIT_MS`] the page
    /// catches up from the saved copy instead of waiting for good.
    #[test]
    fn a_change_waits_for_its_picture_bytes_only_so_long() {
        let mut a = joined(1000);
        let hash = "ab".repeat(32);
        let change = json!({ "rev": 1, "baseRev": 0, "data": { "v": 1, "ops": [], "blobs": [hash] } });
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-apply", "changes": [change] }));
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-need-blob").len(), 1);
        a.pump_sync();
        assert!(sent(&mut a, "collab-need-blob").is_empty(), "asked once");
        assert!(sent(&mut a, "collab-resync").is_empty(), "still waiting");
        // An id lease asked for meanwhile is not held up behind it (as pdf's page).
        a.host_sync.lease_out = true;
        a.host_sync.inbox.push_back(ids(500_000));
        a.pump_sync();
        assert_eq!((a.host_sync.inbox.len(), a.host_sync.lease_out), (1, false));
        assert!(a.host_sync.wake_in().is_some_and(|d| d.as_millis() > 0), "a pass is due when the wait ends");
        a.host_sync.blob_wait_since = Some(crate::now_ms() - BLOB_WAIT_MS - 1.0);
        a.pump_sync();
        assert_eq!(sent(&mut a, "collab-resync").len(), 1);
        assert!(a.host_sync.inbox.is_empty() && a.host_sync.asked.is_empty());
    }

    /// The status lines follow the interface language.
    #[test]
    fn status_lines_follow_the_interface_language() {
        let mut a = joined(1000);
        a.ui.language = crate::i18n::Language::Ko;
        a.host_sync.inbox.push_back(json!({ "type": "gridcraft:collab-ids", "from": 0, "count": 0, "code": "user-cap", "error": "cap" }));
        a.pump_sync();
        let text = a.notice.as_ref().map(|n| n.text.clone()).unwrap_or_default();
        assert!(text.contains("편집을 멈췄습니다") && text.contains("배정된 번호"), "{text}");
    }
}
