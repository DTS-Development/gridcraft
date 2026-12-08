//! Simultaneous editing, cell level: two or more headless sessions joined by a fake server that
//! only orders the batches.

mod comments;

use gridcraft_core::{CellRef, Value};
use gridcraft_model::Workbook;
use serde_json::json;

use craft_collab_ot::client::{Batch, Entry};

use std::sync::Arc;

use crate::sync::{MERGE_DROPPED, Op, PUSHED_OFF, diff};
use crate::{DocState, Session};

/// xorshift: the same seed always makes the same run.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

struct Client {
    s: Session,
    /// How much of the server log this client has received.
    seen: usize,
}

impl Client {
    fn doc(&mut self) -> &mut DocState {
        self.s.active_mut().expect("doc")
    }
}

/// The server: orders batches, nothing else.
#[derive(Default)]
struct Server {
    log: Vec<(usize, u64, u64, Vec<Op>)>,
    /// Orders (revs) of entries put in by hand that the checks must turn down.
    bad: Vec<u64>,
}

struct Room {
    server: Server,
    clients: Vec<Client>,
}

fn base() -> Workbook {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1, 2, 3], [4, 5, 6]]})).expect("seed");
    // One of each kind of object, so concurrent line edits have ranges to move.
    s.execute("home.mergeCells", json!({"range": "D3:E4"})).expect("merge");
    s.execute(
        "home.conditionalFormat",
        json!({"range": "B2:C4", "rule": {"type": "cellIs", "operator": "greaterThan", "value": "2", "preset": "lightRedFill"}}),
    )
    .expect("cf");
    s.execute("data.validation", json!({"range": "D2:D5", "type": "whole", "operator": "between", "formula1": "1", "formula2": "9"}))
        .expect("validation");
    s.execute("insert.table", json!({"range": "G1:H3", "header": true})).expect("table");
    s.execute("data.filter", json!({"range": "J1:J4"})).expect("filter");
    s.execute("insert.chart", json!({"range": "A1:B2"})).expect("chart");
    s.execute("review.newNote", json!({"cell": "C5", "text": "n"})).expect("note");
    s.execute("insert.link", json!({"cell": "E2", "target": "https://example.com"})).expect("link");
    (*s.doc().expect("doc").wb).clone()
}

impl Room {
    fn new(n: usize) -> Room {
        Room::with(base(), n)
    }
    fn with(wb: Workbook, n: usize) -> Room {
        let ids: Vec<u64> = (1..=wb.sheets.len() as u64).collect();
        let clients = (0..n)
            .map(|k| {
                let mut s = Session::new();
                s.add_document(DocState::new(wb.clone(), None, "t".into()));
                let d = s.active_mut().expect("doc");
                d.sync_enable(&ids, (1000 * (k as u64 + 1), 1000), 0, 0).expect("enable");
                if let Some(w) = gc_window() {
                    d.sync_set_gc_window(w);
                }
                send_cap(d);
                Client { s, seen: 0 }
            })
            .collect();
        Room { server: Server::default(), clients }
    }
    fn submit(&mut self, from: usize, out: Vec<Batch<Op>>) {
        for o in out {
            // (As the page and the server pass them on: through JavaScript.)
            let ops = o.ops.iter().map(crate::sync_wire::trip_js).collect();
            self.server.log.push((from, o.seq, o.base, ops));
        }
    }
    /// Gives client `i` up to `max` of the entries it has not seen.
    fn deliver(&mut self, i: usize, max: usize) {
        let start = self.clients[i].seen;
        let end = start.saturating_add(max).min(self.server.log.len());
        let incoming: Vec<Entry<Op>> = self.server.log[start..end]
            .iter()
            .enumerate()
            .map(|(k, (from, _seq, base, ops))| Entry { rev: (start + k + 1) as u64, base: *base, own: *from == i, ops: ops.clone() })
            .collect();
        self.clients[i].seen = end;
        // What the clients send passes the checks the others make (holes and ids that transforms
        // made included); only the entries put in by hand are turned down.
        for e in incoming.iter().filter(|e| !self.server.bad.contains(&e.rev)) {
            if let Err(why) = crate::sync_check::check_ops(&e.ops) {
                panic!("c{i}: rev {} fails the checks: {why}: {:?}", e.rev, e.ops);
            }
        }
        let out = self.clients[i].doc().sync_apply(&incoming).expect("apply");
        let turned_down = self.clients[i].doc().sync_take_rejected();
        let want = incoming.iter().filter(|e| self.server.bad.contains(&e.rev)).count();
        assert_eq!(turned_down.len(), want, "c{i}: {turned_down:?}");
        // No two sheets have one name, confirmed or not (formulas find sheets by name).
        let d = self.clients[i].doc();
        for wb in [Some(d.wb.clone()), d.sync_confirmed_shape()].into_iter().flatten() {
            let mut names: Vec<String> = wb.sheets.iter().map(|x| x.name.to_ascii_lowercase()).collect();
            names.sort();
            assert!(names.windows(2).all(|w| w[0] != w[1]), "c{i}: two sheets of one name: {names:?}");
        }
        self.submit(i, out);
        // The floor the server sends with what it gives out: everyone has had all up to it.
        if gc_window().is_some() && GC_TEST.with(|c| c.get().1).is_none_or(|k| k == i) {
            let floor = self.floor();
            self.clients[i].doc().sync_set_floor(floor);
        }
        self.resync_if_asked(i);
    }
    fn flush(&mut self, i: usize) {
        let out = self.clients[i].doc().sync_take_local();
        self.submit(i, out);
        self.resync_if_asked(i);
    }
    /// What the server may call its floor: everyone has had all up to it, and every entry still
    /// to give out was made on it or later.
    fn floor(&self) -> u64 {
        let seen = self.clients.iter().map(|c| c.seen).min().unwrap_or(0);
        self.server.log[seen..].iter().map(|e| e.2).fold(seen as u64, u64::min)
    }
    /// My edits waited too long to go out (see `DocState::sync_take_resync`): the host resyncs,
    /// laying them again on the saved copy.
    fn resync_if_asked(&mut self, i: usize) {
        if self.clients[i].doc().sync_take_resync().is_none() {
            return;
        }
        let from = (0..self.clients.len()).max_by_key(|&j| self.clients[j].seen).unwrap_or(i);
        rejoin_client(self, i, from);
        GC_RESYNCS.with(|c| c.set(c.get() + 1));
    }
    /// Everything sent, ordered and delivered everywhere.
    fn settle(&mut self) {
        for _ in 0..200 {
            for i in 0..self.clients.len() {
                self.flush(i);
            }
            for i in 0..self.clients.len() {
                self.deliver(i, usize::MAX);
            }
            let quiet = (0..self.clients.len()).all(|i| self.clients[i].seen == self.server.log.len() && self.clients[i].doc().sync_pending() == 0);
            if quiet {
                return;
            }
        }
        panic!("the room never went quiet");
    }
}

/// Cell contents with the values of formula cells left out (each client derives them), styles
/// resolved (as a short hash), and the rows and columns as they travel; one line per item.
/// The stacking keys of the charts, pictures and shapes there are, per sheet.
fn stacking_keys(wb: &Workbook) -> Vec<(u64, String, String)> {
    let mut v = Vec::new();
    for sh in wb.sheets.iter().filter(|s| s.sync_id != crate::sync::FALLBACK) {
        for kind in crate::sync_obj::ALL.into_iter().filter(|k| k.stacked()) {
            for it in kind.items(sh) {
                v.push((sh.sync_id, format!("{kind:?} {}", it["id"]), it["z"].as_str().unwrap_or("-").to_string()));
            }
        }
    }
    v
}

fn normalized(wb: &Workbook) -> String {
    use std::hash::{Hash, Hasher};
    let h = |st: &gridcraft_model::Style| {
        let mut x = std::collections::hash_map::DefaultHasher::new();
        st.hash(&mut x);
        format!("{:04x}", x.finish() & 0xffff)
    };
    let mut out = Vec::new();
    let mut names: Vec<String> = wb
        .names
        .iter()
        .filter_map(|n| {
            let scope = n.scope.map_or(0, |i| wb.sheets[i].sync_id);
            (scope != crate::sync::FALLBACK).then(|| format!("name {scope} {} ={} {:?} {}", n.name, n.formula, n.comment, n.hidden))
        })
        .collect();
    names.sort();
    out.extend(names);
    out.push(book_of(wb));
    out.push(format!("{:?}", table_names(wb)));
    for sh in &wb.sheets {
        // The stand-in sheet of a document with no sheets is local; its content is not synced.
        if sh.sync_id == crate::sync::FALLBACK {
            out.push("sheet fallback".to_string());
            continue;
        }
        out.push(format!("sheet {} {:?} freeze {:?}", sh.sync_id, sh.name, sh.freeze));
        out.push(format!("  print {:?} protected {}", sh.print, sh.protection.is_some()));
        for p in &sh.pivots {
            out.push(format!("  pivot {p:?}"));
        }
        for (at, c) in sh.cells.iter() {
            let f = c.formula.as_ref().map(|f| format!("={}{:?}", f.text, f.array));
            let v = if f.is_some() { String::new() } else { format!("{:?}", c.value) };
            out.push(format!("  cell {},{} {} {} {}", at.row, at.col, f.unwrap_or_default(), v, h(wb.styles.get(c.style))));
        }
        for (i, l) in &sh.rows {
            out.push(format!("  row {i} hidden {} custom {:?} outline {}", l.hidden, l.custom.then_some(l.size), l.outline));
        }
        for (i, l) in &sh.cols {
            out.push(format!("  col {i} {:?} hidden {} outline {}", l.size, l.hidden, l.outline));
        }
        for m in &sh.merges {
            out.push(format!("  merge {}", m.a1()));
        }
        for cf in &sh.cond_formats {
            out.push(format!("  cf {:?}", cf.ranges.iter().map(|r| r.a1()).collect::<Vec<_>>()));
        }
        for dv in &sh.validations {
            out.push(format!("  validation {:?}", dv.ranges.iter().map(|r| r.a1()).collect::<Vec<_>>()));
        }
        for t in &sh.tables {
            out.push(format!("  table {} {} {:?}", t.name, t.range.a1(), t.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()));
        }
        if let Some(af) = &sh.autofilter {
            out.push(format!("  autofilter {}", af.range.a1()));
        }
        for ch in &sh.charts {
            let series: Vec<_> = ch.series.iter().map(|x| (x.name.clone(), x.categories.clone(), x.values.clone())).collect();
            out.push(format!("  chart {} at {:?} {series:?}", ch.id, ch.anchor.cell));
        }
        for (at, c) in &sh.comments {
            out.push(format!("  comment {at:?} {:?} {:?} {:?} {:?} {} {} {}", c.author, c.text, c.replies, c.dates, c.threaded, c.resolved, c.visible));
        }
        for at in sh.hyperlinks.keys() {
            out.push(format!("  link {at:?}"));
        }
        for e in &sh.edit_ranges {
            out.push(format!("  editrange {} {:?}", e.title, e.ranges.iter().map(|r| r.a1()).collect::<Vec<_>>()));
        }
        for (at, p) in &sh.cell_pictures {
            out.push(format!("  picture {at:?} {}", p.alt));
        }
    }
    out.join("\n")
}

fn assert_same(a: &str, b: &str, what: &str) {
    if a != b {
        let (la, lb): (Vec<_>, Vec<_>) = (a.lines().collect(), b.lines().collect());
        let at = la.iter().zip(&lb).position(|(x, y)| x != y).unwrap_or(la.len().min(lb.len()));
        let show = |l: &[&str]| l[at.saturating_sub(3)..(at + 3).min(l.len())].join("\n");
        let head = la[..=at.min(la.len() - 1)].iter().rev().find(|l| l.starts_with("sheet")).copied().unwrap_or("");
        let sheets =
            |l: &[&str]| l.iter().filter(|x| x.starts_with("sheet")).map(|x| x.split(' ').nth(1).unwrap_or("")).collect::<Vec<_>>().join(",");
        panic!(
            "{what}\nsheets left [{}] right [{}]\n--- left near line {at} ({head})\n{}\n--- right\n{}",
            sheets(&la),
            sheets(&lb),
            show(&la),
            show(&lb)
        );
    }
}

/// Every cell value, calculated.
fn values(wb: &Workbook) -> Vec<(usize, CellRef, Value)> {
    let mut v = Vec::new();
    for (i, sh) in wb.sheets.iter().enumerate().filter(|(_, s)| s.sync_id != crate::sync::FALLBACK) {
        v.extend(sh.cells.iter().map(|(at, c)| (i, at, c.value.clone())));
    }
    v
}

fn random_edit(rng: &mut Rng, c: &mut Client) {
    let cell = |rng: &mut Rng| format!("{}{}", (b'A' + rng.below(5) as u8) as char, 1 + rng.below(6));
    let range = |rng: &mut Rng| format!("{}:{}", cell(rng), cell(rng));
    let inputs = ["7", "hello", "=A1+B2", "=SUM(A1:C2)", "3.5", "", "=D4*2", "text with space", "true"];
    let _ = match rng.below(7) {
        0..=2 => c.s.execute("cell.set", json!({"cell": cell(rng), "input": inputs[rng.below(inputs.len() as u64) as usize]})),
        3 => c.s.execute("edit.clearContents", json!({"range": cell(rng)})),
        4 => c.s.execute("home.bold", json!({"range": range(rng), "on": rng.below(2) == 0})),
        5 => c.s.execute("range.setValues", json!({"range": cell(rng), "values": [[rng.below(100), "x"], ["y", rng.below(100)]]})),
        _ => c.s.execute("home.hideRows", json!({"rows": format!("{}", 1 + rng.below(6))})),
    };
}

fn label(op: &Op) -> String {
    match op {
        Op::Cells { s, items } => items
            .iter()
            .map(|(r, c, cell)| {
                format!(
                    "cell {s}:{r},{c} {}",
                    cell.as_ref().map_or("-".into(), |w| w.formula.as_ref().map_or(format!("{:?}", w.value), |f| format!("={}", f.text)))
                )
            })
            .collect::<Vec<_>>()
            .join(" "),
        Op::SheetAdd { id, after, shell } => format!("SheetAdd {id} after {after:?} name {}", shell.get("name").and_then(|n| n.as_str()).unwrap_or("?")),
        other => format!("{other:?}").chars().take(std::env::var("SYNC_LABEL").ok().and_then(|v| v.parse().ok()).unwrap_or(90)).collect(),
    }
}

fn dump(room: &Room) {
    for (n, (from, seq, base, ops)) in room.server.log.iter().enumerate() {
        eprintln!("#{} c{from} seq{seq} base{base}: {}", n + 1, ops.iter().map(label).collect::<Vec<_>>().join(" | "));
    }
}

fn assert_converged(room: &mut Room, seed: u64) {
    assert_converged_with(room, seed, false);
}

/// `table_heals_known`: a seed where a table is known to be set to the server's at an idle moment
/// (see `UNDO_TABLE_HEALS_KNOWN`); heals of other kinds still fail it under STRICT.
fn assert_converged_with(room: &mut Room, seed: u64, table_heals_known: bool) {
    room.settle();
    if std::env::var_os("SYNC_DUMP").is_some() {
        dump(room);
    }
    let first = normalized(&room.clients[0].doc().sync_confirmed().expect("confirmed"));
    let mut ref_ids = None;
    assert_eq!(crate::sync::ID_MISMATCH_HERE.with(|c| c.get()), 0, "seed {seed}: line ids and positions disagreed");
    assert_eq!(crate::sync::LINES_DROPPED_HERE.with(|c| c.get()), 0, "seed {seed}: a line edit was left out");
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        assert_eq!(d.sync_pending(), 0, "seed {seed}: client {i} still has unconfirmed batches");
        // No two merged areas share a cell (Excel refuses such a file), in the local model and the confirmed one.
        let confirmed = d.sync_confirmed().expect("confirmed");
        for (n, wb) in [d.wb.clone(), Arc::new(confirmed)].into_iter().enumerate() {
            for sh in &wb.sheets {
                for (a, ma) in sh.merges.iter().enumerate() {
                    assert!(
                        !sh.merges[a + 1..].iter().any(|mb| ma.intersects(mb)),
                        "seed {seed}: client {i} sheet {} has overlapping merges {:?} (local model first: {})",
                        sh.name,
                        sh.merges.iter().map(|m| m.a1()).collect::<Vec<_>>(),
                        n == 0
                    );
                }
                // A table has a column for each of its columns (the file names each one).
                for t in &sh.tables {
                    assert_eq!(
                        t.columns.len(),
                        (t.range.end.col - t.range.start.col + 1) as usize,
                        "seed {seed}: client {i} table {} at {} has columns {:?} (local model first: {})",
                        t.name,
                        t.range.a1(),
                        t.columns.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                        n == 0
                    );
                }
            }
        }
        // The resync at an idle moment is a safety net: the ops alone must have made them equal.
        if std::env::var_os("SYNC_HEAL_REPORT").is_some() {
            for h in d.sync_healed() {
                eprintln!("HEAL seed {seed} client {i}: {}", h.split_once("]]: ").map_or(h.as_str(), |x| x.1).chars().take(400).collect::<String>());
            }
        } else if strict() {
            let known = |h: &String| table_heals_known && h.starts_with("Table of sheet");
            assert!(d.sync_healed().iter().all(known), "seed {seed}: client {i} was healed by the resync: {:?}", d.sync_healed());
        }
        let confirmed = d.sync_confirmed().expect("confirmed");
        let (lids, clids) = d.sync_line_ids().expect("ids");
        if lids != clids {
            let show = |l: &crate::sync::Lids| {
                let mut v: Vec<_> = l.iter().map(|(k, v)| (*k, v.debug_runs())).collect();
                v.sort_by_key(|x| x.0);
                v
            };
            let (a, b) = (show(&lids), show(&clids));
            let diff: Vec<_> = a.iter().filter(|x| !b.contains(x)).collect();
            let diff2: Vec<_> = b.iter().filter(|x| !a.contains(x)).collect();
            panic!("seed {seed}: client {i} line ids differ from the confirmed ones\n local only {diff:?}\n confirmed only {diff2:?}");
        }
        // Clients clear their lists of dead lines at different times (see `DocState::sync_gc`):
        // then the alive lines agree, and where the objects stand (the models below).
        let alive = |l: &crate::sync::Lids| {
            let mut v: Vec<_> = l.iter().map(|(k, v)| (*k, v.alive_runs())).filter(|x| gc_window().is_none() || x.1 != crate::sync_ids::LineIds::new(crate::sync_ids::initial_id(x.0.0, x.0.1, 0)).alive_runs()).collect();
            v.sort_by_key(|x| x.0);
            v
        };
        match &ref_ids {
            Some(r) if gc_window().is_some() => assert_eq!(alive(&clids), alive(r), "seed {seed}: client {i} alive lines differ from client 0"),
            Some(r) => assert_eq!(&clids, r, "seed {seed}: client {i} line ids differ from client 0"),
            None => ref_ids = Some(clids),
        }
        assert_same(&normalized(&confirmed), &first, &format!("seed {seed}: client {i} confirmed differs"));
        assert_same(&normalized(&d.wb), &first, &format!("seed {seed}: client {i} local differs from confirmed"));
        // The stacking keys (a room's own: not in `normalized`, which also compares with a plain sheet).
        let first_keys = stacking_keys(&room.clients[0].doc().sync_confirmed().expect("confirmed"));
        let d = room.clients[i].doc();
        let confirmed = d.sync_confirmed().expect("confirmed");
        assert_eq!(stacking_keys(&confirmed), first_keys, "seed {seed}: client {i} confirmed stacking keys differ");
        assert_eq!(stacking_keys(&d.wb), first_keys, "seed {seed}: client {i} local stacking keys differ from confirmed");
        let (vl, vc) = (values(&d.wb), values(&confirmed));
        if vl != vc {
            let only_l: Vec<_> = vl.iter().filter(|x| !vc.contains(x)).collect();
            let only_c: Vec<_> = vc.iter().filter(|x| !vl.contains(x)).collect();
            let text = |wb: &Workbook, x: &(usize, CellRef, Value)| {
                wb.sheets.get(x.0).and_then(|sh| sh.cells.get(x.1)).and_then(|c| c.formula.as_ref().map(|f| f.text.clone()))
            };
            let names: Vec<_> = d.wb.sheets.iter().map(|s| format!("{}:{}", s.sync_id, s.name)).collect();
            let forms: Vec<_> = only_l.iter().map(|x| (x.0, x.1, text(&d.wb, x), text(&confirmed, x))).collect();
            panic!(
                "seed {seed}: client {i} calculated values differ\n local only {only_l:?}\n confirmed only {only_c:?}\n formulas {forms:?}\n sheets {names:?}"
            );
        }
    }
}

#[test]
fn an_edit_makes_one_op_however_many_formulas_depend_on_it() {
    let mut s = Session::new();
    s.new_workbook();
    let rows: Vec<serde_json::Value> = (1..=1000).map(|i| json!([format!("=A1*{i}")])).collect();
    s.execute("range.setValues", json!({"range": "B1", "values": rows})).expect("fill");
    let d = s.active_mut().expect("doc");
    d.sync_enable(&[1], (1000, 1000), 0, 0).expect("enable");
    assert!(d.sync_take_local().is_empty());
    s.execute("cell.set", json!({"cell": "A1", "input": "5"})).expect("set");
    let out = s.active_mut().expect("doc").sync_take_local();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].ops.len(), 1, "{:?}", out[0].ops);
}

#[test]
fn viewing_makes_no_ops_and_keeps_a_clean_document_clean() {
    let mut s = Session::new();
    s.new_workbook();
    let d = s.active_mut().expect("doc");
    d.sync_enable(&[1], (1000, 1000), 0, 0).expect("enable");
    assert!(!d.is_dirty());
    s.execute("view.zoom", json!({"percent": 150})).ok();
    s.execute("selection.set", json!({"range": "C3"})).expect("select");
    let d = s.active_mut().expect("doc");
    assert!(d.sync_take_local().is_empty());
}

#[test]
fn a_remote_edit_does_not_make_a_clean_document_dirty_nor_leave_history() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("cell.set", json!({"cell": "E5", "input": "42"})).expect("set");
    room.flush(0);
    room.deliver(1, usize::MAX);
    let d = room.clients[1].doc();
    assert_eq!(d.wb.active().expect("sheet").value(CellRef::parse("E5").expect("ref")), Value::Number(42.0));
    assert!(!d.is_dirty());
    assert!(d.undo.is_empty());
}

#[test]
fn the_last_ordered_edit_of_a_cell_wins_and_unconfirmed_local_edits_are_kept() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("cell.set", json!({"cell": "E5", "input": "from0"})).expect("set");
    room.clients[1].s.execute("cell.set", json!({"cell": "E5", "input": "from1"})).expect("set");
    room.flush(0);
    room.flush(1);
    // Client 1 receives client 0's batch before its own comes back: its own is ordered later.
    room.deliver(1, 1);
    let v = |room: &mut Room, i: usize| room.clients[i].doc().wb.active().expect("sheet").value(CellRef::parse("E5").expect("ref"));
    assert_eq!(v(&mut room, 1), Value::Text("from1".into()));
    assert_converged(&mut room, 0);
    assert_eq!(v(&mut room, 0), Value::Text("from1".into()));
}

/// The objects of `base()` that concurrent line edits must move, read from client `i`.
fn objects(room: &mut Room, i: usize) -> String {
    let d = room.clients[i].doc();
    let sh = d.wb.active().expect("sheet");
    let r = |x: &gridcraft_core::RangeRef| x.a1();
    format!(
        "merge {:?} cf {:?} val {:?} filter {:?} notes {:?} links {:?}",
        sh.merges.iter().map(r).collect::<Vec<_>>(),
        sh.cond_formats.iter().flat_map(|c| c.ranges.iter().map(r)).collect::<Vec<_>>(),
        sh.validations.iter().flat_map(|c| c.ranges.iter().map(r)).collect::<Vec<_>>(),
        sh.autofilter.as_ref().map(|f| r(&f.range)),
        sh.comments.keys().map(|c| format!("{c:?}")).collect::<Vec<_>>(),
        sh.hyperlinks.keys().map(|c| format!("{c:?}")).collect::<Vec<_>>(),
    )
}

#[test]
fn object_ranges_follow_concurrent_line_edits() {
    // One client inserts rows above and a column left of the objects while the other deletes a
    // row inside them; both orders of delivery must leave the ranges moved the same way.
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        let before = objects(&mut room, 0);
        // A new merge of client 0 is in flight while client 1's line edits come in ahead of it.
        room.clients[0].s.execute("home.mergeCells", json!({"range": "G6:H7"})).expect("merge");
        room.clients[0].s.execute("home.insertRows", json!({"rows": "1:2"})).expect("insert");
        room.clients[1].s.execute("home.insertColumns", json!({"cols": "A:A"})).expect("insert");
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let after = objects(&mut room, 0);
        assert_ne!(before, after, "the objects did not move");
        assert_eq!(after, objects(&mut room, 1));
        // Cells D3:E4 were merged; two rows and a column in front, one row deleted before row 4.
        assert!(after.contains("\"H7:I8\""), "{after}");
    }
}

fn merge_list(room: &mut Room, i: usize) -> Vec<String> {
    room.clients[i].doc().wb.active().expect("sheet").merges.iter().map(|m| m.a1()).collect()
}

#[test]
fn the_first_ordered_merge_wins_over_an_overlapping_one() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        let areas = ["A10:B11", "B11:C12"];
        for (i, a) in areas.iter().enumerate() {
            room.clients[i].s.execute("home.mergeCells", json!({"range": a})).expect("merge");
            // A later edit: its undo snapshot holds the merge.
            room.clients[i].s.execute("range.setValues", json!({"range": "K1", "values": [[i]]})).expect("edit");
        }
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let want = vec!["D3:E4".to_string(), areas[first].to_string()];
        assert_eq!(merge_list(&mut room, 0), want);
        assert_eq!(merge_list(&mut room, 1), want);
        // Only the person whose merge lost is told, and no undo step can bring it back.
        assert!(room.clients[first].doc().sync_take_notices().is_empty());
        assert_eq!(room.clients[1 - first].doc().sync_take_notices(), vec![MERGE_DROPPED.to_string()]);
        let loser = room.clients[1 - first].doc();
        let lost = areas[1 - first];
        assert!(!loser.undo.iter().chain(loser.redo.iter()).any(|h| h.wb.active().is_some_and(|s| s.merges.iter().any(|m| m.a1() == lost))));
    }
}

/// Merging an area that is already merged as it is leaves the list as it was (rejoin fuzz seed 2197): it used to
/// take the merge out and put it at the end, a change of order only this side had (the same key sends no op), so
/// the local copy never matched the confirmed one again.
#[test]
fn merging_an_area_merged_as_it_is_keeps_the_order_of_the_merges() {
    for cmd in ["home.mergeCells", "home.mergeAcross"] {
        let mut room = Room::new(2);
        for a in ["A1:B2", "C3:D4"] {
            room.clients[0].s.execute(cmd, json!({"range": a})).expect("merge");
        }
        room.settle();
        let before = merge_list(&mut room, 0);
        room.clients[0].s.execute(cmd, json!({"range": "A1:B2"})).expect("merge again");
        room.settle();
        assert_converged(&mut room, 2197);
        assert_eq!(merge_list(&mut room, 0), before, "{cmd}");
        assert_eq!(merge_list(&mut room, 1), before, "{cmd}");
    }
}

/// The objects of one kind on the active sheet, as they travel, in their list order.
fn kind_list(room: &mut Room, i: usize, kind: crate::sync_obj::ObjKind) -> Vec<serde_json::Value> {
    kind.items(room.clients[i].doc().wb.active().expect("sheet"))
}

/// The names of the workbook in their list order, here and in what the server confirmed.
fn name_order(room: &mut Room, i: usize) -> (Vec<String>, Vec<String>) {
    let d = room.clients[i].doc();
    let local = d.wb.names.iter().map(|n| n.name.clone()).collect();
    let confirmed = d.sync_confirmed().expect("confirmed").names.iter().map(|n| n.name.clone()).collect();
    (local, confirmed)
}

#[test]
fn a_validation_set_again_as_it_is_keeps_the_order_of_the_validations() {
    use crate::sync_obj::ObjKind;
    let mut room = Room::new(2);
    let dv = |r: &str| json!({"range": r, "type": "whole", "operator": "between", "formula1": "1", "formula2": "9"});
    for r in ["H1:H2", "J1:J2"] {
        room.clients[0].s.execute("data.validation", dv(r)).expect("validation");
    }
    room.settle();
    let before = kind_list(&mut room, 0, ObjKind::Validation);
    room.clients[0].s.execute("data.validation", dv("H1:H2")).expect("validation again");
    room.settle();
    assert_converged(&mut room, 2745);
    for i in 0..2 {
        assert_eq!(kind_list(&mut room, i, ObjKind::Validation), before, "c{i}");
    }
}

#[test]
fn an_edit_range_changed_to_what_it_is_keeps_its_place() {
    use crate::sync_obj::ObjKind;
    let mut room = Room::new(2);
    for (t, r) in [("e0", "A1:A2"), ("e1", "B1:B2"), ("e2", "C1:C2")] {
        room.clients[0].s.execute("review.allowEditRanges", json!({"action": "add", "title": t, "range": r})).expect("add");
    }
    room.settle();
    let before = kind_list(&mut room, 0, ObjKind::EditRange);
    room.clients[0].s.execute("review.allowEditRanges", json!({"action": "modify", "title": "e1", "range": "B1:B2"})).expect("modify");
    room.settle();
    assert_converged(&mut room, 2745);
    for i in 0..2 {
        assert_eq!(kind_list(&mut room, i, ObjKind::EditRange), before, "c{i}");
    }
}

#[test]
fn a_name_defined_again_keeps_its_place_for_everyone() {
    let mut room = Room::new(2);
    for (n, f) in [("Zed", "=1"), ("Abc", "=2"), ("Mid", "=3")] {
        room.clients[0].s.execute("formulas.defineName", json!({"name": n, "refersTo": f})).expect("define");
    }
    room.settle();
    // Changed in place, as it is shown and saved.
    room.clients[0].s.execute("formulas.defineName", json!({"name": "Zed", "refersTo": "=4"})).expect("define again");
    room.clients[0].s.execute("formulas.defineName", json!({"name": "Abc", "refersTo": "=2", "oldName": "Abc"})).expect("edit as it is");
    room.settle();
    assert_converged(&mut room, 0);
    let want: Vec<String> = ["Zed", "Abc", "Mid"].map(String::from).to_vec();
    for i in 0..2 {
        assert_eq!(name_order(&mut room, i), (want.clone(), want.clone()), "c{i}");
    }
}

#[test]
fn names_added_together_are_in_the_same_order_for_everyone() {
    let mut room = Room::new(2);
    for (c, v) in [("H1", "Zed"), ("H2", "Abc"), ("I1", "1"), ("I2", "2")] {
        room.clients[0].s.execute("cell.set", json!({"cell": c, "input": v})).expect("set");
    }
    room.settle();
    // One command makes both: the others get them in the order they were made, not by key.
    room.clients[0].s.execute("formulas.createFromSelection", json!({"range": "H1:I2", "left": true, "top": false})).expect("create");
    room.settle();
    assert_converged(&mut room, 0);
    let (local, confirmed) = name_order(&mut room, 0);
    assert_eq!(local, ["Zed", "Abc"]);
    assert_eq!(local, confirmed);
    assert_eq!(name_order(&mut room, 1), (local.clone(), local));
}

#[test]
fn a_conditional_format_moved_up_is_moved_for_everyone() {
    use crate::sync_obj::ObjKind;
    let mut room = Room::new(2);
    for v in ["1", "2", "3"] {
        let rule = json!({"type": "cellIs", "operator": "greaterThan", "value": v, "preset": "lightRedFill"});
        room.clients[0].s.execute("home.conditionalFormat", json!({"range": "H1:H3", "rule": rule})).expect("cf");
    }
    room.settle();
    room.clients[0].s.execute("home.manageRules", json!({"moveUp": 2})).expect("move up");
    let want = kind_list(&mut room, 0, ObjKind::CondFormat);
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(kind_list(&mut room, i, ObjKind::CondFormat), want, "c{i}");
    }
}

#[test]
fn a_block_pasted_onto_itself_keeps_the_order_of_the_merges() {
    let mut room = Room::new(2);
    for a in ["H1:I2", "H5:I6"] {
        room.clients[0].s.execute("home.mergeCells", json!({"range": a})).expect("merge");
    }
    room.settle();
    let before = merge_list(&mut room, 0);
    room.clients[0].s.execute("edit.copy", json!({"range": "H1:I2"})).expect("copy");
    room.clients[0].s.execute("edit.paste", json!({"at": "H1"})).expect("paste");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(merge_list(&mut room, i), before, "c{i}");
    }
}

#[test]
fn a_sparkline_put_again_on_its_cell_keeps_its_place() {
    use crate::sync_obj::ObjKind;
    let mut room = Room::new(2);
    for at in ["K2", "K3"] {
        room.clients[0].s.execute("insert.sparkline", json!({"range": "A1:C1", "location": at})).expect("sparkline");
    }
    room.settle();
    let before = kind_list(&mut room, 0, ObjKind::Sparkline);
    room.clients[0].s.execute("insert.sparkline", json!({"range": "A1:C1", "location": "K2"})).expect("again");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(kind_list(&mut room, i, ObjKind::Sparkline), before, "c{i}");
    }
}

/// A chart moved on its sheet comes to the front (as it did before rooms), by its stacking key
/// only; with someone bringing another chart to the front at the same time, both end the same.
#[test]
fn a_chart_moved_on_its_sheet_comes_to_the_front_for_everyone() {
    let (mut room, ids) = three_charts();
    let keys = |room: &mut Room, i: usize| room.clients[i].doc().wb.active().expect("sheet").obj_z.clone();
    let before = keys(&mut room, 0);
    room.clients[0].s.execute("chart.move", json!({"chart": ids[0], "at": "K10"})).expect("move");
    let ops = room.clients[0].doc().sync_take_local();
    assert_eq!(ops.iter().map(|b| b.ops.len()).sum::<usize>(), 1, "one put: {:?}", ops);
    room.submit(0, ops);
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(chart_ids(&mut room, i), vec![ids[1], ids[2], ids[0]], "c{i}");
    }
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(chart_ids(&mut room, i), ids, "undone c{i}");
        assert_eq!(keys(&mut room, i), before, "undone c{i}");
    }
    for first in [0usize, 1] {
        let (mut room, ids) = three_charts();
        room.clients[0].s.execute("chart.move", json!({"chart": ids[0], "at": "K10"})).expect("move");
        room.clients[1].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[1], "toFront": true})).expect("front");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, 0);
        let order = chart_ids(&mut room, 0);
        assert_eq!(chart_ids(&mut room, 1), order, "first c{first}");
        assert_eq!(order[0], ids[2], "first c{first}");
    }
}

/// The charts of the active sheet by id, in stacking order (the last one on top).
fn chart_ids(room: &mut Room, i: usize) -> Vec<u64> {
    obj_ids(room, i, "chart")
}

fn stacked_kind(kind: &str) -> crate::sync_obj::ObjKind {
    match kind {
        "chart" => crate::sync_obj::ObjKind::Chart,
        "image" => crate::sync_obj::ObjKind::Image,
        _ => crate::sync_obj::ObjKind::Shape,
    }
}

/// The charts, pictures or shapes of the active sheet by id, in stacking order.
fn obj_ids(room: &mut Room, i: usize, kind: &str) -> Vec<u64> {
    kind_list(room, i, stacked_kind(kind)).iter().filter_map(|c| c["id"].as_u64()).collect()
}

/// A 1×1 PNG.
const DOT_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==";

/// A room whose sheet has three of `kind`, everyone having seen them.
fn three_of(kind: &str) -> (Room, Vec<u64>) {
    if kind == "chart" {
        return three_charts();
    }
    let mut room = Room::new(2);
    for at in ["H1", "H4", "H7"] {
        let r = if kind == "image" {
            room.clients[0].s.execute("insert.picture", json!({"base64": DOT_PNG, "at": at}))
        } else {
            room.clients[0].s.execute("insert.shape", json!({"kind": "rectangle", "at": at}))
        };
        r.expect("insert");
    }
    room.settle();
    let ids = obj_ids(&mut room, 0, kind);
    assert_eq!(ids.len(), 3, "{kind}");
    (room, ids)
}

/// A room whose sheet has three charts, everyone having seen them.
fn three_charts() -> (Room, Vec<u64>) {
    three_charts_in(2)
}

fn three_charts_in(n: usize) -> (Room, Vec<u64>) {
    let mut room = Room::new(n);
    for r in ["H1:I2", "H4:I5"] {
        room.clients[0].s.execute("insert.chart", json!({"range": r})).expect("chart");
    }
    room.settle();
    let ids = chart_ids(&mut room, 0);
    assert_eq!(ids.len(), 3);
    (room, ids)
}

/// Bring Forward and Send Backward change only the order of the charts, pictures and shapes: it
/// travels as the moved object's stacking key.
#[test]
fn a_chart_brought_forward_is_brought_forward_for_everyone() {
    for kind in ["chart", "image", "shape"] {
        for (cmd, extreme, pick) in
            [("arrange.bringForward", false, 0), ("arrange.bringForward", true, 0), ("arrange.sendBackward", false, 2), ("arrange.sendBackward", true, 2)]
        {
            let (mut room, ids) = three_of(kind);
            let key = if cmd == "arrange.bringForward" { "toFront" } else { "toBack" };
            room.clients[0].s.execute(cmd, json!({"kind": kind, "id": ids[pick], key: extreme})).expect("arrange");
            let want = obj_ids(&mut room, 0, kind);
            assert_ne!(want, ids, "{kind} {cmd} {extreme}");
            let from = room.server.log.len();
            room.flush(0);
            // One write: the moved object's key.
            let sent: Vec<&Op> = room.server.log[from..].iter().flat_map(|e| &e.3).collect();
            assert!(
                matches!(sent.as_slice(), [Op::Obj { edit: crate::sync_obj::ObjEdit::Put { item, props: Some(p), .. }, .. }] if p == &vec!["z".to_string()] && item["id"].as_u64() == Some(ids[pick])),
                "{kind} {cmd} {extreme}: {sent:?}"
            );
            room.settle();
            assert_converged(&mut room, 0);
            for i in 0..2 {
                assert_eq!(obj_ids(&mut room, i, kind), want, "{kind} {cmd} {extreme} c{i}");
            }
        }
    }
}

#[test]
fn a_chart_brought_forward_and_sent_back_at_once_ends_the_same_for_everyone() {
    for first in [0usize, 1] {
        // The same chart one way and the other: the one ordered last wins.
        let (mut room, ids) = three_charts();
        room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[1], "toFront": true})).expect("front");
        room.clients[1].s.execute("arrange.sendBackward", json!({"kind": "chart", "id": ids[1], "toBack": true})).expect("back");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, 0);
        let order = chart_ids(&mut room, 0);
        assert_eq!(chart_ids(&mut room, 1), order, "first c{first}");
        let want = if first == 0 { vec![ids[1], ids[0], ids[2]] } else { vec![ids[0], ids[2], ids[1]] };
        assert_eq!(order, want, "first c{first}");
        // Two charts, one each way: both move.
        let (mut room, ids) = three_charts();
        room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[0]})).expect("forward");
        room.clients[1].s.execute("arrange.sendBackward", json!({"kind": "chart", "id": ids[2]})).expect("backward");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, 0);
        let order = chart_ids(&mut room, 0);
        assert_eq!(chart_ids(&mut room, 1), order, "first c{first}");
        assert_eq!((order.len(), order.contains(&ids[0]), order.contains(&ids[2])), (3, true, true));
    }
}

#[test]
fn two_charts_brought_to_the_front_at_once_stand_the_same_for_everyone() {
    for first in [0usize, 1] {
        let (mut room, ids) = three_charts();
        room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[0], "toFront": true})).expect("front");
        room.clients[1].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[1], "toFront": true})).expect("front");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, 0);
        let order = chart_ids(&mut room, 0);
        assert_eq!(chart_ids(&mut room, 1), order);
        assert_eq!(order[0], ids[2], "first c{first}");
    }
}

#[test]
fn undoing_a_bring_forward_puts_the_chart_back_with_its_old_key() {
    let (mut room, ids) = three_charts();
    let keys = |room: &mut Room, i: usize| room.clients[i].doc().wb.active().expect("sheet").obj_z.clone();
    let before = keys(&mut room, 0);
    room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[0], "toFront": true})).expect("front");
    room.settle();
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(chart_ids(&mut room, i), ids, "c{i}");
        assert_eq!(keys(&mut room, i), before, "c{i}");
    }
}

#[test]
fn a_joiner_stacks_the_charts_as_the_room_does() {
    let (mut room, ids) = three_charts();
    room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[0], "toFront": true})).expect("front");
    room.settle();
    // Client 1 opens the room again from client 0's saved copy and meta (the file has no keys:
    // the meta brings them).
    let (mut wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    for sh in &mut wb.sheets {
        std::sync::Arc::make_mut(sh).obj_z.clear();
    }
    let mut s = Session::new();
    s.add_document(DocState::new(wb, None, "t".into()));
    s.active_mut().expect("doc").sync_join(&meta, (900_000, 1000), rev, 0).expect("join");
    room.clients[1] = Client { s, seen: rev as usize };
    room.settle();
    let z = |room: &mut Room, i: usize| room.clients[i].doc().wb.active().expect("sheet").obj_z.clone();
    assert_eq!(z(&mut room, 1), z(&mut room, 0));
    let initial: Vec<String> = (0..3).map(crate::sync_frac::initial).collect();
    assert_ne!(z(&mut room, 1).into_values().collect::<Vec<_>>(), initial, "the keys of the move, not ones made afresh");
    // Moved again after joining: the same for both.
    room.clients[1].s.execute("arrange.sendBackward", json!({"kind": "chart", "id": ids[1]})).expect("back");
    room.settle();
    assert_converged(&mut room, 0);
    assert_eq!(chart_ids(&mut room, 1), chart_ids(&mut room, 0));
}

/// A move not yet confirmed when the page resets is laid again on the reopened copy (keys from
/// the meta, the file has none) and goes out as the same one write.
#[test]
fn a_bring_forward_laid_again_after_a_reset_goes_out_once() {
    let (mut room, ids) = three_charts();
    room.clients[0].s.execute("arrange.bringForward", json!({"kind": "chart", "id": ids[0], "toFront": true})).expect("front");
    // Others go on meanwhile (nothing of theirs reaches client 0).
    room.clients[1].s.execute("arrange.sendBackward", json!({"kind": "chart", "id": ids[2], "toBack": true})).expect("back");
    room.flush(1);
    room.deliver(1, usize::MAX);
    let u = room.clients[0].doc().sync_take_unconfirmed().expect("unconfirmed");
    let (wb, meta, rev) = room.clients[1].doc().sync_snapshot().expect("snapshot");
    let bytes = gridcraft_xlsx::write_xlsx(&wb).expect("write");
    let (back, _) = gridcraft_xlsx::read_xlsx(&bytes).expect("read");
    let mut s = Session::new();
    s.add_document(DocState::new(back, None, "t".into()));
    let d = s.active_mut().expect("doc");
    d.sync_join(&meta, (9000, 1000), rev, 0).expect("join");
    assert_eq!(d.sync_reapply(u).expect("reapply"), 0);
    room.clients[0] = Client { s, seen: rev as usize };
    let from = room.server.log.len();
    room.flush(0);
    let sent: Vec<&Op> = room.server.log[from..].iter().flat_map(|e| &e.3).collect();
    assert!(
        matches!(sent.as_slice(), [Op::Obj { edit: crate::sync_obj::ObjEdit::Put { item, props: Some(p), .. }, .. }] if p == &vec!["z".to_string()] && item["id"].as_u64() == Some(ids[0])),
        "{sent:?}"
    );
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(chart_ids(&mut room, i), vec![ids[2], ids[1], ids[0]], "c{i}");
    }
}

/// Keys given when the room opens are no change to save.
#[test]
fn opening_a_room_leaves_a_saved_workbook_saved() {
    let room = Room::new(2);
    for c in &room.clients {
        assert!(!c.s.doc().expect("doc").is_dirty());
        assert!(!c.s.doc().expect("doc").wb.active().expect("sheet").obj_z.is_empty(), "the chart has a key");
    }
}

#[test]
fn a_meta_without_stacking_keys_or_with_wrong_ones_is_turned_down() {
    let (mut room, _) = three_charts();
    let (wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    let mut wb = wb;
    for sh in &mut wb.sheets {
        std::sync::Arc::make_mut(sh).obj_z.clear();
    }
    let join = |m: &serde_json::Value| {
        let mut s = Session::new();
        s.add_document(DocState::new(wb.clone(), None, "t".into()));
        s.active_mut().expect("doc").sync_join(&m.to_string(), (900_000, 1000), rev, 0)
    };
    let m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    assert!(join(&m).is_ok());
    // Keys made here from the order would differ from the room's: the meta is turned down.
    let mut none = m.clone();
    none["zs"] = json!([]);
    assert!(join(&none).is_err(), "no keys");
    let mut gone = m.clone();
    gone.as_object_mut().expect("object").remove("zs");
    assert!(join(&gone).is_err(), "no zs");
    use crate::sync_pack::Texts;
    let keys = Texts::unpack(m["zs"][0][2].as_str().expect("packed")).expect("keys").0;
    let packed = |l: &[&String]| Texts(l.iter().map(|k| k.to_string()).collect()).pack();
    let not_keys = Texts(vec!["0001i".into(), "0001i0".into(), "0002i".into()]).pack();
    let cut = m["zs"][0][2].as_str().expect("packed")[..4].to_string();
    for bad in [packed(&[&keys[0], &keys[1]]), not_keys, packed(&[&keys[1], &keys[0], &keys[2]]), cut, "[]".to_string()] {
        let mut x = m.clone();
        x["zs"][0][2] = json!(bad);
        assert!(join(&x).is_err(), "{bad}");
    }
}

/// A meta comes from whoever saved: a chart series field past the four a series has, ids past
/// the leases or a sheet twice are turned down with an error (not a panic), and the lease asked
/// for does not climb past what the server gives.
#[test]
fn a_meta_with_values_out_of_range_is_turned_down() {
    let (mut room, _) = three_charts();
    let (wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    let join = |m: &serde_json::Value| {
        let mut s = Session::new();
        s.add_document(DocState::new(wb.clone(), None, "t".into()));
        s.active_mut().expect("doc").sync_join(&m.to_string(), (900_000, 1000), rev, 0)
    };
    let m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    assert!(join(&m).is_ok());
    let chart = m["recs"].as_array().expect("recs").iter().position(|r| r[1] == "Chart").expect("a chart's anchor");
    // The lists are packed: each is read, changed and packed again (the starting keys by their place).
    use crate::sync_pack::{Ids, Recs, Start};
    let start = |e: &serde_json::Value| {
        Start::new(e[0].as_u64().expect("sheet"), serde_json::from_value(e[1].clone()).expect("kind"), 0)
    };
    let recs = |f: &dyn Fn(&mut crate::sync_anchor::Rec)| {
        let mut x = m.clone();
        let st = start(&x["recs"][chart]);
        let mut r = Recs::unpack(x["recs"][chart][2].as_str().expect("packed"), Some(&st)).expect("recs");
        f(&mut r.0[0].1);
        x["recs"][chart][2] = json!(r.pack(Some(&st)));
        x
    };
    let x = recs(&|r| {
        r.series = vec![crate::sync_anchor::Slot { series: 0, field: 99, part: [[0, 0], [0, 0]], meta: 0 }];
    });
    assert!(join(&x).is_err(), "a series field past the four");
    let x = recs(&|r| r.float = Some((f32::INFINITY, 0.0, true)));
    assert!(join(&x).is_err(), "an offset that is not a number");
    let mut x = m.clone();
    x["sheets"][0] = json!(i64::MAX);
    assert!(join(&x).is_err(), "a sheet id past the leases");
    let top = DocState::sync_max_id(Some(&x.to_string()), 1);
    assert!(top < crate::sync_check::MAX_ID, "the lease asked for: {top}");
    let mut x = m.clone();
    let st = start(&x["keys"][0]);
    let mut keys = Ids::unpack(x["keys"][0][2].as_str().expect("packed"), Some(&st)).expect("keys");
    keys.0[0] = 1u64 << 50;
    x["keys"][0][2] = json!(keys.pack(Some(&st)));
    assert!(join(&x).is_err(), "a key past the leases");
    assert!(DocState::sync_max_id(Some(&x.to_string()), 1) < crate::sync_check::MAX_ID);
}

#[test]
fn the_same_area_merged_twice_is_one_merge_and_nobody_is_told() {
    let mut room = Room::new(2);
    for i in 0..2 {
        room.clients[i].s.execute("home.mergeCells", json!({"range": "A10:B11"})).expect("merge");
    }
    room.settle();
    assert_converged(&mut room, 0);
    let want = vec!["D3:E4".to_string(), "A10:B11".to_string()];
    assert_eq!(merge_list(&mut room, 0), want);
    assert_eq!(merge_list(&mut room, 1), want);
    for i in 0..2 {
        assert!(room.clients[i].doc().sync_take_notices().is_empty());
    }
}

#[test]
fn a_line_put_in_a_deleted_range_does_not_bring_the_object_back() {
    // The conditional format covers rows 2-4. One person deletes all three; once everyone has seen
    // that, another puts a row where they were: the delete wins, the format stays gone.
    let mut room = Room::new(2);
    assert!(objects(&mut room, 0).contains("cf [\"B2:C4\"]"), "{}", objects(&mut room, 0));
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "2:4"})).expect("delete");
    room.settle();
    assert!(objects(&mut room, 1).contains("cf []"), "{}", objects(&mut room, 1));
    room.clients[1].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let o = objects(&mut room, i);
        assert!(o.contains("cf []"), "client {i}: {o}");
    }
}

#[test]
fn a_copied_sheet_follows_a_concurrent_rename_of_its_source() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("cell.set", json!({"cell": "A1", "input": "5"})).expect("set");
        room.clients[0].s.execute("cell.set", json!({"cell": "B1", "input": "=Sheet1!A1*2"})).expect("set");
        assert_converged(&mut room, 0);
        // One client copies the sheet while the other renames it.
        room.clients[0].s.execute("sheet.move", json!({"sheet": "Sheet1", "to": 1, "copy": true})).expect("copy");
        room.clients[1].s.execute("sheet.rename", json!({"sheet": "Sheet1", "name": "Renamed"})).expect("rename");
        room.flush(first);
        room.flush(1 - first);
        assert_converged(&mut room, 0);
        let d = room.clients[1].doc();
        let text = format!("{:?}", values(&d.wb));
        assert!(!text.contains("Error"), "{text}");
        assert!(
            d.wb.sheets.len() == 2
                && d.wb.sheets.iter().all(|s| s.cells.get(CellRef::parse("B1").expect("ref")).map(|c| c.value.clone()) == Some(Value::Number(10.0)))
        );
        assert!(d.wb.sheets.iter().any(|s| s.name == "Renamed"));
    }
}

#[test]
fn styles_travel_resolved_not_as_local_ids() {
    let mut room = Room::new(2);
    // Different style tables: client 1 interns an unrelated style first.
    room.clients[1].s.execute("home.bold", json!({"range": "H1", "on": true})).expect("bold");
    room.clients[0].s.execute("home.italic", json!({"range": "A1", "on": true})).expect("italic");
    assert_converged(&mut room, 0);
    let d = room.clients[1].doc();
    let st = d.wb.styles.get(d.wb.active().expect("sheet").style_id(CellRef::parse("A1").expect("ref")));
    assert!(st.font.italic);
}

#[test]
fn diff_of_unchanged_workbooks_is_empty() {
    let wb = base();
    assert!(diff(&wb, &wb).is_empty());
}

#[test]
fn random_edits_converge() {
    for seed in 1..=40u64 {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let n = 2 + (seed % 3) as usize;
        let mut room = Room::new(n);
        for _ in 0..120 {
            let i = rng.below(n as u64) as usize;
            match rng.below(5) {
                0 | 1 => random_edit(&mut rng, &mut room.clients[i]),
                2 => room.flush(i),
                _ => {
                    let max = 1 + rng.below(3) as usize;
                    room.deliver(i, max)
                }
            }
        }
        assert!(room.server.log.iter().map(|e| e.3.len()).sum::<usize>() > 15, "seed {seed}: the run made hardly any ops");
        assert_converged(&mut room, seed);
    }
}

/// Charts brought forward, sent back, added, moved and deleted by several people at once: everyone
/// ends with one stacking order, each chart once.
#[test]
fn random_stacking_converges() {
    let seeds: u64 = std::env::var("SYNC_SEEDS").ok().and_then(|v| v.parse().ok()).unwrap_or(200);
    let mut moves = 0;
    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let n = 2 + (seed % 2) as usize;
        let (mut room, _) = three_charts_in(n);
        for _ in 0..80 {
            let i = rng.below(n as u64) as usize;
            let ids = chart_ids(&mut room, i);
            match rng.below(8) {
                0..=2 if !ids.is_empty() => {
                    let id = ids[rng.below(ids.len() as u64) as usize];
                    let (cmd, key) = if rng.below(2) == 0 { ("arrange.bringForward", "toFront") } else { ("arrange.sendBackward", "toBack") };
                    drop(room.clients[i].s.execute(cmd, json!({"kind": "chart", "id": id, key: rng.below(2) == 0})));
                }
                3 if rng.below(3) == 0 => {
                    let r = 1 + rng.below(9);
                    drop(room.clients[i].s.execute("insert.chart", json!({"range": format!("H{r}:I{}", r + 1)})));
                }
                3 if !ids.is_empty() && ids.len() > 1 => {
                    let id = ids[rng.below(ids.len() as u64) as usize];
                    drop(room.clients[i].s.execute("chart.delete", json!({"chart": id})));
                }
                4 if rng.below(4) == 0 => drop(room.clients[i].s.execute("edit.undo", json!({}))),
                5 => room.flush(i),
                _ => {
                    let max = 1 + rng.below(3) as usize;
                    room.deliver(i, max)
                }
            }
        }
        room.settle();
        moves += room
            .server
            .log
            .iter()
            .flat_map(|e| &e.3)
            .filter(|o| matches!(o, Op::Obj { edit: crate::sync_obj::ObjEdit::Put { props: Some(p), .. }, .. } if p.iter().any(|x| x == "z")))
            .count();
        assert_converged(&mut room, seed);
        let order = chart_ids(&mut room, 0);
        for i in 1..n {
            assert_eq!(chart_ids(&mut room, i), order, "seed {seed} c{i}");
        }
        let mut uniq = order.clone();
        uniq.sort_unstable();
        uniq.dedup();
        assert_eq!(uniq.len(), order.len(), "seed {seed}: {order:?}");
        let sh = room.clients[0].doc().wb.active().expect("sheet").clone();
        let keys: Vec<Option<String>> = crate::sync_obj::ObjKind::Chart.items(&sh).iter().map(|c| c["z"].as_str().map(String::from)).collect();
        assert!(keys.iter().all(|k| k.as_deref().is_some_and(|k| crate::sync_frac::is_key(k) && k.len() <= 40)), "seed {seed}: {keys:?}");
    }
    assert!(moves > 10 * seeds as usize, "hardly any moves: {moves}");
}

/// Edits that also move rows, columns and sheets.
/// A new sheet mostly gets a random name of its own. A copy keeps its `Name (2)` half of the
/// time, so two people copying one sheet at once give two sheets one name (the room tells them
/// apart, see `two_copies_of_one_sheet_get_different_names`).
fn unique_names(rng: &mut Rng, c: &mut Client) {
    let copies = rng.below(2) == 0;
    let new: Vec<usize> = c
        .doc()
        .wb
        .sheets
        .iter()
        .enumerate()
        .filter(|(_, s)| s.sync_id != 1 && (s.name.starts_with("Sheet") || (copies && s.name.ends_with(')'))))
        .map(|(i, _)| i)
        .collect();
    for i in new {
        drop(c.s.execute("sheet.rename", json!({"sheet": i, "name": format!("N{}", rng.below(1_000_000))})));
    }
}

fn random_edit_structural(rng: &mut Rng, c: &mut Client) {
    let n = c.doc().wb.sheets.len() as u64;
    let sheet = rng.below(n);
    let line = |rng: &mut Rng| {
        let a = 1 + rng.below(6);
        format!("{a}:{}", a + rng.below(2))
    };
    let cell = |rng: &mut Rng| format!("{}{}", (b'A' + rng.below(5) as u8) as char, 1 + rng.below(6));
    match rng.below(38) {
        0..=3 => random_edit(rng, c),
        4 => drop(c.s.execute("home.insertRows", json!({"rows": line(rng), "sheet": sheet}))),
        5 => drop(c.s.execute("home.deleteRows", json!({"rows": line(rng), "sheet": sheet}))),
        6 => drop(c.s.execute(
            "home.insertColumns",
            json!({"cols": format!("{}:{}", (b'A' + rng.below(5) as u8) as char, (b'A' + rng.below(5) as u8) as char), "sheet": sheet}),
        )),
        7 => drop(c.s.execute(
            "home.deleteColumns",
            json!({"cols": format!("{}:{}", (b'B' + rng.below(4) as u8) as char, (b'B' + rng.below(4) as u8) as char), "sheet": sheet}),
        )),
        8 => {
            // Only points at a sheet this client has (the editor refuses a name that is not there).
            let target = c.doc().wb.sheets.iter().find(|s| s.sync_id == 1).map(|s| s.name.clone());
            if let Some(t) = target {
                drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": format!("={t}!{}+1", cell(rng))})));
            }
        }
        9 => {
            drop(c.s.execute("home.insertSheet", json!({"before": rng.below(n + 1)})));
            unique_names(rng, c);
        }
        10 => drop(c.s.execute("home.deleteSheet", json!({"sheet": sheet}))),
        11 => {
            drop(c.s.execute("sheet.move", json!({"sheet": sheet, "to": rng.below(n), "copy": rng.below(2) == 0})));
            unique_names(rng, c);
        }
        // A rename races with formulas that point at the sheet by name.
        13 | 14 => drop(c.s.execute("sheet.rename", json!({"sheet": sheet, "name": format!("R{}", rng.below(1_000_000))}))),
        15 | 16 => {
            let target = c.doc().wb.sheets.get(rng.below(n) as usize).map(|s| s.name.clone());
            if let Some(t) = target {
                drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": format!("='{t}'!{}+1", cell(rng))})));
            }
        }
        12 => drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": format!("{}", rng.below(9))}))),
        // Objects: ranges that concurrent line edits must move.
        17 => drop(c.s.execute("home.mergeCells", json!({"range": format!("{}:{}", cell(rng), cell(rng)), "sheet": sheet}))),
        18 => drop(c.s.execute(
            "home.conditionalFormat",
            json!({"range": format!("{}:{}", cell(rng), cell(rng)), "sheet": sheet, "rule": {"type": "cellIs", "operator": "greaterThan", "value": "2", "preset": "lightRedFill"}}),
        )),
        19 => drop(c.s.execute("data.validation", json!({"range": format!("{}:{}", cell(rng), cell(rng)), "sheet": sheet, "type": "whole", "operator": "between", "formula1": "1", "formula2": "9"}))),
        20 => drop(c.s.execute("insert.chart", json!({"range": format!("{}:{}", cell(rng), cell(rng)), "sheet": sheet}))),
        21 => drop(c.s.execute("review.newNote", json!({"cell": cell(rng), "sheet": sheet, "text": format!("n{}", rng.below(100))}))),
        22 => drop(c.s.execute("insert.link", json!({"cell": cell(rng), "sheet": sheet, "target": format!("https://e.com/{}", rng.below(100))}))),
        // Parts of a sheet only the editor's own screens change: the workbook is edited directly.
        23 | 24 => {
            let (a, b) = (CellRef::parse(&cell(rng)).expect("ref"), CellRef::parse(&cell(rng)).expect("ref"));
            let tag = rng.below(100);
            let d = c.doc();
            // The editor sees every change as it happens: a command before this edit is collected first.
            d.sync_collect();
            if let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(sheet as usize) {
                {
                    let r = gridcraft_model::EditRange {
                        title: format!("e{}", tag % 3),
                        ranges: vec![gridcraft_core::RangeRef::new(a, b)],
                        password: None,
                        security_descriptor: None,
                    };
                    // As `review.allowEditRanges` does: a range there already is changed where it is.
                    match sh.edit_ranges.iter().position(|e| e.title == r.title) {
                        Some(i) => sh.edit_ranges[i] = r,
                        None => sh.edit_ranges.push(r),
                    }
                }
            }
        }
        25 => {
            let at = CellRef::parse(&cell(rng)).expect("ref");
            let tag = rng.below(4) as u8;
            let d = c.doc();
            d.sync_collect();
            if let Some(sh) = Arc::make_mut(&mut d.wb).sheet_mut(sheet as usize) {
                sh.cell_pictures.insert(at, Arc::new(gridcraft_model::CellPicture { data: vec![tag, 1, 2], mime: "image/png".into(), alt: format!("p{tag}") }));
            }
        }
        // Sheet settings that are not cells: the print area moves with lines, the rest does not.
        26 => drop(c.s.execute("pageLayout.printArea", json!({"range": format!("{}:{}", cell(rng), cell(rng)), "clear": rng.below(4) == 0}))),
        27 => drop(c.s.execute("pageLayout.orientation", json!({"orientation": if rng.below(2) == 0 { "landscape" } else { "portrait" }}))),
        28 => {
            let on = c.doc().wb.active().is_some_and(|sh| sh.protection.is_some());
            drop(c.s.execute(if on { "review.unprotectSheet" } else { "review.protectSheet" }, json!({})));
        }
        29 => {
            let src = c.doc().wb.sheets.iter().find(|s| s.sync_id == 1).map(|s| s.name.clone());
            let dest = c.doc().wb.active().map(|s| s.name.clone());
            if let (Some(src), Some(dest)) = (src, dest) {
                drop(c.s.execute("insert.pivotTable", json!({"source": format!("'{src}'!$A$1:$C$2"), "destination": format!("'{dest}'!H8")})));
            }
        }
        30 => {
            let areas = ["rows", "columns", "values", "filters"];
            drop(c.s.execute("pivot.addField", json!({"field": format!("{}", 1 + rng.below(3)), "area": areas[rng.below(4) as usize]})));
        }
        // Defined names: put, changed, renamed and deleted, at both scopes, and used by formulas.
        31 => {
            let names: Vec<String> = c.doc().wb.sheets.iter().map(|s| s.name.clone()).collect();
            let scope = if rng.below(2) == 0 { "Workbook".to_string() } else { names[sheet as usize].clone() };
            let target = &names[rng.below(n) as usize];
            let name = format!("N{}", rng.below(4));
            let refers = format!("='{target}'!$B${}:$C${}", 1 + rng.below(6), 3 + rng.below(6));
            match rng.below(4) {
                0 => drop(c.s.execute("formulas.deleteName", json!({"name": name, "scope": scope}))),
                1 => drop(c.s.execute(
                    "formulas.defineName",
                    json!({"name": format!("N{}", rng.below(4)), "refersTo": refers, "scope": scope, "oldName": name, "oldScope": scope}),
                )),
                _ => drop(c.s.execute("formulas.defineName", json!({"name": name, "refersTo": refers, "scope": scope, "comment": format!("c{}", rng.below(3))}))),
            }
        }
        32 => drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": format!("=SUM(N{})", rng.below(4))}))),
        // Workbook settings.
        33 => drop(match rng.below(4) {
            0 => c.s.execute("file.properties", json!({"title": format!("t{}", rng.below(5))})),
            // (Not iterative calculation: a circular reference then starts from the value it shows, so
            // its value depends on how often each client worked it out; see the module comment.)
            1 => c.s.execute("formulas.calculationOptions", json!({"maxIterations": 1 + rng.below(9)})),
            2 => c.s.execute("pageLayout.theme", json!({"name": (["Craft", "Ocean", "Ember"])[rng.below(3) as usize]})),
            _ => c.s.execute("review.protectWorkbook", json!({})),
        }),
        34 => drop(c.s.execute("home.newCellStyle", json!({"name": format!("S{}", rng.below(3)), "fromCell": cell(rng)}))),
        // Tables made and renamed at once (names are unique in the workbook).
        35 => {
            let r = 8 + rng.below(6);
            let col = (b'A' + rng.below(5) as u8) as char;
            drop(c.s.execute("insert.table", json!({"range": format!("{col}{r}:{col}{}", r + 1), "sheet": sheet, "header": true})));
        }
        36 => {
            let names: Vec<String> = c.doc().wb.sheets.iter().flat_map(|s| s.tables.iter().map(|t| t.name.clone())).collect();
            if !names.is_empty() {
                let t = names[rng.below(names.len() as u64) as usize].clone();
                drop(c.s.execute("table.rename", json!({"table": t, "name": format!("T{}", rng.below(3))})));
            }
        }
        // A formula naming a table (it follows when the table steps aside for one made at once).
        37 => {
            let names: Vec<String> = c.doc().wb.sheets.iter().flat_map(|s| s.tables.iter().map(|t| t.name.clone())).collect();
            if !names.is_empty() {
                let t = &names[rng.below(names.len() as u64) as usize];
                let f = if rng.below(2) == 0 { format!("=ROWS({t})") } else { format!("=COUNTA({t}[#All])") };
                drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": f})));
            }
        }
        _ => drop(c.s.execute("cell.set", json!({"cell": cell(rng), "sheet": sheet, "input": format!("{}", rng.below(50))}))),
    };
}

/// Whether a resync or keys given out afresh fail the test: always, unless `SYNC_STRICT=0`
/// (to list them with `SYNC_HEAL_REPORT` while looking into one).
fn strict() -> bool {
    std::env::var_os("SYNC_STRICT").is_none_or(|v| v != "0")
}

#[test]
fn random_structural_edits_converge() {
    structural_fuzz(false);
}

/// The same with undo and redo of one's own edits among them (a run of its own, so that the
/// seeds above keep their edits).
#[test]
fn random_structural_edits_with_undo_converge() {
    structural_fuzz(true);
}

/// Seeds past the default run that once broke tables, kept so they stay fixed (the undo ones
/// take a path no hand-built case reached: an undo that lays two columns back, its table change
/// writing both the list and the span).
#[test]
fn structural_seeds_that_broke_tables_converge() {
    structural_fuzz_seeds(false, &[5803]);
    structural_fuzz_seeds(true, &[4048, 5667, 7645, 7911, 7975, 8096]);
}

/// Seed 6824 of the undo fuzz (sim-impl-grid.md "12-03 엔진 undo", 6824): a column put in just
/// past a table end whose line had died, by one who had not seen it die, is inside the table by the
/// ids but outside by the positions. The confirmed model names it in the transform; the local model,
/// which never went through that transform, has no name for it. A known limit of the ops in 0.15.0
/// (columns with ids of their own are for 0.16.0): the idle resync sets the table to the server's,
/// so all agree after it, a formula on the column too, and the person's undo and selection hold.
#[test]
fn structural_seed_6824_agrees_after_the_idle_resync() {
    let mut room = structural_room(true, 6824);
    room.settle();
    let healed = room.clients[0].doc().sync_healed();
    assert!(!healed.is_empty() && healed.iter().all(|h| h.starts_with("Table of sheet")), "only the table is mended: {healed:?}");
    tables_fit(&mut room);
    let sel = room.clients[0].doc().selection.clone();
    room.clients[1].s.execute("cell.set", json!({"cell": "H22", "input": "=COUNTA(T0[Column3])"})).expect("formula");
    room.settle();
    let at = |room: &mut Room, i: usize| room.clients[i].doc().wb.sheets[0].cell(gridcraft_core::CellRef::new(21, 7)).map(|c| c.value.clone());
    for i in 1..room.clients.len() {
        assert_eq!(at(&mut room, 0), at(&mut room, i), "client {i}: a formula on the column");
    }
    assert_eq!(room.clients[0].doc().selection, sel, "the selection stays");
    // The person's undo goes on as before.
    room.clients[0].s.execute("cell.set", json!({"cell": "A30", "input": "7"})).expect("write");
    room.settle();
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
    room.settle();
    assert!(room.clients[1].doc().wb.sheets[0].cell(gridcraft_core::CellRef::new(29, 0)).is_none_or(|c| c.value == gridcraft_core::Value::Empty), "undone");
    room.clients[0].s.execute("edit.undo", json!({})).ok();
    tables_fit(&mut room);
    let n = room.clients[0].doc().sync_healed().len();
    room.settle();
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        assert_eq!(d.sync_pending(), 0);
    }
    assert_eq!(room.clients[0].doc().sync_healed().len(), n, "no more mending after");
}

/// Seeds of the undo fuzz whose table definition the idle resync is known to set to the server's
/// (a heal, still recorded so that a new table bug is not covered up): STRICT lets their table heals
/// pass, and only those; that all end the same is checked as for any seed.
/// - 6824: a column put in just past a dead table end is named by the transform only
///   (sim-impl-grid.md "12-03 엔진 undo", 6824; known limit of 0.15.0, column ids for 0.16.0).
const UNDO_TABLE_HEALS_KNOWN: &[u64] = &[6824];

/// `SYNC_FROM=n`: a fuzz starts at seed `n` (a long run split in parts), else at `first`.
fn seed_from(first: u64) -> u64 {
    std::env::var("SYNC_FROM").ok().and_then(|x| x.parse().ok()).unwrap_or(first)
}

fn structural_fuzz(undo: bool) {
    let seeds: u64 = std::env::var("SYNC_SEEDS").ok().and_then(|x| x.parse().ok()).unwrap_or(60);
    structural_fuzz_seeds(undo, &(seed_from(1)..=seeds).collect::<Vec<_>>());
}

/// The room after the random edits of a structural fuzz seed (not settled).
fn structural_room(undo: bool, seed: u64) -> Room {
    let mut rng = Rng(seed.wrapping_mul(0xD1B5_4A32_D192_ED03) | 1);
    // (Each seed hands out the same leases, run alone or after the others.)
    NEXT_LEASE.with(|c| c.set(100_000 * seed));
    let n = 2 + (seed % 3) as usize;
    let mut room = Room::new(n);
    // `SYNC_REJOIN=k`: about one step in `k` a client resyncs with its edits laid again.
    let rejoin: Option<u64> = std::env::var("SYNC_REJOIN").ok().and_then(|x| x.parse().ok());
    for _ in 0..150 {
        let i = rng.below(n as u64) as usize;
        if let Some(k) = rejoin
            && rng.below(k) == 0
            && room.clients[i].doc().sync_inflight_seq().is_none()
        {
            let from = (0..n).max_by_key(|&j| room.clients[j].seen).unwrap_or(i);
            rejoin_client(&mut room, i, from);
            continue;
        }
        match rng.below(5) {
            0..=2 if undo && rng.below(6) == 0 => {
                let c = if rng.below(3) == 0 { "edit.redo" } else { "edit.undo" };
                drop(room.clients[i].s.execute(c, json!({})));
            }
            0..=2 => random_edit_structural(&mut rng, &mut room.clients[i]),
            3 => room.flush(i),
            _ => {
                let max = 1 + rng.below(3) as usize;
                room.deliver(i, max)
            }
        }
    }
    room
}

fn structural_fuzz_seeds(undo: bool, list: &[u64]) {
    let seeds = list.last().copied().unwrap_or(0);
    for &seed in list {
        if std::env::var("SYNC_SEED").is_ok_and(|x| x != seed.to_string()) {
            continue;
        }
        let mut room = structural_room(undo, seed);
        assert_converged_with(&mut room, seed, undo && UNDO_TABLE_HEALS_KNOWN.contains(&seed));
        // Keys given out afresh would cover up objects that went astray.
        let redone = crate::sync_obj::KEYS_REDONE.with(|c| c.replace(0));
        if strict() {
            assert_eq!(redone, 0, "seed {seed}: object keys were given out afresh");
        }
        if std::env::var_os("SYNC_STATS").is_some() && seed + 1 == seeds {
            eprintln!(
                "STATS heals {} object-order-only {} resolved-again {}",
                crate::sync::HEALS_TOTAL.load(std::sync::atomic::Ordering::Relaxed),
                crate::sync::ORDER_ALIGNS.load(std::sync::atomic::Ordering::Relaxed),
                crate::sync::RESOLVED_AGAIN.load(std::sync::atomic::Ordering::Relaxed)
            );
            for (k, n) in crate::sync::HEAL_KINDS.lock().expect("kinds").iter() {
                eprintln!("HEALKIND {n:4} {k}");
            }
        }
    }
    if gc_window().is_some() {
        eprintln!(
            "GCSTATS dropped runs {} resyncs {}",
            crate::sync::GC_DROPPED.with(std::cell::Cell::get),
            GC_RESYNCS.with(std::cell::Cell::get)
        );
    }
}

/// Timing of a remote row insert into a big sheet next to the same insert done locally. Run with
/// `cargo test --release -p gridcraft-engine --lib big_sheet_timing -- --ignored --nocapture`.
#[test]
#[ignore]
fn big_sheet_timing() {
    let rows = 100_000usize;
    let mut s = Session::new();
    s.new_workbook();
    let values: Vec<serde_json::Value> = (0..rows).map(|r| json!([r, format!("=A{}*2", r + 1), format!("=SUM(A{}:B{})", r.max(1), r + 1)])).collect();
    s.execute("range.setValues", json!({"range": "A1", "values": values})).expect("fill");
    let mut wb = (*s.doc().expect("doc").wb).clone();
    // 1000 objects whose ranges the insert has to move.
    if let Some(sh) = wb.sheet_mut(0) {
        sh.merges = (0..1000u32).map(|i| gridcraft_core::RangeRef::new(CellRef::new(200 + 2 * i, 0), CellRef::new(200 + 2 * i, 1))).collect();
    }
    let mut room = Room { server: Server::default(), clients: Vec::new() };
    for k in 0..2 {
        let mut s = Session::new();
        s.add_document(DocState::new(wb.clone(), None, "t".into()));
        s.active_mut().expect("doc").sync_enable(&[1], (1000 * (k + 1), 1000), 0, 0).expect("enable");
        room.clients.push(Client { s, seen: 0 });
    }
    #[allow(clippy::disallowed_methods)]
    let t = std::time::Instant::now();
    room.clients[0].s.execute("home.insertRows", json!({"rows": "50:50"})).expect("insert");
    let local = t.elapsed();
    room.flush(0);
    #[allow(clippy::disallowed_methods)]
    let t = std::time::Instant::now();
    room.deliver(1, usize::MAX);
    let remote = t.elapsed();
    #[allow(clippy::disallowed_methods)]
    let t = std::time::Instant::now();
    room.flush(1);
    room.deliver(0, usize::MAX);
    let confirm = t.elapsed();
    eprintln!("100k rows, 1000 merges: local insert {local:?}, remote insert {remote:?}, confirm round {confirm:?}");
    // One who only watches, after the insert: the other's one-cell edits arrive one by one (and
    // the sender's own come back confirmed), then 50 waiting ones in 50 calls (one a message, as
    // the host takes them) and 50 in one call.
    let (mut each, mut acks) = (Vec::new(), Vec::new());
    for k in 0..50 {
        room.clients[0].s.execute("range.setValues", json!({"range": format!("A{}", 1000 + 7 * k), "values": [[k]]})).expect("edit");
        room.flush(0);
        let from = t.elapsed();
        room.deliver(1, usize::MAX);
        each.push(t.elapsed() - from);
        let from = t.elapsed();
        room.deliver(0, usize::MAX);
        acks.push(t.elapsed() - from);
    }
    each.sort();
    acks.sort();
    let waiting = |room: &mut Room, at: usize| {
        for k in 0..50 {
            room.clients[0].s.execute("range.setValues", json!({"range": format!("A{}", at + 7 * k), "values": [[k]]})).expect("edit");
            room.flush(0);
            room.deliver(0, usize::MAX);
        }
    };
    waiting(&mut room, 2000);
    let from = t.elapsed();
    for _ in 0..50 {
        room.deliver(1, 1);
    }
    let one_by_one = (t.elapsed() - from) / 50;
    waiting(&mut room, 3000);
    let from = t.elapsed();
    room.deliver(1, usize::MAX);
    let at_once = (t.elapsed() - from) / 50;
    eprintln!(
        "watching: a one-cell edit received {:?} (median) {:?} (most), own confirmed {:?} (median); 50 waiting: {one_by_one:?} each one a call, {at_once:?} each in one call",
        each[25], each[49], acks[25]
    );
    // Crossed inserts on the same sheet: the replay of my unconfirmed insert on the confirmed
    // model (positions, names and formulas) runs when the other one's arrives.
    room.clients[1].s.execute("home.insertRows", json!({"rows": "60:60"})).expect("insert");
    room.clients[0].s.execute("home.insertRows", json!({"rows": "70:70"})).expect("insert");
    room.flush(0);
    let from = t.elapsed();
    room.deliver(1, usize::MAX);
    let crossed = t.elapsed() - from;
    let from = t.elapsed();
    room.flush(1);
    room.deliver(0, usize::MAX);
    room.deliver(1, usize::MAX);
    let crossed_back = t.elapsed() - from;
    eprintln!("crossed inserts: the other one's arriving {crossed:?}, both ordered back {crossed_back:?}");
    if std::env::var("BIG_ONLY").is_ok() {
        return;
    }
    // A rename with 100 defined names: the names and every formula cell are compared as they travel.
    for k in 0..100 {
        room.clients[0].s.execute("formulas.defineName", json!({"name": format!("Name_{k}"), "refersTo": format!("=Sheet1!$A${}:$B${}", k + 1, k + 9)})).expect("name");
    }
    room.settle();
    let from = t.elapsed();
    room.clients[0].s.execute("sheet.rename", json!({"sheet": 0, "name": "Big"})).expect("rename");
    room.flush(0);
    let renamed = t.elapsed() - from;
    let from = t.elapsed();
    room.deliver(1, usize::MAX);
    let renamed_remote = t.elapsed() - from;
    let from = t.elapsed();
    room.deliver(0, usize::MAX);
    let renamed_back = t.elapsed() - from;
    eprintln!("rename with 100 names: local {renamed:?}, remote {renamed_remote:?}, confirm round {renamed_back:?}");
    // The lines standing in a span two people deleted at once, kept aside (1000 rows, 2 columns).
    let wb = room.clients[0].doc().wb.clone();
    let from = t.elapsed();
    let (r, c) = (crate::sync::stash_len(&wb, 0, true, 100, &[(0, 1000)]), crate::sync::stash_len(&wb, 0, false, 0, &[(0, 2)]));
    eprintln!("stash of 1000 rows ({r} cells) and 2 columns ({c} cells): {:?}", t.elapsed() - from);
    // A long session: two people put a row in and take one out by turns (5000 rows, 1000
    // merges); the id lists grow by a run or so an edit (they are never cut down). The cost of
    // 100 edits at each twentieth of the session, and then the runs, the size of the meta a
    // saved copy carries and the time of working the merges out. `LONG_EDITS` sets the length
    // (2000 by default).
    // `LONG_ROWS=n`: the edits fall in the first `n` rows, with a merge every 100 of them
    // (by default 3000 rows and 1000 merges in the first 2000).
    let edits: u32 = std::env::var("LONG_EDITS").ok().and_then(|x| x.parse().ok()).unwrap_or(2000).max(2000);
    let span: Option<u32> = std::env::var("LONG_ROWS").ok().and_then(|x| x.parse().ok());
    let (rows, merges, gap) = span.map_or((3000, 1000, 2), |n| (n.max(20) - 10, n / 100, 100));
    let mut wb = Workbook::new();
    if let Some(sh) = wb.sheet_mut(0) {
        sh.merges = (0..merges).map(|i| gridcraft_core::RangeRef::new(CellRef::new(gap * i, 0), CellRef::new(gap * i, 1))).collect();
    }
    let mut room = Room::with(wb, 2);
    let step = edits / 20;
    let (mut lap, mut laps) = (std::time::Duration::ZERO, Vec::new());
    for k in 0..edits {
        let from = t.elapsed();
        let (cmd, row) = if k % 2 == 0 { ("home.insertRows", 7 + (k * 37) % rows) } else { ("home.deleteRows", 5 + (k * 53) % rows) };
        room.clients[(k % 2) as usize].s.execute(cmd, json!({"rows": format!("{row}:{row}")})).expect("edit");
        room.settle();
        if k % step < 100 {
            lap += t.elapsed() - from;
        }
        if k % step == 99 {
            let d = room.clients[0].doc();
            let runs = d.sync_line_ids().expect("ids").0.get(&(1, true)).map_or(0, |l| l.run_count());
            // What one who comes in now receives besides the file, and one working out of the merges.
            let text = d.sync_snapshot().map(|x| x.1).unwrap_or_default();
            let meta = text.len();
            // How much of it each part takes (KB).
            let parts: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let part = |k: &str| parts.get(k).map_or(0, |v| v.to_string().len() / 1024);
            let parts = format!("lids {} recs {} keys {} order {}", part("lids"), part("recs"), part("keys"), part("order"));
            let from = t.elapsed();
            d.sync_settle_merges();
            let settle = t.elapsed() - from;
            laps.push(format!("{}: {lap:?} ({runs} runs, meta {} KB [{parts}], settle {settle:?})", k - 99, meta / 1024));
            lap = std::time::Duration::ZERO;
        }
    }
    eprintln!("long session of {edits} edits, 100 edits from: {}", laps.join(", "));
}

/// Every pair of concurrent line edits (one of each client, both orders of delivery, rows and
/// columns) leaves the objects the same everywhere without the resync having to change anything.
/// One client makes two line edits in a row, the other one: every combination (rows only).
#[test]
fn every_two_line_edits_against_one_converge_with_the_objects() {
    let edit = |ins: bool, a: u32, n: u32| -> (&'static str, serde_json::Value) {
        let cmd = if ins { "home.insertRows" } else { "home.deleteRows" };
        (cmd, json!({ "rows": format!("{}:{}", a + 1, a + n) }))
    };
    let mut ops: Vec<(bool, u32, u32)> = Vec::new();
    for ins in [true, false] {
        for a in 0..6u32 {
            for n in 1..=2u32 {
                ops.push((ins, a, n));
            }
        }
    }
    let mut failures = Vec::new();
    for &o1 in &ops {
        for &o2 in &ops {
            for &b in &ops {
                for first in [0usize, 1] {
                    let mut room = Room::new(2);
                    let run = |room: &mut Room, i: usize, o: (bool, u32, u32)| {
                        let (c, p) = edit(o.0, o.1, o.2);
                        room.clients[i].s.execute(c, p).is_ok()
                    };
                    if !(run(&mut room, 0, o1) && run(&mut room, 0, o2) && run(&mut room, 1, b)) {
                        continue;
                    }
                    room.flush(first);
                    room.flush(1 - first);
                    room.settle();
                    let healed: Vec<String> = (0..2).flat_map(|i| room.clients[i].doc().sync_healed()).collect();
                    let same = normalized(&room.clients[0].doc().sync_confirmed().expect("c"))
                        == normalized(&room.clients[1].doc().sync_confirmed().expect("c"))
                        && normalized(&room.clients[0].doc().wb) == normalized(&room.clients[1].doc().wb);
                    let ids: Vec<_> = (0..2).map(|i| room.clients[i].doc().sync_line_ids().expect("ids")).collect();
                    let ids_ok = ids[0] == ids[1] && ids[0].0 == ids[0].1;
                    if !ids_ok && failures.is_empty() {
                        let show = |l: &crate::sync::Lids| format!("{:?}", l.iter().map(|(k, v)| (k.0, k.1, v.debug_runs())).collect::<Vec<_>>());
                        for (i, x) in ids.iter().enumerate() {
                            eprintln!("c{i} local {} confirmed {}", show(&x.0), show(&x.1));
                        }
                    }
                    if !healed.is_empty() || !same || !ids_ok {
                        failures.push(format!(
                            "a {o1:?} then {o2:?}, b {b:?}, first {first}: ids {ids_ok} healed {}",
                            healed.iter().map(|h| h.chars().take(500).collect::<String>()).collect::<Vec<_>>().join(" ; ")
                        ));
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} failures, first:\n{}", failures.len(), failures.iter().take(2000).cloned().collect::<Vec<_>>().join("\n"));
    assert_eq!(crate::sync::ID_MISMATCH_HERE.with(|c| c.get()), 0, "line ids and positions disagreed");
}

#[test]
fn every_pair_of_line_edits_converges_with_the_objects() {
    let edit = |ins: bool, rows: bool, a: u32, n: u32| -> (&'static str, serde_json::Value) {
        let (cmd, key) = match (ins, rows) {
            (true, true) => ("home.insertRows", "rows"),
            (false, true) => ("home.deleteRows", "rows"),
            (true, false) => ("home.insertColumns", "cols"),
            (false, false) => ("home.deleteColumns", "cols"),
        };
        let name = |i: u32| if rows { format!("{}", i + 1) } else { ((b'A' + i as u8) as char).to_string() };
        (cmd, json!({ key: format!("{}:{}", name(a), name(a + n - 1)) }))
    };
    let mut failures = Vec::new();
    for rows in [true, false] {
        for (ia, ib) in [(true, true), (true, false), (false, true), (false, false)] {
            for a in 0..8u32 {
                for na in 1..=3u32 {
                    for b in 0..8u32 {
                        for nb in 1..=2u32 {
                            for first in [0usize, 1] {
                                let mut room = Room::new(2);
                                let (c0, p0) = edit(ia, rows, a, na);
                                let (c1, p1) = edit(ib, rows, b, nb);
                                if room.clients[0].s.execute(c0, p0).is_err() || room.clients[1].s.execute(c1, p1).is_err() {
                                    continue;
                                }
                                room.flush(first);
                                room.flush(1 - first);
                                room.settle();
                                let healed: Vec<String> = (0..2).flat_map(|i| room.clients[i].doc().sync_healed()).collect();
                                let same = normalized(&room.clients[0].doc().sync_confirmed().expect("c"))
                                    == normalized(&room.clients[1].doc().sync_confirmed().expect("c"))
                                    && normalized(&room.clients[0].doc().wb) == normalized(&room.clients[1].doc().wb);
                                if (!healed.is_empty() || !same) && std::env::var_os("SYNC_DUMP_FAIL").is_some() && failures.is_empty() {
                                    dump(&room);
                                    for i in 0..2 {
                                        let d = room.clients[i].doc();
                                        let show = |wb: &Workbook| {
                                            wb.sheets[0]
                                                .tables
                                                .iter()
                                                .map(|t| {
                                                    format!(
                                                        "{:?}..{:?} {:?}",
                                                        t.range.start,
                                                        t.range.end,
                                                        t.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()
                                                    )
                                                })
                                                .collect::<Vec<_>>()
                                        };
                                        eprintln!(
                                            "c{i} local {:?} confirmed {:?} healed {}",
                                            show(&d.wb),
                                            show(&d.sync_confirmed().unwrap()),
                                            d.sync_healed().len()
                                        );
                                    }
                                }
                                let ids: Vec<_> = (0..2).map(|i| room.clients[i].doc().sync_line_ids().expect("ids")).collect();
                                let ids_ok = ids[0] == ids[1] && ids[0].0 == ids[0].1;
                                if !healed.is_empty() || !same || !ids_ok {
                                    failures.push(format!(
                                        "rows {rows} ids {ids_ok} ins {ia}/{ib} a {a}x{na} b {b}x{nb} first {first}: healed {}",
                                        healed.iter().map(|h| h.chars().take(700).collect::<String>()).collect::<Vec<_>>().join(" ; ")
                                    ));
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} failures, first:\n{}", failures.len(), failures.iter().take(400).cloned().collect::<Vec<_>>().join("\n"));
}

/// The minimal counterexample of the dead-end class: A inserts a line inside a range and deletes
/// the range's first line, B deletes that line too.
#[test]
fn dead_start_after_a_concurrent_insert_and_delete_agree() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        let ex = |room: &mut Room, i: usize, c: &str, p: serde_json::Value| room.clients[i].s.execute(c, p).expect("run");
        ex(&mut room, 0, "home.insertRows", json!({"rows": "3:3"}));
        ex(&mut room, 0, "home.deleteRows", json!({"rows": "2:2"}));
        ex(&mut room, 1, "home.deleteRows", json!({"rows": "2:2"}));
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        let show = |room: &mut Room, i: usize| {
            let d = room.clients[i].doc();
            let cf = |wb: &Workbook| format!("{:?}", wb.sheets[0].cond_formats.iter().map(|c| c.ranges.clone()).collect::<Vec<_>>());
            format!(
                "c{i} local {} confirmed {} healed {:?}",
                cf(&d.wb),
                cf(&d.sync_confirmed().expect("c")),
                d.sync_healed().iter().map(|h| h.chars().take(300).collect::<String>()).collect::<Vec<_>>()
            )
        };
        let (s0, s1) = (show(&mut room, 0), show(&mut room, 1));
        eprintln!("first {first}: {s0} | {s1}");
        for i in 0..2 {
            assert!(room.clients[i].doc().sync_healed().is_empty(), "first {first} client {i} healed");
        }
    }
}

/// A column inserted in a table while another person deletes the table's columns: the table is
/// hidden for the one and gets the change for the other, and both end with the same columns.
#[test]
fn a_table_change_reaches_a_table_whose_range_is_deleted() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        let ex = |room: &mut Room, i: usize, c: &str, p: serde_json::Value| room.clients[i].s.execute(c, p).expect("run");
        ex(&mut room, 0, "home.insertColumns", json!({"cols": "H:H"}));
        ex(&mut room, 1, "home.deleteColumns", json!({"cols": "G:H"}));
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        let cols =
            |wb: &Workbook| wb.sheets[0].tables.iter().map(|t| t.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "first {first} c{i}: {:?}", d.sync_healed());
            assert_eq!(cols(&d.wb), cols(&d.sync_confirmed().expect("confirmed")), "first {first} c{i}");
        }
        assert_eq!(cols(&room.clients[0].doc().wb), cols(&room.clients[1].doc().wb), "first {first}");
    }
}

/// Two people copy the same sheet at once: both copies would be `Sheet1 (2)`. The one ordered
/// first keeps the name, the other becomes `Sheet1 (3)`, on every client, and a row put into one
/// copy never moves the formulas of the other (formulas follow sheets by name).
#[test]
fn two_copies_of_one_sheet_get_different_names() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        let ex = |room: &mut Room, i: usize, c: &str, p: serde_json::Value| room.clients[i].s.execute(c, p).expect("run");
        ex(&mut room, 0, "sheet.move", json!({"sheet": 0, "to": 1, "copy": true}));
        ex(&mut room, 1, "sheet.move", json!({"sheet": 0, "to": 1, "copy": true}));
        ex(&mut room, 0, "cell.set", json!({"cell": "B2", "sheet": 1, "input": "=D4*2"}));
        ex(&mut room, 1, "cell.set", json!({"cell": "B2", "sheet": 1, "input": "=D4*2"}));
        room.flush(first);
        // The other one sees the first copy while its own is not confirmed yet, and puts a row into its copy.
        room.deliver(1 - first, usize::MAX);
        ex(&mut room, 1 - first, "home.insertRows", json!({"rows": "2:2", "sheet": 1}));
        room.settle();
        assert_converged(&mut room, 0);
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "first {first} c{i}: {:?}", d.sync_healed());
            let mut names: Vec<(String, Option<String>)> =
                d.wb.sheets
                    .iter()
                    .map(|sh| {
                        let f = sh.cells.iter().find_map(|(_, c)| c.formula.as_ref().map(|f| f.text.clone()));
                        (sh.name.clone(), f)
                    })
                    .collect();
            names.sort();
            // One copy got the row (its formula moved), the other did not.
            let f: Vec<Option<&str>> = names.iter().map(|x| x.1.as_deref()).collect();
            assert_eq!(names.iter().map(|x| x.0.as_str()).collect::<Vec<_>>(), ["Sheet1", "Sheet1 (2)", "Sheet1 (3)"], "first {first} c{i}");
            assert!(f[1..].contains(&Some("D5*2")) && f[1..].contains(&Some("D4*2")), "first {first} c{i}: {names:?}");
        }
    }
}

/// A link put into a column someone inserted, while another person deletes the columns around
/// where the new ones land: the new columns stand (the delete did not see them), and so does the
/// link in one of them, on every client, with no correction afterwards.
#[test]
fn a_link_in_a_column_a_concurrent_delete_spares_stays() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("home.insertColumns", json!({"cols": "B:D"})).expect("insert");
        room.clients[0].s.execute("insert.link", json!({"cell": "D2", "target": "https://e.com/kept"})).expect("link");
        room.clients[1].s.execute("home.deleteColumns", json!({"cols": "B:E"})).expect("delete");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, 0);
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "first {first} c{i}: {:?}", d.sync_healed());
            let links: Vec<(CellRef, String)> = d.wb.sheets[0].hyperlinks.iter().map(|(c, h)| (*c, h.target.clone())).collect();
            assert!(links.iter().any(|(_, t)| t == "https://e.com/kept"), "first {first} c{i}: {links:?}");
        }
    }
}

/// Where the ranges and formulas of the first sheet stand: what one person's edits must leave the
/// same with simultaneous editing on as with it off.
fn ranges_of(wb: &Workbook) -> String {
    let sh = &wb.sheets[0];
    let r = |x: &gridcraft_core::RangeRef| x.a1();
    let mut merges: Vec<String> = sh.merges.iter().map(r).collect();
    merges.sort();
    let formulas: Vec<String> = sh.cells.iter().filter_map(|(c, x)| x.formula.as_ref().map(|f| format!("{c:?}={}", f.text))).collect();
    let series: Vec<String> =
        sh.charts.iter().flat_map(|c| c.series.iter().map(|x| format!("{:?}|{:?}|{}", x.name, x.categories, x.values))).collect();
    format!(
        "merges {merges:?}\ncf {:?}\nvalidation {:?}\ntables {:?}\nfilter {:?}\nprint {:?} {:?} {:?}\nseries {series:?}\nanchors {:?}\nsparklines {:?}\nnotes {:?}\nlinks {:?}\nedit {:?}\nformulas {formulas:?}\nnames {:?}",
        sh.cond_formats.iter().map(|c| c.ranges.iter().map(r).collect::<Vec<_>>()).collect::<Vec<_>>(),
        sh.validations.iter().map(|c| c.ranges.iter().map(r).collect::<Vec<_>>()).collect::<Vec<_>>(),
        sh.tables.iter().map(|t| r(&t.range)).collect::<Vec<_>>(),
        sh.autofilter.as_ref().map(|f| r(&f.range)),
        sh.print.print_area.as_ref().map(r),
        sh.print.title_rows,
        sh.print.title_cols,
        sh.charts.iter().map(|c| (c.anchor.cell, c.anchor.mode, c.anchor.width.round() as i64, c.anchor.height.round() as i64)).collect::<Vec<_>>(),
        sh.sparklines.iter().map(|x| (x.cell, x.source.clone())).collect::<Vec<_>>(),
        sh.comments.keys().collect::<Vec<_>>(),
        sh.hyperlinks.keys().collect::<Vec<_>>(),
        sh.edit_ranges.iter().map(|e| e.ranges.iter().map(r).collect::<Vec<_>>()).collect::<Vec<_>>(),
        wb.names.iter().map(|n| format!("{}={}", n.name, n.formula)).collect::<Vec<_>>(),
    )
}

/// The base document with every kind of range a line edit moves: also a print area, print
/// titles, a sparkline, a name and formulas over ranges.
fn parity_base() -> Workbook {
    let mut s = Session::new();
    s.add_document(DocState::new(base(), None, "t".into()));
    for (c, p) in [
        ("pageLayout.printArea", json!({"range": "B2:F8"})),
        ("pageLayout.printTitles", json!({"rows": "2:3", "cols": "B:C"})),
        ("insert.sparkline", json!({"range": "A1:C1", "location": "K2"})),
        ("formulas.defineName", json!({"name": "Block", "refersTo": "=Sheet1!$B$3:$D$5"})),
        ("range.setValues", json!({"range": "L1", "values": [["=SUM(B2:B4)"], ["=SUM(A3:C5)"], ["=B4+C3"], ["=SUM(B4:D4)"]]})),
    ] {
        s.execute(c, p).unwrap_or_else(|e| panic!("{c}: {e}"));
    }
    (*s.doc().expect("doc").wb).clone()
}

/// One person, simultaneous editing off and on: the same line edits leave every range and formula
/// in the same place, while the edits are unconfirmed and after (a line put in next to a deleted
/// one is outside a range that ended on it, as in a plain sheet).
#[test]
fn one_person_edits_the_same_with_sync_on_and_off() {
    let seeds: u64 = std::env::var("PARITY_SEEDS").ok().and_then(|x| x.parse().ok()).unwrap_or(200);
    let wb = parity_base();
    let mut bad = Vec::new();
    for seed in seed_from(0)..seeds {
        let mut rng = Rng(seed * 7919 + 17);
        let mut plain = Session::new();
        plain.add_document(DocState::new(wb.clone(), None, "t".into()));
        let mut room = Room::with(wb.clone(), 1);
        let mut steps = Vec::new();
        for step in 0..12 {
            let a = 1 + rng.below(9);
            let b = a + rng.below(2);
            let col = |x: u64| (b'A' + x as u8) as char;
            let (c, p) = match rng.below(4) {
                0 => ("home.insertRows", json!({"rows": format!("{a}:{b}")})),
                1 => ("home.deleteRows", json!({"rows": format!("{a}:{b}")})),
                2 => ("home.insertColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
                _ => ("home.deleteColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
            };
            steps.push(format!("{c} {p}"));
            let x = plain.execute(c, p.clone()).is_ok();
            let y = room.clients[0].s.execute(c, p).is_ok();
            assert_eq!(x, y, "seed {seed} step {step}: {steps:?}");
            // Sometimes the edit goes out and comes back confirmed, sometimes it waits with others.
            if rng.below(2) == 0 {
                room.flush(0);
                if rng.below(2) == 0 {
                    room.deliver(0, usize::MAX);
                }
            }
            let want = ranges_of(&plain.doc().expect("doc").wb);
            let got = ranges_of(&room.clients[0].doc().wb);
            if want != got {
                bad.push(format!("seed {seed} step {step} local {steps:?}\n{}", show_diff(&want, &got)));
                break;
            }
        }
        room.settle();
        let want = ranges_of(&plain.doc().expect("doc").wb);
        let d = room.clients[0].doc();
        let (got, conf) = (ranges_of(&d.wb), ranges_of(&d.sync_confirmed().expect("confirmed")));
        for (what, g) in [("settled", got), ("confirmed", conf)] {
            if want != g && bad.last().is_none_or(|l| !l.starts_with(&format!("seed {seed} "))) {
                bad.push(format!("seed {seed} {what} {steps:?}\n{}", show_diff(&want, &g)));
            }
        }
    }
    assert!(bad.is_empty(), "{} of {seeds} runs differ; first:\n{}", bad.len(), bad.iter().take(3).cloned().collect::<Vec<_>>().join("\n\n"));
}

/// The lines of `a` and `b` that differ (sync off, sync on).
fn show_diff(a: &str, b: &str) -> String {
    a.lines().zip(b.lines()).filter(|(x, y)| x != y).map(|(x, y)| format!("  off {x}\n  on  {y}")).collect::<Vec<_>>().join("\n")
}

/// The case that showed the difference: a row deleted at the end of ranges, then a row put in
/// at its place. Without sync the new row is outside them, and so with it, confirmed or not.
#[test]
fn a_row_put_in_where_a_range_end_was_deleted_stays_outside() {
    let wb = parity_base();
    for confirm_between in [false, true] {
        let mut plain = Session::new();
        plain.add_document(DocState::new(wb.clone(), None, "t".into()));
        let mut room = Room::with(wb.clone(), 1);
        for (c, p) in [("home.deleteRows", json!({"rows": "4:4"})), ("home.insertRows", json!({"rows": "4:4"}))] {
            plain.execute(c, p.clone()).expect("plain");
            room.clients[0].s.execute(c, p).expect("sync");
            if confirm_between {
                room.settle();
            }
        }
        assert_eq!(ranges_of(&plain.doc().expect("doc").wb), ranges_of(&room.clients[0].doc().wb), "confirm between {confirm_between}");
        room.settle();
        let d = room.clients[0].doc();
        assert_eq!(ranges_of(&plain.doc().expect("doc").wb), ranges_of(&d.sync_confirmed().expect("confirmed")), "confirm between {confirm_between}");
        let f = d.wb.sheets[0].cells.get(CellRef::new(0, 11)).and_then(|c| c.formula.as_ref().map(|f| f.text.clone()));
        assert_eq!(f.as_deref(), Some("SUM(B2:B3)"));
    }
}

/// The plain-sheet result of edits made one after the other.
fn plain_result(wb: &Workbook, edits: &[(&str, serde_json::Value)]) -> String {
    let mut plain = Session::new();
    plain.add_document(DocState::new(wb.clone(), None, "t".into()));
    for (c, p) in edits {
        plain.execute(c, p.clone()).expect("plain");
    }
    ranges_of(&plain.doc().expect("doc").wb)
}

/// Two people: one deletes the last row of the ranges, the other puts a row in where it was after
/// seeing it go. Every range ends where it would in a plain sheet (the new row is outside), on
/// both, whoever's edit the server orders first among the later ones.
#[test]
fn a_row_put_in_after_seeing_a_range_end_go_stays_outside_for_both() {
    let wb = parity_base();
    let del = ("home.deleteRows", json!({"rows": "4:4"}));
    let ins = ("home.insertRows", json!({"rows": "4:4"}));
    let want = plain_result(&wb, &[del.clone(), ins.clone()]);
    let mut room = Room::with(wb, 2);
    room.clients[0].s.execute(del.0, del.1).expect("delete");
    room.settle();
    room.clients[1].s.execute(ins.0, ins.1).expect("insert");
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert_eq!(ranges_of(&d.wb), want, "client {i}");
        assert_eq!(ranges_of(&d.sync_confirmed().expect("confirmed")), want, "client {i} confirmed");
    }
}

/// Two people at the same time: one deletes the last row of the ranges, the other (not having
/// seen it) puts a row in at that row. The new row was inside the ranges for the one who put it
/// in, so the range objects keep it, on both, in either server order. Formulas follow their own
/// adjust path, where the delete takes the end: `SUM(B2:B4)` becomes `SUM(B2:B3)` (an intended
/// difference; one person's edits give the plain sheet's result for both).
#[test]
fn a_row_put_in_at_a_range_end_deleted_at_the_same_time_stays_inside() {
    let wb = parity_base();
    let del = ("home.deleteRows", json!({"rows": "4:4"}));
    let ins = ("home.insertRows", json!({"rows": "4:4"}));
    // The range objects: as in a plain sheet with the insert first, then the delete of the row
    // the end moved to.
    let plain = plain_result(&wb, &[ins.clone(), ("home.deleteRows", json!({"rows": "5:5"}))]);
    let formula = "\"CellRef { row: 0, col: 11 }=SUM(B2:B4)\"";
    assert!(plain.contains(formula));
    let want = plain.replace(formula, "\"CellRef { row: 0, col: 11 }=SUM(B2:B3)\"");
    for first in 0..2 {
        let mut room = Room::with(wb.clone(), 2);
        room.clients[0].s.execute(del.0, del.1.clone()).expect("delete");
        room.clients[1].s.execute(ins.0, ins.1.clone()).expect("insert");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert_eq!(ranges_of(&d.wb), want, "first {first} client {i}");
            assert_eq!(ranges_of(&d.sync_confirmed().expect("confirmed")), want, "first {first} client {i} confirmed");
        }
    }
}

/// A chart that moves and sizes with the cells: the row and the column of its far corner deleted,
/// then lines put in where they were. Its place and size are the plain sheet's, with the edits
/// unconfirmed and after.
#[test]
fn a_chart_whose_far_corner_line_was_deleted_sizes_as_in_a_plain_sheet() {
    let wb = parity_base();
    let sh = &wb.sheets[0];
    let a = sh.charts[0].anchor;
    let (tc, tr, _, _) = crate::cmd::sheet::anchor_corner(sh, &a);
    let col = |x: u32| (b'A' + x as u8) as char;
    let edits = [
        ("home.deleteRows", json!({"rows": format!("{}:{}", tr + 1, tr + 1)})),
        ("home.deleteColumns", json!({"cols": format!("{}:{}", col(tc), col(tc))})),
        ("home.insertRows", json!({"rows": format!("{}:{}", tr + 1, tr + 2)})),
        ("home.insertColumns", json!({"cols": format!("{}:{}", col(tc), col(tc))})),
    ];
    let want = plain_result(&wb, &edits);
    let anchors = |s: &str| s.lines().find(|l| l.starts_with("anchors")).map(str::to_string);
    // The edits change the chart's size (else the test shows nothing).
    assert_ne!(anchors(&want), anchors(&ranges_of(&wb)));
    for confirm_between in [false, true] {
        let mut room = Room::with(wb.clone(), 1);
        for (c, p) in &edits {
            room.clients[0].s.execute(c, p.clone()).expect("sync");
            if confirm_between {
                room.settle();
            }
        }
        assert_eq!(ranges_of(&room.clients[0].doc().wb), want, "confirm between {confirm_between}");
        room.settle();
        let d = room.clients[0].doc();
        assert_eq!(ranges_of(&d.wb), want, "confirm between {confirm_between} settled");
        assert_eq!(ranges_of(&d.sync_confirmed().expect("confirmed")), want, "confirm between {confirm_between} confirmed");
    }
}

/// What simultaneous editing keeps for itself (line ids, who made an edit and when) stays out of
/// the saved file: after one person's line edits, the file saved from the sync model (local and
/// confirmed) is the one saved from a plain sheet with the same edits, sheet by sheet.
#[test]
fn a_file_saved_with_sync_on_is_the_plain_one() {
    use std::io::Read;
    let parts = |wb: &Workbook| {
        let bytes = gridcraft_xlsx::write_xlsx(wb).expect("write");
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).expect("zip");
        let mut out = std::collections::BTreeMap::new();
        for i in 0..zip.len() {
            let mut f = zip.by_index(i).expect("entry");
            let mut text = String::new();
            f.read_to_string(&mut text).expect("text");
            out.insert(f.name().to_string(), text);
        }
        out
    };
    let wb = parity_base();
    for seed in 0..40u64 {
        let mut rng = Rng(seed * 7919 + 17);
        let mut plain = Session::new();
        plain.add_document(DocState::new(wb.clone(), None, "t".into()));
        let mut room = Room::with(wb.clone(), 1);
        for _ in 0..8 {
            let a = 1 + rng.below(9);
            let b = a + rng.below(2);
            let col = |x: u64| (b'A' + x as u8) as char;
            let (c, p) = match rng.below(4) {
                0 => ("home.insertRows", json!({"rows": format!("{a}:{b}")})),
                1 => ("home.deleteRows", json!({"rows": format!("{a}:{b}")})),
                2 => ("home.insertColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
                _ => ("home.deleteColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
            };
            plain.execute(c, p.clone()).ok();
            room.clients[0].s.execute(c, p).ok();
            if rng.below(2) == 0 {
                room.settle();
            }
        }
        let want = parts(&plain.doc().expect("doc").wb);
        let local = parts(&room.clients[0].doc().wb);
        room.settle();
        let conf = parts(&room.clients[0].doc().sync_confirmed().expect("confirmed"));
        for (what, got) in [("local", local), ("confirmed", conf)] {
            for (name, text) in &want {
                assert_eq!(got.get(name), Some(text), "seed {seed} {what} {name}");
            }
            assert_eq!(got.len(), want.len(), "seed {seed} {what}");
        }
    }
}

#[test]
fn a_name_whose_number_cannot_go_up_still_gets_a_free_one() {
    use crate::sync::{free_sheet_name, next_sheet_name};
    let top = "a (18446744073709551615)";
    assert_ne!(next_sheet_name(top), top);
    assert_ne!(next_sheet_name("a (4294967295)"), "a (4294967295)");
    // Two sheets that hold the name (and every name after it) already: still a name, and a free one.
    let mut wb = base();
    let names = [top.to_string(), next_sheet_name(top), "a (4294967295)".into(), "a (2)".into(), "a (3)".into()];
    for (i, n) in names.iter().enumerate() {
        let mut sh = gridcraft_model::Sheet::new(n.clone());
        sh.sync_id = 10 + i as u64;
        wb.sheets.push(Arc::new(sh));
    }
    let got = free_sheet_name(&wb, 99, top);
    assert!(wb.sheets.iter().all(|s| !s.name.eq_ignore_ascii_case(&got)), "{got}");
    assert!(got.chars().count() <= 31);
}

#[test]
fn a_bad_edit_is_turned_down_by_everyone_and_the_room_goes_on() {
    use crate::sync::{LineRef, SheetProp};
    let mut room = Room::new(3);
    room.clients[0].s.execute("range.setValues", json!({"range": "A1", "values": [[7]]})).expect("edit");
    room.flush(0);
    // Ops no editor makes: holes four billion lines long, a name Excel refuses, ids past the lease.
    let bad = vec![
        vec![Op::Lines { s: 1, rows: true, at: 0, count: 1, insert: false, holes: vec![(0, u32::MAX)], ids: LineRef::default() }],
        vec![Op::Cells { s: 1, items: vec![] }, Op::Prop { s: 1, p: SheetProp::Name("a:b".into()) }],
        vec![Op::Lines {
            s: 1,
            rows: true,
            at: 0,
            count: 1,
            insert: false,
            holes: vec![],
            ids: LineRef { del: vec![(1, u32::MAX)], ..LineRef::default() },
        }],
    ];
    for ops in bad {
        let base = room.server.log.len() as u64;
        room.server.log.push((usize::MAX, 0, base, ops));
        room.server.bad.push(room.server.log.len() as u64);
    }
    room.clients[1].s.execute("range.setValues", json!({"range": "B1", "values": [[8]]})).expect("edit");
    room.clients[2].s.execute("home.insertRows", json!({"rows": "1:1"})).expect("rows");
    assert_converged(&mut room, 0);
    for i in 0..3 {
        let wb = room.clients[i].doc().sync_confirmed().expect("confirmed");
        assert_eq!(wb.sheets[0].name, "Sheet1");
        assert_eq!(wb.sheets[0].cells.get(CellRef::new(1, 0)).map(|c| c.value.clone()), Some(Value::Number(7.0)));
        assert_eq!(wb.sheets[0].cells.get(CellRef::new(1, 1)).map(|c| c.value.clone()), Some(Value::Number(8.0)));
    }
}

#[test]
fn a_new_sheet_takes_only_its_shell_and_reused_line_ids_are_turned_down() {
    use crate::sync::LineRef;
    let mut room = Room::new(2);
    // A shell with cells and a merge in it: they come as ops of their own, never with the shell.
    let mut full = gridcraft_model::Sheet::new("X".to_string());
    full.cells.set(CellRef::new(0, 0), gridcraft_model::Cell { value: Value::Number(5.0), ..Default::default() });
    full.merges.push(gridcraft_core::RangeRef::new(CellRef::new(0, 0), CellRef::new(1, 1)));
    let shell = serde_json::to_value(&full).expect("shell");
    room.server.log.push((usize::MAX, 0, 0, vec![Op::SheetAdd { id: 50, after: Some(1), shell }]));
    room.clients[0].s.execute("home.insertRows", json!({"rows": "1:1"})).expect("rows");
    room.settle();
    // The same ids put in again, somewhere else: nobody takes it.
    let Some(Op::Lines { ids, .. }) = room.server.log.iter().flat_map(|e| e.3.iter()).find(|o| matches!(o, Op::Lines { .. })).cloned() else {
        panic!("no line edit")
    };
    let rev = room.server.log.len() as u64;
    let again = Op::Lines { s: 1, rows: true, at: 1, count: 1, insert: true, holes: vec![], ids: LineRef { by: 7, n: 9, ..ids } };
    room.server.log.push((usize::MAX, 0, rev, vec![again]));
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let wb = room.clients[i].doc().sync_confirmed().expect("confirmed");
        let x = wb.sheets.iter().find(|s| s.sync_id == 50).expect("new sheet");
        assert_eq!((x.cells.iter().count(), x.merges.len()), (0, 0));
        // A2 (the 4 of the seed after the row put in at 1) is still on row 3.
        assert_eq!(wb.sheets[0].cells.get(CellRef::new(2, 0)).map(|c| c.value.clone()), Some(Value::Number(4.0)));
    }
}

#[test]
fn print_settings_and_protection_of_a_sheet_travel_and_the_print_area_follows_lines() {
    let mut room = Room::new(2);
    let c0 = &mut room.clients[0].s;
    c0.execute("pageLayout.printArea", json!({"range": "B3:D6"})).expect("area");
    c0.execute("pageLayout.orientation", json!({"orientation": "landscape"})).expect("orientation");
    c0.execute("review.protectSheet", json!({})).expect("protect");
    // At the same time the other one puts rows in above the area.
    room.clients[1].s.execute("home.insertRows", json!({"rows": "1:2"})).expect("rows");
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        for wb in [(*d.wb).clone(), d.sync_confirmed().expect("confirmed")] {
            let sh = &wb.sheets[0];
            assert_eq!(sh.print.print_area.map(|r| r.a1()), Some("B5:D8".to_string()), "client {i}");
            assert_eq!(sh.print.orientation, gridcraft_model::Orientation::Landscape, "client {i}");
            assert!(sh.protection.is_some(), "client {i}");
        }
    }
    // A print area whose lines are deleted at the same time goes, as in a plain sheet.
    room.clients[0].s.execute("review.unprotectSheet", json!({})).expect("unprotect");
    room.settle();
    assert!(room.clients[1].doc().wb.sheets[0].protection.is_none());
    room.clients[1].s.execute("pageLayout.printArea", json!({"range": "A20:B21"})).expect("area");
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "19:23"})).expect("rows");
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert_eq!(d.wb.sheets[0].print.print_area, None, "client {i}");
        assert_eq!(d.sync_confirmed().expect("confirmed").sheets[0].print.print_area, None, "client {i}");
    }
}

#[test]
fn a_rename_reaches_formulas_on_a_protected_sheet() {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    s.execute("cell.set", json!({"cell": "A1", "sheet": 0, "input": "=Sheet2!A1+1"})).expect("formula");
    let mut wb = (*s.doc().expect("doc").wb).clone();
    wb.active_sheet = 0;
    let mut room = Room::with(wb, 2);
    // Protected at the same time as the rename: the renamer was allowed it.
    room.clients[0].s.execute("review.protectSheet", json!({})).expect("protect");
    room.clients[1].s.execute("sheet.rename", json!({"sheet": 1, "name": "Data"})).expect("rename");
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert_eq!(d.wb.sheets[1].name, "Data", "client {i}");
        assert!(d.sync_healed().is_empty(), "client {i}: {:?}", d.sync_healed());
    }
}

#[test]
fn a_pivot_table_made_and_changed_on_a_sheet_reaches_everyone() {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("range.setValues", json!({"range": "A1", "values": [["Region", "Sales"], ["East", 5], ["West", 7], ["East", 1]]})).expect("data");
    let mut room = Room::with((*s.doc().expect("doc").wb).clone(), 2);
    let c0 = &mut room.clients[0].s;
    c0.execute("insert.pivotTable", json!({"source": "Sheet1!$A$1:$B$4", "destination": "Sheet1!E3"})).expect("pivot");
    room.settle();
    room.clients[0].s.execute("pivot.addField", json!({"field": "Region", "area": "rows"})).expect("rows");
    room.clients[0].s.execute("pivot.addField", json!({"field": "Sales", "area": "values"})).expect("values");
    room.settle();
    let want = room.clients[0].doc().wb.sheets[0].pivots.clone();
    assert_eq!(want.len(), 1);
    assert_eq!(want[0].values.len(), 1);
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert_eq!(d.wb.sheets[0].pivots, want, "client {i}");
        assert_eq!(d.sync_confirmed().expect("confirmed").sheets[0].pivots, want, "client {i}");
        assert!(d.sync_healed().is_empty(), "client {i}: {:?}", d.sync_healed());
    }
}

#[test]
fn a_column_width_under_a_chart_leaves_its_size_on_every_client() {
    // A chart sized by its cells keeps the size it has when a column under it is widened (the
    // grid does not resize it then); a line edit that crosses the widening must not size it from
    // the old corner on one client and the new one on the other.
    for order in 0..2 {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.chart", json!({"range": "A1:B2"})).expect("chart");
        room.settle();
        let w0 = room.clients[0].doc().wb.sheets[0].charts[0].anchor.width;
        let col = room.clients[0].doc().wb.sheets[0].charts[0].anchor.cell.col + 1;
        let letter = (b'A' + col as u8) as char;
        room.clients[1].s.execute("home.columnWidth", json!({"cols": format!("{letter}:{letter}"), "width": 207})).expect("width");
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "30:31"})).expect("rows");
        if order == 1 {
            room.flush(0);
        }
        room.settle();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "order {order} client {i}: {:?}", d.sync_healed());
            assert_eq!(d.wb.sheets[0].charts[0].anchor.width, w0, "order {order} client {i}");
        }
    }
}

#[test]
fn a_chart_put_in_while_lines_under_it_change_size_or_come_in_is_the_same_everywhere() {
    // Where a new chart lands, from a scratch run.
    let mut scratch = Room::new(1);
    scratch.clients[0].s.execute("insert.chart", json!({"range": "A1:B2"})).expect("chart");
    let n = scratch.clients[0].doc().wb.sheets[0].charts.len();
    let a = scratch.clients[0].doc().wb.sheets[0].charts[n - 1].anchor;
    let letter = |c: u32| ((b'A' + c as u8) as char).to_string();
    let inside = letter(a.cell.col + 1);
    let row = a.cell.row + 3;
    // Chart in (0), a column inside it widened (1) and a row inside it made taller (1), a column
    // and a row put in inside it (2): every order of the three, with two or three of them.
    let perms: [[usize; 3]; 6] = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    for use_insert in [false, true] {
        for p in perms {
            let mut room = Room::new(3);
            room.clients[0].s.execute("insert.chart", json!({"range": "A1:B2"})).expect("chart");
            room.clients[1].s.execute("home.columnWidth", json!({"cols": format!("{inside}:{inside}"), "width": 207})).expect("width");
            room.clients[1].s.execute("home.rowHeight", json!({"rows": format!("{}:{}", row + 1, row + 1), "height": 60})).expect("height");
            if use_insert {
                room.clients[2].s.execute("home.insertColumns", json!({"cols": format!("{inside}:{inside}")})).expect("col");
                room.clients[2].s.execute("home.insertRows", json!({"rows": format!("{}:{}", row + 1, row + 1)})).expect("row");
            }
            for i in p {
                room.flush(i);
            }
            room.settle();
            let mut seen = Vec::new();
            for i in 0..3 {
                let d = room.clients[i].doc();
                assert!(d.sync_healed().is_empty(), "insert {use_insert} order {p:?} client {i}: {:?}", d.sync_healed());
                let c = &d.wb.sheets[0].charts[n - 1].anchor;
                seen.push((c.width, c.height));
            }
            assert!(seen.windows(2).all(|w| w[0] == w[1]), "insert {use_insert} order {p:?}: {seen:?}");
        }
    }
}

#[test]
fn a_column_under_a_chart_widened_and_deleted_at_once_leaves_one_size() {
    for order in 0..2 {
        let mut room = Room::new(2);
        let a = room.clients[0].doc().wb.sheets[0].charts[0].anchor;
        let inside = ((b'A' + (a.cell.col + 2) as u8) as char).to_string();
        room.clients[0].s.execute("home.columnWidth", json!({"cols": format!("{inside}:{inside}"), "width": 207})).expect("width");
        room.clients[1].s.execute("home.deleteColumns", json!({"cols": format!("{inside}:{inside}")})).expect("delete");
        room.flush(order);
        room.flush(1 - order);
        room.settle();
        let mut seen = Vec::new();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "order {order} client {i}: {:?}", d.sync_healed());
            seen.push(d.wb.sheets[0].charts[0].anchor.width);
        }
        assert_eq!(seen[0], seen[1], "order {order}");
    }
}

#[test]
fn a_print_area_over_rows_one_side_put_in_and_the_other_deleted_is_the_same_everywhere() {
    for order in 0..2 {
        let mut room = Room::new(2);
        room.clients[0].s.execute("pageLayout.printArea", json!({"range": "A1:C6"})).expect("area");
        room.settle();
        // One puts rows in and deletes the first; the other deletes the row between them at the same time.
        room.clients[0].s.execute("home.insertRows", json!({"rows": "3:4"})).expect("insert");
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1"})).expect("delete");
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "2:2"})).expect("delete");
        room.flush(order);
        room.flush(1 - order);
        room.settle();
        let mut seen = Vec::new();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "order {order} client {i}: {:?}", d.sync_healed());
            seen.push(d.wb.sheets[0].print.print_area.map(|r| r.a1()));
        }
        assert_eq!(seen[0], seen[1], "order {order}");
    }
}

#[test]
fn a_column_put_in_after_one_widened_at_the_same_time_is_as_wide_everywhere() {
    for order in 0..2 {
        let mut room = Room::new(2);
        // The new column takes the format of the one before it, which the other one widens.
        room.clients[0].s.execute("home.columnWidth", json!({"cols": "B:B", "width": 207})).expect("width");
        room.clients[1].s.execute("home.insertColumns", json!({"cols": "C:D"})).expect("insert");
        room.flush(order);
        room.flush(1 - order);
        room.settle();
        let mut seen = Vec::new();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "order {order} client {i}: {:?}", d.sync_healed());
            seen.push(d.wb.sheets[0].cols.clone());
        }
        assert_eq!(seen[0], seen[1], "order {order}");
    }
}

#[test]
fn a_formula_naming_a_sheet_nobody_has_yet_names_the_same_one_everywhere_once_two_get_that_name() {
    for order in 0..2 {
        let mut room = Room::new(2);
        room.clients[0].s.execute("cell.set", json!({"cell": "B1", "input": "=Later!A1+1"})).expect("set");
        room.settle();
        // Both add a sheet and give it the name the formula names.
        for i in 0..2 {
            let c = &mut room.clients[i].s;
            c.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
            let name = c.doc().expect("doc").wb.sheets[1].name.clone();
            c.execute("sheet.rename", json!({"sheet": name, "name": "Later"})).expect("rename");
        }
        room.flush(order);
        room.flush(1 - order);
        room.settle();
        let mut seen = Vec::new();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "order {order} client {i}: {:?}", d.sync_healed());
            let b1 = d.wb.sheets[0].cells.get(CellRef::parse("B1").expect("ref")).and_then(|c| c.formula.as_ref().map(|f| f.text.to_string()));
            seen.push(b1);
        }
        assert_eq!(seen[0], seen[1], "order {order}");
    }
}

#[test]
fn a_formula_naming_the_stand_in_sheet_is_worked_out_again_when_that_sheet_goes() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    room.settle();
    // Each deletes one of the two sheets: none is left, so each shows a stand-in sheet.
    let names: Vec<String> = room.clients[0].doc().wb.sheets.iter().map(|s| s.name.clone()).collect();
    room.clients[0].s.execute("home.deleteSheet", json!({"sheet": names[0]})).expect("delete");
    room.clients[1].s.execute("home.deleteSheet", json!({"sheet": names[1]})).expect("delete");
    room.settle();
    // One names the stand-in, points a formula at it and copies it: the copy's formula names the
    // stand-in, which then goes (a real sheet exists).
    let c = &mut room.clients[1].s;
    let stand_in = c.doc().expect("doc").wb.sheets[0].name.clone();
    c.execute("sheet.rename", json!({"sheet": stand_in, "name": "Base"})).expect("rename");
    c.execute("cell.set", json!({"cell": "A1", "sheet": "Base", "input": "=Base!C4+1"})).expect("set");
    c.execute("sheet.move", json!({"sheet": "Base", "to": 1, "copy": true})).expect("copy");
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert!(d.sync_healed().is_empty(), "client {i}: {:?}", d.sync_healed());
    }
}

/// The sheet each name of `wb` is scoped to, by sync id (0: the workbook), sorted.
fn name_scopes(wb: &Workbook) -> Vec<(String, u64)> {
    let mut v: Vec<(String, u64)> = wb.names.iter().map(|n| (n.name.clone(), n.scope.map_or(0, |i| wb.sheets[i].sync_id))).collect();
    v.sort();
    v
}

#[test]
fn a_sheet_level_name_stays_on_its_sheet_when_others_add_move_and_delete_sheets() {
    let mut room = Room::new(2);
    for _ in 0..2 {
        room.clients[0].s.execute("home.insertSheet", json!({"before": 9})).expect("sheet");
    }
    room.settle();
    let names: Vec<String> = room.clients[0].doc().wb.sheets.iter().map(|s| s.name.clone()).collect();
    let c = &mut room.clients[0].s;
    c.execute("formulas.defineName", json!({"name": "Here", "refersTo": format!("={}!$A$1", names[1]), "scope": names[1]})).expect("name");
    c.execute("formulas.defineName", json!({"name": "Gone", "refersTo": format!("={}!$A$1", names[0]), "scope": names[0]})).expect("name");
    c.execute("formulas.defineName", json!({"name": "Book", "refersTo": format!("={}!$B$2", names[0])})).expect("name");
    let before = name_scopes(&room.clients[0].doc().wb);
    let mid = room.clients[0].doc().wb.sheets[1].sync_id;
    let c = &mut room.clients[1].s;
    c.execute("home.insertSheet", json!({"before": 0})).expect("sheet");
    c.execute("sheet.move", json!({"sheet": names[2], "to": 0})).expect("move");
    c.execute("home.deleteSheet", json!({"sheet": names[0]})).expect("delete");
    room.settle();
    let d = room.clients[0].doc();
    let after = name_scopes(&d.wb);
    assert!(after.contains(&("Here".to_string(), mid)), "{before:?} -> {after:?}");
    assert!(!after.iter().any(|n| n.0 == "Gone"), "{after:?}");
    let book = d.wb.names.iter().find(|n| n.name == "Book").expect("book");
    assert!(book.formula.contains("#REF!"), "{}", book.formula);
}

/// Each name of `wb`: its scope's sync id, name, formula, comment and whether it is hidden, sorted.
fn names_of(wb: &Workbook) -> Vec<(u64, String, String, String, bool)> {
    let mut v: Vec<_> = wb
        .names
        .iter()
        .map(|n| (n.scope.map_or(0, |i| wb.sheets[i].sync_id), n.name.clone(), n.formula.clone(), n.comment.clone(), n.hidden))
        .collect();
    v.sort();
    v
}

fn assert_names_same(room: &mut Room) -> Vec<(u64, String, String, String, bool)> {
    let first = names_of(&room.clients[0].doc().wb);
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        assert!(d.sync_healed().is_empty(), "c{i}: {:?}", d.sync_healed());
        assert_eq!(names_of(&d.wb), first, "c{i}");
        assert_eq!(names_of(&d.sync_confirmed().expect("confirmed")), first, "c{i} confirmed");
    }
    first
}

#[test]
fn a_name_defined_changed_and_deleted_reaches_everyone() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.insertSheet", json!({"before": 9})).expect("sheet");
    room.settle();
    let second = room.clients[0].doc().wb.sheets[1].name.clone();
    let c = &mut room.clients[0].s;
    c.execute("formulas.defineName", json!({"name": "Rate", "refersTo": "=0.07", "comment": "tax"})).expect("name");
    c.execute("formulas.defineName", json!({"name": "Spot", "refersTo": format!("={second}!$C$3"), "scope": second})).expect("name");
    c.execute("formulas.defineName", json!({"name": "Old", "refersTo": "=Sheet1!$A$1"})).expect("name");
    room.settle();
    let got = assert_names_same(&mut room);
    assert_eq!(got.len(), 3, "{got:?}");
    // The other one changes one, renames the sheet another names, and deletes the third.
    let c = &mut room.clients[1].s;
    c.execute("formulas.defineName", json!({"name": "Rate", "refersTo": "=0.1", "oldName": "Rate"})).expect("edit");
    c.execute("sheet.rename", json!({"sheet": second, "name": "Other"})).expect("rename");
    c.execute("formulas.deleteName", json!({"name": "Old"})).expect("delete");
    room.settle();
    let got = assert_names_same(&mut room);
    assert_eq!(got.len(), 2, "{got:?}");
    assert!(got.iter().any(|n| n.1 == "Rate" && n.2 == "0.1"), "{got:?}");
    assert!(got.iter().any(|n| n.1 == "Spot" && n.2 == "Other!$C$3"), "{got:?}");
}

#[test]
fn a_name_defined_while_rows_go_in_points_at_the_same_cells_everywhere() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("formulas.defineName", json!({"name": "Spot", "refersTo": "=Sheet1!$B$3:$C$6"})).expect("name");
        room.clients[1].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        let got = assert_names_same(&mut room);
        assert_eq!(got.iter().map(|n| n.2.as_str()).collect::<Vec<_>>(), ["Sheet1!$B$5:$C$8"], "first {first}");
    }
}

#[test]
fn two_people_defining_one_name_at_once_keep_the_later_one() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("formulas.defineName", json!({"name": "Rate", "refersTo": "=1"})).expect("name");
        room.clients[1].s.execute("formulas.defineName", json!({"name": "RATE", "refersTo": "=2"})).expect("name");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        let got = assert_names_same(&mut room);
        assert_eq!(got.len(), 1, "first {first}: {got:?}");
        assert_eq!(got[0].2, if first == 0 { "2" } else { "1" }, "first {first}");
    }
}

#[test]
fn a_name_of_a_sheet_deleted_meanwhile_goes_with_it() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("home.insertSheet", json!({"before": 9})).expect("sheet");
        room.settle();
        let second = room.clients[0].doc().wb.sheets[1].name.clone();
        room.clients[0]
            .s
            .execute("formulas.defineName", json!({"name": "Spot", "refersTo": format!("={second}!$C$3"), "scope": second}))
            .expect("name");
        room.clients[0].s.execute("formulas.defineName", json!({"name": "Far", "refersTo": format!("={second}!$C$3")})).expect("name");
        room.clients[1].s.execute("home.deleteSheet", json!({"sheet": second})).expect("delete");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        let got = assert_names_same(&mut room);
        assert_eq!(got.iter().map(|n| (n.1.as_str(), n.2.as_str())).collect::<Vec<_>>(), [("Far", "#REF!")], "first {first}");
    }
}

#[test]
fn a_name_that_came_in_after_my_rename_reads_the_same_as_the_confirmed_one() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("sheet.rename", json!({"sheet": 0, "name": "Mine"})).expect("rename");
    room.clients[1].s.execute("formulas.defineName", json!({"name": "Far", "refersTo": "='Nope'!$A$1"})).expect("name");
    room.flush(1);
    room.flush(0);
    room.settle();
    let got = assert_names_same(&mut room);
    assert_eq!(got.len(), 1, "{got:?}");
}

#[test]
fn a_name_on_a_sheet_stays_there_when_my_sheet_order_is_put_back() {
    // My sheet move and another's put the list in the order the server gave them.
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        for _ in 0..2 {
            room.clients[0].s.execute("home.insertSheet", json!({"before": 9})).expect("sheet");
        }
        room.settle();
        let names: Vec<String> = room.clients[0].doc().wb.sheets.iter().map(|s| s.name.clone()).collect();
        room.clients[0]
            .s
            .execute("formulas.defineName", json!({"name": "Spot", "refersTo": "=1", "scope": names[2]}))
            .expect("name");
        room.settle();
        room.clients[0].s.execute("sheet.move", json!({"sheet": names[0], "to": 2})).expect("move");
        room.clients[1].s.execute("sheet.move", json!({"sheet": names[2], "to": 0})).expect("move");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_names_same(&mut room);
    }
}

#[test]
fn a_name_reads_the_same_for_its_author_and_for_the_others() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("formulas.defineName", json!({"name": "Spot", "refersTo": "='Sheet1'!$B$2"})).expect("name");
    room.settle();
    let got = assert_names_same(&mut room);
    assert_eq!(got[0].2, "Sheet1!$B$2");
}

/// The workbook settings everyone shares.
fn book_of(wb: &Workbook) -> String {
    let mut styles: Vec<String> = wb.cell_styles.iter().map(|(n, s)| format!("{n}={s:?}")).collect();
    styles.sort();
    format!(
        "{:?}\n{:?}\n{} {:?}\n{:?}\n{:?}\n{styles:?}",
        wb.props, wb.calc, wb.protected_structure, wb.structure_password, wb.theme, wb.custom_lists
    )
}

fn assert_book_same(room: &mut Room) -> String {
    let first = book_of(&room.clients[0].doc().wb);
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        assert!(d.sync_healed().is_empty(), "c{i}: {:?}", d.sync_healed());
        assert_eq!(book_of(&d.wb), first, "c{i}");
        assert_eq!(book_of(&d.sync_confirmed().expect("confirmed")), first, "c{i} confirmed");
    }
    first
}

#[test]
fn workbook_settings_reach_everyone() {
    let mut room = Room::new(2);
    let base = book_of(&room.clients[0].doc().wb);
    let c = &mut room.clients[0].s;
    c.execute("file.properties", json!({"title": "Plan", "author": "Kim"})).expect("props");
    c.execute("formulas.calculationOptions", json!({"iterative": true, "maxIterations": 7})).expect("calc");
    c.execute("review.protectWorkbook", json!({"on": true, "password": "pa55"})).expect("protect");
    c.execute("pageLayout.theme", json!({"name": "Ocean"})).expect("theme");
    c.execute("home.newCellStyle", json!({"name": "Mine", "fromCell": "A1"})).expect("style");
    room.settle();
    let got = assert_book_same(&mut room);
    assert_ne!(got, base);
    // The other one takes the protection off and the style away.
    let c = &mut room.clients[1].s;
    c.execute("review.protectWorkbook", json!({"on": false, "password": "pa55"})).expect("unprotect");
    Arc::make_mut(&mut c.active_mut().expect("doc").wb).cell_styles.clear();
    room.settle();
    let got = assert_book_same(&mut room);
    assert!(got.contains("false None"), "{got}");
    assert!(room.clients[0].doc().wb.cell_styles.is_empty());
}

#[test]
fn two_settings_changed_at_once_keep_the_later_one_each() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("file.properties", json!({"title": "A"})).expect("props");
        room.clients[0].s.execute("pageLayout.theme", json!({"name": "Ocean"})).expect("theme");
        room.clients[1].s.execute("file.properties", json!({"title": "B"})).expect("props");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_book_same(&mut room);
        let d = room.clients[0].doc();
        assert_eq!(d.wb.props.title, if first == 0 { "B" } else { "A" }, "first {first}");
        assert_eq!(d.wb.theme.name, "Ocean", "first {first}");
    }
}

#[test]
fn a_name_on_a_sheet_nobody_has_points_where_a_sheet_given_that_name_meanwhile_goes() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        // Nobody has a Sheet2 yet: the name points at nothing.
        room.clients[0].s.execute("formulas.defineName", json!({"name": "Far", "refersTo": "=Sheet2!$A$1"})).expect("name");
        // Meanwhile the other one adds Sheet2 and renames it.
        let c = &mut room.clients[1].s;
        c.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
        c.execute("sheet.rename", json!({"sheet": 1, "name": "Other"})).expect("rename");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_names_same(&mut room);
    }
}

#[test]
fn a_formula_on_a_sheet_nobody_has_points_where_a_sheet_given_that_name_meanwhile_goes() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("cell.set", json!({"cell": "A1", "input": "=Sheet2!A1+1"})).expect("set");
        let c = &mut room.clients[1].s;
        c.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
        c.execute("sheet.rename", json!({"sheet": 1, "name": "Other"})).expect("rename");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, first as u64);
        let d = room.clients[0].doc();
        let f = d.wb.sheets.iter().find(|s| s.name == "Sheet1").and_then(|s| s.cells.get(CellRef::new(0, 0))).and_then(|c| c.formula.clone());
        assert_eq!(f.map(|f| f.text.clone()).as_deref(), Some("Other!A1+1"), "first {first}");
    }
}

#[test]
fn a_name_over_a_row_put_in_whose_neighbours_both_went_at_once_reads_the_same_everywhere() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("formulas.defineName", json!({"name": "Box", "refersTo": "=Sheet1!$B$1:$C$3"})).expect("name");
        room.settle();
        // One puts a row in between rows 2 and 3 of the range and then deletes those two; the other
        // deletes the same two at once.
        let c = &mut room.clients[0].s;
        c.execute("home.insertRows", json!({"rows": "3:3"})).expect("insert");
        c.execute("home.deleteRows", json!({"rows": "2:2"})).expect("delete");
        c.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "2:3"})).expect("delete");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_names_same(&mut room);
    }
}

/// Every field of the workbook and of a sheet either travels (and how) or stays with each person.
/// A field added to the model stops this compiling until it is placed here.
#[test]
fn every_workbook_and_sheet_field_travels_or_is_local_on_purpose() {
    let Workbook {
        sheets: _,              // SheetAdd / SheetDelete / SheetMove, with the sheet's own fields below
        names: _,               // Op::Name
        styles: _,              // each cell's and line's style goes whole (WireCell, WireLine) and is interned here
        theme: _,               // Op::Book Theme
        date_system: _,         // local: set by the file that was opened, no command changes it
        calc: _,                // Op::Book Calc
        active_sheet: _,        // local: each person's own view
        props: _,               // Op::Book Props
        protected_structure: _, // Op::Book Structure
        structure_password: _,  // Op::Book Structure
        custom_lists: _,        // Op::Book CustomLists
        cell_styles: _,         // Op::CellStyle
        vba_project: _,         // local: kept from the file, no command changes it
        csv_delimiter: _,       // local: how the file was read
        preserved: _,           // local: parts kept from the file
        source_dir: _,          // local: where the file was opened from
    } = Workbook::default();
    let gridcraft_model::Sheet {
        name: _,               // Prop Name (SheetAdd shell first)
        cells: _,              // Op::Cells
        cell_pictures: _,      // Obj Picture
        spill: _,              // local: worked out by the calculation
        spill_ranges: _,       // local: worked out by the calculation
        cols: _,               // Op::Col; inserts and deletes Op::Lines
        rows: _,               // Op::Row; inserts and deletes Op::Lines
        default_col_width: _,  // Prop ColWidth
        default_row_height: _, // Prop RowHeight
        merges: _,             // Obj Merge
        freeze: _,             // Prop Freeze
        tab_color: _,          // Prop TabColor
        visibility: _,         // Prop Visibility
        show_gridlines: _,     // Prop Gridlines
        show_headings: _,      // Prop Headings
        show_formulas: _,      // Prop Formulas
        show_zeros: _,         // Prop Zeros
        right_to_left: _,      // Prop Rtl
        zoom: _,               // local: each person's own view
        cond_formats: _,       // Obj CondFormat
        validations: _,        // Obj Validation
        tables: _,             // Obj Table
        autofilter: _,         // Obj Filter
        comments: _,           // Obj Comment
        hyperlinks: _,         // Obj Link
        charts: _,             // Obj Chart
        images: _,             // Obj Image
        shapes: _,             // Obj Shape
        sparklines: _,         // Obj Sparkline
        slicers: _,            // Obj Slicer
        pivots: _,             // Obj Pivot
        protection: _,         // Prop Protection
        edit_ranges: _,        // Obj EditRange
        print: _,              // Prop Print (the print area: Prop PrintArea)
        view_active: _,        // local: each person's own view
        view_top_left: _,      // local: each person's own view
        view: _,               // local: each person's own view
        preserved: _,          // local: parts kept from the file
        sync_id: _,            // the sheet's room id itself
        obj_z: _,              // Obj Chart/Image/Shape "z"
    } = gridcraft_model::Sheet::new("x".to_string());
}

fn table_names(wb: &Workbook) -> Vec<String> {
    // (The stand-in sheet is each person's own.)
    let mut v: Vec<String> = wb.sheets.iter().filter(|s| s.sync_id != crate::sync::FALLBACK).flat_map(|s| s.tables.iter().map(|t| t.name.clone())).collect();
    v.sort();
    v
}

#[test]
fn two_tables_made_at_once_get_different_names() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "A10:B12", "header": true})).expect("table");
        room.clients[1].s.execute("insert.table", json!({"range": "D10:E12", "header": true})).expect("table");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, first as u64);
        let mut got = Vec::new();
        for i in 0..2 {
            let d = room.clients[i].doc();
            got.push(table_names(&d.wb));
            got.push(table_names(&d.sync_confirmed().expect("confirmed")));
        }
        let want = got[0].clone();
        assert!(got.iter().all(|g| *g == want), "first {first}: {got:?}");
        assert!(want.windows(2).all(|w| !w[0].eq_ignore_ascii_case(&w[1])), "first {first}: {want:?}");
        // The one the server put second steps aside.
        let later = room.clients[0].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col == if first == 0 { 3 } else { 0 }).map(|t| t.name.clone());
        assert_eq!(later.as_deref(), Some("Table2_2"), "first {first}: {want:?}");
    }
}

#[test]
fn a_formula_over_a_row_put_in_whose_neighbours_both_went_at_once_reads_the_same_everywhere() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("range.setValues", json!({"range": "J1", "values": [["=SUM(B1:C3)"]]})).expect("set");
        room.settle();
        let c = &mut room.clients[0].s;
        c.execute("home.insertRows", json!({"rows": "3:3"})).expect("insert");
        c.execute("home.deleteRows", json!({"rows": "2:2"})).expect("delete");
        c.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "2:3"})).expect("delete");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "first {first} c{i}: {:?}", d.sync_healed());
        }
        assert_converged(&mut room, first as u64);
    }
}

fn value_at(room: &mut Room, i: usize, cell: &str) -> String {
    let at = CellRef::parse(cell).expect("cell");
    room.clients[i].doc().wb.sheets[0].cells.get(at).map_or("-".into(), |c| match &c.value {
        Value::Number(n) => n.to_string(),
        Value::Text(t) => t.to_string(),
        v => format!("{v:?}"),
    })
}

fn set(room: &mut Room, i: usize, cell: &str, v: f64) {
    room.clients[i].s.execute("range.setValues", json!({"range": cell, "values": [[v]]})).expect("set");
}

fn undo(room: &mut Room, i: usize) {
    room.clients[i].s.execute("edit.undo", json!({})).expect("undo");
}

/// Undo while editing with others takes back only my edit: theirs elsewhere stays.
#[test]
fn undo_takes_back_my_edit_and_leaves_theirs() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    set(&mut room, 1, "J2", 2.0);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!((value_at(&mut room, i, "J1"), value_at(&mut room, i, "J2")), ("-".into(), "2".into()), "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// A cell someone else wrote after mine stays theirs, quietly; when nothing of the step is left
/// the person is told once.
#[test]
fn undo_leaves_a_cell_someone_wrote_after_me() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    room.settle();
    set(&mut room, 1, "J1", 2.0);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    assert_eq!(value_at(&mut room, 0, "J1"), "2");
    assert_eq!(room.clients[0].doc().sync_take_notices(), vec![crate::sync::UNDO_NOTHING.to_string()]);
    assert_converged(&mut room, 0);
    // Only the cells they wrote are left alone.
    room.clients[0].s.execute("range.setValues", json!({"range": "J3:J4", "values": [[3], [4]]})).expect("set");
    room.settle();
    set(&mut room, 1, "J3", 5.0);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    assert_eq!((value_at(&mut room, 1, "J3"), value_at(&mut room, 1, "J4")), ("5".into(), "-".into()));
    assert!(room.clients[0].doc().sync_take_notices().is_empty());
    assert_converged(&mut room, 0);
}

/// Their write of the same cell ordered before my unconfirmed one: taking mine back leaves theirs
/// (the history without my edit), not what was there before either.
#[test]
fn undo_after_their_write_ordered_before_mine_leaves_theirs() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    set(&mut room, 1, "J1", 2.0);
    room.flush(1);
    room.flush(0);
    room.settle();
    assert_eq!(value_at(&mut room, 0, "J1"), "1");
    undo(&mut room, 0);
    room.settle();
    assert_eq!((value_at(&mut room, 0, "J1"), value_at(&mut room, 1, "J1")), ("2".into(), "2".into()));
    assert!(room.clients[0].doc().sync_take_notices().is_empty());
    assert_converged(&mut room, 0);
}

/// Rows put in above my cell before I undo: the undo finds it where it went, and the formula it
/// puts back points where its cells went.
#[test]
fn undo_follows_rows_put_in_by_someone_else() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("range.setValues", json!({"range": "J5:J6", "values": [[7], ["=J5*2"]]})).expect("set");
    room.settle();
    room.clients[0].s.execute("range.setValues", json!({"range": "J6", "values": [[9]]})).expect("set");
    room.settle();
    room.clients[1].s.execute("home.insertRows", json!({"rows": "1:2"})).expect("insert");
    room.settle();
    undo(&mut room, 0);
    room.settle();
    let f = room.clients[1].doc().wb.sheets[0].cells.get(CellRef::parse("J8").expect("cell")).and_then(|c| c.formula.as_ref().map(|f| f.text.clone()));
    assert_eq!(f.as_deref(), Some("J7*2"));
    assert_eq!(value_at(&mut room, 1, "J8"), "14");
    assert_converged(&mut room, 0);
}

/// Two steps of mine when an edit of theirs comes in: both still take back what they should.
#[test]
fn undo_twice_after_their_edit() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J5", 1.0);
    room.settle();
    set(&mut room, 0, "K5", 1.0);
    set(&mut room, 0, "K6", 2.0);
    room.settle();
    set(&mut room, 1, "L5", 3.0);
    room.settle();
    undo(&mut room, 0);
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!((value_at(&mut room, i, "K5"), value_at(&mut room, i, "K6"), value_at(&mut room, i, "L5")), ("-".into(), "-".into(), "3".into()));
    }
    assert_converged(&mut room, 0);
}

/// Redo makes the edit again; a new edit clears what could be made again.
#[test]
fn redo_after_undo_and_a_new_edit_clears_it() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    assert_eq!(value_at(&mut room, 1, "J1"), "-");
    room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
    room.settle();
    assert_eq!(value_at(&mut room, 1, "J1"), "1");
    undo(&mut room, 0);
    set(&mut room, 0, "J2", 2.0);
    assert!(room.clients[0].s.execute("edit.redo", json!({})).is_err());
    room.settle();
    assert_converged(&mut room, 0);
}

#[test]
fn a_used_up_lease_goes_on_in_the_next_one_and_keeps_its_author() {
    let mut s = Session::new();
    s.new_workbook();
    s.active_mut().expect("doc").sync_enable(&[1], (1000, 3), 0, 0).expect("enable");
    for _ in 0..3 {
        s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
    }
    let d = s.active_mut().expect("doc");
    assert_eq!(d.sync_ids_left(), 0);
    assert!(d.sync_lease(5000, 10));
    // A lease below the ids already handed out would give them twice.
    assert!(!d.sync_lease(1001, 10));
    assert_eq!(d.sync_ids_left(), 10);
    s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
    let d = s.active_mut().expect("doc");
    d.sync_collect();
    let refs: Vec<(u64, u64, u64)> = d
        .sync
        .as_ref()
        .expect("sync")
        .client
        .pending()
        .iter()
        .filter_map(|o| match o {
            Op::Lines { ids, .. } => Some((ids.base, ids.by, ids.n)),
            _ => None,
        })
        .collect();
    let bases: Vec<u64> = [1000u64, 1001, 1002, 5000].iter().map(|k| (1u64 << 63) | (k << 22)).collect();
    assert_eq!(refs.iter().map(|r| r.0).collect::<Vec<_>>(), bases);
    assert!(refs.iter().all(|r| r.1 == 1000), "{refs:?}");
    assert!(refs.windows(2).all(|w| w[0].2 < w[1].2), "{refs:?}");
    assert_eq!(d.sync_ids_left(), 9);
}


/// A third person opens the saved copy (the confirmed workbook through an xlsx file) in the
/// middle of the session.
fn join_from_saved_copy(room: &mut Room, from: usize) {
    let (wb, meta, rev) = room.clients[from].doc().sync_snapshot().expect("snapshot");
    assert_eq!(rev, room.server.log.len() as u64);
    let bytes = gridcraft_xlsx::write_xlsx(&wb).expect("write");
    let (back, _) = gridcraft_xlsx::read_xlsx(&bytes).expect("read");
    let mut s = Session::new();
    s.add_document(DocState::new(back, None, "t".into()));
    let k = room.clients.len() as u64 + 1;
    s.active_mut().expect("doc").sync_join(&meta, (1000 * k, 1000), rev, 0).expect("join");
    room.clients.push(Client { s, seen: room.server.log.len() });
}

#[test]
fn someone_who_opens_the_saved_copy_midway_edits_along() {
    let mut room = Room::new(2);
    // Lines and objects made during the session get ids and keys no saved file holds.
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
    room.clients[1].s.execute("home.insertColumns", json!({"columns": "B:B"})).expect("insert");
    room.settle();
    room.clients[0].s.execute("home.mergeCells", json!({"range": "A12:B12"})).expect("merge");
    room.clients[1].s.execute("insert.table", json!({"range": "L10:M12", "header": true})).expect("table");
    room.clients[1].s.execute("review.newNote", json!({"cell": "A9", "text": "m"})).expect("note");
    room.settle();
    join_from_saved_copy(&mut room, 0);
    let (a, b) = (normalized(&room.clients[0].doc().sync_confirmed().expect("c")), normalized(&room.clients[2].doc().sync_confirmed().expect("c")));
    if a != b {
        for (x, y) in a.lines().zip(b.lines()).filter(|(x, y)| x != y).take(12) {
            eprintln!("A {}\nB {}", x.chars().take(400).collect::<String>(), y.chars().take(400).collect::<String>());
        }
        eprintln!("lines {} vs {}", a.lines().count(), b.lines().count());
    }
    assert_eq!(a, b, "the saved copy is the confirmed workbook");
    // Now everyone edits what was made before the third person came.
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
    room.clients[1].s.execute("home.deleteRows", json!({"rows": "12:12"})).expect("delete");
    room.clients[2].s.execute("home.insertRows", json!({"rows": "11:11"})).expect("insert");
    room.clients[2].s.execute("home.deleteColumns", json!({"columns": "B:B"})).expect("delete");
    room.clients[2].s.execute("table.rename", json!({"table": "Table2", "name": "Mine"})).expect("rename");
    room.clients[1].s.execute("home.insertRows", json!({"rows": "10:10"})).expect("insert");
    assert_converged(&mut room, 0);
    let ids: Vec<_> = (0..3).map(|i| room.clients[i].doc().sync_line_ids().expect("ids")).collect();
    assert!(ids.iter().all(|x| *x == ids[0]), "{ids:?}");
}

#[test]
fn a_meta_that_does_not_fit_the_file_is_turned_down() {
    let mut room = Room::new(1);
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
    room.settle();
    let (wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    assert_eq!(room.clients[0].doc().sync_snapshot().map(|x| x.1), Some(meta.clone()), "one state gives one text");
    // A merge moved in the file: the meta's ids put it elsewhere.
    let mut moved = wb.clone();
    let m = moved.sheets[0].merges[0];
    Arc::make_mut(&mut moved.sheets[0]).merges[0] = gridcraft_core::RangeRef::parse("A20:B20").unwrap_or(m);
    let mut d = DocState::new(moved, None, "t".into());
    assert!(d.sync_join(&meta, (2000, 1000), rev, 0).is_err());
    assert!(!d.sync_active());
    let mut d = DocState::new(wb, None, "t".into());
    assert!(d.sync_join("{}", (2000, 1000), rev, 0).is_err());
    // A meta of the first form (line ids as JSON runs, made while this was written) is turned down.
    let mut old: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    old["v"] = json!(1);
    old["lids"] = json!([[1, true, {"runs": [], "tail": 0}]]);
    let e = d.sync_join(&old.to_string(), (2000, 1000), rev, 0).expect_err("first form");
    assert!(e.contains("version 1"), "{e}");
    old["v"] = json!(2);
    assert!(d.sync_join(&old.to_string(), (2000, 1000), rev, 0).is_err());
    assert!(!d.sync_active());
    assert!(d.sync_join(&meta, (2000, 1000), rev, 0).is_ok());
}

#[test]
fn a_sheet_name_two_people_give_at_once_steps_aside_from_the_confirmed_names() {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("home.insertSheet", json!({})).expect("sheet");
    s.execute("home.insertSheet", json!({})).expect("sheet");
    for (i, n) in ["a", "b", "N (2)"].iter().enumerate() {
        s.execute("sheet.rename", json!({"sheet": i, "name": n})).expect("rename");
    }
    let wb = (*s.doc().expect("doc").wb).clone();
    let mut room = Room::with(wb, 3);
    // My rename of the third sheet is not confirmed while the two others give one name at once.
    room.clients[0].s.execute("sheet.rename", json!({"sheet": 2, "name": "X"})).expect("rename");
    room.clients[1].s.execute("sheet.rename", json!({"sheet": 0, "name": "N"})).expect("rename");
    room.clients[2].s.execute("sheet.rename", json!({"sheet": 1, "name": "N"})).expect("rename");
    room.flush(1);
    room.flush(2);
    room.deliver(0, usize::MAX);
    room.settle();
    for i in 0..3 {
        let d = room.clients[i].doc();
        assert!(d.sync_healed().is_empty(), "c{i}: {:?}", d.sync_healed());
    }
    assert_converged(&mut room, 0);
}

#[test]
fn deleting_every_row_twice_leaves_lines_to_stand_on() {
    // A plain sheet gets new empty rows at the bottom for the deleted ones: so does the id list.
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1048576"})).expect("delete all");
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1048576"})).expect("delete all");
    room.clients[1].s.execute("home.insertRows", json!({"rows": "3:3"})).expect("insert");
    room.clients[1].s.execute("home.mergeCells", json!({"range": "A6:B6"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
    room.clients[1].s.execute("home.mergeCells", json!({"range": "C8:D9"})).expect("merge");
    assert_converged(&mut room, 0);
    let (local, _) = room.clients[0].doc().sync_line_ids().expect("ids");
    let rows = local.get(&(1, true)).expect("rows");
    assert!(rows.id_at(gridcraft_core::MAX_ROWS - 1).is_some(), "the last row has an id");
}

#[test]
fn a_row_put_in_by_someone_else_works_the_formulas_out_once_and_its_return_not_at_all() {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1, "=A1*2"], [2, "=SUM(A1:A2)"], [3, "=B2+A3"]]})).expect("fill");
    let mut room = Room::with((*s.doc().expect("doc").wb).clone(), 2);
    let recalcs = || crate::cmd::RECALCS.with(|c| c.get());
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
    room.flush(0);
    let before = recalcs();
    room.deliver(1, usize::MAX);
    assert_eq!(recalcs() - before, 1, "the other one's copy is worked out once");
    let before = recalcs();
    room.deliver(0, usize::MAX);
    assert_eq!(recalcs() - before, 0, "my own insert coming back changes no value");
    assert_converged(&mut room, 0);
}

#[test]
fn rows_put_in_on_one_sheet_leave_the_charts_of_another_alone() {
    // base() has a chart over A1:B2 of the first sheet; the rows go into a second one.
    let mut s = Session::new();
    s.add_document(DocState::new(base(), None, "t".into()));
    s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    let mut room = Room::with((*s.doc().expect("doc").wb).clone(), 2);
    room.clients[0].s.execute("sheet.activate", json!({"sheet": 1})).ok();
    let target = room.clients[0].doc().wb.active_sheet;
    assert_eq!(target, 1, "the rows go into the second sheet");
    let settles = || crate::sync::CHART_SETTLES.with(|c| c.get());
    let before = settles();
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
    room.flush(0);
    room.deliver(1, usize::MAX);
    room.deliver(0, usize::MAX);
    assert_eq!(settles() - before, 0, "the chart names nothing on the second sheet");
    assert_converged(&mut room, 0);
}

#[test]
fn typing_in_a_cell_turns_no_object_list_into_json() {
    let mut room = Room::new(2);
    let made = || crate::sync_obj::ITEMS_MADE.with(|c| c.get());
    room.settle();
    let before = made();
    room.clients[0].s.execute("range.setValues", json!({"range": "Z9", "values": [[5]]})).expect("type");
    room.flush(0);
    assert_eq!(made() - before, 0, "nothing but a cell changed");
    assert_converged(&mut room, 0);
}

/// Two tables made at once with one name: the later one steps aside (`Name_2`) and its
/// author's formula written with the old name follows it, whichever the server takes first.
#[test]
fn a_formula_naming_a_table_that_stepped_aside_follows_it() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        for (i, (range, cell)) in [("A10:B12", "J1"), ("D10:E12", "J2")].into_iter().enumerate() {
            let c = &mut room.clients[i].s;
            c.execute("insert.table", json!({"range": range, "header": true})).expect("table");
            c.execute("cell.set", json!({"cell": cell, "input": "=ROWS(Table2)"})).expect("formula");
        }
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        assert_converged(&mut room, first as u64);
        // Each formula still names the table its author made.
        let d = room.clients[0].doc();
        let sh = &d.wb.sheets[0];
        for (row, col) in [(0u32, 0u32), (1, 3)] {
            let own = sh.tables.iter().find(|t| t.range.start.col == col).map(|t| t.name.clone()).expect("table");
            let f = sh.cells.get(CellRef::new(row, 9)).and_then(|c| c.formula.as_ref().map(|f| f.text.clone())).expect("formula");
            assert_eq!(f, format!("ROWS({own})"), "first {first}: J{}", row + 1);
        }
    }
}

/// My table steps aside for one made at once while my row delete above it is unconfirmed: the
/// rename moves with the delete, and my formula that named the table follows it as soon as the
/// rename arrives (not only when my edits come back).
#[test]
fn a_formula_naming_a_table_that_stepped_aside_and_moved_follows_it() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("insert.table", json!({"range": "A20:B22", "header": true})).expect("table");
    let c = &mut room.clients[1].s;
    c.execute("insert.table", json!({"range": "D10:E12", "header": true})).expect("table");
    let name = c.doc().expect("doc").wb.sheets[0].tables.last().map(|t| t.name.clone()).expect("table");
    c.execute("cell.set", json!({"cell": "J2", "input": format!("=ROWS({name})")})).expect("formula");
    c.execute("home.deleteRows", json!({"rows": "5:5"})).expect("delete");
    room.flush(0);
    room.flush(1);
    room.deliver(1, 1);
    let d = room.clients[1].doc();
    let f = d.wb.sheets[0].cells.get(CellRef::new(1, 9)).and_then(|c| c.formula.as_ref().map(|f| f.text.clone()));
    assert_eq!(f.as_deref(), Some(format!("ROWS({name}_2)").as_str()));
    room.settle();
    assert_converged(&mut room, 0);
}

/// Columns put into a table while someone deletes the columns around them: the columns put in
/// stand (a delete takes only the lines its author saw), and the table keeps their names.
#[test]
fn table_columns_put_in_while_their_neighbours_go_keep_their_names() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("insert.table", json!({"range": "B20:C23", "header": true})).expect("table");
    room.settle();
    room.clients[0].s.execute("home.insertColumns", json!({"cols": "C:E"})).expect("insert");
    room.clients[1].s.execute("home.deleteColumns", json!({"cols": "B:C"})).expect("delete");
    room.flush(0);
    room.flush(1);
    room.settle();
    assert_converged(&mut room, 0);
    let d = room.clients[0].doc();
    let t = d.wb.sheets[0].tables.iter().find(|t| t.range.start.row == 19).expect("table");
    let (r, cols) = (t.range, t.columns.iter().map(|c| c.name.clone()).collect::<Vec<_>>());
    assert_eq!((r.end.col - r.start.col + 1) as usize, cols.len(), "{cols:?}");
}

/// A value typed in the last row (column) while someone puts a row (column) in at the top goes
/// off the sheet whichever reaches the server first (the insert wins, the same everywhere), and the
/// person who typed it is told.
fn last_line_value_goes(cell: &str, cmd: &str, p: serde_json::Value, insert_first: bool) {
    let mut room = Room::new(2);
    room.settle();
    room.clients[0].s.execute("cell.set", json!({"cell": cell, "input": "keep"})).expect("type");
    room.clients[1].s.execute(cmd, p).expect("insert");
    let order = if insert_first { [1, 0] } else { [0, 1] };
    room.flush(order[0]);
    room.flush(order[1]);
    room.settle();
    for c in &mut room.clients {
        let kept = c.doc().wb.sheets[0].cells.iter().any(|(_, cell)| format!("{:?}", cell.value).contains("keep"));
        assert!(!kept, "{cell}, insert first {insert_first}: client {} kept the value", c.doc().uid);
    }
    let told: Vec<_> = room.clients.iter_mut().map(|c| c.doc().sync_take_notices()).collect();
    assert_eq!(told, [vec![PUSHED_OFF.to_string()], vec![]], "{cell}, insert first {insert_first}");
    assert_converged(&mut room, 0);
}

#[test]
fn a_value_on_the_last_row_or_column_goes_off_with_a_line_put_in_at_once_and_its_writer_is_told() {
    for insert_first in [false, true] {
        last_line_value_goes("A1048576", "home.insertRows", json!({"rows": "1:1"}), insert_first);
        last_line_value_goes("XFD1", "home.insertColumns", json!({"cols": "A:A"}), insert_first);
    }
}

/// One property of an object changed by me and another by someone else: undo takes back mine only.
#[test]
fn undo_of_a_table_setting_leaves_the_one_they_changed() {
    let mut room = Room::new(2);
    let name = room.clients[0].doc().wb.sheets[0].tables[0].name.clone();
    room.clients[0].s.execute("table.bandedColumns", json!({"table": name, "on": true})).expect("banded");
    room.settle();
    room.clients[1].s.execute("table.style", json!({"table": name, "style": "TableStyleMedium9"})).expect("style");
    room.settle();
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        let t = room.clients[i].doc().wb.sheets[0].tables[0].clone();
        assert!(!t.banded_cols, "client {i}");
        assert_eq!(t.style, "TableStyleMedium9", "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// Working out how to take back a command does not use up ids: objects it would bring back get
/// theirs only when it is taken back.
#[test]
fn recording_an_undo_step_uses_no_ids() {
    let mut room = Room::new(2);
    let left = room.clients[0].doc().sync_ids_left();
    room.clients[0].s.execute("home.unmergeCells", json!({"range": "D3:E4"})).expect("unmerge");
    assert_eq!(room.clients[0].doc().sync_ids_left(), left);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(room.clients[i].doc().wb.sheets[0].merges.len(), 1, "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// A new object (it takes a number of its own) collected with a line edit on a sheet with table
/// headers still goes out with it, numbered as the others get it.
#[test]
fn a_new_chart_collected_with_a_line_edit_reaches_the_others() {
    use crate::sync_obj::ObjKind;
    let mut room = Room::new(2);
    // (On a sheet without charts yet: line edits do not keep track of where charts are.)
    let chart = {
        let d = room.clients[0].doc();
        let sh = Arc::make_mut(&mut d.wb).sheet_mut(0).expect("sheet");
        let items = ObjKind::Chart.items(sh);
        ObjKind::Chart.set_items(sh, Vec::new());
        d.sync_collect();
        items[0].clone()
    };
    room.settle();
    {
        let s = &mut room.clients[0].s;
        s.sync_log_lines(0, gridcraft_formula::adjust::Axis::Rows, 30, 1, true);
        let d = s.active_mut().expect("doc");
        let sh = Arc::make_mut(&mut d.wb).sheet_mut(0).expect("sheet");
        ObjKind::Chart.set_items(sh, vec![chart]);
        d.sync_collect();
    }
    room.settle();
    for i in 0..2 {
        assert_eq!(room.clients[i].doc().wb.sheets[0].charts.len(), 1, "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// One person, undo and redo among line edits and cell writes: with simultaneous editing on, they
/// leave the workbook as they do with it off (a run of its own, so the seeds above keep their edits).
#[test]
fn one_person_undoes_the_same_with_sync_on_and_off() {
    let seeds: u64 = std::env::var("PARITY_SEEDS").ok().and_then(|x| x.parse().ok()).unwrap_or(200);
    let mut wb = parity_base();
    // (The room's sheet ids, so that the plain workbook reads the same.)
    for (i, sh) in wb.sheets.iter_mut().enumerate() {
        Arc::make_mut(sh).sync_id = i as u64 + 1;
    }
    let mut bad = Vec::new();
    for seed in seed_from(0)..seeds {
        if std::env::var("SYNC_SEED").is_ok_and(|x| x != seed.to_string()) {
            continue;
        }
        let mut rng = Rng(seed * 6007 + 29);
        let mut plain = Session::new();
        plain.add_document(DocState::new(wb.clone(), None, "t".into()));
        let mut room = Room::with(wb.clone(), 1);
        let mut steps = Vec::new();
        for step in 0..14 {
            let a = 1 + rng.below(9);
            let b = a + rng.below(2);
            let col = |x: u64| (b'A' + x as u8) as char;
            let (c, p) = match rng.below(8) {
                0 => ("home.insertRows", json!({"rows": format!("{a}:{b}")})),
                1 => ("home.deleteRows", json!({"rows": format!("{a}:{b}")})),
                2 => ("home.insertColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
                3 => ("home.deleteColumns", json!({"cols": format!("{}:{}", col(a - 1), col(b - 1))})),
                4 => ("cell.set", json!({"cell": format!("{}{a}", col(b)), "input": format!("{}", rng.below(50))})),
                5 => ("edit.redo", json!({})),
                _ => ("edit.undo", json!({})),
            };
            steps.push(format!("{c} {p}"));
            let x = plain.execute(c, p.clone()).is_ok();
            let y = room.clients[0].s.execute(c, p).is_ok();
            if x != y {
                bad.push(format!("seed {seed} step {step}: plain ok {x}, sync ok {y}: {steps:?}"));
                break;
            }
            if rng.below(2) == 0 {
                room.flush(0);
                if rng.below(2) == 0 {
                    room.deliver(0, usize::MAX);
                }
            }
            let (want, got) = (normalized(&plain.doc().expect("doc").wb), normalized(&room.clients[0].doc().wb));
            if want != got {
                bad.push(format!("seed {seed} step {step} {steps:?}\n{}", show_diff(&want, &got)));
                break;
            }
        }
        room.settle();
        let (want, got) = (normalized(&plain.doc().expect("doc").wb), normalized(&room.clients[0].doc().wb));
        if want != got && bad.last().is_none_or(|l| !l.starts_with(&format!("seed {seed} "))) {
            bad.push(format!("seed {seed} settled {steps:?}\n{}", show_diff(&want, &got)));
        }
    }
    assert!(bad.is_empty(), "{} of {seeds} runs differ; first:\n{}", bad.len(), bad.iter().take(3).cloned().collect::<Vec<_>>().join("\n\n"));
}

/// A table made by one person while another puts in or deletes columns in its range (the delete
/// may cover a column a third one put in): it has a column for each of its columns everywhere.
#[test]
fn a_new_table_keeps_a_column_for_each_when_its_columns_change_at_once() {
    let edits: [&[(usize, &str, &str)]; 4] = [
        &[(1, "home.insertColumns", "B:B")],
        &[(1, "home.deleteColumns", "B:B")],
        &[(1, "home.insertColumns", "B:C")],
        &[(2, "home.insertColumns", "C:C"), (1, "home.deleteColumns", "B:C")],
    ];
    for (n, edit) in edits.iter().enumerate() {
        for first in [0usize, 1] {
            let mut room = Room::new(3);
            room.clients[0].s.execute("insert.table", json!({"range": "A10:D12", "header": true})).expect("table");
            for &(i, c, cols) in *edit {
                room.clients[i].s.execute(c, json!({"cols": cols})).expect("run");
                if i == 2 {
                    room.flush(2);
                    room.deliver(1, usize::MAX);
                }
            }
            room.flush(first);
            room.flush(1 - first);
            room.settle();
            for i in 0..3 {
                let d = room.clients[i].doc();
                assert!(d.sync_healed().is_empty(), "edit {n} first {first} c{i}: {:?}", d.sync_healed());
                for wb in [d.wb.clone(), Arc::new(d.sync_confirmed().expect("confirmed"))] {
                    for t in &wb.sheets[0].tables {
                        assert_eq!(t.columns.len(), (t.range.end.col - t.range.start.col + 1) as usize, "edit {n} first {first} c{i}: {} {}", t.name, t.range.a1());
                    }
                }
            }
        }
    }
}

/// The tables on the first sheet and their columns, checked to fit their widths.
fn tables_fit(room: &mut Room) {
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        for wb in [Some(d.wb.clone()), d.sync_confirmed_shape()].into_iter().flatten() {
            for t in &wb.sheets[0].tables {
                let names: Vec<_> = t.columns.iter().map(|c| c.name.clone()).collect();
                assert_eq!((t.range.end.col - t.range.start.col + 1) as usize, names.len(), "client {i}: {} at {:?}: {names:?}", t.name, t.range);
            }
        }
    }
}

/// Columns put in between a table's first two columns while someone else deletes its first and
/// last: they are its columns (their author put them inside).
#[test]
fn columns_put_in_a_table_whose_first_column_goes_at_once_are_its_columns() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("insert.table", json!({"range": "L1:N3", "header": true})).expect("table");
    room.settle();
    room.clients[0].s.execute("home.deleteColumns", json!({"cols": "N:N"})).expect("delete");
    room.clients[0].s.execute("home.deleteColumns", json!({"cols": "L:L"})).expect("delete");
    room.clients[1].s.execute("home.insertColumns", json!({"cols": "M:N"})).expect("insert");
    room.flush(0);
    room.flush(1);
    room.settle();
    tables_fit(&mut room);
    let t = room.clients[0].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col >= 10).expect("table").clone();
    assert_eq!(t.range.end.col - t.range.start.col, 2);
    assert_converged(&mut room, 0);
}

/// A table's columns all deleted while someone puts one in between them: the table comes back
/// with the new column only.
#[test]
fn a_column_put_in_a_table_whose_columns_all_go_at_once_is_its_one_column() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("insert.table", json!({"range": "L1:M3", "header": true})).expect("table");
    room.settle();
    room.clients[0].s.execute("home.deleteColumns", json!({"cols": "L:M"})).expect("delete");
    room.clients[1].s.execute("home.insertColumns", json!({"cols": "M:M"})).expect("insert");
    room.flush(0);
    room.flush(1);
    room.settle();
    tables_fit(&mut room);
    assert_converged(&mut room, 0);
}

/// Someone deletes a table's last column and puts one in right after the column left (outside
/// the table), while someone else deletes both: the new column is not the table's, whoever
/// deleted the last column first (seed 370 of the fuzz with undo, with more kinds of edits).
#[test]
fn a_column_put_after_a_table_whose_last_column_its_author_deleted_stays_outside() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("insert.table", json!({"range": "L1:M3", "header": true})).expect("table");
    room.settle();
    room.clients[0].s.execute("home.deleteColumns", json!({"cols": "L:M"})).expect("delete");
    room.clients[1].s.execute("home.deleteColumns", json!({"cols": "M:M"})).expect("delete");
    room.clients[1].s.execute("home.insertColumns", json!({"cols": "M:M"})).expect("insert");
    room.flush(0);
    room.flush(1);
    room.settle();
    tables_fit(&mut room);
    for i in 0..2 {
        let left: Vec<_> = room.clients[i].doc().wb.sheets[0].tables.iter().filter(|t| t.range.start.col >= 9).map(|t| t.range).collect();
        assert!(left.is_empty(), "client {i}: {left:?}");
    }
    assert_converged(&mut room, 0);
}

/// Seed 2423: a header renamed in a table whose columns then all go, while someone puts columns
/// in between its ends. The table comes back with the new columns under their own names (the
/// renamed column is gone), the same for everyone.
#[test]
fn a_renamed_column_that_goes_takes_its_name_with_it() {
    let mut room = Room::new(3);
    room.clients[0].s.execute("insert.table", json!({"range": "L1:M3", "header": true})).expect("table");
    room.settle();
    room.clients[1].s.execute("home.deleteColumns", json!({"cols": "L:L"})).expect("delete");
    room.flush(1);
    room.clients[1].s.execute("cell.set", json!({"cell": "L1", "sheet": 0, "input": "TRUE"})).expect("rename");
    room.clients[0].s.execute("home.deleteColumns", json!({"cols": "L:M"})).expect("delete");
    room.flush(0);
    room.clients[2].s.execute("home.insertColumns", json!({"cols": "M:O"})).expect("insert");
    room.flush(2);
    room.flush(1);
    room.settle();
    tables_fit(&mut room);
    for i in 0..3 {
        let names: Vec<String> =
            room.clients[i].doc().wb.sheets[0].tables.iter().filter(|t| t.range.start.col >= 9).flat_map(|t| t.columns.iter().map(|c| c.name.clone())).collect();
        assert!(!names.iter().any(|n| n == "TRUE"), "client {i}: {names:?}");
        assert_eq!(names.len(), 3, "client {i}: {names:?}");
    }
    assert_converged(&mut room, 0);
}

/// Taking back my delete of rows puts in new rows (new ids: the old ones are gone for everyone),
/// and the cells and the formulas my delete broke come back on them.
#[test]
fn undoing_a_delete_of_rows_puts_the_cells_on_new_rows() {
    let row_id = |room: &mut Room, i: usize, pos: u32| {
        let ids = room.clients[i].doc().sync_line_ids().expect("ids").0;
        ids.get(&(1, true)).cloned().unwrap_or_else(|| crate::sync_ids::LineIds::new(crate::sync_ids::initial_id(1, true, 0))).id_at(pos)
    };
    let mut room = Room::new(2);
    room.clients[0].s.execute("range.setValues", json!({"range": "J5:J6", "values": [[7], ["=J5*2"]]})).expect("set");
    room.clients[0].s.execute("range.setValues", json!({"range": "L2", "values": [["=J6+1"]]})).expect("set");
    room.settle();
    let old = [row_id(&mut room, 0, 4), row_id(&mut room, 0, 5)];
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "5:6"})).expect("delete");
    room.settle();
    set(&mut room, 1, "A1", 1.0);
    room.settle();
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        let now = [row_id(&mut room, i, 4), row_id(&mut room, i, 5)];
        assert!(now.iter().all(|id| id.is_some() && !old.contains(id)), "c{i}: rows {now:?} were {old:?}");
        assert_eq!(value_at(&mut room, i, "J5"), "7", "c{i}");
        assert_eq!(value_at(&mut room, i, "J6"), "14", "c{i}");
        let f = room.clients[i].doc().wb.sheets[0].cells.get(CellRef::parse("L2").expect("cell")).and_then(|c| c.formula.as_ref().map(|f| f.text.clone()));
        assert_eq!(f.as_deref(), Some("J6+1"), "c{i}");
    }
    assert_eq!(row_id(&mut room, 0, 4), row_id(&mut room, 1, 4));
    assert_converged(&mut room, 0);
}

/// One person gives a chart new data while another moves it: the move says nothing about the
/// series, so the new data stays where the lines take it (a row put in after included).
#[test]
fn moving_a_chart_leaves_the_series_someone_else_gave_it() {
    for first in [0usize, 1] {
        let mut room = Room::new(2);
        room.clients[1].s.execute("chart.selectData", json!({"range": "D1:E2"})).expect("data");
        room.clients[0].s.execute("chart.move", json!({"at": "H10"})).expect("move");
        room.flush(first);
        room.deliver(1 - first, usize::MAX);
        room.clients[1].s.execute("home.insertColumns", json!({"cols": "A:A"})).expect("insert");
        room.settle();
        let series = |wb: &Workbook| wb.sheets[0].charts.iter().map(|c| c.series.iter().map(|x| x.values.clone()).collect::<Vec<_>>()).collect::<Vec<_>>();
        for i in 0..2 {
            let d = room.clients[i].doc();
            assert!(d.sync_healed().is_empty(), "first {first} c{i}: {:?}", d.sync_healed());
            assert_eq!(series(&d.wb), series(&d.sync_confirmed().expect("confirmed")), "first {first} c{i}");
        }
        assert_eq!(series(&room.clients[0].doc().wb), series(&room.clients[1].doc().wb), "first {first}");
    }
}

/// Taking back my delete of a sheet puts it in again under a new id (the old one is gone for
/// everyone), with its cells, and the formulas my delete broke point at it again. An older step
/// of mine on it still takes back its edit there, and a write of theirs elsewhere stays.
#[test]
fn undoing_a_delete_of_a_sheet_puts_it_back_under_a_new_id() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    room.settle();
    let name = room.clients[0].doc().wb.sheets[1].name.clone();
    let c = &mut room.clients[0].s;
    c.execute("cell.set", json!({"cell": "B2", "sheet": name, "input": "7"})).expect("set");
    c.execute("cell.set", json!({"cell": "B3", "sheet": name, "input": "8"})).expect("set");
    room.clients[1].s.execute("cell.set", json!({"cell": "J1", "sheet": 0, "input": format!("={name}!B2+1")})).expect("formula");
    room.settle();
    let old = room.clients[0].doc().wb.sheets[1].sync_id;
    room.clients[0].s.execute("home.deleteSheet", json!({"sheet": name})).expect("delete");
    room.settle();
    assert_eq!(room.clients[1].doc().wb.sheets.len(), 1);
    set(&mut room, 1, "J2", 5.0);
    undo(&mut room, 0);
    room.settle();
    let text = |room: &mut Room, i: usize, si: usize, cell: &str| {
        let at = CellRef::parse(cell).expect("cell");
        room.clients[i].doc().wb.sheets[si].cells.get(at).map_or("-".to_string(), |c| format!("{:?}", c.value))
    };
    for i in 0..2 {
        let d = room.clients[i].doc();
        assert_eq!(d.wb.sheets.len(), 2, "client {i}");
        assert_eq!(d.wb.sheets[1].name, name, "client {i}");
        assert_ne!(d.wb.sheets[1].sync_id, old, "client {i}: a new id");
        assert_eq!(text(&mut room, i, 1, "B2"), "Number(7.0)", "client {i}");
        assert_eq!(value_at(&mut room, i, "J1"), "8", "client {i}: the formula reads the sheet again");
        assert_eq!(value_at(&mut room, i, "J2"), "5", "client {i}: their write stays");
    }
    assert_converged(&mut room, 0);
    // The step before the delete (B3) takes back its write on the sheet that came back.
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(text(&mut room, i, 1, "B3"), "-", "client {i}");
        assert_eq!(text(&mut room, i, 1, "B2"), "Number(7.0)", "client {i}");
    }
    assert_converged(&mut room, 0);
    // Redo twice deletes it again; one more undo brings it back under yet another id.
    room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
    room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
    room.settle();
    let second = room.clients[1].doc().wb.sheets.len();
    assert_eq!(second, 1);
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(room.clients[i].doc().wb.sheets.len(), 2, "client {i}");
        assert_eq!(text(&mut room, i, 1, "B3"), "Number(8.0)", "client {i}");
        assert_eq!(value_at(&mut room, i, "J1"), "8", "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// Three people take back their deletes at once (none has seen the others' undo): the lines and
/// sheets that come back get new ids from each one's own lease, so no two ids meet, none is an
/// id the deletes took, and everyone ends up with the same lines, sheets and cells.
#[test]
fn undoing_deletes_at_once_gives_out_ids_that_do_not_meet() {
    let mut room = Room::new(3);
    room.clients[0].s.execute("range.setValues", json!({"range": "J5:J6", "values": [[1], [2]]})).expect("set");
    room.clients[1].s.execute("range.setValues", json!({"range": "J10:J11", "values": [[3], [4]]})).expect("set");
    room.clients[2].s.execute("range.setValues", json!({"range": "C1:D1", "values": [[5, 6]]})).expect("set");
    for i in 0..2 {
        room.clients[i].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    }
    room.settle();
    for c in &mut room.clients {
        Arc::make_mut(&mut c.doc().wb).active_sheet = 0;
    }
    let names: Vec<String> = room.clients[0].doc().wb.sheets[1..].iter().map(|s| s.name.clone()).collect();
    room.clients[0].s.execute("cell.set", json!({"cell": "A1", "sheet": names[0], "input": "7"})).expect("set");
    room.clients[1].s.execute("cell.set", json!({"cell": "A1", "sheet": names[1], "input": "8"})).expect("set");
    room.settle();
    let all_ids = |room: &mut Room, i: usize| {
        // (Lines nobody touched are not listed; they stand on the sheet's first ids.)
        let lids = room.clients[i].doc().sync_line_ids().expect("ids").0;
        let sheets: Vec<u64> = room.clients[i].doc().wb.sheets.iter().map(|s| s.sync_id).collect();
        let mut ids = sheets.clone();
        for s in sheets {
            for rows in [true, false] {
                let l = lids.get(&(s, rows)).cloned().unwrap_or_else(|| crate::sync_ids::LineIds::new(crate::sync_ids::initial_id(s, rows, 0)));
                ids.extend((0..40).filter_map(|p| l.id_at(p)));
            }
        }
        ids
    };
    let line = |room: &mut Room, rows: bool, pos: u32| {
        let s = room.clients[0].doc().wb.sheets[0].sync_id;
        let lids = room.clients[0].doc().sync_line_ids().expect("ids").0;
        lids.get(&(s, rows))
            .cloned()
            .unwrap_or_else(|| crate::sync_ids::LineIds::new(crate::sync_ids::initial_id(s, rows, 0)))
            .id_at(pos)
            .expect("line")
    };
    let mut gone: Vec<u64> =
        [(true, 4), (true, 5), (true, 9), (true, 10), (false, 2), (false, 3)].into_iter().map(|(r, p)| line(&mut room, r, p)).collect();
    let sheet_ids: Vec<u64> = room.clients[0].doc().wb.sheets[1..].iter().map(|s| s.sync_id).collect();
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "5:6"})).expect("delete");
    room.clients[1].s.execute("home.deleteRows", json!({"rows": "10:11"})).expect("delete");
    room.clients[2].s.execute("home.deleteColumns", json!({"cols": "C:D"})).expect("delete");
    room.settle();
    for (i, name) in names.iter().enumerate() {
        room.clients[i].s.execute("home.deleteSheet", json!({"sheet": name})).expect("delete");
    }
    room.settle();
    gone.extend(&sheet_ids);
    assert!(all_ids(&mut room, 0).iter().all(|id| !gone.contains(id)));
    // Each takes back the sheet delete, then the line delete, before anyone hears of the others.
    for i in 0..3 {
        undo(&mut room, i);
        if i < 2 {
            undo(&mut room, i);
        }
    }
    room.settle();
    for i in 0..3 {
        let ids = all_ids(&mut room, i);
        let mut seen = std::collections::HashSet::new();
        let twice: Vec<u64> = ids.iter().filter(|id| !seen.insert(**id)).copied().collect();
        assert!(twice.is_empty(), "c{i}: ids given twice {twice:?}");
        let back: Vec<u64> = ids.iter().filter(|id| gone.contains(id)).copied().collect();
        assert!(back.is_empty(), "c{i}: ids the deletes took came back {back:?}");
        let d = room.clients[i].doc();
        assert_eq!(d.wb.sheets.len(), 3, "c{i}");
        assert!(d.wb.sheets.iter().all(|s| !sheet_ids.contains(&s.sync_id)), "c{i}");
        for (cell, v) in [("J5", "1"), ("J6", "2"), ("J10", "3"), ("J11", "4"), ("C1", "5"), ("D1", "6")] {
            assert_eq!(value_at(&mut room, i, cell), v, "c{i} {cell}");
        }
        for (k, v) in ["7", "8"].iter().enumerate() {
            let d = room.clients[i].doc();
            let sh = d.wb.sheets.iter().find(|s| s.name == names[k]).expect("sheet back");
            let got = sh.cells.get(CellRef::parse("A1").expect("cell")).map(|c| format!("{:?}", c.value));
            assert!(got.as_deref().is_some_and(|g| g.contains(v)), "c{i} {}: {got:?}", names[k]);
        }
    }
    assert_converged(&mut room, 0);
}

/// `SYNC_CAP=n`: a batch holds `n` ops at most, so a command's edit often goes in several.
fn send_cap(d: &mut DocState) {
    if let Some(n) = std::env::var("SYNC_CAP").ok().and_then(|x| x.parse().ok()) {
        d.sync_set_send_cap(n, usize::MAX);
    }
}

/// `SYNC_GC=w`: the id lists drop lines dead more than `w` orders below the server's floor, which
/// the test server sends (the fuzz runs with a small window, so that it happens often).
/// (A test of its own sets it with [`GC_TEST`].)
fn gc_window() -> Option<u64> {
    GC_TEST.with(|c| c.get().0).or_else(|| std::env::var("SYNC_GC").ok().and_then(|x| x.parse().ok()))
}

thread_local! {
    /// Resyncs the send check asked for, and leases handed to clients that joined again.
    static GC_RESYNCS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static NEXT_LEASE: std::cell::Cell<u64> = const { std::cell::Cell::new(100_000) };
    /// The window a test sets, and the one client the floor goes to (`None`: all).
    static GC_TEST: std::cell::Cell<(Option<u64>, Option<usize>)> = const { std::cell::Cell::new((None, None)) };
}

/// Random edits in rooms with a GC window of `w`, the floor going only to client `only` when it
/// is given: the lists then are cleared at other times (or not at all) on each client, and the
/// room still comes to one state. Returns the runs dropped and the resyncs asked for.
fn gc_rounds(seeds: u64, w: u64, only: Option<usize>, late: bool) -> (usize, usize) {
    GC_TEST.with(|c| c.set((Some(w), only)));
    let start = (crate::sync::GC_DROPPED.with(std::cell::Cell::get), GC_RESYNCS.with(std::cell::Cell::get));
    for seed in 1..=seeds {
        let mut rng = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
        let n = 2 + (seed % 2) as usize;
        let mut room = Room::new(n);
        for step in 0..200 {
            // Half way, someone joins on the saved copy of the one furthest on.
            if late && step == 100 {
                let from = (0..room.clients.len()).max_by_key(|&j| room.clients[j].seen).unwrap_or(0);
                room.clients.push(Room::with(base(), 1).clients.remove(0));
                let k = room.clients.len() - 1;
                rejoin_client(&mut room, k, from);
            }
            let i = rng.below(room.clients.len() as u64) as usize;
            match rng.below(5) {
                0..=2 => random_edit_structural(&mut rng, &mut room.clients[i]),
                3 => room.flush(i),
                _ => {
                    let max = 1 + rng.below(3) as usize;
                    room.deliver(i, max)
                }
            }
        }
        assert_converged(&mut room, seed);
    }
    GC_TEST.with(|c| c.set((None, None)));
    (crate::sync::GC_DROPPED.with(std::cell::Cell::get) - start.0, GC_RESYNCS.with(std::cell::Cell::get) - start.1)
}

/// Every client clears its lists when the floor comes to it (each at its own time).
#[test]
fn gc_on_each_client_at_its_own_time_converges() {
    let (dropped, resyncs) = gc_rounds(40, 5, None, false);
    assert!(dropped > 0 && resyncs > 0, "dropped {dropped} resyncs {resyncs}");
}

/// Only one client ever clears its lists: the others keep every dead line, and resolve the same.
#[test]
fn gc_on_one_client_only_converges() {
    let (dropped, _) = gc_rounds(40, 5, Some(0), false);
    assert!(dropped > 0, "dropped {dropped}");
}

/// Someone joins half way on a saved copy whose lists were cleared, and edits with the rest.
#[test]
fn gc_late_joiner_converges() {
    let (dropped, _) = gc_rounds(40, 5, None, true);
    assert!(dropped > 0, "dropped {dropped}");
}

/// An edit held back while the others went far on (past the window) is not sent as it is: the
/// client resyncs and lays it again, and it is there for everyone.
#[test]
fn gc_held_edit_resyncs_and_is_kept() {
    GC_TEST.with(|c| c.set((Some(5), None)));
    let mut room = Room::new(2);
    // Client 1 puts a row in after row 3 and holds it.
    room.clients[1].s.execute("home.insertRows", json!({"rows": "4:4"})).expect("insert");
    room.clients[1].s.execute("cell.set", json!({"cell": "A4", "input": "held"})).expect("set");
    // Client 0 takes rows 2..3 out and goes on for a while.
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "2:3"})).expect("delete");
    room.flush(0);
    for k in 0..20 {
        room.clients[0].s.execute("cell.set", json!({"cell": format!("K{}", k + 1), "input": k.to_string()})).expect("set");
        room.flush(0);
        room.deliver(0, usize::MAX);
    }
    let before = GC_RESYNCS.with(std::cell::Cell::get);
    room.deliver(1, usize::MAX);
    assert!(GC_RESYNCS.with(std::cell::Cell::get) > before, "the held edit went out as it was");
    room.settle();
    assert_converged(&mut room, 0);
    let held = Value::Text("held".into());
    assert!(room.clients[0].doc().wb.sheets[0].cells.iter().any(|(_, c)| c.value == held), "the held edit is gone");
    GC_TEST.with(|c| c.set((None, None)));
}

/// A window that was away a long time (the server stopped counting it, so the floor and the
/// others' lists went on without it) comes back with one batch out and more held: it resyncs on
/// the cleared copy and every one of its edits is there for everyone.
#[test]
fn gc_long_away_window_keeps_its_edits() {
    GC_TEST.with(|c| c.set((Some(5), Some(0))));
    let dropped = crate::sync::GC_DROPPED.with(std::cell::Cell::get);
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "2:3"})).expect("delete");
    room.flush(0);
    // Client 1 sends one batch (no answer comes: it is away) and holds two more edits.
    room.clients[1].s.execute("home.insertRows", json!({"rows": "4:4"})).expect("insert");
    room.clients[1].s.execute("cell.set", json!({"cell": "A4", "input": "out"})).expect("set");
    room.flush(1);
    room.clients[1].s.execute("home.insertColumns", json!({"columns": "C:C"})).expect("insert");
    room.clients[1].s.execute("cell.set", json!({"cell": "C1", "input": "held"})).expect("set");
    room.clients[1].s.execute("cell.set", json!({"cell": "F12", "input": "late"})).expect("set");
    // Client 0 goes far on, putting lines in and taking them out; the floor follows it alone.
    for k in 0..30 {
        let r = 20 + k % 5;
        room.clients[0].s.execute("home.insertRows", json!({"rows": format!("{r}:{}", r + 1)})).expect("insert");
        room.clients[0].s.execute("home.deleteRows", json!({"rows": format!("{r}:{}", r + 1)})).expect("delete");
        room.clients[0].s.execute("cell.set", json!({"cell": format!("K{}", k + 1), "input": k.to_string()})).expect("set");
        room.flush(0);
        room.deliver(0, usize::MAX);
        let seen = room.clients[0].seen as u64;
        room.clients[0].doc().sync_set_floor(seen);
    }
    assert!(crate::sync::GC_DROPPED.with(std::cell::Cell::get) > dropped, "client 0 cleared nothing");
    let before = GC_RESYNCS.with(std::cell::Cell::get);
    room.deliver(1, usize::MAX);
    room.flush(1);
    assert!(GC_RESYNCS.with(std::cell::Cell::get) > before, "the held edits went out as they were");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let cells = &room.clients[i].doc().wb.sheets[0].cells;
        for v in ["out", "held", "late"] {
            assert!(cells.iter().any(|(_, c)| c.value == Value::Text(v.into())), "c{i}: {v} is gone");
        }
    }
    GC_TEST.with(|c| c.set((None, None)));
}

/// Client `i` resyncs as the host does: its undo steps and unconfirmed edits taken out, the saved
/// copy (as client `from` has it) joined with a new lease, the edits laid again on it.
fn rejoin_client(room: &mut Room, i: usize, from: usize) {
    let h = room.clients[i].doc().sync_take_history().expect("history");
    let u = room.clients[i].doc().sync_take_unconfirmed().expect("unconfirmed");
    // (The fuzz puts in pictures a file can not hold: the workbook goes as it is.)
    let (mut wb, meta, rev) = room.clients[from].doc().sync_snapshot().expect("snapshot");
    let meta = crate::sync_wire::through_js(serde_json::from_str(&meta).expect("meta")).to_string();
    // The stacking keys come back from the meta (a file has none).
    for sh in &mut wb.sheets {
        Arc::make_mut(sh).obj_z.clear();
    }
    let mut s = Session::new();
    s.add_document(DocState::new(wb, None, "t".into()));
    let d = s.active_mut().expect("doc");
    let lease = NEXT_LEASE.with(|c| c.replace(c.get() + 1000));
    d.sync_join(&meta, (lease, 1000), rev, 0).expect("join");
    send_cap(d);
    if let Some(w) = gc_window() {
        d.sync_set_gc_window(w);
    }
    // The server gives the transform material from its floor on again (as a join does, with GC or without).
    // (From far enough back that each entry's base is in it, as the server's closure does.)
    let mut floor = room.floor().min(rev);
    while let Some(b) = room.server.log[floor as usize..].iter().map(|e| e.2).min().filter(|&b| b < floor) {
        floor = b;
    }
    d.sync_welcome_floor(floor);
    let replay: Vec<Entry<Op>> = room.server.log[floor as usize..rev as usize]
        .iter()
        .enumerate()
        .map(|(k, (from, _, base, ops))| Entry { rev: floor + k as u64 + 1, base: *base, own: *from == i, ops: ops.clone() })
        .collect();
    assert!(d.sync_apply(&replay).expect("replay").is_empty());
    let lost = d.sync_reapply(u).expect("reapply");
    d.sync_restore_history(h, lost, false);
    // What was laid again goes out now, and passes the check.
    let bad = d.sync_too_old();
    let out = d.sync_take_local();
    assert!(d.sync_take_resync().is_none(), "c{i}: the edits laid again fail the send check: {bad:?}");
    room.clients[i] = Client { s, seen: rev as usize };
    room.submit(i, out);
}

/// Client `i` reopens the saved copy (as client `from` has it) after a reset, its undo steps
/// carried over (see [`DocState::sync_take_history`]); its unconfirmed edits are not laid again
/// here (`lost`, `rejected` as the host tells).
fn reset_client(room: &mut Room, i: usize, from: usize, lost: usize, rejected: bool) {
    let h = room.clients[i].doc().sync_take_history().expect("history");
    let (wb, meta, rev) = room.clients[from].doc().sync_snapshot().expect("snapshot");
    let bytes = gridcraft_xlsx::write_xlsx(&wb).expect("write");
    let (back, _) = gridcraft_xlsx::read_xlsx(&bytes).expect("read");
    let mut s = Session::new();
    s.add_document(DocState::new(back, None, "t".into()));
    let d = s.active_mut().expect("doc");
    d.sync_join(&meta, (9000 + 1000 * i as u64, 1000), rev, 0).expect("join");
    d.sync_restore_history(h, lost, rejected);
    room.clients[i] = Client { s, seen: rev as usize };
}

/// A reset keeps my undo steps: they move with the rows others put in meanwhile, a cell someone
/// else wrote meanwhile stays theirs, and a row I deleted comes back where it was.
#[test]
fn a_reset_keeps_my_undo_steps_over_what_others_did_meanwhile() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    set(&mut room, 0, "J5", 5.0);
    set(&mut room, 0, "J8", 8.0);
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "8:8"})).expect("delete");
    room.settle();
    // Others go on while I am away (nothing of theirs reaches me).
    room.clients[1].s.execute("home.insertRows", json!({"rows": "1:2"})).expect("insert");
    set(&mut room, 1, "J3", 9.0);
    room.flush(1);
    room.deliver(1, usize::MAX);
    reset_client(&mut room, 0, 1, 0, false);
    assert_eq!(value_at(&mut room, 0, "J7"), "5");
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J10"), "8", "c{i}");
    }
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J10"), "-", "c{i}");
    }
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J7"), "-", "c{i}");
    }
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J3"), "9", "c{i}");
    }
    assert_eq!(room.clients[0].doc().sync_take_notices(), vec![crate::sync::UNDO_NOTHING.to_string()]);
    // Taken back steps are made again too.
    let redo = |room: &mut Room| room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
    redo(&mut room);
    redo(&mut room);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J7"), "5", "c{i}");
    }
    assert_converged(&mut room, 0);
}

/// The steps of my edits a reset could not keep go: the ones the server turned down, or all the
/// unconfirmed ones when some were lost. The confirmed ones stay.
#[test]
fn a_reset_drops_the_steps_of_my_edits_it_did_not_keep() {
    for (lost, rejected) in [(1, false), (0, true)] {
        let mut room = Room::new(2);
        set(&mut room, 0, "J1", 1.0);
        room.settle();
        set(&mut room, 0, "J2", 2.0);
        // The batch with J2 goes out and is turned down (it never reaches the log).
        drop(room.clients[0].doc().sync_take_local());
        set(&mut room, 0, "J3", 3.0);
        reset_client(&mut room, 0, 1, lost, rejected);
        assert_eq!(value_at(&mut room, 0, "J1"), "1");
        // J3's step stays only when the turned-down batch was all that went (it was not lost).
        if rejected {
            undo(&mut room, 0);
            assert_eq!(room.clients[0].doc().sync_take_notices(), vec![crate::sync::UNDO_NOTHING.to_string()], "rejected");
        }
        undo(&mut room, 0);
        room.settle();
        for i in 0..2 {
            assert_eq!(value_at(&mut room, i, "J1"), "-", "lost {lost} c{i}");
        }
        assert!(!room.clients[0].doc().sync_can_undo(false), "lost {lost} rejected {rejected}");
        assert_converged(&mut room, 0);
    }
}

/// A drag runs its command over and over: the steps it makes become one (as without others),
/// taken back at once over what others did meanwhile; the undo list shows the names.
#[test]
fn steps_of_a_drag_become_one() {
    let mut room = Room::new(2);
    let list = |room: &mut Room| room.clients[0].s.execute("history.list", json!({})).expect("list");
    set(&mut room, 0, "J1", 1.0);
    room.clients[0].s.execute("home.insertRows", json!({"rows": "3:3"})).expect("insert");
    room.clients[0].doc().sync_coalesce_last();
    room.clients[0].s.execute("home.insertRows", json!({"rows": "5:5"})).expect("insert");
    room.clients[0].doc().sync_coalesce_last();
    set(&mut room, 0, "J6", 6.0);
    set(&mut room, 0, "J7", 7.0);
    room.clients[0].doc().sync_coalesce_last();
    // Others put rows in above and write meanwhile.
    room.clients[1].s.execute("home.insertRows", json!({"rows": "1:1"})).expect("insert");
    set(&mut room, 1, "K9", 9.0);
    room.settle();
    let before = list(&mut room);
    assert_eq!(before["undo"].as_array().map(Vec::len), Some(3), "{before}");
    assert_eq!(before["undo"][0], before["undo"][2], "{before}");
    assert_ne!(before["undo"][0], before["undo"][1], "{before}");
    assert_eq!(value_at(&mut room, 0, "K11"), "9");
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "J7"), "-", "c{i}");
        assert_eq!(value_at(&mut room, i, "J8"), "-", "c{i}");
    }
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        // The two rows of mine went; theirs and what they wrote stay.
        assert_eq!(value_at(&mut room, i, "J2"), "1", "c{i}");
        assert_eq!(value_at(&mut room, i, "K9"), "9", "c{i}");
    }
    let after = list(&mut room);
    assert_eq!(after["undo"], json!([before["undo"][2]]), "{after}");
    assert_eq!(after["redo"], json!([before["undo"][1], before["undo"][0]]), "{after}");
    // Made again at once too.
    room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
    room.settle();
    for i in 0..2 {
        assert_eq!(value_at(&mut room, i, "K11"), "9", "c{i}");
    }
    assert_converged(&mut room, 0);
}

/// My delete of a table's row taken back (a change of the table's rows only) while someone puts
/// a column in the table: it has the rows of mine and the columns of theirs, in either order (the
/// shape of seed 2213; the exact case is held by a test in `sync_xform`).
#[test]
fn rows_of_a_table_taken_back_while_a_column_goes_in_keep_the_new_column() {
    for first in [0, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "L1:M4", "header": true})).expect("table");
        room.settle();
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
        room.settle();
        room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
        room.clients[1].s.execute("home.insertColumns", json!({"cols": "M:M"})).expect("insert");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        tables_fit(&mut room);
        for i in 0..2 {
            let t = room.clients[i].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col == 11).map(|t| t.range.a1());
            assert_eq!(t.as_deref(), Some("L1:N4"), "first {first} client {i}");
        }
        assert_converged(&mut room, 0);
    }
}

/// A table's rows all deleted (it is hidden) while someone else deletes its first column and puts
/// a row in it: the table comes back with the column that stands only, on every client and in
/// either order (seed 4247 of the fuzz).
#[test]
fn a_column_deleted_from_a_hidden_table_is_gone_when_it_comes_back() {
    for first in [0, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "L1:M3", "header": true})).expect("table");
        room.settle();
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:3"})).expect("delete");
        room.clients[1].s.execute("home.deleteColumns", json!({"cols": "L:L"})).expect("delete");
        room.clients[1].s.execute("home.insertRows", json!({"rows": "2:2"})).expect("insert");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        tables_fit(&mut room);
        for i in 0..2 {
            let d = room.clients[i].doc();
            for wb in [Some(d.wb.clone()), d.sync_confirmed_shape()].into_iter().flatten() {
                let t = wb.sheets[0].tables.iter().find(|t| t.range.start.col >= 10).expect("table");
                let names: Vec<&str> = t.columns.iter().map(|c| c.name.as_str()).collect();
                assert_eq!((t.range.a1(), names), ("L1".to_string(), vec!["Column2"]), "first {first} client {i}");
            }
        }
        assert_converged(&mut room, 0);
    }
}

/// A header renamed while someone else makes the table longer: the name stays, in either order.
#[test]
fn a_header_renamed_while_the_table_grows_keeps_its_name() {
    for first in [0, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "P1:Q3", "header": true})).expect("table");
        room.settle();
        room.clients[0].s.execute("cell.set", json!({"cell": "P1", "input": "Name"})).expect("rename");
        let name = room.clients[1].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col == 15).map(|t| t.name.clone()).expect("name");
        room.clients[1].s.execute("table.resize", json!({"table": name, "range": "P1:Q5"})).expect("resize");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        tables_fit(&mut room);
        for i in 0..2 {
            let t = room.clients[i].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col == 15).map(|t| (t.range.a1(), t.columns[0].name.clone()));
            assert_eq!(t, Some(("P1:Q5".to_string(), "Name".to_string())), "first {first} client {i}");
        }
        assert_converged(&mut room, 0);
    }
}

/// The filter's rows all deleted (it is hidden) and a new filter put in its place (an undo of the
/// delete, or a new one) while someone else puts a row among the deleted ones: the new filter
/// stays the sheet's one, on every client and in either order (seeds 3013 and 4711 of the undo
/// fuzz).
#[test]
fn a_hidden_filter_does_not_come_back_over_a_new_one() {
    for undo in [true, false] {
        for first in [0, 1] {
            let mut room = Room::new(2);
            room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:4"})).expect("delete");
            if undo {
                room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
            } else {
                room.clients[0].s.execute("data.filter", json!({"range": "K6:K8"})).expect("filter");
            }
            room.clients[1].s.execute("home.insertRows", json!({"rows": "3:3"})).expect("insert");
            room.flush(first);
            room.flush(1 - first);
            room.settle();
            for i in 0..2 {
                let d = room.clients[i].doc();
                for wb in [Some(d.wb.clone()), d.sync_confirmed_shape()].into_iter().flatten() {
                    let col = wb.sheets[0].autofilter.as_ref().map(|f| f.range.start.col);
                    assert_eq!(col, Some(if undo { 9 } else { 10 }), "undo {undo} first {first} client {i}");
                }
            }
            assert_converged(&mut room, 0);
        }
    }
}

/// A table of mine that steps aside (someone else gave the name first) on a sheet I deleted
/// meanwhile: my formula that named it names it by the new name here too, as the server has it
/// (seed 3352 of the undo fuzz), and not the other person's table of the old name.
#[test]
fn a_formula_naming_my_table_on_a_deleted_sheet_follows_its_step_aside() {
    let mut room = Room::new(2);
    room.clients[1].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    room.settle();
    room.clients[0].s.execute("insert.table", json!({"range": "L10:M12", "sheet": 0, "header": true})).expect("table");
    room.clients[1].s.execute("insert.table", json!({"range": "A1:B3", "sheet": 1, "header": true})).expect("table");
    let mine = room.clients[1].doc().wb.sheets[1].tables[0].name.clone();
    assert_eq!(mine, room.clients[0].doc().wb.sheets[0].tables.last().expect("table").name, "one name");
    room.clients[1].s.execute("cell.set", json!({"cell": "A20", "sheet": 0, "input": format!("=COUNTA({mine}[#All])")})).expect("formula");
    room.clients[1].s.execute("home.deleteSheet", json!({"sheet": 1})).expect("delete");
    room.flush(0);
    room.flush(1);
    room.settle();
    for i in 0..2 {
        let d = room.clients[i].doc();
        let text = d.wb.sheets[0].cell(gridcraft_core::CellRef::new(19, 0)).and_then(|c| c.formula.as_ref()).map(|f| f.text.clone());
        assert_eq!(text, Some(format!("COUNTA({mine}_2[#All])")), "client {i}");
    }
    assert_converged(&mut room, 0);
}

/// Someone deletes a table's header row and renames a header, while someone else puts rows in
/// right under the header and renames a header too: where the table starts is the one the ids
/// give, not the number the later rename carries, in either order (seed 5803 of the fuzz).
#[test]
fn headers_renamed_at_once_leave_the_rows_where_the_ids_put_them() {
    for first in [0, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "L1:M4", "header": true})).expect("table");
        room.settle();
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1"})).expect("delete");
        room.clients[0].s.execute("cell.set", json!({"cell": "M1", "input": "Mine"})).expect("rename");
        room.clients[1].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
        room.clients[1].s.execute("cell.set", json!({"cell": "L1", "input": "Theirs"})).expect("rename");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        tables_fit(&mut room);
        assert_converged(&mut room, 0);
    }
}

/// My delete of a table's last row taken back while someone deletes its header row and names a
/// column: the table has the row that is back and not the one below it that came back with it,
/// in either order (seed 7975 of the undo fuzz: the rows of my change of the table were numbers
/// that had not followed the header's delete once the other's change of the columns took its ids).
#[test]
fn a_table_row_taken_back_while_its_header_goes_is_in_the_table() {
    for first in [0, 1] {
        let mut room = Room::new(2);
        room.clients[0].s.execute("insert.table", json!({"range": "L1:M3", "header": true})).expect("table");
        room.settle();
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "3:4"})).expect("delete");
        room.settle();
        room.clients[1].s.execute("edit.undo", json!({})).expect("undo");
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1"})).expect("header");
        room.clients[0].s.execute("cell.set", json!({"cell": "L1", "input": "Name"})).expect("rename");
        room.flush(first);
        room.flush(1 - first);
        room.settle();
        tables_fit(&mut room);
        for i in 0..2 {
            let t = room.clients[i].doc().wb.sheets[0].tables.iter().find(|t| t.range.start.col == 11).map(|t| t.range.a1());
            assert_eq!(t.as_deref(), Some("L1:M2"), "first {first} client {i}");
        }
        assert_converged(&mut room, 0);
    }
}

/// My delete of a table's rows taken back while someone renames its header and someone else
/// deletes the row left: all see the same table, in any order (seed 8096 of the undo fuzz: the
/// rename took the ids of the ends from my change, and the table was put by numbers where the
/// ids hid it).
#[test]
fn table_rows_taken_back_while_renamed_and_emptied_agree() {
    for order in [[0, 1, 2], [2, 1, 0], [1, 2, 0], [2, 0, 1]] {
        let mut room = Room::new(3);
        room.clients[0].s.execute("insert.table", json!({"range": "L1:L3", "header": true})).expect("table");
        room.settle();
        room.clients[1].s.execute("home.deleteRows", json!({"rows": "2:3"})).expect("delete");
        room.settle();
        room.clients[1].s.execute("edit.undo", json!({})).expect("undo");
        room.clients[2].s.execute("cell.set", json!({"cell": "L1", "input": "Name"})).expect("rename");
        room.clients[0].s.execute("home.deleteRows", json!({"rows": "1:1"})).expect("empty");
        for i in order {
            room.flush(i);
        }
        room.settle();
        tables_fit(&mut room);
        assert_converged(&mut room, 0);
    }
}

/// Two steps taken back at once (the undo list): each goes to the redo list under its own name, and
/// making both again puts them back (review 12-04 core A C1).
#[test]
fn undoing_two_steps_at_once_keeps_both_for_redo() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    room.clients[0].s.execute("home.rowHeight", json!({"rows": "3:3", "height": 40})).expect("height");
    set(&mut room, 0, "J2", 2.0);
    room.settle();
    let (undo_names, _) = room.clients[0].doc().sync_history_labels().expect("labels");
    room.clients[0].s.execute("edit.undo", json!({"steps": 2})).expect("undo");
    room.settle();
    let (left, redo_names) = room.clients[0].doc().sync_history_labels().expect("labels");
    assert_eq!(left, undo_names[2..].to_vec());
    assert_eq!(redo_names, undo_names[..2].iter().rev().cloned().collect::<Vec<_>>(), "the redo list names the steps taken back");
    assert_eq!((value_at(&mut room, 1, "J2"), value_at(&mut room, 1, "J1")), ("-".into(), "1".into()));
    assert!((room.clients[1].doc().wb.sheets[0].row_height(2) - 40.0).abs() > 0.5, "the height is taken back");
    room.clients[0].s.execute("edit.redo", json!({"steps": 2})).expect("redo");
    room.settle();
    assert_eq!(value_at(&mut room, 1, "J2"), "2");
    assert!((room.clients[1].doc().wb.sheets[0].row_height(2) - 40.0).abs() < 0.5, "the height is back");
    let (again, none) = room.clients[0].doc().sync_history_labels().expect("labels");
    assert_eq!((again, none), (undo_names, Vec::new()));
    assert_converged(&mut room, 0);
}

/// Two steps taken back at once, one of them deleting a chart: the chart comes back under the
/// key the other step names, so the redo of both deletes it again (review 12-04 core 2 S6).
#[test]
fn undoing_two_steps_with_a_deleted_chart_keeps_both_for_redo() {
    let (mut room, ids) = three_charts();
    room.clients[0].s.execute("object.delete", json!({"kind": "chart", "id": ids[1]})).expect("delete");
    room.clients[0].s.execute("chart.move", json!({"chart": ids[2], "at": "K10"})).expect("move");
    set(&mut room, 0, "J2", 2.0);
    room.settle();
    let (undo_names, _) = room.clients[0].doc().sync_history_labels().expect("labels");
    room.clients[0].s.execute("edit.undo", json!({"steps": 3})).expect("undo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(chart_ids(&mut room, i).len(), 3, "c{i}: the chart is back");
        assert_eq!(value_at(&mut room, i, "J2"), "-", "c{i}");
    }
    let (left, redo_names) = room.clients[0].doc().sync_history_labels().expect("labels");
    assert_eq!(left, undo_names[3..].to_vec());
    assert_eq!(redo_names, undo_names[..3].iter().rev().cloned().collect::<Vec<_>>());
    room.clients[0].s.execute("edit.redo", json!({"steps": 3})).expect("redo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let order = chart_ids(&mut room, i);
        assert_eq!((order.len(), order.last()), (2, Some(&ids[2])), "c{i}: deleted again, the moved one on top");
        assert_eq!(value_at(&mut room, i, "J2"), "2", "c{i}");
    }
    assert_eq!(room.clients[0].doc().sync_history_labels().expect("labels"), (undo_names, Vec::new()));
}

/// A command that panicked while taking a step back leaves no half-taken step for the next
/// command to record, and the room is read again (review 12-04 core A W2).
#[test]
fn a_command_that_failed_part_way_leaves_no_step_behind() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J1", 1.0);
    room.settle();
    let d = room.clients[0].doc();
    assert!(d.sync_undo_take(false).is_some());
    d.sync_command_failed(true);
    assert!(d.sync_take_resync().is_some(), "the room is read again");
    set(&mut room, 0, "J2", 2.0);
    let (undo_names, redo_names) = room.clients[0].doc().sync_history_labels().expect("labels");
    assert_eq!(undo_names, vec!["Set Values".to_string()]);
    assert!(redo_names.is_empty(), "{redo_names:?}");
}

/// Their row height and name, ordered before my unconfirmed writes of the same: my undo leaves
/// theirs, as it does a cell (review 12-04 core A W1).
#[test]
fn undo_after_their_setting_ordered_before_mine_leaves_theirs() {
    let mut room = Room::new(2);
    let define = |room: &mut Room, i: usize, f: &str| {
        room.clients[i].s.execute("formulas.defineName", json!({"name": "Rate", "refersTo": f})).expect("name");
    };
    room.clients[0].s.execute("home.rowHeight", json!({"rows": "3:3", "height": 40})).expect("height");
    define(&mut room, 0, "=1");
    room.clients[1].s.execute("home.rowHeight", json!({"rows": "3:3", "height": 60})).expect("height");
    define(&mut room, 1, "=2");
    room.flush(1);
    room.flush(0);
    room.settle();
    undo(&mut room, 0);
    undo(&mut room, 0);
    room.settle();
    for i in 0..2 {
        let wb = &room.clients[i].doc().wb;
        assert!((wb.sheets[0].row_height(2) - 60.0).abs() < 0.5, "client {i}: their height stays");
        assert_eq!(wb.names.iter().find(|n| n.name == "Rate").map(|n| n.formula.as_str()), Some("2"), "client {i}: their name stays");
    }
    assert_converged(&mut room, 0);
}

/// Ids leased past what the others take are turned down: an edit made with them would be dropped
/// by everyone (review 12-04 core A S4).
#[test]
fn a_lease_past_the_largest_id_is_turned_down() {
    let max = crate::sync_check::MAX_ID;
    let mut room = Room::new(1);
    let d = room.clients[0].doc();
    assert!(!d.sync_lease(max - 10, 100));
    assert!(d.sync_lease(max - 100, 100));
    let mut s = Session::new();
    s.add_document(DocState::new(Workbook::new(), None, "t".into()));
    let d = s.active_mut().expect("doc");
    assert!(d.sync_enable(&[7], (max, 1), 0, 0).is_err());
}

/// One command with more ops than a batch holds goes out in several batches, in order, each
/// within the cap; the others end with all of it, and its undo takes all of it back (review
/// 12-04 core B C2).
#[test]
fn an_edit_larger_than_a_batch_goes_in_several() {
    let mut room = Room::new(2);
    room.clients[0].doc().sync_set_send_cap(3, usize::MAX);
    room.clients[0].s.execute("home.rowHeight", json!({"rows": "1:20", "height": 40})).expect("height");
    room.settle();
    let mine: Vec<usize> = room.server.log.iter().filter(|e| e.0 == 0).map(|e| e.3.len()).collect();
    assert!(mine.len() >= 7 && mine.iter().all(|&n| n <= 3), "{mine:?}");
    let tall = |room: &mut Room, i: usize| (0..20).filter(|&r| (room.clients[i].doc().wb.sheets[0].row_height(r) - 40.0).abs() < 0.5).count();
    assert_eq!(tall(&mut room, 1), 20);
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
    room.settle();
    assert_eq!(tall(&mut room, 1), 0, "taken back everywhere");
    assert_converged(&mut room, 0);
    // No ops: nothing goes out until a cap is set again.
    room.clients[0].doc().sync_set_send_cap(0, usize::MAX);
    set(&mut room, 0, "A1", 1.0);
    room.flush(0);
    assert_eq!(room.clients[0].doc().sync_inflight_seq(), None, "held back");
    room.clients[0].doc().sync_set_send_cap(usize::MAX, usize::MAX);
    room.settle();
    assert_eq!(value_at(&mut room, 1, "A1"), "1");
}

/// While a batch of mine is on its way the waiting edits are not sized for a next one (the host
/// asks every frame): nothing is serialized until it is ordered back (review 12-04 performance W1).
#[test]
fn the_waiting_edits_are_not_sized_while_a_batch_is_out() {
    let mut room = Room::new(2);
    room.clients[0].doc().sync_set_send_cap(3, usize::MAX);
    room.clients[0].s.execute("home.rowHeight", json!({"rows": "1:20", "height": 40})).expect("height");
    room.flush(0);
    let sent = room.server.log.len();
    assert_eq!(sent, 1, "the first part went");
    crate::sync::OPS_SIZED.with(|c| c.set(0));
    for _ in 0..5 {
        room.flush(0);
    }
    set(&mut room, 0, "A1", 1.0);
    room.flush(0);
    assert_eq!(crate::sync::OPS_SIZED.with(std::cell::Cell::get), 0, "nothing sized while one is out");
    assert_eq!(room.server.log.len(), sent, "nothing more went");
    room.settle();
    assert!(crate::sync::OPS_SIZED.with(std::cell::Cell::get) > 0, "sized again once it came back");
    assert_eq!(value_at(&mut room, 1, "A1"), "1");
    assert_converged(&mut room, 0);
}

/// Sheet names that differ in a non-ASCII letter's case are two sheets to the workbook (it
/// matches names by ASCII case) and so to the formulas that travel: each names its own sheet
/// (review 12-04 core B S7).
#[test]
fn sheet_names_differing_in_non_ascii_case_stay_two_sheets() {
    let mut room = Room::new(2);
    let c = &mut room.clients[0].s;
    c.execute("sheet.rename", json!({"sheet": 0, "name": "Über"})).expect("rename");
    c.execute("home.insertSheet", json!({"before": 0})).expect("insert");
    c.execute("sheet.rename", json!({"sheet": 0, "name": "über"})).expect("rename");
    c.execute("sheet.activate", json!({"sheet": 1})).expect("activate");
    c.execute("cell.set", json!({ "cell": "B1", "input": "='über'!A1+1" })).expect("formula");
    room.settle();
    let text = |room: &mut Room, i: usize| {
        let d = room.clients[i].doc();
        let sh = d.wb.sheets.iter().find(|s| s.name == "Über").expect("sheet");
        sh.cells.get(CellRef::parse("B1").expect("cell")).and_then(|c| c.formula.as_ref()).map(|f| f.text.clone())
    };
    let mine = text(&mut room, 0);
    assert!(mine.as_deref().is_some_and(|t| t.contains("über")), "{mine:?}");
    assert_eq!(text(&mut room, 1), mine, "names the other sheet");
    assert_converged(&mut room, 0);
}

/// Taking back my line edit on a sheet someone protected since is refused as the line commands
/// are (core review S8): the lines and cells stay as they are for everyone.
#[test]
fn undoing_my_line_edit_on_a_sheet_protected_since_is_refused() {
    for insert in [true, false] {
        let mut room = Room::new(2);
        set(&mut room, 0, "J2", 1.0);
        set(&mut room, 0, "J5", 2.0);
        room.settle();
        let cmd = if insert { "home.insertRows" } else { "home.deleteRows" };
        room.clients[0].s.execute(cmd, json!({"rows": "2:3"})).expect("lines");
        room.settle();
        room.clients[1].s.execute("review.protectSheet", json!({})).expect("protect");
        room.settle();
        let before = (value_at(&mut room, 0, "J2"), value_at(&mut room, 0, "J5"));
        let r = room.clients[0].s.execute("edit.undo", json!({}));
        assert!(r.is_err(), "insert {insert}: the undo went through");
        room.settle();
        assert_converged(&mut room, 0);
        for i in 0..2 {
            assert_eq!((value_at(&mut room, i, "J2"), value_at(&mut room, i, "J5")), before, "insert {insert} c{i}");
        }
    }
}

/// Taking back my cell edit on a sheet someone protected since keeps the rules of the cell
/// commands: a locked cell's content and the formats stay; an unlocked cell can be taken back.
#[test]
fn undoing_my_cell_edit_on_a_sheet_protected_since_keeps_the_protection() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.lockCell", json!({"range": "J4", "on": false})).expect("unlock");
    set(&mut room, 0, "J2", 1.0);
    room.clients[0].s.execute("home.bold", json!({"range": "J3", "on": true})).expect("bold");
    room.settle();
    room.clients[1].s.execute("review.protectSheet", json!({})).expect("protect");
    room.settle();
    set(&mut room, 0, "J4", 5.0);
    room.settle();
    // The unlocked cell's value is mine to take back.
    undo(&mut room, 0);
    room.settle();
    assert_eq!((value_at(&mut room, 0, "J4"), value_at(&mut room, 1, "J4")), ("Empty".into(), "Empty".into()));
    // The bold of J3: formats are not to be changed on the protected sheet.
    let bold = |room: &mut Room, i: usize| {
        let wb = &room.clients[i].doc().wb;
        wb.styles.get(wb.sheets[0].style_id(gridcraft_core::CellRef::new(2, 9))).font.bold
    };
    assert!(room.clients[0].s.execute("edit.undo", json!({})).is_err(), "the bold was taken back");
    room.settle();
    // The value of locked J2.
    room.clients[0].s.execute("edit.undo", json!({})).ok();
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert!(bold(&mut room, i), "c{i}");
        assert_eq!(value_at(&mut room, i, "J2"), "1", "c{i}");
    }
}

/// An undo step that the protection refuses in part changes nothing: the lines it would put back
/// before the locked cells it refuses stay out.
#[test]
fn an_undo_step_refused_in_part_changes_nothing() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J2", 1.0);
    set(&mut room, 0, "J3", 7.0);
    set(&mut room, 0, "J4", 9.0);
    room.settle();
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "3:3"})).expect("delete");
    room.settle();
    // Rows may go in; locked cells may not be written.
    room.clients[1].s.execute("review.protectSheet", json!({"insertRows": true})).expect("protect");
    room.settle();
    assert!(room.clients[0].s.execute("edit.undo", json!({})).is_err(), "the undo went through");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!((value_at(&mut room, i, "J3"), value_at(&mut room, i, "J4")), ("9".into(), "-".into()), "c{i}");
    }
}

/// An undo the protection refuses keeps its step (no empty step goes to the redo list), and takes
/// it back once the sheet is unprotected; of two steps taken at once, the first is taken back and
/// the refused second stays (review 12-04 core W1·S6c).
#[test]
fn an_undo_refused_by_the_protection_keeps_its_step() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.lockCell", json!({"range": "J4", "on": false})).expect("unlock");
    room.clients[0].s.execute("home.bold", json!({"range": "J3", "on": true})).expect("bold");
    set(&mut room, 0, "J4", 5.0);
    room.settle();
    room.clients[1].s.execute("review.protectSheet", json!({})).expect("protect");
    room.settle();
    let labels = |room: &mut Room| room.clients[0].doc().sync_history_labels().expect("labels");
    let (names, none) = labels(&mut room);
    assert_eq!((names.len(), none.len()), (3, 0), "{names:?}");
    // The value of unlocked J4 goes; the bold of J3 is refused and stays to take back.
    assert!(room.clients[0].s.execute("edit.undo", json!({"steps": 2})).is_err(), "the bold was taken back");
    room.settle();
    assert_eq!(labels(&mut room), (names[1..].to_vec(), names[..1].to_vec()));
    assert_eq!((value_at(&mut room, 0, "J4"), value_at(&mut room, 1, "J4")), ("Empty".into(), "Empty".into()));
    assert!(room.clients[0].s.execute("edit.undo", json!({})).is_err(), "refused again");
    assert_eq!(labels(&mut room), (names[1..].to_vec(), names[..1].to_vec()), "refusing again loses nothing");
    room.clients[1].s.execute("review.unprotectSheet", json!({})).expect("unprotect");
    room.settle();
    undo(&mut room, 0);
    room.settle();
    let bold = |room: &mut Room, i: usize| {
        let wb = &room.clients[i].doc().wb;
        wb.styles.get(wb.sheets[0].style_id(gridcraft_core::CellRef::new(2, 9))).font.bold
    };
    assert!(!bold(&mut room, 0) && !bold(&mut room, 1), "the bold is taken back once it may be");
    assert_eq!(labels(&mut room), (names[2..].to_vec(), names[..2].iter().rev().cloned().collect::<Vec<_>>()));
    assert_converged(&mut room, 0);
}

/// An undo whose command fails after changing part of the workbook: an error keeps what it
/// changed as the step of the redo list; a panic puts the workbook back as it was and reads the
/// room again, with no step half recorded. Everyone ends the same (review 12-04 core S6b).
#[test]
fn an_undo_failing_part_way_leaves_the_lists_whole() {
    for how in [1u8, 2] {
        let mut room = Room::new(2);
        set(&mut room, 0, "J2", 1.0);
        set(&mut room, 0, "J5", 2.0);
        room.settle();
        room.clients[0].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
        room.settle();
        let labels = |room: &mut Room| room.clients[0].doc().sync_history_labels().expect("labels");
        let (names, _) = labels(&mut room);
        let before = (value_at(&mut room, 0, "J4"), value_at(&mut room, 0, "J7"));
        crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(how));
        assert!(room.clients[0].s.execute("edit.undo", json!({})).is_err(), "how {how}");
        crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(0));
        if how == 1 {
            // The rows went: that is the step taken back, to make again.
            assert_eq!(labels(&mut room), (names[1..].to_vec(), names[..1].to_vec()));
            assert_eq!(value_at(&mut room, 0, "J2"), "1");
        } else {
            assert_eq!((value_at(&mut room, 0, "J4"), value_at(&mut room, 0, "J7")), before, "put back as it was");
            let (_, redo) = labels(&mut room);
            assert!(redo.is_empty(), "no step half recorded: {redo:?}");
        }
        room.settle();
        assert_converged(&mut room, 0);
        if how == 1 {
            room.clients[0].s.execute("edit.redo", json!({})).expect("redo");
            room.settle();
            assert_eq!((value_at(&mut room, 1, "J4"), value_at(&mut room, 1, "J7")), before, "made again");
            assert_converged(&mut room, 0);
        }
    }
}

/// Taking back a whole row's format on a sheet protected since is refused as formatting it is.
#[test]
fn undoing_my_row_format_on_a_sheet_protected_since_is_refused() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.bold", json!({"range": "5:5", "on": true})).expect("bold");
    room.settle();
    room.clients[1].s.execute("review.protectSheet", json!({})).expect("protect");
    room.settle();
    assert!(room.clients[0].s.execute("edit.undo", json!({})).is_err(), "the undo went through");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let wb = &room.clients[i].doc().wb;
        let st = wb.sheets[0].rows.get(&4).and_then(|l| l.style);
        assert!(st.is_some_and(|st| wb.styles.get(st).font.bold), "c{i}");
    }
}

/// A command that needs more edit ids than are left (the next ones are another client's) is not
/// done: the workbook and my edits waiting to go out stay as they were, and it goes once more ids
/// came (review 12-04 core 2 W2).
#[test]
fn a_command_past_my_lease_is_not_done_and_my_edits_stay() {
    let mut room = Room::new(2);
    let k = room.clients[0].doc().sync_ids_left() - 300;
    room.clients[0].s.execute("home.mergeAcross", json!({"range": format!("A1:B{k}")})).expect("merge");
    room.settle();
    assert_eq!(room.clients[0].doc().sync_ids_left(), 300);
    // The next client's lease follows mine: its merges take the ids just past it.
    room.clients[1].s.execute("home.mergeAcross", json!({"range": "D1:E400"})).expect("merge");
    room.settle();
    // An edit of mine waits to go out (not settled) when the big command comes.
    set(&mut room, 0, "J1", 7.0);
    let wb = room.clients[0].doc().wb.clone();
    let big = format!("A{}:B{}", k + 1, k + 1000);
    let r = room.clients[0].s.execute("home.mergeAcross", json!({"range": big}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb), "the workbook is as it was");
    assert_eq!(room.clients[0].doc().sync_ids_left(), 300, "no id taken");
    assert_eq!(room.clients[0].doc().sync_take_notices(), vec![crate::sync::IDS_SHORT.to_string()]);
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(merge_list(&mut room, i).len() as u64, k + 400, "c{i}");
        assert_eq!(value_at(&mut room, i, "J1"), "7", "c{i}: my waiting edit went out");
    }
    // More ids came: now it goes.
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    room.clients[0].s.execute("home.mergeAcross", json!({"range": big})).expect("merge");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let merges = merge_list(&mut room, i);
        assert_eq!(merges.len() as u64, k + 1400, "c{i}");
        assert!(merges.iter().any(|m| m == "D400:E400") && merges.iter().any(|m| m == &format!("A{}:B{}", k + 1, k + 1)), "c{i}");
    }
}

/// A meta turned down once the workbook was being touched (here: no stacking keys, after the
/// object ids were written) leaves the workbook as it was, and not edited.
#[test]
fn a_meta_turned_down_leaves_the_workbook_as_it_was() {
    let (mut room, _) = three_charts();
    let (mut wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    for sh in &mut wb.sheets {
        let sh = Arc::make_mut(sh);
        sh.obj_z.clear();
        for (i, c) in sh.charts.iter_mut().enumerate() {
            c.id = 1000 + i as u32;
        }
    }
    let mut m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    m["zs"] = json!([]);
    let mut s = Session::new();
    s.add_document(DocState::new(wb, None, "t".into()));
    let d = s.active_mut().expect("doc");
    assert!(d.sync_join(&m.to_string(), (900_000, 1000), rev, 0).is_err());
    assert_eq!(d.wb.sheets[0].charts.iter().map(|c| c.id).collect::<Vec<_>>(), vec![1000, 1001, 1002]);
    assert!(!d.is_dirty() && !d.sync_active());
}

/// A meta whose hidden object holds a place outside the grid is turned down as an op with it is
/// (security review 12-04 S4).
#[test]
fn a_meta_with_a_hidden_object_out_of_the_grid_is_turned_down() {
    let mut room = Room::new(1);
    room.clients[0].s.execute("home.mergeCells", json!({"range": "D3:E4"})).expect("merge");
    room.clients[0].s.execute("home.deleteRows", json!({"rows": "3:4"})).expect("delete");
    room.settle();
    let (wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    let join = |meta: &str| {
        let mut s = Session::new();
        s.add_document(DocState::new(wb.clone(), None, "t".into()));
        let d = s.active_mut().expect("doc");
        let r = d.sync_join(meta, (900_000, 1000), rev, 0);
        (r, d.sync_active())
    };
    assert!(join(&meta).0.is_ok(), "the meta as it is joins");
    let mut m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    let mut hidden = 0;
    for rec in m["recs"].as_array_mut().expect("recs") {
        let (s, kind) = (rec[0].as_u64().expect("sheet"), serde_json::from_value::<crate::sync_obj::ObjKind>(rec[1].clone()).expect("kind"));
        let start = crate::sync_pack::Start::new(s, kind, 0);
        let mut recs = crate::sync_pack::Recs::unpack(rec[2].as_str().expect("text"), Some(&start)).expect("unpack");
        for (_, r) in &mut recs.0 {
            if let Some(h) = &mut r.hidden {
                h["start"]["row"] = json!(u64::from(u32::MAX));
                hidden += 1;
            }
        }
        rec[2] = json!(recs.pack(Some(&start)));
    }
    assert_eq!(hidden, 1, "the merge is held hidden");
    let (r, active) = join(&m.to_string());
    assert!(r.is_err() && !active, "{r:?}");
}

/// Leaves client 0 with 102 ids, the steps "merge 200", "unmerge them" (taking it back needs 200
/// new ids) to take back, and a big merge (making it again needs more ids than are left) to make again.
fn room_short_of_ids_for_an_undo() -> Room {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "A1:B200"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.unmergeCells", json!({"range": "A1:B200"})).expect("unmerge");
    room.settle();
    let k = room.clients[0].doc().sync_ids_left() - 102;
    // The next client's lease follows mine.
    room.clients[1].s.execute("home.mergeAcross", json!({"range": "G1:H50"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": format!("D2000:E{}", 1999 + k)})).expect("merge");
    room.settle();
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo the big merge");
    room.settle();
    assert_eq!(room.clients[0].doc().sync_ids_left(), 102);
    room
}

/// An undo or redo that needs more ids than are left is not done and keeps the steps where they
/// were, one step or more at once (review 12-07: the steps it took were lost).
#[test]
fn an_undo_past_my_lease_keeps_its_steps() {
    let labels = |room: &mut Room| room.clients[0].doc().sync_history_labels().expect("labels");
    let refused = |room: &mut Room, cmd: &str, p: serde_json::Value| {
        let (before, steps) = (labels(room), room.clients[0].doc().sync_history_debug());
        let wb = room.clients[0].doc().wb.clone();
        let r = room.clients[0].s.execute(cmd, p);
        assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{cmd}: {r:?}");
        assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb), "{cmd}: the workbook is as it was");
        assert_eq!(labels(room), before, "{cmd}: the steps are where they were");
        // (Their ops too: keys and sheet ids the command gave them are not kept.)
        assert_eq!(room.clients[0].doc().sync_history_debug(), steps, "{cmd}: the steps are as they were");
        room.settle();
        assert_converged(room, 0);
    };
    // One step; once more ids came, it goes (the room starts with D3:E4 merged).
    let mut room = room_short_of_ids_for_an_undo();
    refused(&mut room, "edit.undo", json!({}));
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        assert_eq!(merge_list(&mut room, i).len(), 251, "c{i}");
    }
    assert_eq!(labels(&mut room), (vec!["Merge Across".to_string()], vec!["Unmerge Cells".to_string(), "Merge Across".to_string()]));
    // Two steps at once: the first (taking back a merge across 2 rows) would go, the second not.
    let mut room = room_short_of_ids_for_an_undo();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "J1:K2"})).expect("merge");
    room.settle();
    refused(&mut room, "edit.undo", json!({"steps": 2}));
    for i in 0..2 {
        assert!(merge_list(&mut room, i).iter().any(|m| m == "J1:K1"), "c{i}");
    }
    // A redo.
    let mut room = room_short_of_ids_for_an_undo();
    refused(&mut room, "edit.redo", json!({}));
    // Two steps, the first of which takes more ids than are left and is recorded as an edit that
    // cannot be taken back (the lists start again, and no second step is left to take): the
    // lists are as they were all the same.
    let mut room = room_short_of_ids_for_an_undo();
    crate::sync::NO_INVERSE.with(|f| f.set(true));
    refused(&mut room, "edit.undo", json!({"steps": 2}));
    assert!(!crate::sync::NO_INVERSE.with(|f| f.replace(false)), "the lists were not cleared");
}

/// A meta turned down after simultaneous editing was being turned on (the object keys do not fit
/// the objects) leaves my undo and redo history as it was (security review 12-04 S1).
#[test]
fn a_meta_turned_down_keeps_my_undo_history() {
    let (mut room, _) = three_charts();
    let (wb, meta, rev) = room.clients[0].doc().sync_snapshot().expect("snapshot");
    let mut m: serde_json::Value = serde_json::from_str(&meta).expect("meta");
    m["keys"] = json!([]);
    let mut s = Session::new();
    s.add_document(DocState::new(wb, None, "t".into()));
    s.execute("range.setValues", json!({"range": "Z50", "values": [[1.0]]})).expect("set");
    s.execute("range.setValues", json!({"range": "Z51", "values": [[2.0]]})).expect("set");
    s.execute("edit.undo", json!({})).expect("undo");
    let d = s.active_mut().expect("doc");
    let (undo, redo) = (d.undo.len(), d.redo.len());
    assert_eq!((undo, redo), (1, 1));
    let r = d.sync_join(&m.to_string(), (900_000, 1000), rev, 0);
    assert!(r.as_ref().is_err_and(|e| e.contains("not where")), "{r:?}");
    assert!(!d.sync_active());
    assert_eq!((d.undo.len(), d.redo.len()), (undo, redo));
    s.execute("edit.undo", json!({})).expect("undo");
    assert!(s.active().expect("doc").wb.sheets[0].cells.get(CellRef::parse("Z50").expect("cell")).is_none(), "Z50 taken back");
}

/// After an undo refused for want of ids, the ids it would have taken go to the next command; the
/// steps left do not name them, so taking those back later touches only what they took (review
/// 12-07 core C1: the keys the refused undo gave the steps stayed).
#[test]
fn the_steps_left_by_an_undo_past_my_lease_name_nothing_it_made() {
    let mut room = room_short_of_ids_for_an_undo();
    let r = room.clients[0].s.execute("edit.undo", json!({}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    room.settle();
    // A merge of mine takes the ids the undo would have.
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "J1:K2"})).expect("merge");
    room.settle();
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    // Take back that merge, the unmerge (the 200 merges come back) and the merge of 200.
    for _ in 0..3 {
        room.clients[0].s.execute("edit.undo", json!({})).expect("undo");
        room.settle();
    }
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let m = merge_list(&mut room, i);
        assert!(!m.iter().any(|x| x.starts_with('J')), "c{i}: {m:?}");
        assert!(!m.iter().any(|x| x.starts_with('A')), "c{i}: {m:?}");
        assert_eq!(m.len(), 51, "c{i}: D3:E4 and the other's 50: {m:?}");
    }
}

/// An undo of a sheet delete gives the sheet a new id and renames it in the steps left; when the
/// undo is turned down for want of ids, the steps name the old id again (review 12-07 core C1).
#[test]
fn a_sheet_brought_back_by_an_undo_past_my_lease_leaves_the_steps_as_they_were() {
    let mut room = Room::new(2);
    room.clients[0].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    room.settle();
    let name = room.clients[0].doc().wb.active().expect("sheet").name.clone();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "A1:B200"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.unmergeCells", json!({"range": "A1:B200"})).expect("unmerge");
    room.settle();
    let k = room.clients[0].doc().sync_ids_left() - 102;
    room.clients[1].s.execute("home.mergeAcross", json!({"range": "G1:H50"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": format!("D2000:E{}", 1999 + k)})).expect("merge");
    room.settle();
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo the big merge");
    room.settle();
    room.clients[0].s.execute("home.deleteSheet", json!({"sheet": name})).expect("delete");
    room.settle();
    assert!(room.clients[0].doc().sync_ids_left() < 200);
    // The sheet comes back (a new id), then its 200 merges do not fit.
    let (steps, wb) = (room.clients[0].doc().sync_history_debug(), room.clients[0].doc().wb.clone());
    let r = room.clients[0].s.execute("edit.undo", json!({"steps": 2}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb));
    assert_eq!(room.clients[0].doc().sync_history_debug(), steps, "the steps name the old sheet id");
    room.settle();
    assert_converged(&mut room, 0);
    // Once more ids came, both go.
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    room.clients[0].s.execute("edit.undo", json!({"steps": 2})).expect("undo");
    room.settle();
    assert_converged(&mut room, 0);
    for i in 0..2 {
        let wb = &room.clients[i].doc().wb;
        let sh = wb.sheets.iter().find(|s| s.name == name).expect("the sheet is back");
        assert_eq!(sh.merges.len(), 200, "c{i}");
    }
}

/// An undo of two steps whose first takes more ids than are left and whose second is refused
/// (the other protected its sheet) is turned down as a whole, as one that only ran short is: the
/// workbook and the steps are as they were and nothing goes out (review 12-07 core W1). A command
/// turned down so is not in the journal (core W2).
#[test]
fn a_command_that_ran_short_and_then_failed_is_put_back_too() {
    let mut room = Room::new(2);
    let first = room.clients[0].doc().wb.sheets[0].name.clone();
    room.clients[0].s.execute("home.insertSheet", json!({"before": 1})).expect("sheet");
    room.settle();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "A1:B200"})).expect("merge");
    room.clients[0].s.execute("cell.set", json!({"cell": "Z50", "sheet": first, "input": "7"})).expect("set");
    room.settle();
    room.clients[0].s.execute("home.unmergeCells", json!({"range": "A1:B200"})).expect("unmerge");
    room.settle();
    let k = room.clients[0].doc().sync_ids_left() - 102;
    room.clients[1].s.execute("home.mergeAcross", json!({"range": "G1:H50"})).expect("merge");
    room.settle();
    room.clients[0].s.execute("home.mergeAcross", json!({"range": format!("D2000:E{}", 1999 + k)})).expect("merge");
    room.settle();
    room.clients[0].s.execute("edit.undo", json!({})).expect("undo the big merge");
    room.settle();
    assert_eq!(room.clients[1].doc().wb.active().expect("sheet").name, first);
    room.clients[1].s.execute("review.protectSheet", json!({})).expect("protect");
    room.settle();
    let (steps, wb) = (room.clients[0].doc().sync_history_debug(), room.clients[0].doc().wb.clone());
    let r = room.clients[0].s.execute("edit.undo", json!({"steps": 2}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb));
    assert_eq!(room.clients[0].doc().sync_history_debug(), steps);
    assert!(room.clients[0].doc().sync_take_resync().is_none(), "nothing to read again");
    room.settle();
    assert_converged(&mut room, 0);
    // A merge that runs short is not in the journal.
    let n = room.clients[0].s.journal.len();
    let r = room.clients[0].s.execute("home.mergeAcross", json!({"range": "K1:L300"}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert_eq!(room.clients[0].s.journal.len(), n);
    assert!(room.clients[0].doc().sync_ids_wanted() > 0);
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    assert_eq!(room.clients[0].doc().sync_ids_wanted(), 0);
    room.clients[0].s.execute("home.mergeAcross", json!({"range": "K1:L300"})).expect("merge");
    assert_eq!(room.clients[0].s.journal.len(), n + 1);
    room.settle();
    assert_converged(&mut room, 0);
}

/// A command's point does not keep the room's side of the sync state (the client, the confirmed
/// copy and its ids, keys and anchors): touching it inside a command is caught in debug builds
/// (review 12-07, the lead's condition on perf W1).
#[test]
#[should_panic(expected = "inside a command")]
fn the_rooms_side_is_not_touched_inside_a_command() {
    let mut room = Room::new(2);
    let d = room.clients[0].doc();
    let _point = d.sync_point().expect("point");
    d.sync_take_local();
}

#[test]
#[should_panic(expected = "a command changed the room's side")]
fn a_change_to_the_rooms_side_inside_a_command_is_caught() {
    let mut room = Room::new(2);
    let d = room.clients[0].doc();
    let point = d.sync_point().expect("point");
    d.sync.as_mut().expect("sync").ckeys.insert((999, crate::sync_obj::ObjKind::Merge), vec![1]);
    d.sync_overran(&point);
}

/// Commands that run other commands, with others: the outer command's point holds for all of
/// them (an inner one takes none), their edits go out once the outer one stands, and everyone
/// ends the same (review 12-07 second core C1: an inner point overwrote the outer one's).
#[test]
fn commands_that_run_commands_go_out_whole() {
    let mut room = Room::new(2);
    let c = |room: &mut Room, id: &str, p: serde_json::Value| {
        room.clients[0].s.execute(id, p.clone()).unwrap_or_else(|e| panic!("{id} {p}: {e}"));
    };
    c(&mut room, "range.setValues", json!({"range": "K1:M7", "values": [["k", "v", "w"], ["a", 1, 2], ["a", 3, 4], ["b", 5, 6], ["b", 5, 6], ["c", 7, 8], ["c", 9, 1]]}));
    c(&mut room, "cell.set", json!({"cell": "A1", "input": "teh cat teh"}));
    room.settle();
    c(&mut room, "review.changeSpelling", json!({"word": "teh", "to": "the", "cell": "A1"}));
    c(&mut room, "review.changeSpelling", json!({"word": "teh", "to": "the", "all": true}));
    c(&mut room, "automate.recordActions", json!({}));
    c(&mut room, "cell.set", json!({"cell": "B1", "input": "5"}));
    c(&mut room, "automate.recordActions", json!({"stop": true, "name": "S"}));
    c(&mut room, "automate.runScript", json!({"name": "S"}));
    c(&mut room, "insert.chart", json!({"range": "K1:L4"}));
    c(&mut room, "chart.changeType", json!({"type": "line"}));
    c(&mut room, "selection.set", json!({"range": "C1"}));
    c(&mut room, "insert.symbol", json!({"char": "€"}));
    c(&mut room, "selection.set", json!({"range": "L8"}));
    c(&mut room, "formulas.autoSum", json!({}));
    c(&mut room, "pageLayout.themeFonts", json!({"major": "Arial", "minor": "Arial"}));
    c(&mut room, "home.drawBorder", json!({"range": "B2:C3", "edge": "outline"}));
    c(&mut room, "data.subtotal", json!({"range": "K1:M7", "groupBy": "K", "columns": ["L"]}));
    c(&mut room, "insert.table", json!({"range": "P1:Q5", "header": true}));
    c(&mut room, "range.setValues", json!({"range": "P2:Q5", "values": [[1, 2], [1, 2], [3, 4], [3, 4]]}));
    c(&mut room, "selection.set", json!({"range": "P2"}));
    c(&mut room, "table.removeDuplicates", json!({}));
    c(&mut room, "range.setValues", json!({"range": "S1:T3", "values": [["Ann Lee", "Ann"], ["Bo Kim", null], ["Cy Park", null]]}));
    c(&mut room, "data.flashFill", json!({"range": "T1:T3"}));
    room.settle();
    assert_converged(&mut room, 0);
    // Each step of the outer ones is taken back as a step of mine.
    for _ in 0..4 {
        c(&mut room, "edit.undo", json!({}));
        room.settle();
    }
    assert_converged(&mut room, 0);
}

/// A command run by another that takes more ids than are leased turns the outer one down whole:
/// the workbook, the steps and the journal are as they were, nothing goes out.
#[test]
fn a_script_past_my_lease_is_not_done_at_all() {
    let mut room = room_short_of_ids_for_an_undo();
    let steps = json!([{"command": "cell.set", "params": {"cell": "Z1", "input": "1"}}, {"command": "home.mergeAcross", "params": {"range": "K1:L300"}}]);
    room.clients[0].s.execute("automate.newScript", json!({"name": "Big", "commands": steps})).expect("script");
    room.settle();
    let (hist, wb, n) = (room.clients[0].doc().sync_history_debug(), room.clients[0].doc().wb.clone(), room.clients[0].s.journal.len());
    let r = room.clients[0].s.execute("automate.runScript", json!({"name": "Big"}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb));
    assert_eq!(room.clients[0].doc().sync_history_debug(), hist);
    assert_eq!(room.clients[0].s.journal.len(), n, "the inner commands are not in the journal either");
    room.settle();
    assert_converged(&mut room, 0);
    assert!(room.clients[1].doc().wb.active().expect("sheet").cell(gridcraft_core::CellRef::new(0, 25)).is_none(), "the first step did not go out");
    assert!(room.clients[0].doc().sync_lease(900_000, 5000));
    room.clients[0].s.execute("automate.runScript", json!({"name": "Big"})).expect("run");
    room.settle();
    assert_converged(&mut room, 0);
    assert_eq!(merge_list(&mut room, 1).iter().filter(|m| m.starts_with('K')).count(), 300);
}

/// A command that needs more ids past my leases than [`crate::sync::WANTED_MAX`] is turned down
/// as too big: nothing is asked for it (a larger ask would spend the person's share and leave
/// the document read-only), and a small one asks as before (review 12-07 second perf S3).
#[test]
fn a_command_needing_too_many_ids_asks_for_none() {
    let mut room = Room::new(2);
    let d = room.clients[0].doc();
    d.sync_take_notices();
    let point = d.sync_point().expect("point");
    d.sync.as_mut().expect("sync").next_id.past = crate::sync::WANTED_MAX + 1;
    assert!(!d.sync_back(point));
    assert_eq!(d.sync_ids_wanted(), 0);
    assert_eq!(d.sync_take_notices(), vec![crate::sync::IDS_TOO_MANY.to_string()]);
    let point = d.sync_point().expect("point");
    d.sync.as_mut().expect("sync").next_id.past = crate::sync::WANTED_MAX;
    assert!(d.sync_back(point));
    assert_eq!(d.sync_ids_wanted(), crate::sync::WANTED_MAX);
    assert_eq!(d.sync_take_notices(), vec![crate::sync::IDS_SHORT.to_string()]);
}

/// A command run by another that panics leaves the outer command's held ops with it: they go
/// out once, when the outer one ends, and the room is read again (review 12-07 third core W1:
/// the inner one handed them over part way, and an outer one past its lease then lost the
/// resync).
#[test]
fn a_command_run_by_another_that_panics_leaves_it_whole() {
    let mut room = Room::new(2);
    set(&mut room, 0, "J2", 1.0);
    set(&mut room, 0, "J5", 2.0);
    room.settle();
    room.clients[0].s.execute("home.insertRows", json!({"rows": "2:3"})).expect("insert");
    room.settle();
    let steps = json!([
        {"command": "cell.set", "params": {"cell": "Z1", "input": "1"}},
        {"command": "edit.undo", "params": {}},
        {"command": "edit.undo", "params": {}},
        {"command": "edit.undo", "params": {}},
        {"command": "cell.set", "params": {"cell": "Z2", "input": "2"}}
    ]);
    room.clients[0].s.execute("automate.newScript", json!({"name": "S", "commands": steps})).expect("script");
    room.settle();
    crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(2));
    let r = room.clients[0].s.execute("automate.runScript", json!({"name": "S"}));
    crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(0));
    assert!(matches!(r, Err(crate::EngineError::Internal(..))), "{r:?}");
    room.settle();
    assert_converged(&mut room, 0);
}

/// The same, with the outer command past my lease: it is turned down whole, nothing of it went
/// out, and everyone ends the same.
#[test]
fn a_command_run_by_another_that_panics_past_my_lease_is_not_done_at_all() {
    let mut room = room_short_of_ids_for_an_undo();
    let steps = json!([
        {"command": "home.insertRows", "params": {"rows": "2:3"}},
        {"command": "home.mergeAcross", "params": {"range": "K1:L300"}},
        {"command": "edit.undo", "params": {}},
        {"command": "edit.undo", "params": {}}
    ]);
    room.clients[0].s.execute("automate.newScript", json!({"name": "S", "commands": steps})).expect("script");
    room.settle();
    let (hist, wb) = (room.clients[0].doc().sync_history_debug(), room.clients[0].doc().wb.clone());
    crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(2));
    let r = room.clients[0].s.execute("automate.runScript", json!({"name": "S"}));
    crate::cmd::sheet::FAIL_INVERSE.with(|f| f.set(0));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert!(Arc::ptr_eq(&room.clients[0].doc().wb, &wb));
    assert_eq!(room.clients[0].doc().sync_history_debug(), hist);
    room.settle();
    assert_converged(&mut room, 0);
    assert!(merge_list(&mut room, 1).iter().all(|m| !m.starts_with('K')), "nothing of it went out");
}

/// A command turned down takes the journal lines of the commands it ran off, even when they
/// filled the journal past its trim (review 12-07 third core S1).
#[test]
fn a_command_turned_down_near_the_journal_trim_leaves_none_of_its_lines() {
    let mut room = room_short_of_ids_for_an_undo();
    let steps = json!([{"command": "cell.set", "params": {"cell": "Z1", "input": "1"}}, {"command": "home.mergeAcross", "params": {"range": "K1:L300"}}]);
    room.clients[0].s.execute("automate.newScript", json!({"name": "Big", "commands": steps})).expect("script");
    room.settle();
    let s = &mut room.clients[0].s;
    while s.journal.len() < 9_999 {
        s.journal.push(("test.mark".to_string(), json!({})));
    }
    let r = s.execute("automate.runScript", json!({"name": "Big"}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert_eq!(s.journal.len(), 9_999);
    assert_eq!(s.journal.last().map(|(id, _)| id.as_str()), Some("test.mark"));
}

/// The same when the script moves to another workbook before the journal fills: the lines are
/// still taken off (review 12-07 fourth core S1: only the active document was looked at).
#[test]
fn a_command_turned_down_after_moving_to_another_workbook_leaves_none_of_its_lines() {
    let mut room = room_short_of_ids_for_an_undo();
    let steps = json!([
        {"command": "home.mergeAcross", "params": {"range": "K1:L300"}},
        {"command": "file.new", "params": {}},
        {"command": "cell.set", "params": {"cell": "A1", "input": "1"}},
        {"command": "cell.set", "params": {"cell": "A2", "input": "2"}}
    ]);
    room.clients[0].s.execute("automate.newScript", json!({"name": "Big", "commands": steps})).expect("script");
    room.settle();
    let s = &mut room.clients[0].s;
    while s.journal.len() < 9_998 {
        s.journal.push(("test.mark".to_string(), json!({})));
    }
    let r = s.execute("automate.runScript", json!({"name": "Big"}));
    assert!(matches!(r, Err(crate::EngineError::Disabled(..))), "{r:?}");
    assert_eq!(s.journal.len(), 9_998);
    assert_eq!(s.journal.last().map(|(id, _)| id.as_str()), Some("test.mark"));
}
