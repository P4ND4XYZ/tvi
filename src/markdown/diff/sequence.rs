use std::{
    collections::{HashMap, HashSet},
    hash::Hash,
    ops::Range,
};

/// An exact longest common subsequence, as increasing pairs of input indices.
/// Storage is linear in the input lengths, including for repeated elements.
pub(super) fn matches<T: Eq + Hash>(a: &[T], b: &[T]) -> Vec<(usize, usize)> {
    let (prefix, suffix) = ends(a, b);
    let mut result: Vec<_> = (0..prefix).map(|i| (i, i)).collect();
    let a_end = a.len() - suffix;
    let b_end = b.len() - suffix;
    if prefix < a_end && prefix < b_end {
        // Values absent on the other side cannot be part of any common subsequence.
        let (aa, ai) = shared(&a[prefix..a_end], &b[prefix..b_end]);
        let (bb, bi) = shared(&b[prefix..b_end], &a[prefix..a_end]);
        let mut work = vec![Work::Compare(0..aa.len(), 0..bb.len())];
        while let Some(task) = work.pop() {
            match task {
                Work::Equal(a, b, n) => {
                    result.extend((0..n).map(|i| (prefix + ai[a + i], prefix + bi[b + i])));
                }
                Work::Compare(mut a, mut b) => {
                    let (start, end) = ends(&aa[a.clone()], &bb[b.clone()]);
                    result.extend(
                        (0..start).map(|i| (prefix + ai[a.start + i], prefix + bi[b.start + i])),
                    );
                    a.start += start;
                    b.start += start;
                    a.end -= end;
                    b.end -= end;
                    if end > 0 {
                        work.push(Work::Equal(a.end, b.end, end));
                    }
                    let (al, bl) = (&aa[a.clone()], &bb[b.clone()]);
                    match (al.len(), bl.len()) {
                        (0, _) | (_, 0) => {}
                        (1, _) => {
                            if let Some(j) = bl.iter().position(|item| item == &al[0]) {
                                result.push((prefix + ai[a.start], prefix + bi[b.start + j]));
                            }
                        }
                        (_, 1) => {
                            if let Some(i) = al.iter().position(|item| item == &bl[0]) {
                                result.push((prefix + ai[a.start + i], prefix + bi[b.start]));
                            }
                        }
                        (n, m) => {
                            let split = middle(al, bl);
                            if split.is_some_and(|(_, _, distance)| distance == n + m) {
                                continue;
                            }
                            // Dense edits (or an overlap at an edge) use an exact
                            // bit-parallel midpoint rather than a large edit frontier.
                            let (i, j) = split
                                .map(|(i, j, _)| (i, j))
                                .filter(|&(i, j)| (i, j) != (0, 0) && (i, j) != (n, m))
                                .unwrap_or_else(|| bit_split(al, bl));
                            work.push(Work::Compare(a.start + i..a.end, b.start + j..b.end));
                            work.push(Work::Compare(a.start..a.start + i, b.start..b.start + j));
                        }
                    }
                }
            }
        }
    }
    result.extend((0..suffix).map(|i| (a_end + i, b_end + i)));
    result
}

enum Work {
    Compare(Range<usize>, Range<usize>),
    Equal(usize, usize, usize),
}

fn ends<T: Eq>(a: &[T], b: &[T]) -> (usize, usize) {
    let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    let suffix = a[prefix..]
        .iter()
        .rev()
        .zip(b[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    (prefix, suffix)
}

fn shared<'a, T: Eq + Hash>(a: &'a [T], b: &[T]) -> (Vec<&'a T>, Vec<usize>) {
    let keys: HashSet<_> = b.iter().collect();
    a.iter()
        .enumerate()
        .filter(|(_, value)| keys.contains(value))
        .map(|(i, value)| (value, i))
        .unzip()
}

// Bidirectional Myers edit frontiers: the first intersection is on a shortest
// insertion/deletion path. Bound only this fast path, never the exact comparison.
fn middle<T: Eq>(a: &[T], b: &[T]) -> Option<(usize, usize, usize)> {
    const FAST_DISTANCE: isize = 96;
    let (n, m) = (
        isize::try_from(a.len()).ok()?,
        isize::try_from(b.len()).ok()?,
    );
    let delta = n - m;
    let total = n.checked_add(m)?;
    let max = (total / 2 + total % 2).min(FAST_DISTANCE);
    if delta.abs() > 2 * max {
        return None;
    }
    let offset = max.checked_add(1)?;
    let size = usize::try_from(offset.checked_mul(2)?.checked_add(1)?).ok()?;
    let mut forward = vec![-1; size];
    let mut reverse = vec![-1; size];
    let index = |k: isize| usize::try_from(offset + k).ok();
    let odd = delta % 2 != 0;
    for d in 0..=max {
        for k in (-d..=d).step_by(2) {
            let i = index(k)?;
            let x = advance(a, b, &mut forward, (n, m), (i, d, k), false);
            let other = delta - k;
            if odd && other.abs() < d && x >= 0 {
                let back = reverse[index(other)?];
                if back >= 0 && x + back >= n {
                    return Some((
                        usize::try_from(x).ok()?,
                        usize::try_from(x - k).ok()?,
                        usize::try_from(2 * d - 1).ok()?,
                    ));
                }
            }
        }
        for k in (-d..=d).step_by(2) {
            let i = index(k)?;
            let x = advance(a, b, &mut reverse, (n, m), (i, d, k), true);
            let other = delta - k;
            if !odd && other.abs() <= d && x >= 0 {
                let front = forward[index(other)?];
                if front >= 0 && x + front >= n {
                    return Some((
                        usize::try_from(front).ok()?,
                        usize::try_from(front - other).ok()?,
                        usize::try_from(2 * d).ok()?,
                    ));
                }
            }
        }
    }
    None
}

fn advance<T: Eq>(
    a: &[T],
    b: &[T],
    frontier: &mut [isize],
    (n, m): (isize, isize),
    (i, d, k): (usize, isize, isize),
    reverse: bool,
) -> isize {
    let valid = |x| (0..=n).contains(&x) && (0..=m).contains(&(x - k));
    let mut x = if d == 0 {
        0
    } else {
        let up = if k < d { frontier[i + 1] } else { -1 };
        let left = if k > -d && frontier[i - 1] >= 0 {
            frontier[i - 1] + 1
        } else {
            -1
        };
        match (valid(left), valid(up)) {
            (true, true) => left.max(up),
            (true, false) => left,
            (false, true) => up,
            (false, false) => -1,
        }
    };
    if x >= 0 {
        let mut y = x - k;
        while x < n && y < m {
            let (i, j) = if reverse {
                (n - x - 1, m - y - 1)
            } else {
                (x, y)
            };
            let (Ok(i), Ok(j)) = (usize::try_from(i), usize::try_from(j)) else {
                break;
            };
            if a[i] != b[j] {
                break;
            }
            x += 1;
            y += 1;
        }
    }
    frontier[i] = x;
    x
}

fn bit_split<T: Eq + Hash>(a: &[T], b: &[T]) -> (usize, usize) {
    let mid = a.len() / 2;
    let left = bit_row(&a[..mid], b, false);
    let right = bit_row(&a[mid..], b, true);
    let at = (0..=b.len()).max_by_key(|&j| left[j] + right[b.len() - j]);
    (mid, at.unwrap_or(0))
}

// Each set bit marks a column where the LCS prefix score increases by one.
// Masks are sparse by word: even an alphabet with no repeated elements stores
// at most one (word, mask) entry per input position, not a dense alphabet × row.
fn bit_row<T: Eq + Hash>(a: &[T], b: &[T], reverse: bool) -> Vec<usize> {
    let mut masks = HashMap::<&T, Vec<(usize, u64)>>::new();
    for j in 0..b.len() {
        let key = &b[if reverse { b.len() - j - 1 } else { j }];
        let positions = masks.entry(key).or_default();
        let (word, bit) = (j / 64, 1u64 << (j % 64));
        if let Some((_, mask)) = positions.last_mut().filter(|(index, _)| *index == word) {
            *mask |= bit;
        } else {
            positions.push((word, bit));
        }
    }
    let mut state = vec![0u64; b.len().div_ceil(64)];
    for i in 0..a.len() {
        let key = &a[if reverse { a.len() - i - 1 } else { i }];
        let Some(mask) = masks.get(key) else { continue };
        let mut mask = mask.as_slice();
        let mut shift = 1;
        let mut borrow = false;
        // X = S | match_mask; S' = X & !(X - ((S << 1) | 1)).
        // Carry and borrow cross word boundaries in the same bit vector.
        for (index, state) in state.iter_mut().enumerate() {
            let x = if let Some((&(word, bits), tail)) = mask.split_first()
                && index == word
            {
                mask = tail;
                *state | bits
            } else {
                *state
            };
            let y = (*state << 1) | shift;
            shift = *state >> 63;
            let (difference, first) = x.overflowing_sub(y);
            let (difference, second) = difference.overflowing_sub(u64::from(borrow));
            borrow = first || second;
            *state = x & !difference;
        }
    }
    let mut row = Vec::with_capacity(b.len() + 1);
    row.push(0);
    let mut count = 0;
    for j in 0..b.len() {
        if (state[j / 64] & (1u64 << (j % 64))) != 0 {
            count += 1;
        }
        row.push(count);
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    // Independent, full DP table on small inputs only.
    fn optimal_row(a: &[u8], b: &[u8]) -> Vec<usize> {
        let mut table = vec![vec![0; b.len() + 1]; a.len() + 1];
        for (i, a) in a.iter().enumerate() {
            for (j, b) in b.iter().enumerate() {
                table[i + 1][j + 1] = if a == b {
                    table[i][j] + 1
                } else {
                    table[i][j + 1].max(table[i + 1][j])
                };
            }
        }
        table.pop().unwrap_or_default()
    }

    #[test]
    fn matches_have_the_exact_optimal_length_even_with_repetition() {
        let inputs: Vec<Vec<u8>> = (0..=4)
            .flat_map(|len| {
                (0..3_u32.pow(len))
                    .map(move |n| (0..len).map(|i| (n / 3_u32.pow(i) % 3) as u8).collect())
            })
            .collect();
        for a in &inputs {
            for b in &inputs {
                let pairs = matches(a, b);
                assert_eq!(
                    pairs.len(),
                    optimal_row(a, b)[b.len()],
                    "{a:?} {b:?}: {pairs:?}"
                );
                assert!(pairs.iter().all(|&(i, j)| a[i] == b[j]));
                assert!(pairs.windows(2).all(|p| p[0].0 < p[1].0 && p[0].1 < p[1].1));
            }
        }
    }

    #[test]
    fn dense_splits_are_exact_across_word_boundaries() {
        fn symbols(len: usize, mut seed: u32) -> Vec<u8> {
            (0..len)
                .map(|_| {
                    seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (seed >> 27) as u8
                })
                .collect()
        }
        let a = symbols(353, 10);
        let b = symbols(381, 20);
        let row = optimal_row(&a, &b);
        let length = row[b.len()];
        assert!(a.len() + b.len() - 2 * length > 192);
        assert_eq!(bit_row(&a, &b, false), row);
        let reversed_a: Vec<_> = a.iter().copied().rev().collect();
        let reversed_b: Vec<_> = b.iter().copied().rev().collect();
        assert_eq!(bit_row(&a, &b, true), optimal_row(&reversed_a, &reversed_b));
        let pairs = matches(&a, &b);
        assert_eq!(pairs.len(), length);
        assert!(pairs.iter().all(|&(i, j)| a[i] == b[j]));
        assert!(pairs.windows(2).all(|p| p[0].0 < p[1].0 && p[0].1 < p[1].1));
    }

    #[test]
    fn a_long_repeated_sequence_can_match_on_both_sides_of_a_small_edit() {
        let left = vec![1; 40_000];
        let mut right = left.clone();
        right[20_000] = 2;
        let pairs = matches(&left, &right);
        assert_eq!(pairs.len(), 39_999);
        assert_eq!(pairs[19_999..20_001], [(19_999, 19_999), (20_001, 20_001)]);
    }
}
