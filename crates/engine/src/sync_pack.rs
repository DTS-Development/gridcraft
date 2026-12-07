//! The short texts a saved copy's meta carries its lists in: numbers of 7 bits a byte, most of
//! them told as the difference from the one before, then base64. Each list is turned down whole
//! when it is anything but what [`Ids`], [`Recs`] or [`Texts`] wrote (cut short, more after it, an unknown
//! form or flag).

use std::collections::HashMap;

use serde_json::Value as Json;

use crate::sync::SheetId;
use crate::sync_anchor::{Part, Rec, Slot};
use crate::sync_obj::{ObjKind, initial_key};

pub(crate) fn put_var(out: &mut Vec<u8>, mut x: u64) {
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

/// A difference that may go either way, small either way.
pub(crate) fn put_diff(out: &mut Vec<u8>, a: u64, b: u64) {
    let d = a.wrapping_sub(b) as i64;
    put_var(out, ((d << 1) ^ (d >> 63)) as u64);
}

/// Reads the packed form back, refusing anything that is not one.
pub(crate) struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    pub(crate) fn new(bytes: &'a [u8]) -> Self {
        Reader(bytes)
    }
    pub(crate) fn byte(&mut self) -> Result<u8, String> {
        let (&b, rest) = self.0.split_first().ok_or("packed: cut short")?;
        self.0 = rest;
        Ok(b)
    }
    pub(crate) fn var(&mut self) -> Result<u64, String> {
        let mut x = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            x |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(x);
            }
        }
        Err("packed: a number too long".into())
    }
    pub(crate) fn diff(&mut self, b: u64) -> Result<u64, String> {
        let z = self.var()?;
        let d = ((z >> 1) as i64) ^ -((z & 1) as i64);
        Ok(b.wrapping_add(d as u64))
    }
    /// `n` things to read, each a byte at least: a count above what is left is no list.
    pub(crate) fn room(&self, n: u64) -> Result<usize, String> {
        if n > self.0.len() as u64 { Err("packed: cut short".into()) } else { Ok(n as usize) }
    }
    fn bytes(&mut self, n: u64) -> Result<&'a [u8], String> {
        let n = self.room(n)?;
        let (b, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(b)
    }
    pub(crate) fn done(&self) -> bool {
        self.0.is_empty()
    }
}

/// The form byte each list starts with.
const FORM: u8 = 1;

fn start(text: &str, what: &str) -> Result<Vec<u8>, String> {
    let b = crate::io::base64_decode(text).ok_or_else(|| format!("{what}: not base64"))?;
    if b.first() != Some(&FORM) {
        return Err(format!("{what}: an unknown form"));
    }
    Ok(b)
}

fn end(rd: &Reader, what: &str) -> Result<(), String> {
    if rd.done() { Ok(()) } else { Err(format!("{what}: more after the list")) }
}

/// The keys a list's objects start with ([`initial_key`], a hash of the sheet, kind and place):
/// told by their place, a byte or so, rather than as the 64-bit hash they are. The places looked
/// for are `0..upto` (a key found nowhere there is told whole, as any other).
pub struct Start {
    sheet: SheetId,
    kind: ObjKind,
    find: HashMap<u64, u64>,
}

impl Start {
    pub fn new(sheet: SheetId, kind: ObjKind, upto: usize) -> Self {
        Start { sheet, kind, find: (0..upto).map(|i| (initial_key(sheet, kind, i), i as u64)).collect() }
    }
    fn key(&self, i: u64) -> Result<u64, String> {
        usize::try_from(i).map(|i| initial_key(self.sheet, self.kind, i)).map_err(|_| "packed: a place out of range".into())
    }
}

/// The last place and the last other key told (each key is told from the one of its kind).
#[derive(Default)]
struct LastKey(u64, u64);

/// A key: its place (low bit 1) or the key itself (low bit 0), as the difference from the last
/// of its kind (as a number of up to 65 bits).
fn put_key(out: &mut Vec<u8>, k: u64, last: &mut LastKey, start: Option<&Start>) {
    let (tag, d) = match start.and_then(|s| s.find.get(&k)) {
        Some(&i) => (1, i.wrapping_sub(std::mem::replace(&mut last.0, i)) as i64),
        None => (0, k.wrapping_sub(std::mem::replace(&mut last.1, k)) as i64),
    };
    let mut x = u128::from(((d << 1) ^ (d >> 63)) as u64) << 1 | tag;
    while x >= 0x80 {
        out.push((x as u8) | 0x80);
        x >>= 7;
    }
    out.push(x as u8);
}

fn read_key(rd: &mut Reader, last: &mut LastKey, start: Option<&Start>) -> Result<u64, String> {
    let mut x = 0u128;
    for shift in (0..70).step_by(7) {
        let b = rd.byte()?;
        x |= u128::from(b & 0x7f) << shift;
        if b < 0x80 {
            if x >> 65 != 0 {
                break;
            }
            let z = (x >> 1) as u64;
            let d = (((z >> 1) as i64) ^ -((z & 1) as i64)) as u64;
            if x & 1 == 0 {
                last.1 = last.1.wrapping_add(d);
                return Ok(last.1);
            }
            let s = start.ok_or("packed: a starting key where there are none")?;
            last.0 = last.0.wrapping_add(d);
            return s.key(last.0);
        }
    }
    Err("packed: a key too long".into())
}

/// A list of ids (object keys, object ids, the order of a list): each told from the one before
/// of its kind, so keys handed out one after another, and the starting keys in their order, take
/// a byte each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ids(pub Vec<u64>);

impl Ids {
    pub fn pack(&self, st: Option<&Start>) -> String {
        let mut out = vec![FORM];
        put_var(&mut out, self.0.len() as u64);
        let mut last = LastKey::default();
        for &x in &self.0 {
            put_key(&mut out, x, &mut last, st);
        }
        crate::io::base64_encode(&out)
    }

    pub fn unpack(text: &str, st: Option<&Start>) -> Result<Self, String> {
        let b = start(text, "ids")?;
        let mut rd = Reader::new(&b[1..]);
        let n = rd.var()?;
        let mut v = Vec::with_capacity(rd.room(n)?);
        let mut last = LastKey::default();
        for _ in 0..n {
            v.push(read_key(&mut rd, &mut last, st)?);
        }
        end(&rd, "ids")?;
        Ok(Ids(v))
    }
}

/// A JSON value (a hidden object) told shortly: a tag byte, then numbers of 7 bits a byte, texts
/// by length, and the names of fields once each per list (after that by their number).
fn put_json(out: &mut Vec<u8>, v: &Json, names: &mut Vec<String>) {
    match v {
        Json::Null => out.push(0),
        Json::Bool(b) => out.push(1 + u8::from(*b)),
        Json::Number(n) => {
            if let Some(u) = n.as_u64() {
                out.push(3);
                put_var(out, u);
            } else if let Some(i) = n.as_i64() {
                out.push(4);
                put_var(out, !(i as u64));
            } else {
                out.push(5);
                out.extend_from_slice(&n.as_f64().unwrap_or(0.0).to_bits().to_le_bytes());
            }
        }
        Json::String(t) => {
            out.push(6);
            put_text(out, t);
        }
        Json::Array(a) => {
            out.push(7);
            put_var(out, a.len() as u64);
            for x in a {
                put_json(out, x, names);
            }
        }
        Json::Object(o) => {
            out.push(8);
            put_var(out, o.len() as u64);
            for (k, x) in o {
                match names.iter().position(|n| n == k) {
                    Some(i) => put_var(out, i as u64),
                    None => {
                        put_var(out, names.len() as u64);
                        put_text(out, k);
                        names.push(k.clone());
                    }
                }
                put_json(out, x, names);
            }
        }
    }
}

fn put_text(out: &mut Vec<u8>, t: &str) {
    put_var(out, t.len() as u64);
    out.extend_from_slice(t.as_bytes());
}

fn read_text(rd: &mut Reader) -> Result<String, String> {
    let len = rd.var()?;
    std::str::from_utf8(rd.bytes(len)?).map(str::to_string).map_err(|_| "packed: a text not UTF-8".into())
}

/// The longest field name of a packed value (the fields of an object item are short words).
const MAX_NAME: usize = 64;

fn read_json(rd: &mut Reader, names: &mut Vec<String>, depth: u32) -> Result<Json, String> {
    if depth > 64 {
        return Err("packed: a value too deep".into());
    }
    Ok(match rd.byte()? {
        0 => Json::Null,
        1 => Json::Bool(false),
        2 => Json::Bool(true),
        3 => Json::from(rd.var()?),
        4 => Json::from(!rd.var()? as i64),
        5 => {
            let b = rd.bytes(8)?;
            let f = f64::from_bits(u64::from_le_bytes(b.try_into().map_err(|_| "packed: cut short")?));
            Json::Number(serde_json::Number::from_f64(f).ok_or("packed: a number that is none")?)
        }
        6 => Json::String(read_text(rd)?),
        7 => {
            let n = rd.var()?;
            let mut a = Vec::with_capacity(rd.room(n)?);
            for _ in 0..n {
                a.push(read_json(rd, names, depth + 1)?);
            }
            Json::Array(a)
        }
        8 => {
            let n = rd.var()?;
            let mut o = serde_json::Map::new();
            for _ in 0..rd.room(n)? {
                let i = rd.var()?;
                let k = if i == names.len() as u64 {
                    let k = read_text(rd)?;
                    // (A name is copied each time an object names it again: a long one would let a
                    // short list fill memory.)
                    if k.len() > MAX_NAME {
                        return Err("packed: a field name too long".into());
                    }
                    names.push(k.clone());
                    k
                } else {
                    names.get(i as usize).cloned().ok_or("packed: an unknown field name")?
                };
                let x = read_json(rd, names, depth + 1)?;
                o.insert(k, x);
            }
            Json::Object(o)
        }
        _ => return Err("packed: an unknown value".into()),
    })
}

/// The anchors of one list's objects, by key (told as in [`Ids`], the starting keys first in their
/// order; the list comes back in that order), a flag byte (hidden,
/// floating, sized by cells, has series), the ranges, then what the flags say. A range's start ids
/// are told from the last range's and its end ids from its start, so a merge takes about ten bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recs(pub Vec<(u64, Rec)>);

/// The ids the last range read stood on (rows start, columns start).
#[derive(Default)]
struct Last(u64, u64);

fn put_part(out: &mut Vec<u8>, p: &Part, last: &mut Last) {
    put_diff(out, p[0][0], last.0);
    put_diff(out, p[0][1], p[0][0]);
    put_diff(out, p[1][0], last.1);
    put_diff(out, p[1][1], p[1][0]);
    *last = Last(p[0][0], p[1][0]);
}

fn read_part(rd: &mut Reader, last: &mut Last) -> Result<Part, String> {
    let r0 = rd.diff(last.0)?;
    let r1 = rd.diff(r0)?;
    let c0 = rd.diff(last.1)?;
    let c1 = rd.diff(c0)?;
    *last = Last(r0, c0);
    Ok([[r0, r1], [c0, c1]])
}

impl Recs {
    pub fn pack(&self, st: Option<&Start>) -> String {
        let mut out = vec![FORM];
        put_var(&mut out, self.0.len() as u64);
        let mut all: Vec<&(u64, Rec)> = self.0.iter().collect();
        all.sort_by_key(|(k, _)| st.and_then(|s| s.find.get(k)).map_or((1, *k), |i| (0, *i)));
        let (mut key, mut last, mut names) = (LastKey::default(), Last::default(), Vec::new());
        for (k, r) in all {
            put_key(&mut out, *k, &mut key, st);
            let flags = u8::from(r.hidden.is_some())
                | u8::from(r.float.is_some()) << 1
                | u8::from(r.float.is_some_and(|f| f.2)) << 2
                | u8::from(!r.series.is_empty()) << 3;
            out.push(flags);
            put_var(&mut out, r.parts.len() as u64);
            for p in &r.parts {
                put_part(&mut out, p, &mut last);
            }
            if let Some((x, y, _)) = r.float {
                out.extend_from_slice(&x.to_bits().to_le_bytes());
                out.extend_from_slice(&y.to_bits().to_le_bytes());
            }
            if let Some(h) = &r.hidden {
                put_json(&mut out, h, &mut names);
            }
            if !r.series.is_empty() {
                put_var(&mut out, r.series.len() as u64);
                for sl in &r.series {
                    put_var(&mut out, sl.series as u64);
                    put_var(&mut out, sl.field as u64);
                    put_part(&mut out, &sl.part, &mut last);
                    put_var(&mut out, sl.meta);
                }
            }
        }
        crate::io::base64_encode(&out)
    }

    pub fn unpack(text: &str, st: Option<&Start>) -> Result<Self, String> {
        let b = start(text, "anchors")?;
        let mut rd = Reader::new(&b[1..]);
        let n = rd.var()?;
        let mut v = Vec::with_capacity(rd.room(n)?);
        let (mut key, mut last, mut names) = (LastKey::default(), Last::default(), Vec::new());
        let f32_at = |rd: &mut Reader| -> Result<f32, String> {
            let b = rd.bytes(4)?;
            Ok(f32::from_bits(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        };
        for _ in 0..n {
            let k = read_key(&mut rd, &mut key, st)?;
            let flags = rd.byte()?;
            if flags >> 4 != 0 || (flags & 6 == 4) {
                return Err("anchors: an unknown flag".into());
            }
            let np = rd.var()?;
            let mut parts = Vec::with_capacity(rd.room(np)?);
            for _ in 0..np {
                parts.push(read_part(&mut rd, &mut last)?);
            }
            let float = if flags & 2 != 0 { Some((f32_at(&mut rd)?, f32_at(&mut rd)?, flags & 4 != 0)) } else { None };
            let hidden = if flags & 1 != 0 { Some(read_json(&mut rd, &mut names, 0)?) } else { None };
            let mut series = Vec::new();
            if flags & 8 != 0 {
                let ns = rd.var()?;
                for _ in 0..rd.room(ns)? {
                    let series_i = usize::try_from(rd.var()?).map_err(|_| "anchors: a series out of range")?;
                    let field = usize::try_from(rd.var()?).map_err(|_| "anchors: a field out of range")?;
                    let part = read_part(&mut rd, &mut last)?;
                    series.push(Slot { series: series_i, field, part, meta: rd.var()? });
                }
            }
            v.push((k, Rec { parts, hidden, float, series }));
        }
        end(&rd, "anchors")?;
        Ok(Recs(v))
    }
}

/// Texts (the stacking keys of a list, in its order, so each shares a start with the one before):
/// how many bytes of the one before it starts with, then the rest, its length and its bytes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Texts(pub Vec<String>);

impl Texts {
    pub fn pack(&self) -> String {
        let mut out = vec![FORM];
        put_var(&mut out, self.0.len() as u64);
        let mut last: &[u8] = &[];
        for t in &self.0 {
            let t = t.as_bytes();
            let same = last.iter().zip(t).take_while(|(a, b)| a == b).count();
            put_var(&mut out, same as u64);
            put_var(&mut out, (t.len() - same) as u64);
            out.extend_from_slice(&t[same..]);
            last = t;
        }
        crate::io::base64_encode(&out)
    }

    pub fn unpack(text: &str) -> Result<Self, String> {
        let b = start(text, "texts")?;
        let mut rd = Reader::new(&b[1..]);
        let n = rd.var()?;
        let mut v: Vec<String> = Vec::with_capacity(rd.room(n)?);
        let mut last: Vec<u8> = Vec::new();
        for _ in 0..n {
            let same = rd.var()?;
            if same > last.len() as u64 {
                return Err("texts: more of the one before than it has".into());
            }
            last.truncate(same as usize);
            let len = rd.var()?;
            // (The texts are stacking keys: each copies what it shares with the one before, so
            // their length is what keeps a short list from filling memory.)
            if same.saturating_add(len) > crate::sync_frac::MAX_LEN as u64 {
                return Err("texts: one longer than a key".into());
            }
            last.extend_from_slice(rd.bytes(len)?);
            v.push(String::from_utf8(last.clone()).map_err(|_| "texts: not UTF-8")?);
        }
        end(&rd, "texts")?;
        Ok(Texts(v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn cuts(p: &str, ok: impl Fn(&str) -> bool) {
        let bytes = crate::io::base64_decode(p).expect("base64");
        for cut in 1..bytes.len() {
            assert!(!ok(&crate::io::base64_encode(&bytes[..cut])), "cut at {cut}");
        }
        let mut more = bytes.clone();
        more.push(0);
        assert!(!ok(&crate::io::base64_encode(&more)), "a byte more");
        let mut other = bytes;
        other[0] = 9;
        assert!(!ok(&crate::io::base64_encode(&other)), "another form");
        assert!(!ok("[1,2]"), "not base64");
    }

    #[test]
    fn stacking_keys_pack_and_unpack_to_themselves() {
        let keys = Texts(vec!["0001i".into(), "0001ii".into(), "0002i".into(), "0002".into(), String::new(), "Zz~한".into()]);
        for list in [keys.clone(), Texts::default()] {
            assert_eq!(Texts::unpack(&list.pack()), Ok(list.clone()));
        }
        cuts(&keys.pack(), |t| Texts::unpack(t).is_ok());
        // More of the one before than it has.
        let b = vec![FORM, 2, 0, 1, b'a', 2, 0];
        assert!(Texts::unpack(&crate::io::base64_encode(&b)).is_err());
    }

    #[test]
    fn the_lists_of_a_meta_pack_and_unpack_to_themselves() {
        let key = |i: usize| initial_key(1, ObjKind::Merge, i);
        let st = Start::new(1, ObjKind::Merge, 8);
        let read = Start::new(1, ObjKind::Merge, 0);
        // Leased keys, starting keys (the ninth is past what is looked for: told whole) and any.
        let ids = Ids(vec![key(0), key(1), 70_001, 70_002, key(5), key(2), 70_003, key(9), 1 << 63 | 5, 3, 0, u64::MAX]);
        for list in [ids.clone(), Ids::default()] {
            assert_eq!(Ids::unpack(&list.pack(Some(&st)), Some(&read)), Ok(list.clone()));
            assert_eq!(Ids::unpack(&list.pack(None), None), Ok(list.clone()));
        }
        assert!(ids.pack(Some(&st)).len() < ids.pack(None).len(), "the starting keys are told short");
        assert!(Ids::unpack(&ids.pack(Some(&st)), None).is_err(), "starting keys and none to work them out");
        cuts(&ids.pack(Some(&st)), |t| Ids::unpack(t, Some(&read)).is_ok());

        let at = |r: u64, c: u64| -> Part { [[(1 << 62) | r, (1 << 62) | (r + 1)], [(1 << 62) | (1 << 21) | c, (1 << 62) | (1 << 21) | c]] };
        let plain = |parts| Rec { parts, hidden: None, float: None, series: vec![] };
        // In the order they come back: starting keys by place, then the others by key.
        let recs = Recs(vec![
            (key(0), plain(vec![at(7, 7)])),
            (key(3), Rec {
                parts: vec![at(7, 7)],
                hidden: None,
                float: Some((1.0, 2.0, false)),
                series: vec![Slot { series: 0, field: 1, part: at(2, 3), meta: 5 | 2 << 8 }, Slot { series: 2, field: 0, part: at(0, 0), meta: 0 }],
            }),
            (2, Rec { hidden: Some(json!({"start": {"col": 0, "row": 7}, "end": {"col": 1, "row": 7}, "name": 1.0})), ..plain(vec![]) }),
            (70_010, plain(vec![at(3, 2)])),
            (70_011, Rec { parts: vec![at(1, 9), at(40, 0)], hidden: Some(json!({"name": "c", "v": [1, -2, 0.5, u64::MAX, i64::MIN, null, true, false, "한", {"name": [], "o": {}}]})), float: Some((0.25, -3.5, true)), series: vec![] }),
            (1 << 63 | 4, plain(vec![[[u64::MAX, 0], [5, 1 << 63]]])),
        ]);
        assert_eq!(Recs::unpack(&recs.pack(Some(&st)), Some(&read)), Ok(recs.clone()));
        let mut back = recs.0.clone();
        back.reverse();
        assert_eq!(Recs::unpack(&Recs(back).pack(Some(&st)), Some(&read)), Ok(recs.clone()), "packed in the same order");
        cuts(&recs.pack(Some(&st)), |t| Recs::unpack(t, Some(&read)).is_ok());
    }

    /// A short list does not unpack into a large one (security review C1): a long first text and
    /// then texts that copy all of it, or a long field name named by many objects.
    #[test]
    fn a_short_list_does_not_unpack_into_a_large_one() {
        let longest = "1".repeat(crate::sync_frac::MAX_LEN);
        assert!(Texts::unpack(&Texts(vec![longest.clone(), longest.clone()]).pack()).is_ok());
        let mut b = vec![FORM];
        put_var(&mut b, 1001);
        put_var(&mut b, 0);
        put_var(&mut b, 1000);
        b.extend(std::iter::repeat_n(b'1', 1000));
        for _ in 0..1000 {
            put_var(&mut b, 1000);
            put_var(&mut b, 0);
        }
        assert!(Texts::unpack(&crate::io::base64_encode(&b)).is_err(), "texts longer than a key");

        let read = Start::new(1, ObjKind::Merge, 0);
        let rec = |name: &str| Rec { parts: vec![], hidden: Some(json!([{ name: null }, { name: null }])), float: None, series: vec![] };
        let ok = |name: &str| Recs::unpack(&Recs(vec![(70_001, rec(name))]).pack(None), Some(&read)).is_ok();
        assert!(ok(&"n".repeat(MAX_NAME)));
        assert!(!ok(&"n".repeat(MAX_NAME + 1)), "a field name too long");
    }
}
