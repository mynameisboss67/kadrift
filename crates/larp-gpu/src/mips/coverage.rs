//! Union of landed byte ranges inside one mip buffer.
use std::collections::BTreeMap;

/// A complete first write is consumed immediately. No tree node needs
/// allocating. Partial and overlapping requests still use the full union.
pub(super) fn whole(covered: usize, from: usize, len: usize, size: usize) -> bool {
    covered == 0 && from == 0 && len == size && size != 0
}

#[test]
fn whole_only_bypasses_the_tree_on_a_complete_first_write() {
    assert!(whole(0, 0, 4096, 4096));
    assert!(!whole(1, 0, 4096, 4096));
    assert!(!whole(0, 0, 4095, 4096));
    assert!(!whole(0, 1, 4096, 4096));
    assert!(!whole(0, 0, 0, 0));
}

/// Merge the original ranges before rounding inwards; adjacent textures
/// can jointly cover a page. Reuse the input allocation throughout.
pub(super) fn whole_pages(ranges: &mut Vec<(usize, usize)>) -> usize {
    const PAGE: usize = 4096;
    ranges.sort_unstable();
    ranges.dedup_by(|next, last| {
        if next.0 > last.1 {
            return false;
        }
        last.1 = last.1.max(next.1);
        true
    });
    let mut shared = 0;
    ranges.retain_mut(|(a, b)| {
        let n = *b - *a;
        *a = a.checked_next_multiple_of(PAGE).unwrap_or(usize::MAX);
        *b = *b / PAGE * PAGE;
        shared += n - b.saturating_sub(*a);
        *a < *b
    });
    shared
}

#[test]
fn page_union_never_discards_a_gap_or_partial_page() {
    let mut ranges = vec![(8193, 12288), (0, 2048), (2048, 8191), (64, 4096), (0, 2048), (12288, 16384)];
    let base = ranges.as_ptr();
    assert_eq!(whole_pages(&mut ranges), 8190);
    assert_eq!(ranges, [(0, 4096), (12288, 16384)]);
    assert_eq!(ranges.as_ptr(), base);
    let mut top = vec![(usize::MAX - 42, usize::MAX)];
    assert_eq!(whole_pages(&mut top), 42);
    assert!(top.is_empty());
}

pub(super) fn stock(landed: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let joined: Vec<(usize, usize)> = landed
        .range(..=to)
        .rev()
        .take_while(|&(_, &end)| end >= from)
        .map(|(&s, &e)| (s, e))
        .collect();
    let (mut start, mut end, mut before, mut twice) = (from, to, 0, false);
    for (s, e) in joined {
        landed.remove(&s);
        twice |= s < to && e > from;
        before += e - s;
        start = start.min(s);
        end = end.max(e);
    }
    landed.insert(start, end);
    (end - start - before, twice)
}

/// Map invariant, shared with stock: disjoint ranges which neither overlap nor
/// touch. from <= to; the landing caller checks bounds and skips empty holds.
pub(super) fn fast(map: &mut BTreeMap<usize, usize>, from: usize, to: usize) -> (usize, bool) {
    let mut previous = map.range_mut(..=to).rev();
    let Some((&last, last_end)) = previous.next() else {
        map.insert(from, to);
        return (to - from, false);
    };
    if *last_end < from {
        map.insert(from, to);
        return (to - from, false);
    }
    if last <= from {
        // This is the rightmost range starting <= to and its end reaches from.
        // No earlier range can touch from. Its start stays put; update only its end.
        let added = to.saturating_sub(*last_end);
        let twice = last < to && *last_end > from;
        *last_end = (*last_end).max(to);
        return (added, twice);
    }

    // One or more right-hand pieces must be rekeyed. Keep the first key inline
    // (a single right-hand neighbour needs no temporary allocation).
    let end = to.max(*last_end);
    let mut start = from;
    let mut before = *last_end - last;
    let mut twice = last < to && *last_end > from;
    let mut others = Vec::new();
    for (&s, e) in previous {
        if *e < from {
            break;
        }
        before += *e - s;
        twice |= s < to && *e > from;
        start = start.min(s);
        others.push(s);
    }
    map.remove(&last);
    for s in others {
        map.remove(&s);
    }
    map.insert(start, end);
    (end - start - before, twice)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runs(mask: u64, n: usize) -> BTreeMap<usize, usize> {
        let mut i = 0;
        let mut m = BTreeMap::new();
        while i < n {
            if mask & (1u64 << i) == 0 {
                i += 1;
                continue;
            }
            let start = i;
            while i < n && mask & (1u64 << i) != 0 {
                i += 1;
            }
            m.insert(start, i);
        }
        m
    }
    #[test]
    fn exhaustive_against_independent_bitmap_and_stock() {
        let n = 10;
        for mask in 0..(1u64 << n) {
            let initial = runs(mask, n);
            for from in 0..n {
                for to in from + 1..=n {
                    let bytes = ((1u64 << (to - from)) - 1) << from;
                    let want = ((bytes & !mask).count_ones() as usize, (bytes & mask) != 0);
                    let expected = runs(mask | bytes, n);
                    for update in [fast, stock] {
                        let mut m = initial.clone();
                        assert_eq!(update(&mut m, from, to), want);
                        assert_eq!(m, expected);
                    }
                }
            }
        }
    }

    #[test]
    fn boundaries_duplicates_and_empty_ranges_match_stock() {
        let max = usize::MAX;
        let mut a = BTreeMap::new();
        let mut b = BTreeMap::new();
        for (f, t) in [
            (0, 1),
            (max - 8, max),
            (max - 12, max - 8),
            (max - 32, max - 12),
            (max - 30, max - 12),
            (max, max),
            (max - 32, max - 32),
            (1, max - 32),
            (0, max),
            (0, 0),
        ] {
            assert_eq!(fast(&mut a, f, t), stock(&mut b, f, t));
            assert_eq!(a, b);
        }
    }
    #[test]
    fn failed_or_overlapping_requests_do_not_publish_early() {
        fn simulate(
            order: &[usize],
            update: fn(&mut BTreeMap<usize, usize>, usize, usize) -> (usize, bool),
            fail: Option<usize>,
        ) -> Vec<(usize, bool, bool, bool)> {
            let mut m = BTreeMap::new();
            let mut sum = 0;
            let mut failed = false;
            let mut steps = Vec::new();
            for (step, &i) in order.iter().enumerate() {
                let (add, overlap) = update(&mut m, i * 512, (i + 1) * 512);
                sum += add;
                failed |= fail == Some(step);
                steps.push((sum, overlap, sum == 8 * 512, sum == 8 * 512 && !failed));
            }
            steps
        }
        for order in [
            [0, 2, 4, 0, 6, 1, 7, 5, 3],
            [7, 6, 7, 5, 4, 3, 2, 1, 0],
            [0, 1, 2, 0, 3, 4, 5, 6, 7],
        ] {
            for fail in std::iter::once(None).chain((0..order.len()).map(Some)) {
                let a = simulate(&order, fast, fail);
                assert_eq!(a, simulate(&order, stock, fail));
                for (_, _, complete, publish) in &a[..a.len() - 1] {
                    assert!(!complete && !publish);
                }
                let final_step = a.last().unwrap();
                assert!(final_step.2);
                assert_eq!(final_step.3, fail.is_none());
            }
        }
    }

    #[test]
    fn published_payload_and_step_match_independent_byte_oracle() {
        type Cover = fn(&mut BTreeMap<usize, usize>, usize, usize) -> (usize, bool);
        type Published = Option<(usize, [u8; 113])>;
        let mut rng = 0x5ca7_4481u32;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng as usize
        };
        for trial in 0..192 {
            let mut chunks = Vec::new();
            for _ in 0..24 {
                let f = next() % 113;
                chunks.push((f, (f + 1 + next() % 27).min(113)));
            }
            chunks.extend([(0, 27), (70, 113), (27, 70)]);
            for fail in [None, Some(next() % chunks.len())] {
                let mut expected: Published = None;
                let mut bytes = [None; 113];
                let mut failed = false;
                for (i, &(f, t)) in chunks.iter().enumerate() {
                    failed |= Some(i) == fail;
                    for k in f..t {
                        bytes[k] = Some((trial * 13 + i * 11 + k * 7) as u8);
                    }
                    if bytes.iter().all(Option::is_some) {
                        if !failed {
                            expected = Some((i, bytes.map(Option::unwrap)));
                        }
                        break;
                    }
                }
                for update in [fast as Cover, stock as Cover] {
                    let mut map = BTreeMap::new();
                    let mut covered = 0;
                    let mut bad = false;
                    let mut buf = [0; 113];
                    let mut presented: Published = None;
                    for (i, &(f, t)) in chunks.iter().enumerate() {
                        for (j, b) in buf[f..t].iter_mut().enumerate() {
                            *b = (trial * 13 + i * 11 + (f + j) * 7) as u8;
                        }
                        bad |= Some(i) == fail;
                        covered += update(&mut map, f, t).0;
                        if covered == buf.len() {
                            if !bad {
                                presented = Some((i, buf));
                            }
                            break;
                        }
                    }
                    assert_eq!(presented, expected);
                }
            }
        }
    }

    #[test]
    fn mixed_long_sequences_preserve_all_intervals_and_byte_counts() {
        let mut rng = 7u32;
        let mut next = || {
            rng ^= rng << 13;
            rng ^= rng >> 17;
            rng ^= rng << 5;
            rng
        };
        for _ in 0..128 {
            let mut a = BTreeMap::new();
            let mut b = BTreeMap::new();
            for _ in 0..256 {
                let f = (next() % 512) as usize;
                let t = f + (next() % 24 + 1) as usize;
                assert_eq!(fast(&mut a, f, t), stock(&mut b, f, t));
                assert_eq!(a, b);
            }
        }
    }
}
