//! Operational transformation of simultaneous-editing ops (see [`crate::sync`]).
//!
//! `transform_seq(remote, local, names)` takes the remote ops (ordered first) and the unconfirmed
//! local ops (ordered after them) that were both made against the same state and returns
//! `(remote', local')`: `remote'` applies after `local`, `local'` after `remote`, and both reach
//! the same workbook. Only line inserts/deletes and sheet deletes change other ops; registers and
//! the rest of the sheet list pass through. A position inside deleted lines drops the op.

use std::collections::HashMap;

use gridcraft_formula::adjust::{Axis, Edit, adjust};

use crate::sync::{Op, SheetId, WireCell, WireFormula};

type Names = HashMap<SheetId, String>;

pub(crate) fn transform_seq(a: Vec<Op>, b: Vec<Op>, names: &Names) -> (Vec<Op>, Vec<Op>) {
    if a.is_empty() || b.is_empty() {
        return (a, b);
    }
    if a.len() == 1 && b.len() == 1 {
        return pair(&a[0], &b[0], names);
    }
    if b.len() > 1 {
        let mut rest = b;
        let first = vec![rest.remove(0)];
        let (a1, first2) = transform_seq(a, first, names);
        let (a2, rest2) = transform_seq(a1, rest, names);
        let mut out = first2;
        out.extend(rest2);
        return (a2, out);
    }
    let mut rest = a;
    let first = vec![rest.remove(0)];
    let (first2, b1) = transform_seq(first, b, names);
    let (rest2, b2) = transform_seq(rest, b1, names);
    let mut out = first2;
    out.extend(rest2);
    (out, b2)
}

/// `a` was ordered first (the remote one), `b` second (the local one).
fn pair(a: &Op, b: &Op, names: &Names) -> (Vec<Op>, Vec<Op>) {
    (over(a, b, false, names), over(b, a, true, names))
}

/// `x` after `by`. `x_later`: `x` is ordered after `by` (decides a tie of two inserts at one index).
fn over(x: &Op, by: &Op, x_later: bool, names: &Names) -> Vec<Op> {
    // Two writes of one register: the one ordered last wins, the other is not applied at all.
    if !x_later
        && let (Some(a), Some(b)) = (x.key(), by.key())
        && a == b
    {
        return vec![];
    }
    match by {
        Op::Lines { s, rows, at, count, insert } => over_lines(x, *s, *rows, *at, *count, *insert, x_later, names),
        Op::SheetDelete { id } => match x {
            Op::Cell { s, .. } | Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } | Op::Lines { s, .. } if s == id => vec![],
            Op::SheetMove { id: m, .. } if m == id => vec![],
            // A formula written meanwhile that points at the deleted sheet gets what the delete
            // gave the formulas already there.
            Op::Cell { s, r, c, cell: Some(w) } => {
                let mut w = w.clone();
                if let (Some(f), Some(gone)) = (&w.formula, names.get(id)) {
                    let mut order: Vec<(&SheetId, &String)> = names.iter().collect();
                    order.sort();
                    let order: Vec<String> = order.into_iter().map(|(_, n)| n.clone()).collect();
                    let text = match gridcraft_formula::parse(&f.text) {
                        Ok(e) => gridcraft_formula::print(&gridcraft_formula::adjust::delete_sheet(e, gone, &order)),
                        Err(_) => f.text.clone(),
                    };
                    w.formula = Some(WireFormula { text, array: f.array });
                }
                vec![Op::Cell { s: *s, r: *r, c: *c, cell: Some(w) }]
            }
            _ => vec![x.clone()],
        },
        _ => vec![x.clone()],
    }
}

fn map_insert(i: u32, at: u32, n: u32) -> u32 {
    if i >= at { i + n } else { i }
}

fn map_delete(i: u32, at: u32, n: u32) -> Option<u32> {
    if i < at {
        Some(i)
    } else if i >= at + n {
        Some(i - n)
    } else {
        None
    }
}

fn map_line(i: u32, at: u32, n: u32, insert: bool) -> Option<u32> {
    if insert { Some(map_insert(i, at, n)) } else { map_delete(i, at, n) }
}

/// A formula that lives on sheet `host`, after a line edit on sheet `target`.
fn adjust_formula(f: &WireFormula, host: &str, target: &str, edit: &Edit) -> WireFormula {
    let text = match gridcraft_formula::parse(&f.text) {
        Ok(e) => gridcraft_formula::print(&adjust(e, host, target, edit)),
        Err(_) => f.text.clone(),
    };
    WireFormula { text, array: f.array }
}

#[allow(clippy::too_many_arguments)]
fn over_lines(x: &Op, s: SheetId, rows: bool, at: u32, count: u32, insert: bool, x_later: bool, names: &Names) -> Vec<Op> {
    let edit = if insert {
        Edit::Insert { axis: if rows { Axis::Rows } else { Axis::Cols }, at, count }
    } else {
        Edit::Delete { axis: if rows { Axis::Rows } else { Axis::Cols }, at, count }
    };
    match x {
        Op::Cell { s: xs, r, c, cell } => {
            // A formula anywhere may point into the sheet that changed.
            let cell: Option<WireCell> = cell.as_ref().map(|w| {
                let mut w = w.clone();
                if let (Some(f), Some(host), Some(target)) = (&w.formula, names.get(xs), names.get(&s)) {
                    // Two sheets can briefly share a name (both added at once): ids decide whether
                    // an unqualified reference is on the changed sheet.
                    let host = if *xs != s && host == target { format!("{host}\u{1}") } else { host.clone() };
                    w.formula = Some(adjust_formula(f, &host, target, &edit));
                }
                w
            });
            if *xs != s {
                return vec![Op::Cell { s: *xs, r: *r, c: *c, cell }];
            }
            let (r2, c2) = if rows { (map_line(*r, at, count, insert), Some(*c)) } else { (Some(*r), map_line(*c, at, count, insert)) };
            match (r2, c2) {
                (Some(r), Some(c)) => vec![Op::Cell { s: *xs, r, c, cell }],
                _ => vec![],
            }
        }
        Op::Row { s: xs, i, line } if *xs == s && rows => {
            map_line(*i, at, count, insert).map(|i| Op::Row { s: *xs, i, line: line.clone() }).into_iter().collect()
        }
        Op::Col { s: xs, i, line } if *xs == s && !rows => {
            map_line(*i, at, count, insert).map(|i| Op::Col { s: *xs, i, line: line.clone() }).into_iter().collect()
        }
        Op::Lines { s: xs, rows: xrows, at: xa, count: xn, insert: xi } if *xs == s && *xrows == rows => {
            lines_over_lines((*xa, *xn, *xi), (at, count, insert), x_later)
                .into_iter()
                .map(|(a, n)| Op::Lines { s: *xs, rows, at: a, count: n, insert: *xi })
                .collect()
        }
        _ => vec![x.clone()],
    }
}

/// `x = (at, count, insert)` after `by`, on the same sheet and axis: the pieces `(at, count)` x
/// becomes (none when everything x deletes is already gone). Pieces of a split delete are in the
/// order they must be applied (the upper one first, so the lower keeps its position).
fn lines_over_lines(x: (u32, u32, bool), by: (u32, u32, bool), x_later: bool) -> Vec<(u32, u32)> {
    let (a, n, x_insert) = x;
    let (p, m, by_insert) = by;
    match (x_insert, by_insert) {
        (true, true) => {
            // Two inserts at one index: the later-ordered one goes first (stays at `a`).
            let a2 = if p < a || (p == a && !x_later) { a + m } else { a };
            vec![(a2, n)]
        }
        (true, false) => {
            let a2 = if a <= p {
                a
            } else if a >= p + m {
                a - m
            } else {
                p
            };
            vec![(a2, n)]
        }
        (false, true) => {
            if p <= a {
                vec![(a + m, n)]
            } else if p >= a + n {
                vec![(a, n)]
            } else {
                // The insert falls inside the lines to delete: delete both sides, not the new lines.
                let lower = p - a;
                let upper = a + n - p;
                vec![(p + m, upper), (a, lower)]
            }
        }
        (false, false) => {
            let end = a + n;
            let by_end = p + m;
            let overlap = end.min(by_end).saturating_sub(a.max(p));
            let left = n - overlap;
            if left == 0 {
                return vec![];
            }
            let a2 = if a >= by_end {
                a - m
            } else if a >= p {
                p
            } else {
                a
            };
            vec![(a2, left)]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::lines_over_lines;

    #[test]
    fn deletes_that_overlap_remove_only_what_is_left() {
        // x deletes 2..6, by deleted 4..8: 2..4 is left.
        assert_eq!(lines_over_lines((2, 4, false), (4, 4, false), true), vec![(2, 2)]);
        // x inside by: nothing left.
        assert_eq!(lines_over_lines((5, 2, false), (4, 4, false), true), vec![]);
        // by before x: x moves up.
        assert_eq!(lines_over_lines((6, 2, false), (2, 3, false), true), vec![(3, 2)]);
    }

    #[test]
    fn an_insert_inside_a_delete_splits_it() {
        // x deletes 2..8 (6 lines); by inserts 3 at 5: delete the upper part (now 8..11) first.
        assert_eq!(lines_over_lines((2, 6, false), (5, 3, true), true), vec![(8, 3), (2, 3)]);
    }

    #[test]
    fn two_inserts_at_one_index_are_ordered() {
        // The remote one (earlier) ends up after the later one's lines: later stays, earlier moves.
        assert_eq!(lines_over_lines((4, 2, true), (4, 3, true), true), vec![(4, 2)]);
        assert_eq!(lines_over_lines((4, 3, true), (4, 2, true), false), vec![(6, 3)]);
    }

    fn run(mut v: Vec<u32>, op: (u32, u32, bool), tag: u32) -> Vec<u32> {
        let (a, n, ins) = op;
        let (a, n) = (a as usize, n as usize);
        if ins {
            let at = a.min(v.len());
            for k in 0..n {
                v.insert(at + k, tag + k as u32);
            }
        } else if a < v.len() {
            v.drain(a..(a + n).min(v.len()));
        }
        v
    }

    /// Whatever the order two line edits reach a client in, the lines end up the same.
    #[test]
    fn line_edits_commute_after_transformation() {
        let all: Vec<(u32, u32, bool)> = (0..7).flat_map(|a| (1..4).flat_map(move |n| [(a, n, true), (a, n, false)])).collect();
        for &a in &all {
            for &b in &all {
                let base: Vec<u32> = (0..10).collect();
                // a was ordered first: one client applied a then b' (b over a), the other b then a'.
                let mut left = run(base.clone(), a, 100);
                for p in super::lines_over_lines(b, a, true) {
                    left = run(left, (p.0, p.1, b.2), 200);
                }
                let mut right = run(base, b, 200);
                for p in super::lines_over_lines(a, b, false) {
                    right = run(right, (p.0, p.1, a.2), 100);
                }
                assert_eq!(left, right, "a {a:?} b {b:?}");
            }
        }
    }

    use super::{Names, transform_seq};
    use crate::sync::{Op, WireCell};
    use gridcraft_core::Value;
    use gridcraft_model::Style;

    /// Rows of one sheet, each holding the tag of the cell set in column 0 (0 = none).
    fn apply(rows: &mut Vec<u32>, op: &Op) {
        match op {
            Op::Lines { at, count, insert, .. } => {
                let (a, n) = (*at as usize, *count as usize);
                if *insert {
                    let at = a.min(rows.len());
                    rows.splice(at..at, std::iter::repeat_n(0, n));
                } else if a < rows.len() {
                    rows.drain(a..(a + n).min(rows.len()));
                }
            }
            Op::Cell { r, cell, .. } => {
                let r = *r as usize;
                if r < rows.len() {
                    rows[r] = match cell {
                        Some(w) => match w.value {
                            Value::Number(x) => x as u32,
                            _ => 0,
                        },
                        None => 0,
                    };
                }
            }
            _ => {}
        }
    }

    struct R(u64);
    impl R {
        fn below(&mut self, n: u64) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0 % n
        }
    }

    /// A random sequence of edits that is valid on `len` rows (it tracks the length).
    fn random_seq(r: &mut R, mut len: u32, tag: u32) -> Vec<Op> {
        let mut out = Vec::new();
        for k in 0..(1 + r.below(5)) {
            match r.below(3) {
                0 if len > 0 => out.push(Op::Cell {
                    s: 1,
                    r: r.below(len as u64) as u32,
                    c: 0,
                    cell: Some(WireCell { value: Value::Number((tag + k as u32) as f64), formula: None, style: Style::default() }),
                }),
                1 => {
                    let (at, n) = (r.below(len as u64 + 1) as u32, 1 + r.below(2) as u32);
                    out.push(Op::Lines { s: 1, rows: true, at, count: n, insert: true });
                    len += n;
                }
                _ if len > 0 => {
                    let at = r.below(len as u64) as u32;
                    let n = (1 + r.below(2) as u32).min(len - at);
                    out.push(Op::Lines { s: 1, rows: true, at, count: n, insert: false });
                    len -= n;
                }
                _ => {}
            }
        }
        out
    }

    /// Two sequences made from one state converge whichever is ordered first.
    #[test]
    fn sequences_converge_after_transformation() {
        let names = Names::new();
        let mut r = R(0x9E37_79B9_7F4A_7C15);
        for case in 0..20_000 {
            let a = random_seq(&mut r, 8, 100);
            let b = random_seq(&mut r, 8, 200);
            let (a2, b2) = transform_seq(a.clone(), b.clone(), &names);
            let mut left: Vec<u32> = vec![0; 8];
            for op in a.iter().chain(&b2) {
                apply(&mut left, op);
            }
            let mut right: Vec<u32> = vec![0; 8];
            for op in b.iter().chain(&a2) {
                apply(&mut right, op);
            }
            assert_eq!(left, right, "case {case}\n a {a:?}\n b {b:?}\n a2 {a2:?}\n b2 {b2:?}");
        }
    }
}
