pub(super) fn merge_page_intervals(intervals: &mut Vec<(usize, usize)>) {
    if intervals.is_empty() {
        return;
    }
    intervals.sort_unstable_by_key(|&(a, b)| (a, b));
    let mut write = 0;
    for i in 1..intervals.len() {
        let (first, last) = intervals[i];
        if first <= intervals[write].1 {
            intervals[write].1 = intervals[write].1.max(last);
        } else {
            write += 1;
            intervals[write] = (first, last);
        }
    }
    intervals.truncate(write + 1);
}

#[inline]
pub(super) fn ahead_contains(ranges: &[(usize, usize)], first: usize, last: usize) -> bool {
    let idx = ranges.partition_point(|&(a, _)| a <= first);
    idx > 0 && ranges[idx - 1].1 >= last
}

/// Insert into sorted coverage without re-sorting every successful probe.
pub(super) fn insert(intervals: &mut Vec<(usize, usize)>, first: usize, last: usize) {
    if intervals.last().is_none_or(|&(_, end)| end < first) {
        intervals.push((first, last));
        return;
    }
    let from = intervals.partition_point(|&(_, end)| end < first);
    let to = intervals.partition_point(|&(start, _)| start <= last);
    if from == to {
        intervals.insert(from, (first, last));
    } else {
        intervals[from] = (first.min(intervals[from].0), last.max(intervals[to - 1].1));
        intervals.drain(from + 1..to);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inserted_coverage_matches_full_merge_even_when_probes_bridge_ranges() {
        let mut inserted = Vec::new();
        let mut merged = Vec::new();
        let mut state = 0x98b0u32;
        for i in 0..1024 {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            let first = (state as usize >> 9) % 4096;
            let last = first + 1 + i % 8;
            insert(&mut inserted, first, last);
            merged.push((first, last));
            merge_page_intervals(&mut merged);
            assert_eq!(inserted, merged);
        }
        let mut bridge = vec![(3, 5), (7, 9), (12, 14), (22, 23)];
        insert(&mut bridge, 5, 12);
        assert_eq!(bridge, [(3, 14), (22, 23)]);
        assert!(ahead_contains(&bridge, 4, 13));
        assert!(!ahead_contains(&bridge, 14, 22));
    }
}
