//! Line ids for simultaneous editing: the rows (or columns) of a sheet as runs of ids, the
//! deleted ones kept as dead runs. A range end that lies on a deleted line is remembered as that
//! line's id, so a line put in next to it afterwards is inside or outside the range the same way
//! whatever order the edits arrive in.
//!
//! The list covers the whole axis: a run is `len` consecutive ids, alive or dead, and the runs
//! stand in line order. Memory follows the number of edits, not the number of lines.
//!
//! Every run also knows the edit that put its lines in and the one that deleted them ([`Stamp`]):
//! a range end on a deleted line goes to the line that stood next to it when it was deleted, not
//! to one put in afterwards by someone who saw it go (as in a plain sheet, a row put in where the
//! last row of a range was deleted is outside the range).

/// Lines on an axis (a power of two above the most rows and columns a sheet has).
pub const AXIS_LEN: u32 = 1 << 21;

/// The id of line `pos` of a sheet's rows or columns before any edit: the same on every client.
pub fn initial_id(sheet: u64, rows: bool, pos: u32) -> u64 {
    (1 << 62) | (sheet << 22) | (u64::from(!rows) << 21) | u64::from(pos)
}

/// The first id of the lines a delete leaves at the end of the list that starts at `first`: the
/// starting id with the top bit too (`3 << 62 | …`), a space no starting line (`1 << 62 | …`) nor
/// leased one (`1 << 63 | id << 22 | …`, `id` below 2^40) has, in the starting ids' order. Room
/// for 2^21 such lines per list: past it they run into the next list's (as before they ran into the
/// columns'). (The stand-in sheet's ids have the top bits already: they wrap, as they did.)
fn tail_of(first: u64) -> u64 {
    if first >> 62 == 1 { first | 1 << 63 } else { first.wrapping_add(u64::from(AXIS_LEN)) }
}

/// Whether `id` is a line a sheet starts with or one a delete left at the end: their ids follow
/// their order (see [`tail_of`]).
pub(crate) fn in_id_order(id: u64) -> bool {
    id >> 62 == 1 || id >> 62 == 3
}

/// The order of the edits that are not confirmed yet: above every server order (`rev`).
pub const PENDING: u64 = 1 << 62;

/// Who made a line edit and what they had seen: `by` the author (0: the lines a document starts
/// with), `seen` the last server order they had, `n` the author's own count of line edits, `rev`
/// the edit's server order ([`PENDING`] + `n` while it is not confirmed).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Stamp {
    pub by: u64,
    pub seen: u64,
    pub n: u64,
    pub rev: u64,
}

impl Stamp {
    /// Whether the author of `self` had seen the edit `t` when they made theirs.
    fn saw(&self, t: &Stamp) -> bool {
        t.rev <= self.seen || (t.by != 0 && t.by == self.by && t.n < self.n)
    }

    /// Whether `self` was ordered before `t` (the edits of one batch share their server order and
    /// stand in the author's order).
    fn before(&self, t: &Stamp) -> bool {
        (self.rev, self.n) < (t.rev, t.n)
    }
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
struct Run {
    id: u64,
    len: u32,
    alive: bool,
    /// The edit that put the lines in.
    ins: Stamp,
    /// The edit that deleted them (when not alive).
    death: Stamp,
    /// The edits that deleted them again, already dead (ordered after `death`): their authors saw
    /// the lines die too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    also: Vec<Stamp>,
}

/// The ids of one axis of one sheet, in line order. Saved packed ([`LineIds::pack`]).
#[derive(Clone, Debug, serde::Deserialize)]
#[serde(try_from = "String")]
pub struct LineIds {
    runs: Vec<Run>,
    /// The id of the next line put at the end for a deleted one (see [`LineIds::delete_ids`]).
    tail: u64,
    /// Lookups by position and by id (made from `runs` after every change).
    #[serde(skip)]
    idx: Index,
}

/// What [`LineIds`] looks up by: the lines before each run, alive ones and all (one more entry
/// than there are runs), and the runs by first id.
#[derive(Clone, Debug, Default)]
struct Index {
    alive: Vec<u32>,
    all: Vec<u32>,
    by_id: Vec<(u64, usize)>,
}

impl serde::Serialize for LineIds {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.pack())
    }
}

impl TryFrom<String> for LineIds {
    type Error = String;
    fn try_from(s: String) -> Result<Self, String> {
        LineIds::unpack(&s)
    }
}

/// The packed form's version (the first byte).
const PACKED: u8 = 1;

use crate::sync_pack::{Reader, put_diff, put_var};

impl PartialEq for LineIds {
    fn eq(&self, o: &Self) -> bool {
        self.runs == o.runs && self.tail == o.tail
    }
}

/// A place in the list: run, offset in it.
type Spot = (usize, u32);

impl LineIds {
    /// Lines `first..` in their order, all alive.
    pub fn new(first: u64) -> Self {
        let mut l = LineIds {
            runs: vec![Run { id: first, len: AXIS_LEN, alive: true, ins: Stamp::default(), death: Stamp::default(), also: Vec::new() }],
            tail: tail_of(first),
            idx: Index::default(),
        };
        l.reindex();
        l
    }

    /// The list as a short text (what the meta of a saved copy carries): a version byte, then
    /// numbers of 7 bits a byte. Each run is a flag byte (alive, id right after the run before,
    /// one line, stamps left out when they are the start's, deleted again), then what the flags do
    /// not say; the authors are numbered once, and a stamp's `seen` is told from its `rev`.
    /// About 20 bytes a run before the base64.
    pub fn pack(&self) -> String {
        let mut by: Vec<u64> = self.runs.iter().flat_map(|r| [r.ins.by, r.death.by].into_iter().chain(r.also.iter().map(|t| t.by))).collect();
        by.sort_unstable();
        by.dedup();
        let mut out = vec![PACKED];
        put_var(&mut out, self.tail);
        put_var(&mut out, by.len() as u64);
        let mut last = 0;
        for &b in &by {
            put_var(&mut out, b - last);
            last = b;
        }
        put_var(&mut out, self.runs.len() as u64);
        let stamp = |out: &mut Vec<u8>, t: &Stamp| {
            put_var(out, by.binary_search(&t.by).unwrap_or(0) as u64);
            put_var(out, t.n);
            put_var(out, t.rev);
            put_diff(out, t.rev, t.seen);
        };
        let mut next = 0u64;
        for r in &self.runs {
            let flags = u8::from(r.alive)
                | u8::from(r.id == next) << 1
                | u8::from(r.len == 1) << 2
                | u8::from(r.ins == Stamp::default()) << 3
                | u8::from(r.death == Stamp::default()) << 4
                | u8::from(!r.also.is_empty()) << 5;
            out.push(flags);
            if r.id != next {
                put_diff(&mut out, r.id, next);
            }
            if r.len != 1 {
                put_var(&mut out, u64::from(r.len));
            }
            if r.ins != Stamp::default() {
                stamp(&mut out, &r.ins);
            }
            if r.death != Stamp::default() {
                stamp(&mut out, &r.death);
            }
            if !r.also.is_empty() {
                put_var(&mut out, r.also.len() as u64);
                for t in &r.also {
                    stamp(&mut out, t);
                }
            }
            next = r.id.wrapping_add(u64::from(r.len));
        }
        crate::io::base64_encode(&out)
    }

    /// The list [`Self::pack`] gave (an error for anything else, the form saved before included).
    pub fn unpack(text: &str) -> Result<Self, String> {
        let bytes = crate::io::base64_decode(text).ok_or("line ids: not base64")?;
        let mut rd = Reader::new(&bytes);
        if rd.byte()? != PACKED {
            return Err("line ids: an unknown form".into());
        }
        let tail = rd.var()?;
        let nby = rd.var()?;
        // (Every number takes a byte at least: a count above what is left is no list.)
        let mut by = Vec::with_capacity(rd.room(nby)?);
        let mut last = 0u64;
        for _ in 0..nby {
            last = last.checked_add(rd.var()?).ok_or("line ids: an author out of range")?;
            by.push(last);
        }
        let nruns = rd.var()?;
        let mut runs = Vec::with_capacity(rd.room(nruns)?);
        let stamp = |rd: &mut Reader| -> Result<Stamp, String> {
            let b = *by.get(rd.var()? as usize).ok_or("line ids: an unknown author")?;
            let n = rd.var()?;
            let rev = rd.var()?;
            let seen = rev.wrapping_sub(rd.diff(0)?);
            Ok(Stamp { by: b, seen, n, rev })
        };
        let (mut next, mut total) = (0u64, 0u32);
        for _ in 0..nruns {
            let flags = rd.byte()?;
            if flags >> 6 != 0 {
                return Err("line ids: an unknown flag".into());
            }
            let id = if flags & 2 != 0 { next } else { rd.diff(next)? };
            let len = if flags & 4 != 0 { 1 } else { u32::try_from(rd.var()?).map_err(|_| "line ids: a run too long")? };
            total = total.checked_add(len).filter(|_| len > 0).ok_or("line ids: too many lines")?;
            let ins = if flags & 8 != 0 { Stamp::default() } else { stamp(&mut rd)? };
            let death = if flags & 16 != 0 { Stamp::default() } else { stamp(&mut rd)? };
            let mut also = Vec::new();
            if flags & 32 != 0 {
                let k = rd.var()?;
                for _ in 0..rd.room(k)? {
                    also.push(stamp(&mut rd)?);
                }
            }
            runs.push(Run { id, len, alive: flags & 1 != 0, ins, death, also });
            next = id.wrapping_add(u64::from(len));
        }
        if !rd.done() {
            return Err("line ids: more after the list".into());
        }
        // Each id names one line: no two runs share one (a lookup by id would find either).
        let mut spans: Vec<(u64, u32)> = runs.iter().map(|r| (r.id, r.len)).collect();
        spans.sort_unstable();
        let mut end = 0u64;
        for (i, &(id, len)) in spans.iter().enumerate() {
            if i > 0 && id < end {
                return Err("line ids: two runs share ids".into());
            }
            end = id.checked_add(u64::from(len)).ok_or("line ids: a run past the last id")?;
        }
        let mut l = LineIds { runs, tail, idx: Index::default() };
        l.reindex();
        Ok(l)
    }

    /// The largest lease number the list uses: the ids of leased inserts (`1 << 63 | id << 22 |
    /// i`), and the authors and their counts of the edits on it.
    pub fn top_leased(&self) -> u64 {
        let mut top = 0;
        for r in &self.runs {
            if r.id >> 62 == 2 {
                top = top.max((r.id & !(1 << 63)) >> 22);
            }
            for st in [&r.ins, &r.death].into_iter().chain(&r.also) {
                top = top.max(st.by).max(st.n);
            }
        }
        top
    }

    /// Makes the lookups again from the runs.
    fn reindex(&mut self) {
        let n = self.runs.len();
        let (mut alive, mut all) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
        let (mut a, mut f) = (0u32, 0u32);
        for r in &self.runs {
            alive.push(a);
            all.push(f);
            if r.alive {
                a += r.len;
            }
            f += r.len;
        }
        alive.push(a);
        all.push(f);
        let mut by_id: Vec<(u64, usize)> = self.runs.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
        by_id.sort_unstable();
        self.idx = Index { alive, all, by_id };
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
    #[cfg(test)]
    pub fn run_count(&self) -> usize {
        self.runs.len()
    }

    /// The runs as `(first id - initial, len, alive)`, for test output.
    #[cfg(test)]
    pub fn debug_runs(&self) -> Vec<(i64, u32, bool)> {
        self.runs
            .iter()
            .map(|r| (if r.id >> 62 == 2 { -((r.id >> 22) as i64 & 0xfff) } else { (r.id & 0x1f_ffff) as i64 }, r.len.min(99), r.alive))
            .collect()
    }

    /// Whether the two lists hold the same lines in the same order, alive or dead alike (who made
    /// the edits and when left out).
    pub fn same_lines(&self, o: &LineIds) -> bool {
        let shape = |l: &LineIds| {
            let mut v: Vec<(u64, u32, bool)> = Vec::with_capacity(l.runs.len());
            for r in &l.runs {
                match v.last_mut() {
                    Some(x) if x.2 == r.alive && x.0 + u64::from(x.1) == r.id => x.1 += r.len,
                    _ => v.push((r.id, r.len, r.alive)),
                }
            }
            v
        };
        shape(self) == shape(o)
    }

    /// Where the alive line `pos` stands: the run whose alive lines reach past it.
    fn spot_of_alive(&self, pos: u32) -> Option<Spot> {
        let i = self.idx.alive[1..].partition_point(|&a| a <= pos);
        (i < self.runs.len()).then(|| (i, pos - self.idx.alive[i]))
    }

    /// Where `id` stands: the run with the last first id not above it.
    fn spot_of(&self, id: u64) -> Option<Spot> {
        let k = self.idx.by_id.partition_point(|x| x.0 <= id).checked_sub(1)?;
        let i = self.idx.by_id[k].1;
        let r = &self.runs[i];
        (id - r.id < u64::from(r.len)).then(|| (i, (id - r.id) as u32))
    }

    /// The id of the alive line at `pos`.
    pub fn id_at(&self, pos: u32) -> Option<u64> {
        self.spot_of_alive(pos).map(|(i, o)| self.runs[i].id + u64::from(o))
    }

    /// The ids of the `count` alive lines from `pos` on, as runs of consecutive ids.
    pub fn ids_at(&self, pos: u32, count: u32) -> Vec<(u64, u32)> {
        let mut out = Vec::new();
        let Some((first, off)) = self.spot_of_alive(pos) else { return out };
        let (mut skip, mut want) = (off, count);
        for r in self.runs[first..].iter().filter(|r| r.alive) {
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
        let before = self.idx.alive[at];
        let r = &self.runs[at];
        Some(if r.alive { (before + off, true) } else { (before, false) })
    }

    /// From `id` towards the start (`back`) or the end, the ids of the runs on the way (their last
    /// id going back, else their first), nearest first: where to look for a line another list
    /// still has when it dropped `id`.
    pub fn ids_from(&self, id: u64, back: bool) -> Vec<u64> {
        let Some((at, _)) = self.spot_of(id) else { return Vec::new() };
        let near = |r: &Run| if back { r.id + u64::from(r.len) - 1 } else { r.id };
        if back { self.runs[..at].iter().rev().map(near).collect() } else { self.runs[at + 1..].iter().map(near).collect() }
    }

    /// Where a range end on `id` lands when the runs `gone` names (by first id, length, alive,
    /// order of the delete) are dropped (see [`Self::gc`]): `id` itself when its run stays, else
    /// the id of the run its walk comes to; `None` when it comes to no run or `id` is not here.
    pub fn land(&self, id: u64, is_end: bool, gone: &dyn Fn(u64, u32, bool, u64) -> bool) -> Option<u64> {
        let (at, _) = self.spot_of(id)?;
        let marks: Vec<bool> = self.runs.iter().map(|r| gone(r.id, r.len, r.alive, r.death.rev)).collect();
        if !marks[at] {
            return Some(id);
        }
        let r = &self.runs[self.walk(at, is_end, &marks).0?];
        Some(if is_end { r.id + u64::from(r.len) - 1 } else { r.id })
    }

    /// The order of the delete `id` died of; `None` when it is alive or not here.
    pub fn died_at(&self, id: u64) -> Option<u64> {
        let (at, _) = self.spot_of(id)?;
        let r = &self.runs[at];
        (!r.alive).then_some(r.death.rev)
    }

    /// The place of `id` among all the lines, dead ones counted.
    pub fn full_pos(&self, id: u64) -> Option<u32> {
        let (at, off) = self.spot_of(id)?;
        Some(self.idx.all[at] + off)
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
        self.runs.insert(i + 1, Run { id: r.id + u64::from(off), len: r.len - off, ..r });
        i + 1
    }

    /// Joins neighbours that are one run (consecutive ids, same state).
    fn compact(&mut self) {
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len());
        for r in self.runs.drain(..) {
            match out.last_mut() {
                Some(l) if l.alive == r.alive && l.ins == r.ins && l.death == r.death && l.also == r.also && l.id + u64::from(l.len) == r.id => l.len += r.len,
                _ => out.push(r),
            }
        }
        self.runs = out;
        self.reindex();
    }

    /// Marks the lines dead by the edit `by`. Ids that are not here are left alone, and so are
    /// lines that are dead already (the first delete is the one they died of). As many new lines
    /// as died go at the end, the way a sheet gets empty lines at the bottom, so the axis never
    /// runs short. Their ids count on from the list's own: however the deletes are ordered, the
    /// same lines die in all and the end is the same. (Ids are unique within a list.)
    pub fn delete_ids(&mut self, ids: &[(u64, u32)], by: Stamp) {
        // The runs of ids sorted and joined, so each run of the list is matched in one pass (an
        // id that is not here costs nothing, however long its run).
        let mut spans: Vec<(u64, u64)> = ids.iter().filter(|r| r.1 > 0).map(|&(first, len)| (first, first.saturating_add(u64::from(len)))).collect();
        spans.sort_unstable();
        let mut joined: Vec<(u64, u64)> = Vec::with_capacity(spans.len());
        for (a, b) in spans {
            match joined.last_mut() {
                Some(l) if a <= l.1 => l.1 = l.1.max(b),
                _ => joined.push((a, b)),
            }
        }
        if joined.is_empty() {
            return;
        }
        let mut out: Vec<Run> = Vec::with_capacity(self.runs.len() + 2 * joined.len() + 1);
        let mut died = 0u32;
        for r in self.runs.drain(..) {
            let end = r.id.saturating_add(u64::from(r.len));
            let mut k = joined.partition_point(|x| x.1 <= r.id);
            if k == joined.len() || joined[k].0 >= end {
                out.push(r);
                continue;
            }
            if !r.alive && (r.death == by || r.also.contains(&by)) {
                // The same delete again (ids it named twice): nothing new.
                out.push(r);
                continue;
            }
            if !r.alive {
                // Lines that are dead already: they stay dead of the first delete, and the author
                // of this one is noted as having seen them die.
                let mut at = r.id;
                while k < joined.len() && joined[k].0 < end {
                    let (a, b) = (joined[k].0.max(at), joined[k].1.min(end));
                    if a > at {
                        out.push(Run { id: at, len: (a - at) as u32, ..r.clone() });
                    }
                    let mut again = Run { id: a, len: (b - a) as u32, ..r.clone() };
                    again.also.push(by);
                    out.push(again);
                    at = b;
                    k += 1;
                }
                if at < end {
                    out.push(Run { id: at, len: (end - at) as u32, ..r });
                }
                continue;
            }
            let mut at = r.id;
            let piece = |from: u64, to: u64, dead: bool| Run {
                id: from,
                len: (to - from) as u32,
                alive: !dead,
                death: if dead { by } else { r.death },
                ..r.clone()
            };
            while k < joined.len() && joined[k].0 < end {
                let (a, b) = (joined[k].0.max(at), joined[k].1.min(end));
                if a > at {
                    out.push(piece(at, a, false));
                }
                out.push(piece(a, b, true));
                died += (b - a) as u32;
                at = b;
                k += 1;
            }
            if at < end {
                out.push(piece(at, end, false));
            }
        }
        if died > 0 {
            out.push(Run { id: self.tail, len: died, alive: true, ins: Stamp::default(), death: Stamp::default(), also: Vec::new() });
            self.tail = self.tail.wrapping_add(u64::from(died));
        }
        self.runs = out;
        self.compact();
    }

    /// Where a range end that rests on `id` stands: the line's position when it is alive. A dead
    /// line goes to the line that stood next to it when it died: the one before it for the end of
    /// a range (`is_end`), after it for the start. Lines put in by someone who had seen it die (or
    /// had deleted it again, already dead) and lines that were dead already are passed over; one
    /// that died later is followed in the same way from its own death. An end with nothing before
    /// it is -1; a start with nothing after it is the number of alive lines.
    pub fn resolve(&self, id: u64, is_end: bool) -> Option<i64> {
        let (at, off) = self.spot_of(id)?;
        let alive_before = |i: usize| -> i64 { i64::from(self.idx.alive[i]) };
        let r = &self.runs[at];
        if r.alive {
            return Some(alive_before(at) + i64::from(off));
        }
        // The death followed, and the deletes of it whose authors saw it (the first one and those
        // that deleted it again).
        let mut t = (r.death, r.also.as_slice());
        // The other lines of the run died with it: the walk goes on past them.
        fn stops<'a>(q: &'a Run, t: &mut (Stamp, &'a [Stamp])) -> bool {
            if q.ins.saw(&t.0) || t.1.iter().any(|x| q.ins.saw(x)) || (!q.alive && q.death.before(&t.0)) {
                return false;
            }
            if q.alive {
                return true;
            }
            *t = (q.death, q.also.as_slice());
            false
        }
        if is_end {
            for i in (0..at).rev() {
                if stops(&self.runs[i], &mut t) {
                    return Some(alive_before(i) + i64::from(self.runs[i].len) - 1);
                }
            }
            Some(-1)
        } else {
            for i in at + 1..self.runs.len() {
                if stops(&self.runs[i], &mut t) {
                    return Some(alive_before(i));
                }
            }
            Some(alive_before(self.runs.len()))
        }
    }

    /// The walk [`Self::resolve`] makes from the dead run `at` (`is_end`: towards the start), as
    /// it would be with the runs `gone` dropped: the run it comes to that stays (none: the end of
    /// the list), and the gone runs whose death it takes on.
    fn walk(&self, at: usize, is_end: bool, gone: &[bool]) -> (Option<usize>, Vec<usize>) {
        let mut t = (self.runs[at].death, self.runs[at].also.as_slice());
        let mut followed = Vec::new();
        let order: Box<dyn Iterator<Item = usize>> = if is_end { Box::new((0..at).rev()) } else { Box::new(at + 1..self.runs.len()) };
        for i in order {
            let q = &self.runs[i];
            if q.ins.saw(&t.0) || t.1.iter().any(|x| q.ins.saw(x)) || (!q.alive && q.death.before(&t.0)) {
                continue;
            }
            if q.alive || !gone[i] {
                return (Some(i), followed);
            }
            t = (q.death, q.also.as_slice());
            followed.push(i);
        }
        (None, followed)
    }

    /// Drops the dead runs whose delete was ordered at or before `floor` (every edit still to come
    /// was made by someone who had seen them go), and forgets who put in the lines put in at or
    /// before it (no edit to come can be one they had not seen), so neighbours join. The runs
    /// `pinned` names (by first id and length) stay, with what their walks (see [`Self::resolve`])
    /// need. `anchors` are range ends `(id, is_end)`: the ids they stand on now, in order, moved
    /// off the dropped runs to the run their walk comes to, so they resolve as before now and
    /// after any edit to come. One whose walk comes to no run keeps its id and its walk.
    pub fn gc(&mut self, floor: u64, pinned: &dyn Fn(u64, u32) -> bool, anchors: &[(u64, bool)]) -> Vec<u64> {
        let n = self.runs.len();
        let old = |r: &Run| !r.alive && r.death.rev <= floor;
        let mut gone: Vec<bool> = self.runs.iter().map(|r| old(r) && !pinned(r.id, r.len)).collect();
        // Runs whose stamp a kept walk needs: it passes them because of who put them in.
        let mut keep_ins = vec![false; n];
        // A run that stays dead of an old delete walks as before: what it follows stays too.
        let mut todo: Vec<usize> = (0..n).filter(|&i| old(&self.runs[i]) && !gone[i]).collect();
        let keep_walk = |at: usize, is_end: bool, gone: &mut Vec<bool>, keep_ins: &mut Vec<bool>, todo: &mut Vec<usize>| {
            let (to, followed) = self.walk(at, is_end, gone);
            let path = match (is_end, to) {
                (true, Some(i)) => i + 1..at,
                (true, None) => 0..at,
                (false, Some(i)) => at + 1..i,
                (false, None) => at + 1..n,
            };
            keep_ins[path].iter_mut().for_each(|k| *k = true);
            for k in followed {
                gone[k] = false;
                todo.push(k);
            }
        };
        while let Some(at) = todo.pop() {
            keep_walk(at, true, &mut gone, &mut keep_ins, &mut todo);
            keep_walk(at, false, &mut gone, &mut keep_ins, &mut todo);
        }
        let mut out = Vec::with_capacity(anchors.len());
        for &(id, is_end) in anchors {
            let Some((at, _)) = self.spot_of(id).filter(|s| gone[s.0]) else {
                out.push(id);
                continue;
            };
            match self.walk(at, is_end, &gone) {
                (Some(i), _) => {
                    let r = &self.runs[i];
                    out.push(if is_end { r.id + u64::from(r.len) - 1 } else { r.id });
                }
                (None, _) => {
                    // Nothing before (after) it: it stays where it is, walking as before.
                    gone[at] = false;
                    let mut todo = vec![at];
                    while let Some(k) = todo.pop() {
                        keep_walk(k, true, &mut gone, &mut keep_ins, &mut todo);
                        keep_walk(k, false, &mut gone, &mut keep_ins, &mut todo);
                    }
                    out.push(id);
                }
            }
        }
        let runs = std::mem::take(&mut self.runs);
        self.runs = runs
            .into_iter()
            .zip(gone.into_iter().zip(keep_ins))
            .filter(|(_, (g, _))| !g)
            .map(|(mut r, (_, k))| {
                if !k && r.ins.rev <= floor {
                    r.ins = Stamp::default();
                }
                r
            })
            .collect();
        self.compact();
        out
    }

    /// Puts `count` new alive lines (ids from `base`) in at alive position `pos`, which the
    /// ordering of the edits has settled. `after` is the line the author saw just before them.
    /// Dead lines can stand between the alive neighbours (the gap): the new lines go right behind
    /// `after` when it is in the gap (or is the alive line in front of it), else in front of the
    /// gap's dead lines. Never past an alive line, so the position stays what the ordering said.
    pub fn insert(&mut self, after: Option<u64>, pos: u32, base: u64, count: u32, by: Stamp) {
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
        self.runs.insert(at, Run { id: base, len: count, alive: true, ins: by, death: Stamp::default(), also: Vec::new() });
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
    const ST: Stamp = Stamp { by: 0, seen: 0, n: 0, rev: 1 };
    /// One person's `n`-th line edit, confirmed as `rev` with everything before it seen.
    fn me(n: u64, rev: u64) -> Stamp {
        Stamp { by: 7, seen: rev - 1, n, rev }
    }

    #[test]
    fn a_new_list_is_one_run() {
        let l = ids();
        assert_eq!(l.run_count(), 1);
        assert_eq!(l.id_at(5), Some(id(5)));
        assert_eq!(l.rank(id(7)), Some((7, true)));
    }

    /// The lines a delete leaves at the end take ids no other list of any sheet has (a row's
    /// were the same sheet's columns'), that still follow the starting lines' order.
    #[test]
    fn the_lines_left_at_the_end_have_ids_of_their_own() {
        let mut rows = ids();
        let cols = LineIds::new(initial_id(1, false, 0));
        let mut last_cols = LineIds::new(initial_id(1, false, 0));
        last_cols.delete_ids(&last_cols.ids_at(0, 2), ST);
        rows.delete_ids(&rows.ids_at(0, 2), ST);
        let end = AXIS_LEN - 2;
        for (l, others) in [(&rows, [&cols, &LineIds::new(initial_id(2, true, 0))]), (&last_cols, [&ids(), &LineIds::new(initial_id(2, true, 0))])] {
            for at in [end, end + 1] {
                let tail = l.id_at(at).expect("a line at the end");
                assert!(others.iter().all(|o| o.rank(tail).is_none()), "{tail:#x}");
                assert!(crate::sync_xform::le_ids(l.id_at(at - 1).expect("before"), tail), "{tail:#x}");
                assert_eq!(l.top_leased(), 0, "{tail:#x} is no leased id");
            }
        }
    }

    #[test]
    fn deleting_marks_the_lines_and_moves_the_rest_up() {
        let mut l = ids();
        l.delete_ids(&l.ids_at(2, 3), ST);
        assert_eq!(l.id_at(1), Some(id(1)));
        assert_eq!(l.id_at(2), Some(id(5)));
        assert_eq!(l.rank(id(3)), Some((2, false)));
        assert_eq!(l.rank(id(5)), Some((2, true)));
        // (The lines left at the end have ids of their own: a run of their own.)
        assert_eq!(l.run_count(), 4);
    }

    #[test]
    fn an_insert_goes_before_the_line_the_author_saw_after_it() {
        // The author put a line before row 2 (id 2); someone deleted row 2 first.
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)], ST);
        l.insert(Some(id(1)), 2, 100, 1, ST);
        // Row 2 is dead; the new line is in front of it, after row 1.
        assert_eq!(l.id_at(2), Some(100));
        assert_eq!(l.id_at(3), Some(id(3)));
        assert_eq!(l.rank(id(2)), Some((3, false)));
        // The other order: the insert first, then the delete.
        let mut m = ids();
        m.insert(Some(id(1)), 2, 100, 1, ST);
        m.delete_ids(&[(id(2), 1)], ST);
        assert_eq!(l, m);
    }

    #[test]
    fn an_insert_behind_a_deleted_line_goes_after_it() {
        // The author put a line before row 3 (id 3), so after row 2; row 2 is deleted.
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)], ST);
        l.insert(Some(id(2)), 2, 100, 1, ST);
        assert_eq!(l.rank(id(2)), Some((2, false)));
        assert_eq!(l.id_at(2), Some(100));
        let mut m = ids();
        m.insert(Some(id(2)), 3, 100, 1, ST);
        m.delete_ids(&[(id(2), 1)], ST);
        assert_eq!(l, m);
    }

    #[test]
    fn a_delete_does_not_take_a_line_put_in_the_middle_of_its_span() {
        let mut l = ids();
        let span = l.ids_at(1, 3);
        l.insert(Some(id(1)), 2, 100, 1, ST);
        l.delete_ids(&span, ST);
        assert_eq!(l.id_at(0), Some(id(0)));
        assert_eq!(l.id_at(1), Some(100));
        assert_eq!(l.id_at(2), Some(id(4)));
    }

    #[test]
    fn two_inserts_in_one_gap_stand_in_the_order_of_their_positions() {
        let mut l = ids();
        l.insert(Some(id(0)), 1, 100, 1, ST);
        // The second author saw the same gap; the ordering put it after the first.
        l.insert(Some(id(0)), 2, 200, 1, ST);
        assert_eq!((l.id_at(1), l.id_at(2), l.id_at(3)), (Some(100), Some(200), Some(id(1))));
    }

    #[test]
    fn many_edits_keep_a_few_runs() {
        let mut l = ids();
        for i in 0..1000u32 {
            l.insert(None, i + 1, 1_000 + u64::from(i), 1, ST);
        }
        l.delete_ids(&l.ids_at(0, 500), ST);
        assert!(l.run_count() < 10, "{}", l.run_count());
    }

    #[test]
    fn an_end_on_a_deleted_line_stays_off_a_line_put_in_after() {
        // Rows 1..=3 (ids 1..=3); row 3 is deleted, then a row is put in where it was.
        let mut l = ids();
        l.delete_ids(&[(id(3), 1)], me(1, 1));
        l.insert(Some(id(2)), 3, 100, 1, me(2, 2));
        assert_eq!(l.resolve(id(3), true), Some(2));
        // Someone who had not seen the delete put the row in: it is inside.
        let mut m = ids();
        m.delete_ids(&[(id(3), 1)], Stamp { by: 7, seen: 0, n: 1, rev: 1 });
        m.insert(Some(id(2)), 3, 100, 1, Stamp { by: 8, seen: 0, n: 1, rev: 2 });
        assert_eq!(m.resolve(id(3), true), Some(3));
        // The same author before the first edit was confirmed (it had not seen rev 1 yet).
        let mut p = ids();
        p.delete_ids(&[(id(3), 1)], me(1, 1));
        p.insert(Some(id(2)), 3, 100, 1, Stamp { by: 7, seen: 0, n: 2, rev: 2 });
        assert_eq!(p.resolve(id(3), true), Some(2));
    }

    #[test]
    fn two_overlapping_ranges_keep_a_row_put_in_where_both_lost_lines() {
        // Ranges 1..=5 and 4..=8; rows 4..=5 are deleted, then a row is put in at 4.
        let mut l = ids();
        l.delete_ids(&[(id(4), 2)], me(1, 1));
        l.insert(Some(id(3)), 4, 100, 1, me(2, 2));
        assert_eq!((l.resolve(id(1), false), l.resolve(id(5), true)), (Some(1), Some(3)));
        assert_eq!((l.resolve(id(4), false), l.resolve(id(8), true)), (Some(5), Some(7)));
    }

    #[test]
    fn a_line_deleted_twice_died_of_the_first_delete() {
        let mut l = ids();
        l.delete_ids(&[(id(3), 1)], me(1, 1));
        l.delete_ids(&[(id(2), 2)], me(2, 2));
        // Row 3 died first: the end on it passes row 2 (dead later) and goes to row 1.
        assert_eq!(l.resolve(id(3), true), Some(1));
        // The end on row 2 (died at 2): row 1.
        assert_eq!(l.resolve(id(2), true), Some(1));
        // A row put in after both, by someone who saw them: not taken.
        l.insert(Some(id(1)), 2, 100, 1, me(3, 3));
        assert_eq!((l.resolve(id(3), true), l.resolve(id(2), true)), (Some(1), Some(1)));
    }

    #[test]
    fn a_start_on_a_deleted_line_goes_to_the_next_line() {
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)], me(1, 1));
        l.insert(Some(id(1)), 2, 100, 1, me(2, 2));
        // The new row stands before the dead one: the start goes past it to row 3, now at 3.
        assert_eq!(l.resolve(id(2), false), Some(3));
    }

    #[test]
    fn edits_of_one_batch_keep_the_author_order() {
        // Row 2 deleted, a row put in where it was, then row 3 deleted: all in one batch (rev 1).
        let b = |n: u64| Stamp { by: 7, seen: 0, n, rev: 1 };
        let mut l = ids();
        l.delete_ids(&[(id(2), 1)], b(1));
        l.insert(Some(id(1)), 2, 100, 1, b(2));
        l.delete_ids(&[(id(3), 1)], b(3));
        // The end on row 3 passes row 2 (died before it) and stops on the new row (put in before
        // row 3 died), as it did while the edits were unconfirmed.
        assert_eq!(l.resolve(id(3), true), Some(2));
        let mut p = ids();
        p.delete_ids(&[(id(2), 1)], Stamp { rev: PENDING + 1, ..b(1) });
        p.insert(Some(id(1)), 2, 100, 1, Stamp { rev: PENDING + 2, ..b(2) });
        p.delete_ids(&[(id(3), 1)], Stamp { rev: PENDING + 3, ..b(3) });
        assert_eq!(p.resolve(id(3), true), Some(2));
    }

    #[test]
    fn a_long_run_of_unknown_ids_is_passed_in_one_step() {
        let mut l = ids();
        l.insert(Some(id(1)), 2, 1 << 63, 3, me(1, 1));
        // Four billion ids, none of them here but a few: done at once, not one id at a time (it
        // took seconds that way, and minutes with a few such runs).
        l.delete_ids(&[(1, u32::MAX), (id(4), 2), ((1 << 63) + 1, 1)], me(2, 2));
        assert_eq!((l.rank(id(4)), l.rank(id(5)), l.rank(id(6))), (Some((6, false)), Some((6, false)), Some((6, true))));
        assert_eq!(l.rank((1 << 63) + 1), Some((3, false)));
        assert_eq!(l.alive_runs()[..3], [(id(0), 2), (1 << 63, 1), ((1 << 63) + 2, 1)]);
        // Runs of ids out of order and overlapping each other do the same as one by one.
        let mut a = ids();
        let mut b = ids();
        a.delete_ids(&[(id(9), 3), (id(2), 4), (id(4), 2)], me(1, 1));
        for r in [(id(9), 3), (id(2), 4), (id(4), 2)] {
            b.delete_ids(&[r], me(1, 1));
        }
        assert_eq!(a, b);
    }

    #[test]
    fn the_lookups_give_what_walking_the_runs_gives() {
        // Walks the runs the plain way: (alive before, all before) for each run.
        fn walk(l: &LineIds, id: u64) -> Option<(u32, bool, u32)> {
            let (mut alive, mut all) = (0u32, 0u32);
            for r in &l.runs {
                if id >= r.id && id - r.id < u64::from(r.len) {
                    let off = (id - r.id) as u32;
                    return Some((if r.alive { alive + off } else { alive }, r.alive, all + off));
                }
                if r.alive {
                    alive += r.len;
                }
                all += r.len;
            }
            None
        }
        let mut l = ids();
        let mut seed = 7u64;
        let mut next = |m: u32| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) as u32) % m
        };
        let mut base = 1u64 << 40;
        for n in 1..400u64 {
            if next(2) == 0 {
                let (at, count) = (next(60), 1 + next(3));
                l.insert(l.id_at(at.saturating_sub(1)), at, base, count, me(n, n));
                base += 10;
            } else {
                let del = l.ids_at(next(60), 1 + next(3));
                l.delete_ids(&del, me(n, n));
            }
        }
        assert!(l.run_count() > 100, "the edits left many runs: {}", l.run_count());
        let back: LineIds = serde_json::from_str(&serde_json::to_string(&l).expect("save")).expect("load");
        assert_eq!(back, l);
        for list in [&l, &back] {
            let probes = list.runs.iter().flat_map(|r| [r.id, r.id + u64::from(r.len) - 1, r.id + u64::from(r.len)]);
            for id in probes.chain([0, u64::MAX, base + 5]) {
                let want = walk(list, id);
                assert_eq!(list.rank(id), want.map(|w| (w.0, w.1)), "rank of {id}");
                assert_eq!(list.full_pos(id), want.map(|w| w.2), "place of {id}");
                if let Some((pos, true, _)) = want {
                    assert_eq!(list.id_at(pos), Some(id), "id at {pos}");
                }
            }
        }
    }

    /// A packed list (deletes again included) reads back as it was, lookups and all.
    #[test]
    fn a_list_packs_and_unpacks_to_itself() {
        let mut l = ids();
        l.delete_ids(&[(id(2), 2)], me(1, 1));
        l.delete_ids(&[(id(3), 1)], Stamp { by: 8, seen: 0, n: 1, rev: 2 });
        let back = LineIds::unpack(&l.pack()).expect("load");
        assert_eq!(back, l);
        assert_eq!(back.idx.all, l.idx.all);
        // Through the meta's JSON too, and a fresh list.
        assert_eq!(serde_json::from_str::<LineIds>(&serde_json::to_string(&l).expect("save")).expect("load"), l);
        assert_eq!(LineIds::unpack(&LineIds::new(9).pack()).expect("load"), LineIds::new(9));
    }

    /// The form saved before (runs as JSON) and broken text are turned down, not misread.
    #[test]
    fn a_list_in_another_form_is_turned_down() {
        let mut l = ids();
        l.delete_ids(&[(id(2), 2)], me(1, 1));
        assert!(serde_json::from_str::<LineIds>(r#"{"runs":[],"tail":5}"#).is_err());
        let p = l.pack();
        let bytes = crate::io::base64_decode(&p).expect("base64");
        for cut in 0..bytes.len() {
            assert!(LineIds::unpack(&crate::io::base64_encode(&bytes[..cut])).is_err(), "cut at {cut}");
        }
        let mut more = bytes.clone();
        more.push(0);
        assert!(LineIds::unpack(&crate::io::base64_encode(&more)).is_err());
        let mut other = bytes;
        other[0] = 9;
        assert!(LineIds::unpack(&crate::io::base64_encode(&other)).is_err());
    }

    /// A saved list whose runs share ids, or run past the last id, is turned down (a lookup by id
    /// would find either run; the sums past the end would wrap).
    #[test]
    fn a_list_whose_runs_share_ids_is_turned_down() {
        let run = |id: u64, len: u32| Run { id, len, alive: true, ins: Stamp::default(), death: Stamp::default(), also: Vec::new() };
        let packed = |runs: Vec<Run>| LineIds { runs, tail: 0, idx: Index::default() }.pack();
        assert!(LineIds::unpack(&packed(vec![run(10, 5), run(20, 3)])).is_ok());
        assert!(LineIds::unpack(&packed(vec![run(10, 5), run(12, 3)])).is_err());
        assert!(LineIds::unpack(&packed(vec![run(20, 3), run(10, 11)])).is_err());
        assert!(LineIds::unpack(&packed(vec![run(10, 5), run(10, 5)])).is_err());
        assert!(LineIds::unpack(&packed(vec![run(u64::MAX - 1, 5)])).is_err());
    }

    /// The history the gc tests replay: who edited, having seen what, in server order.
    struct Hist {
        rng: u64,
        /// The list as it was after each server order (index = rev).
        at: Vec<LineIds>,
        n: [u64; 4],
        next: u64,
    }
    impl Hist {
        fn new(seed: u64) -> Self {
            Hist { rng: seed, at: vec![ids()], n: [0; 4], next: 1_000_000 }
        }
        fn below(&mut self, k: u64) -> u64 {
            self.rng ^= self.rng << 13;
            self.rng ^= self.rng >> 7;
            self.rng ^= self.rng << 17;
            self.rng % k
        }
        /// One more edit by someone who had seen `seen` or later (and at most 6 behind), done to
        /// each of `lists` (the same lines alive in all).
        fn edit(&mut self, lists: &mut [&mut LineIds], seen_from: u64) {
            let rev = self.at.len() as u64;
            let low = seen_from.max(rev.saturating_sub(7));
            let seen = low + self.below(rev - low);
            let by = 1 + self.below(3);
            self.n[by as usize] += 1;
            let st = Stamp { by, seen, n: self.n[by as usize], rev };
            let (p, ins, count) = (self.below(20) as u32, self.below(5) < 3, 1 + self.below(3) as u32);
            let view = &self.at[seen as usize];
            if ins {
                let after = if p > 0 { view.id_at(p - 1) } else { None };
                // Where the ordering puts it: behind `after`, wherever that is now.
                let pos = after.map_or(0, |a| lists[0].resolve(a, true).expect("known") + 1) as u32;
                let base = self.next;
                self.next += 10;
                for l in lists.iter_mut() {
                    l.insert(after, pos, base, count, st);
                }
            } else {
                let del = view.ids_at(p, count);
                for l in lists.iter_mut() {
                    l.delete_ids(&del, st);
                }
            }
            self.at.push(lists[0].clone());
        }
    }

    /// Every id the history ever had (alive or dead), for anchors.
    fn all_ids(h: &Hist) -> Vec<u64> {
        let mut v: Vec<u64> = h.at.iter().flat_map(|l| l.runs.iter().flat_map(|r| r.id..r.id + u64::from(r.len.min(25)))).collect();
        v.sort_unstable();
        v.dedup();
        v
    }

    #[test]
    fn gc_resolves_as_before_for_edits_that_saw_the_floor() {
        let mut shrank = 0;
        for seed in 1..=300u64 {
            let mut h = Hist::new(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
            let mut a = ids();
            for _ in 0..40 {
                h.edit(&mut [&mut a], 0);
            }
            let ends: Vec<(u64, bool)> = all_ids(&h).into_iter().flat_map(|id| [(id, true), (id, false)]).collect();
            let mut b = a.clone();
            let mut moved = ends.clone();
            for round in 0..3 {
                let floor = h.at.len() as u64 - 1 - h.below(8);
                let pin = h.below(1 << 20);
                let now = b.gc(floor, &|id, _| id % 7 == pin % 7, &moved.iter().map(|e| (e.0, e.1)).collect::<Vec<_>>());
                for (m, id) in moved.iter_mut().zip(now) {
                    m.0 = id;
                }
                for _ in 0..15 {
                    h.edit(&mut [&mut a, &mut b], floor);
                    assert_eq!(a.alive_runs(), b.alive_runs(), "seed {seed} round {round}");
                    for (e, m) in ends.iter().zip(&moved) {
                        assert_eq!(a.resolve(e.0, e.1), b.resolve(m.0, m.1), "seed {seed} round {round} end {e:?} -> {m:?}");
                    }
                }
            }
            assert!(b.run_count() <= a.run_count(), "seed {seed}");
            shrank += usize::from(b.run_count() < a.run_count());
        }
        assert!(shrank > 200, "{shrank}");
    }

    #[test]
    fn gc_is_not_safe_for_an_edit_that_had_not_seen_the_floor() {
        // Row 3 dies at rev 1; an end on it stands on row 2.
        let mut a = ids();
        a.delete_ids(&[(id(3), 1)], me(1, 1));
        let mut b = a.clone();
        let moved = b.gc(1, &|_, _| false, &[(id(3), true)]);
        assert_eq!(moved, vec![id(2)]);
        assert_eq!(b.run_count(), a.run_count() - 1);
        // A line put in behind row 2 by someone who had seen row 3 die: both ends stay on row 2.
        let saw = Stamp { by: 8, seen: 1, n: 1, rev: 2 };
        let (mut a1, mut b1) = (a.clone(), b.clone());
        a1.insert(Some(id(2)), 3, 100, 1, saw);
        b1.insert(Some(id(2)), 3, 100, 1, saw);
        assert_eq!(a1.resolve(id(3), true), b1.resolve(id(2), true));
        // The same by someone who had not: the end that kept row 3 goes onto the new line.
        let blind = Stamp { seen: 0, ..saw };
        a.insert(Some(id(2)), 3, 100, 1, blind);
        b.insert(Some(id(2)), 3, 100, 1, blind);
        assert_eq!(a.resolve(id(3), true), Some(3));
        assert_eq!(b.resolve(id(2), true), Some(2));
    }
}
