//! Simultaneous editing, cell level: two or more headless sessions joined by a fake server that
//! only orders the batches.

use gridcraft_core::{CellRef, Value};
use gridcraft_model::Workbook;
use serde_json::json;

use crate::sync::{Incoming, Op, Outgoing, diff};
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
    log: Vec<(usize, u64, Vec<Op>)>,
}

struct Room {
    server: Server,
    clients: Vec<Client>,
}

fn base() -> Workbook {
    let mut s = Session::new();
    s.new_workbook();
    s.execute("range.setValues", json!({"range": "A1", "values": [[1, 2, 3], [4, 5, 6]]})).expect("seed");
    (*s.doc().expect("doc").wb).clone()
}

impl Room {
    fn new(n: usize) -> Room {
        let wb = base();
        let ids: Vec<u64> = (1..=wb.sheets.len() as u64).collect();
        let clients = (0..n)
            .map(|_| {
                let mut s = Session::new();
                s.add_document(DocState::new(wb.clone(), None, "t".into()));
                s.active_mut().expect("doc").sync_enable(&ids).expect("enable");
                Client { s, seen: 0 }
            })
            .collect();
        Room { server: Server::default(), clients }
    }
    fn submit(&mut self, from: usize, out: Vec<Outgoing>) {
        for (seq, ops) in out {
            self.server.log.push((from, seq, ops));
        }
    }
    /// Gives client `i` up to `max` of the entries it has not seen.
    fn deliver(&mut self, i: usize, max: usize) {
        let end = self.clients[i].seen.saturating_add(max).min(self.server.log.len());
        let incoming: Vec<Incoming> = self.server.log[self.clients[i].seen..end]
            .iter()
            .map(|(from, seq, ops)| Incoming { own_seq: (*from == i).then_some(*seq), ops: ops.clone() })
            .collect();
        self.clients[i].seen = end;
        let out = self.clients[i].doc().sync_apply(&incoming).expect("apply");
        self.submit(i, out);
    }
    fn flush(&mut self, i: usize) {
        let out = self.clients[i].doc().sync_take_local();
        self.submit(i, out);
    }
    /// Everything sent, ordered and delivered everywhere.
    fn settle(&mut self) {
        for _ in 0..10 {
            for i in 0..self.clients.len() {
                self.flush(i);
            }
            for i in 0..self.clients.len() {
                self.deliver(i, usize::MAX);
            }
        }
    }
}

/// Cell contents with the values of formula cells left out (each client derives them), styles
/// resolved, and the rows and columns as they travel.
fn normalized(wb: &Workbook) -> String {
    let mut out = Vec::new();
    for sh in &wb.sheets {
        let cells: Vec<_> = sh
            .cells
            .iter()
            .map(|(at, c)| {
                let f = c.formula.as_ref().map(|f| (f.text.clone(), f.array));
                let v = if f.is_some() { Value::Empty } else { c.value.clone() };
                json!([at.row, at.col, f, v, wb.styles.get(c.style)])
            })
            .collect();
        let rows: Vec<_> = sh.rows.iter().map(|(i, l)| json!([i, l.hidden, l.custom.then_some(l.size), l.outline])).collect();
        let cols: Vec<_> = sh.cols.iter().map(|(i, l)| json!([i, l.size, l.hidden, l.outline])).collect();
        out.push(json!({"id": sh.sync_id, "cells": cells, "rows": rows, "cols": cols}));
    }
    serde_json::to_string(&out).expect("json")
}

/// Every cell value, calculated.
fn values(wb: &Workbook) -> Vec<(usize, CellRef, Value)> {
    let mut v = Vec::new();
    for (i, sh) in wb.sheets.iter().enumerate() {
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

fn assert_converged(room: &mut Room, seed: u64) {
    room.settle();
    let first = normalized(&room.clients[0].doc().sync_confirmed().expect("confirmed"));
    for i in 0..room.clients.len() {
        let d = room.clients[i].doc();
        assert_eq!(d.sync_pending(), 0, "seed {seed}: client {i} still has unconfirmed batches");
        let confirmed = d.sync_confirmed().expect("confirmed");
        assert_eq!(normalized(&confirmed), first, "seed {seed}: client {i} confirmed differs");
        assert_eq!(normalized(&d.wb), first, "seed {seed}: client {i} local differs from confirmed");
        assert_eq!(values(&d.wb), values(&confirmed), "seed {seed}: client {i} calculated values differ");
    }
}

#[test]
fn an_edit_makes_one_op_however_many_formulas_depend_on_it() {
    let mut s = Session::new();
    s.new_workbook();
    let rows: Vec<serde_json::Value> = (1..=1000).map(|i| json!([format!("=A1*{i}")])).collect();
    s.execute("range.setValues", json!({"range": "B1", "values": rows})).expect("fill");
    let d = s.active_mut().expect("doc");
    d.sync_enable(&[1]).expect("enable");
    assert!(d.sync_take_local().is_empty());
    s.execute("cell.set", json!({"cell": "A1", "input": "5"})).expect("set");
    let out = s.active_mut().expect("doc").sync_take_local();
    assert_eq!(out.len(), 1);
    assert_eq!(out[0].1.len(), 1, "{:?}", out[0].1);
}

#[test]
fn viewing_makes_no_ops_and_keeps_a_clean_document_clean() {
    let mut s = Session::new();
    s.new_workbook();
    let d = s.active_mut().expect("doc");
    d.sync_enable(&[1]).expect("enable");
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
        assert!(room.server.log.iter().map(|e| e.2.len()).sum::<usize>() > 15, "seed {seed}: the run made hardly any ops");
        assert_converged(&mut room, seed);
    }
}
