//! Ids and keys past 2^53 as they travel: written as decimal text, so JavaScript (the page's
//! wasm bridge, the room server's `JSON.parse`) cannot round them. Line ids (`1 << 62 | …`,
//! `1 << 63 | …`) and the keys of the objects a document starts with (`… | 1 << 63`) are such
//! numbers. Read back from text or from a whole number (one up to 2^53 is exact either way).

use serde::de::{self, Deserializer, Visitor};
use serde::{Deserialize, Serialize, Serializer};

/// An id as it travels (see the module).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WireId(pub u64);

impl Serialize for WireId {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for WireId {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl Visitor<'_> for V {
            type Value = WireId;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("an id as decimal text or a whole number")
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> Result<WireId, E> {
                Ok(WireId(v))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> Result<WireId, E> {
                u64::try_from(v).map(WireId).map_err(|_| E::custom("a negative id"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> Result<WireId, E> {
                // (Digits only: no sign, space or exponent.)
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_digit()) {
                    return Err(E::custom("an id that is not decimal digits"));
                }
                v.parse().map(WireId).map_err(|_| E::custom("an id past 64 bits"))
            }
        }
        d.deserialize_any(V)
    }
}

/// `#[serde(with = "crate::sync_wire::id")]` on a `u64`.
pub(crate) mod id {
    use super::*;
    pub fn serialize<S: Serializer>(v: &u64, s: S) -> Result<S::Ok, S::Error> {
        WireId(*v).serialize(s)
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
        WireId::deserialize(d).map(|x| x.0)
    }
}

/// On a `Vec<u64>`.
pub(crate) mod ids {
    use super::*;
    pub fn serialize<S: Serializer>(v: &[u64], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter().map(|x| WireId(*x)))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
        Ok(Vec::<WireId>::deserialize(d)?.into_iter().map(|x| x.0).collect())
    }
}

/// On a `Vec<(u64, u32)>` (an id and a count or a size).
pub(crate) mod id_pairs {
    use super::*;
    pub fn serialize<S: Serializer>(v: &[(u64, u32)], s: S) -> Result<S::Ok, S::Error> {
        s.collect_seq(v.iter().map(|(a, b)| (WireId(*a), *b)))
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<(u64, u32)>, D::Error> {
        Ok(Vec::<(WireId, u32)>::deserialize(d)?.into_iter().map(|(a, b)| (a.0, b)).collect())
    }
}

/// What a trip through JavaScript does to JSON: every number becomes a double (`JSON.parse`,
/// or the page's bridge), and comes back as the whole number nearest to it (the tests' room
/// sends everything through it).
#[cfg(test)]
pub(crate) fn through_js(v: serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match v {
        J::Number(n) => match n.as_f64() {
            Some(f) if f.fract() == 0.0 && (0.0..1.8e19).contains(&f) => J::from(f as u64),
            _ => J::Number(n),
        },
        J::Array(a) => J::Array(a.into_iter().map(through_js).collect()),
        J::Object(o) => J::Object(o.into_iter().map(|(k, x)| (k, through_js(x))).collect()),
        x => x,
    }
}

/// `x` sent through JavaScript and read back.
#[cfg(test)]
pub(crate) fn trip_js<T: Serialize + serde::de::DeserializeOwned>(x: &T) -> T {
    let text = serde_json::to_string(&through_js(serde_json::to_value(x).expect("to JSON"))).expect("text");
    serde_json::from_str(&text).expect("read back after JavaScript")
}

#[cfg(test)]
mod tests {
    use crate::sync::{LineRef, Op};
    use crate::sync_ids::initial_id;
    use crate::sync_obj::{ObjEdit, ObjKind, initial_key};
    fn trip(op: &Op) -> Op {
        super::trip_js(op)
    }

    #[test]
    fn ids_past_2_pow_53_cross_javascript_unchanged() {
        let leased = (1u64 << 63) | (7 << 22);
        let first = initial_id(3, true, 5);
        assert_ne!(first as f64 as u64, first, "the id is one a double rounds");
        let insert = Op::Lines {
            s: 3,
            rows: true,
            at: 5,
            count: 2,
            insert: true,
            holes: vec![],
            ids: LineRef { base: leased, before: first, after: initial_id(3, true, 4), del: vec![], by: 7 << 22, seen: 12, n: 30 },
        };
        assert_eq!(trip(&insert), insert);
        let delete = Op::Lines {
            s: 3,
            rows: false,
            at: 1,
            count: 3,
            insert: false,
            holes: vec![],
            ids: LineRef { del: vec![(initial_id(3, false, 1), 2), (leased + 5, 1)], by: 7 << 22, seen: 12, n: 31, ..LineRef::default() },
        };
        assert_eq!(trip(&delete), delete);
        let ends = vec![first, leased + 1, initial_id(3, false, 0), 0];
        let put = Op::Obj {
            s: 3,
            kind: ObjKind::Chart,
            key: initial_key(3, ObjKind::Chart, 0),
            edit: ObjEdit::Put { item: serde_json::json!({"id": 5}), props: None, ends, sizes: vec![(first, 1_101_004_800), (leased + 1, 7)] },
        };
        assert_eq!(trip(&put), put);
    }

    /// Ids read back from text or from whole numbers; nothing else.
    #[test]
    fn an_id_reads_from_text_or_a_whole_number() {
        let read = |t: &str| serde_json::from_str::<super::WireId>(t).map(|x| x.0);
        assert_eq!(read("\"13835058055282163712\"").unwrap(), 13_835_058_055_282_163_712);
        assert_eq!(read("42").unwrap(), 42);
        for bad in ["-1", "1.5", "\"\"", "\"-1\"", "\"1e3\"", "\" 1\"", "\"18446744073709551616\"", "null", "[]"] {
            assert!(read(bad).is_err(), "{bad}");
        }
        assert_eq!(serde_json::to_string(&super::WireId(u64::MAX)).unwrap(), "\"18446744073709551615\"");
    }
}
