//! Operational transformation of simultaneous-editing ops (see [`crate::sync`]).
//!
//! The transform of [`crate::sync::Op`] for [`craft_collab_ot`]: `a.transform(b, a_first)` is `a`
//! as it applies after `b`. Only line inserts/deletes and sheet deletes change other ops;
//! registers and the rest of the sheet list pass through, except that of two writes of one
//! register the one ordered first is dropped. A position inside deleted lines drops the op.

use std::collections::HashSet;

use craft_collab_ot::core::Transform;
use gridcraft_formula::adjust::{Axis, Edit, adjust};

use crate::sync::{Op, SheetId, WireFormula, host_name};
use crate::sync_obj::{self, ObjEdit};

/// `a.transform(b, a_first)`: `a` as it applies after `b` (see [`Transform`]). Stateless: formulas
/// travel with sheet ids in place of names ([`crate::sync`]), so no sheet list is needed here.
impl Transform for Op {
    fn transform(&self, other: &Op, a_first: bool) -> Vec<Op> {
        over(self, other, !a_first)
    }
}

/// `x` after `by`. `x_later`: `x` is ordered after `by` (decides a tie of two inserts at one index).
fn over(x: &Op, by: &Op, x_later: bool) -> Vec<Op> {
    // Two writes of one register: the one ordered last wins, the other is not applied at all.
    if !x_later {
        match (x, by) {
            (Op::Row { s, i, .. }, Op::Row { s: s2, i: i2, .. }) | (Op::Col { s, i, .. }, Op::Col { s: s2, i: i2, .. }) if s == s2 && i == i2 => {
                return vec![];
            }
            (Op::Prop { s, p }, Op::Prop { s: s2, p: p2 }) if s == s2 && p.slot() == p2.slot() => return vec![],
            (
                Op::Obj { s, kind, key, edit: ObjEdit::Put { item, props: Some(mine) } },
                Op::Obj { s: s2, kind: k2, key: key2, edit: ObjEdit::Put { props: Some(theirs), .. } },
            ) if s == s2 && kind == k2 && key == key2 => {
                // Of one property the later write wins; other properties of the object both stay.
                let keep: Vec<String> = mine.iter().filter(|p| !theirs.contains(p)).cloned().collect();
                return if keep.is_empty() {
                    vec![]
                } else {
                    vec![Op::Obj { s: *s, kind: *kind, key: *key, edit: ObjEdit::Put { item: item.clone(), props: Some(keep) } }]
                };
            }
            // A note or link put on one cell twice: the later one stays.
            (
                Op::Obj { s, kind, edit: ObjEdit::Put { item, props: None }, .. },
                Op::Obj { s: s2, kind: k2, edit: ObjEdit::Put { item: other, props: None }, .. },
            ) if s == s2 && kind == k2 && kind.at_keyed() && item.get("at") == other.get("at") => return vec![],
            (Op::Cells { s, items }, Op::Cells { s: s2, items: other }) if s == s2 => {
                let taken: HashSet<(u32, u32)> = other.iter().map(|(r, c, _)| (*r, *c)).collect();
                let keep: Vec<_> = items.iter().filter(|(r, c, _)| !taken.contains(&(*r, *c))).cloned().collect();
                return if keep.is_empty() { vec![] } else { vec![Op::Cells { s: *s, items: keep }] };
            }
            _ => {}
        }
    }
    // A change to an object another op has removed is gone with it.
    if let (Op::Obj { s, kind, key, edit: ObjEdit::Put { props: Some(_), .. } }, Op::Obj { s: s2, kind: k2, key: key2, edit: ObjEdit::Del }) = (x, by)
        && s == s2
        && kind == k2
        && key == key2
    {
        return vec![];
    }
    match by {
        Op::Lines { s, rows, at, count, insert } => over_lines(x, *s, *rows, *at, *count, *insert, x_later),
        Op::SheetDelete { id } => match x {
            Op::Cells { s, .. } | Op::Row { s, .. } | Op::Col { s, .. } | Op::Prop { s, .. } | Op::Lines { s, .. } | Op::Obj { s, .. } if s == id => {
                vec![]
            }
            Op::SheetMove { id: m, .. } if m == id => vec![],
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

/// A formula that lives on sheet `host` (a room id), after a line edit on sheet `target`.
fn adjust_formula(f: &WireFormula, host: SheetId, target: SheetId, edit: &Edit) -> WireFormula {
    let text = match gridcraft_formula::parse(&f.text) {
        Ok(e) => gridcraft_formula::print(&adjust(e, &host_name(host), &host_name(target), edit)),
        Err(_) => f.text.clone(),
    };
    WireFormula { text, array: f.array }
}

fn over_lines(x: &Op, s: SheetId, rows: bool, at: u32, count: u32, insert: bool, x_later: bool) -> Vec<Op> {
    let axis = if rows { Axis::Rows } else { Axis::Cols };
    let edit = if insert { Edit::Insert { axis, at, count } } else { Edit::Delete { axis, at, count } };
    match x {
        Op::Cells { s: xs, items } => {
            // A formula anywhere may point into the sheet that changed.
            let mut out = Vec::with_capacity(items.len());
            for (r, c, cell) in items {
                let cell = cell.as_ref().map(|w| {
                    let mut w = w.clone();
                    if let Some(f) = &w.formula {
                        w.formula = Some(adjust_formula(f, *xs, s, &edit));
                    }
                    w
                });
                if *xs != s {
                    out.push((*r, *c, cell));
                    continue;
                }
                let (r2, c2) = if rows { (map_line(*r, at, count, insert), Some(*c)) } else { (Some(*r), map_line(*c, at, count, insert)) };
                if let (Some(r), Some(c)) = (r2, c2) {
                    out.push((r, c, cell));
                }
            }
            if out.is_empty() { vec![] } else { vec![Op::Cells { s: *xs, items: out }] }
        }
        Op::Obj { s: xs, kind, key, edit: ObjEdit::Put { item, props } } => {
            let mut item = item.clone();
            if *xs != s {
                // Only the formulas of a chart or sparkline can point at the sheet that changed.
                sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
            } else {
                sync_obj::adjust_texts(*kind, &mut item, *xs, s, rows, at, count, insert);
                match sync_obj::shift_item(*kind, &item, rows, at, count, insert) {
                    Some(moved) => item = moved,
                    None => return vec![],
                }
            }
            vec![Op::Obj { s: *xs, kind: *kind, key: *key, edit: ObjEdit::Put { item, props: props.clone() } }]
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

    use crate::sync::{Op, WireCell};
    use craft_collab_ot::core::transform_seq;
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
            Op::Cells { items, .. } => {
                for (r, _, cell) in items {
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
                0 if len > 0 => out.push(Op::Cells {
                    s: 1,
                    items: vec![(
                        r.below(len as u64) as u32,
                        0,
                        Some(WireCell { value: Value::Number((tag + k as u32) as f64), formula: None, style: Style::default() }),
                    )],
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
        let mut r = R(0x9E37_79B9_7F4A_7C15);
        for case in 0..20_000 {
            let a = random_seq(&mut r, 8, 100);
            let b = random_seq(&mut r, 8, 200);
            let (a2, b2) = transform_seq(&a, &b, true);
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
