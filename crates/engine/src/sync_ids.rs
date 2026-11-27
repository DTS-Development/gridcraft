//! Line ids for simultaneous editing: the rows (or columns) of a sheet as runs of ids, the
//! deleted ones kept as dead runs. A range end that lies on a deleted line is remembered as that
//! line's id, so a line put in next to it afterwards is inside or outside the range the same way
//! whatever order the edits arrive in.
//!
//! The list covers the whole axis: a run is `len` consecutive ids, alive or dead, and the runs
//! stand in line order. Memory follows the number of edits, not the number of lines.

/// Lines on an axis (a power of two above the most rows and columns a sheet has).
pub const AXIS_LEN: u32 = 1 << 21;

/// The id of line `pos` of a sheet's rows or columns before any edit: the same on every client.
pub fn initial_id(sheet: u64, rows: bool, pos: u32) -> u64 {
    (1 << 62) | (sheet << 22) | (u64::from(!rows) << 21) | u64::from(pos)
}

#[derive(Clone, Debug, PartialEq)]
struct Run {
    id: u64,
    len: u32,
    alive: bool,
}

/// The ids of one axis of one sheet, in line order.
#[derive(Clone, Debug, PartialEq)]
pub struct LineIds {
    runs: Vec<Run>,
}

/// A place in the list: run, offset in it.
type Spot = (usize, u32);

impl LineIds {
    /// Lines `first..` in their order, all alive.
    pub fn new(first: u64) -> Self {
        LineIds { runs: vec![Run { id: first, len: AXIS_LEN, alive: true }] }
    }

    /// The alive lines in order, as runs of consecutive ids (what the positions rest on).
    pub fn alive_runs(&self) -> Vec<(u64, u32)> {
        let mut out: Vec<(u64, u32)> = Vec::new();
        for r in self.runs.iter().filter(|r| r.alive) {
            match out.last_mut() {
                Some(l) if l.0 + u64::from(l.1) == r.id => l.1 += r.len,
                _ => out.push((r.id, r.len)),
            }
        }
        out
    }

    /// The runs (a measure of the memory: it follows the edits, not the lines).
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }

    /// The runs as `(first id - initial, len, alive)`, for test output.
    #[cfg(test)]
    pub fn debug_runs(&self) -> Vec<(i64, u32, bool)> {
        self.runs
            .iter()
            .map(|r| (if r.id >> 63 == 1 { -((r.id >> 22) as i64 & 0xfff) } else { (r.id & 0x1f_ffff) as i64 }, r.len.min(99), r.alive))
            .collect()
    }

    /// Where the alive line `pos` stands.
    fn spot_of_alive(&self, pos: u32) -> Option<Spot> {
        let mut left = pos;
        for (i, r) in self.runs.iter().enumerate() {
            if r.alive {
                if left < r.len {
                    return Some((i, left));
                }
                left -= r.len;
            }
        }
        None
    }

    /// Where `id` stands.
    fn spot_of(&self, id: u64) -> Option<Spot> {
        self.runs.iter().position(|r| id >= r.id && id - r.id < u64::from(r.len)).map(|i| (i, (id - self.runs[i].id) as u32))
    }

    /// The id of the alive line at `pos`.
    pub fn id_at(&self, pos: u32) -> Option<u64> {
        self.spot_of_alive(pos).map(|(i, o)| self.runs[i].id + u64::from(o))
    }

    /// The ids of the `count` alive lines from `pos` on, as runs of consecutive ids.
    pub fn ids_at(&self, pos: u32, count: u32) -> Vec<(u64, u32)> {
        let mut out = Vec::new();
        let (mut skip, mut want) = (pos, count);
        for r in self.runs.iter().filter(|r| r.alive) {
            if want == 0 {
                break;
            }
            if skip >= r.len {
                skip -= r.len;
                continue;
            }
            let n = (r.len - skip).min(want);
            out.push((r.id + u64::from(skip), n));
            want -= n;
            skip = 0;
        }
        out
    }

    /// The alive lines before `id`'s place, and whether the line is itself alive. For a dead line
    /// the number is the position of the alive line that follows it.
    pub fn rank(&self, id: u64) -> Option<(u32, bool)> {
        let (at, off) = self.spot_of(id)?;
        let before: u32 = self.runs[..at].iter().filter(|r| r.alive).map(|r| r.len).sum();
        let r = &self.runs[at];
        Some(if r.alive { (before + off, true) } else { (before, false) })
    }

    /// The place of `id` among all the lines, dead ones counted.
    pub fn full_pos(&self, id: u64) -> Option<u32> {
        let (at, off) = self.spot_of(id)?;
        Some(self.runs[..at].iter().map(|r| r.len).sum::<u32>() + off)
    }

    /// Splits the run at `spot` so that the offset starts a run; returns the index of that run.
    fn cut(&mut self, (i, off): Spot) -> usize {
        if off == 0 {
            return i;
        }
        if off >= self.runs[i].len {
            return i + 1;
        }
        let r = self.runs[i].clone();
        self.runs[i].len = off;
        self.runs.insert(i + 1, Run { id: r.id + u64::from(off), len: r.len - off, alive: r.alive });
        i + 1
    }

    /// Joins neighbours that are one run (consecutive ids, same state).
    fn compact(&mut self) {
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len());
        for r in self.runs.drain(..) {
            match out.last_mut() {
                Some(l) if l.alive == r.alive && l.id + u64::from(l.len) == r.id => l.len += r.len,
                _ => out.push(r),
            }
        }
        self.runs = out;
    }

    /// Marks the lines dead. Ids that are not here are left alone.
    pub fn delete_ids(&mut self, ids: &[(u64, u32)]) {
        for &(first, len) in ids {
            let (mut id, mut left) = (first, len);
            while left > 0 {
                let Some(spot) = self.spot_of(id) else {
                    id += 1;
                    left -= 1;
                    continue;
                };
                let n = (self.runs[spot.0].len - spot.1).min(left);
                let at = self.cut(spot);
                if self.runs[at].len > n {
                    self.cut((at, n));
                }
                self.runs[at].alive = false;
                id += u64::from(n);
                left -= n;
            }
        }
        self.compact();
    }

    /// Puts `count` new alive lines (ids from `base`) in at alive position `pos`, which the
    /// ordering of the edits has settled. `after` is the line the author saw just before them.
    /// Dead lines can stand between the alive neighbours (the gap): the new lines go right behind
    /// `after` when it is in the gap (or is the alive line in front of it), else in front of the
    /// gap's dead lines. Never past an alive line, so the position stays what the ordering said.
    pub fn insert(&mut self, after: Option<u64>, pos: u32, base: u64, count: u32) {
        if count == 0 {
            return;
        }
        let (i, off) = self.spot_of_alive(pos).unwrap_or((self.runs.len(), 0));
        let at = if off > 0 {
            self.cut((i, off))
        } else {
            // The gap: the dead runs between the alive line before `pos` and the one at it.
            let mut first = i;
            while first > 0 && !self.runs[first - 1].alive {
                first -= 1;
            }
            let after_spot = after.and_then(|id| self.spot_of(id)).filter(|&(k, o)| {
                // In the gap, or the alive line just before it (which stays behind either way).
                (first..i).contains(&k) || (first > 0 && k == first - 1 && o + 1 == self.runs[k].len)
            });
            if let Some((k, o)) = after_spot { self.cut((k, o + 1)) } else { first }
        };
        self.runs.insert(at, Run { id: base, len: count, alive: true });
        self.compact();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> LineIds {
        LineIds::new(initial_id(1, true, 0))
    }
    fn id(i: u32) -> u64 {
        initial_id(1, true, i)
    }

    #[test]
    fn a_new_list_is_one_run() {
        let l = ids();
        assert_eq!(l.run_count(), 1);
        assert_eq!(l.id_at(5), Some(id(5)));
        assert_eq!(l.rank(id(7)), Some((7, true)));
    }

    #[test]
    fn deleting_marks_the_lines_and_moves_the_rest_up() {
        let mut l = ids();
        l.delete_ids(&l.ids_at(2, 3));
        assert_eq!(l.id_at(1), Some(id(1)));
        assert_eq!(l.id_at(2), Some(id(5)));
        assert_eq!(l.rank(id(3)), Some((2, false)));
        assert_eq!(l.rank(id(5)), Some((2, true)));
        assert_eq!(l.run_count(), 3);
    }

    #[test]
    fn an_insert_goes_before_the_line_the_author_saw_after_it() {
        // The author put a line before row 2 (id 2); someone deleted row 2 first.
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)]);
        l.insert(Some(id(1)), 2, 100, 1);
        // Row 2 is dead; the new line is in front of it, after row 1.
        assert_eq!(l.id_at(2), Some(100));
        assert_eq!(l.id_at(3), Some(id(3)));
        assert_eq!(l.rank(id(2)), Some((3, false)));
        // The other order: the insert first, then the delete.
        let mut m = ids();
        m.insert(Some(id(1)), 2, 100, 1);
        m.delete_ids(&[(id(2), 1)]);
        assert_eq!(l, m);
    }

    #[test]
    fn an_insert_behind_a_deleted_line_goes_after_it() {
        // The author put a line before row 3 (id 3), so after row 2; row 2 is deleted.
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)]);
        l.insert(Some(id(2)), 2, 100, 1);
        assert_eq!(l.rank(id(2)), Some((2, false)));
        assert_eq!(l.id_at(2), Some(100));
        let mut m = ids();
        m.insert(Some(id(2)), 3, 100, 1);
        m.delete_ids(&[(id(2), 1)]);
        assert_eq!(l, m);
    }

    #[test]
    fn a_delete_does_not_take_a_line_put_in_the_middle_of_its_span() {
        let mut l = ids();
        let span = l.ids_at(1, 3);
        l.insert(Some(id(1)), 2, 100, 1);
        l.delete_ids(&span);
        assert_eq!(l.id_at(0), Some(id(0)));
        assert_eq!(l.id_at(1), Some(100));
        assert_eq!(l.id_at(2), Some(id(4)));
    }

    #[test]
    fn two_inserts_in_one_gap_stand_in_the_order_of_their_positions() {
        let mut l = ids();
        l.insert(Some(id(0)), 1, 100, 1);
        // The second author saw the same gap; the ordering put it after the first.
        l.insert(Some(id(0)), 2, 200, 1);
        assert_eq!((l.id_at(1), l.id_at(2), l.id_at(3)), (Some(100), Some(200), Some(id(1))));
    }

    #[test]
    fn many_edits_keep_a_few_runs() {
        let mut l = ids();
        for i in 0..1000u32 {
            l.insert(None, i + 1, 1_000 + u64::from(i), 1);
        }
        l.delete_ids(&l.ids_at(0, 500));
        assert!(l.run_count() < 10, "{}", l.run_count());
    }
}
