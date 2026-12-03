//! Copied from deckcraft `sim_frac` (the same keys and rules), for the stacking order of a sheet's
//! charts, pictures and shapes.
//!
//! Fractional order keys for simultaneous editing: strings that sort between any two others, so
//! putting a shape between two neighbours changes only that shape's key. Keys are digit strings
//! (`0-9a-z`, read as a fraction 0.d1d2…) that never end in `0`; plain byte order is key order.

const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
const BASE: usize = 36;

fn val(b: u8) -> usize {
    DIGITS.iter().position(|d| *d == b).unwrap_or(0)
}

/// The longest key an editor takes (longer ones are dropped: the same on every version).
pub const MAX_LEN: usize = 64;
/// A list whose keys grew past this has its long run spread again (see `Idx::assign`), well
/// before [`MAX_LEN`]: an editor without that still has room to put keys next to them.
pub const RESPREAD_AT: usize = 32;
/// Keys up to this long bound the run that is spread again.
pub const SHORT: usize = 16;

/// Whether `k` is a key this module could have made.
pub fn is_key(k: &str) -> bool {
    !k.is_empty() && k.len() <= MAX_LEN && k.bytes().all(|b| DIGITS.contains(&b)) && !k.ends_with('0')
}

/// The key of the `i`-th item (from 0) of a list loaded without keys: the same on every editor
/// that reads the same file.
pub fn initial(i: usize) -> String {
    let mut n = i + 1;
    let mut d = [b'0'; 4];
    for slot in d.iter_mut().rev() {
        *slot = DIGITS[n % BASE];
        n /= BASE;
    }
    // A fixed width keeps byte order the same as list order; the last digit is never 0.
    let mut s = String::from_utf8_lossy(&d).to_string();
    s.push('i');
    s
}

/// A key strictly between `a` (none: before everything) and `b` (none: after everything). `a < b`
/// when both are given.
pub fn between(a: Option<&str>, b: Option<&str>) -> String {
    mid(a.unwrap_or(""), b)
}

fn mid(a: &str, b: Option<&str>) -> String {
    if let Some(b) = b {
        // Share the common prefix (a is read as padded with zeros).
        let n = (0..b.len()).take_while(|i| a.as_bytes().get(*i).copied().unwrap_or(b'0') == b.as_bytes()[*i]).count();
        if n > 0 {
            let a_rest = a.get(n..).unwrap_or("");
            return format!("{}{}", &b[..n], mid(a_rest, Some(&b[n..])));
        }
    }
    let da = a.bytes().next().map_or(0, val);
    let db = b.and_then(|b| b.bytes().next()).map_or(BASE, val);
    if db - da > 1 {
        return (DIGITS[(da + db).div_ceil(2)] as char).to_string();
    }
    // Neighbouring first digits.
    match b {
        Some(b) if b.len() > 1 => b[..1].to_string(),
        _ => format!("{}{}", DIGITS[da] as char, mid(a.get(1..).unwrap_or(""), None)),
    }
}

/// `n` keys in order, all strictly between `a` and `b`.
pub fn spread(a: Option<&str>, b: Option<&str>, n: usize) -> Vec<String> {
    if n == 0 {
        return vec![];
    }
    let m = between(a, b);
    let left = (n - 1) / 2;
    let mut out = spread(a, Some(&m), left);
    out.push(m.clone());
    out.extend(spread(Some(&m), b, n - 1 - left));
    out
}

/// Keys for a list in its order (deckcraft's `Idx::assign`), changing as few as possible: the
/// longest run of `keys` already in order stays, the rest (and those `free`: new here) get keys
/// between their neighbours; a run of keys grown long is spread again between short ones.
pub fn fit(keys: &[Option<String>], free: &[bool]) -> Vec<String> {
    let n = keys.len();
    let cand: Vec<usize> = (0..n).filter(|i| !free.get(*i).copied().unwrap_or(true) && keys[*i].as_deref().is_some_and(is_key)).collect();
    let ks: Vec<&str> = cand.iter().map(|i| keys[*i].as_deref().unwrap_or_default()).collect();
    // Longest strictly increasing run of keys.
    let mut tails: Vec<usize> = vec![];
    let mut prev = vec![usize::MAX; cand.len()];
    for ci in 0..cand.len() {
        let pos = tails.partition_point(|t| ks[*t] < ks[ci]);
        if pos > 0 {
            prev[ci] = tails[pos - 1];
        }
        if pos == tails.len() {
            tails.push(ci);
        } else {
            tails[pos] = ci;
        }
    }
    let mut out: Vec<Option<String>> = vec![None; n];
    let mut c = tails.last().copied();
    while let Some(ci) = c {
        out[cand[ci]] = keys[cand[ci]].clone();
        c = (prev[ci] != usize::MAX).then_some(prev[ci]);
    }
    let mut i = 0;
    while i < n {
        if out[i].is_some() {
            i += 1;
            continue;
        }
        let mut j = i;
        while j < n && out[j].is_none() {
            j += 1;
        }
        let a = i.checked_sub(1).and_then(|p| out[p].clone());
        let b = out.get(j).cloned().flatten();
        for (off, k) in spread(a.as_deref(), b.as_deref(), j - i).into_iter().enumerate() {
            out[i + off] = Some(k);
        }
        i = j;
    }
    let mut out: Vec<String> = out.into_iter().map(Option::unwrap_or_default).collect();
    respread_long(&mut out);
    out
}

/// Keys put in the same gap again and again grow by a digit every few times: before they reach
/// [`MAX_LEN`], the run of long keys around them gets keys spread again between the nearest short
/// ones (plain moves for the others).
fn respread_long(keys: &mut [String]) {
    let n = keys.len();
    let Some(first) = (0..n).find(|i| keys[*i].len() > RESPREAD_AT) else { return };
    let last = (0..n).rev().find(|i| keys[*i].len() > RESPREAD_AT).unwrap_or(first);
    let (mut lo, mut hi) = (first, last);
    while lo > 0 && keys[lo - 1].len() > SHORT {
        lo -= 1;
    }
    while hi + 1 < n && keys[hi + 1].len() > SHORT {
        hi += 1;
    }
    let a = lo.checked_sub(1).map(|i| keys[i].clone());
    let b = keys.get(hi + 1).cloned();
    for (off, k) in spread(a.as_deref(), b.as_deref(), hi - lo + 1).into_iter().enumerate() {
        keys[lo + off] = k;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_key_goes_between_any_two_keys() {
        let mut keys = vec![initial(0), initial(1)];
        let mut seed = 7u64;
        for _ in 0..500 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            let at = (seed >> 33) as usize % (keys.len() + 1);
            let a = if at == 0 { None } else { Some(keys[at - 1].as_str()) };
            let b = keys.get(at).map(String::as_str);
            let k = between(a, b);
            assert!(is_key(&k), "{k}");
            assert!(a.is_none_or(|a| a < k.as_str()) && b.is_none_or(|b| k.as_str() < b), "{a:?} {k} {b:?}");
            keys.insert(at, k);
        }
        assert!(keys.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn initial_keys_sort_like_the_list() {
        let ks: Vec<String> = (0..2000).map(initial).collect();
        assert!(ks.windows(2).all(|w| w[0] < w[1]));
        assert!(ks.iter().all(|k| is_key(k)));
    }

    #[test]
    fn spread_makes_n_ordered_keys_inside_the_gap() {
        let a = initial(3);
        let b = initial(4);
        let ks = spread(Some(&a), Some(&b), 10);
        assert_eq!(ks.len(), 10);
        assert!(ks.windows(2).all(|w| w[0] < w[1]) && ks[0] > a && ks[9] < b);
        assert_eq!(spread(None, None, 3).len(), 3);
    }

    #[test]
    fn fit_keeps_the_keys_in_order_and_gives_the_rest_keys_between() {
        let k = |i| Some(initial(i));
        // The third moved to the front: only it gets a new key.
        let out = fit(&[k(2), k(0), k(1)], &[false; 3]);
        assert_eq!(&out[1..], &[initial(0), initial(1)]);
        assert!(out[0] < out[1]);
        // A new one at the end, one with no key in the middle.
        let out = fit(&[k(0), None, k(1), k(1)], &[false, false, false, true]);
        assert!(out.windows(2).all(|w| w[0] < w[1]) && out[0] == initial(0) && out[2] == initial(1));
    }

    #[test]
    fn keys_moved_to_the_same_gap_again_and_again_stay_short() {
        let mut keys: Vec<Option<String>> = (0..3).map(|i| Some(initial(i))).collect();
        for _ in 0..2000 {
            // The last one goes between the first two, each time.
            let last = keys.pop().flatten();
            keys.insert(1, last);
            keys = fit(&keys, &[false; 3]).into_iter().map(Some).collect();
            assert!(keys.iter().all(|k| k.as_deref().is_some_and(|k| is_key(k) && k.len() <= RESPREAD_AT + 1)), "{keys:?}");
            assert!(keys.windows(2).all(|w| w[0] < w[1]));
        }
    }
}
