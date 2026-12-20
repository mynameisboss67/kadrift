//! CPU-only submission helpers. The new paths are opt-in independently.
//!
//! Partitioning changes only ownership of scratch vectors. Weighting changes
//! only how the existing list parts are enumerated, never their command order.

use std::ffi::OsStr;

pub(super) fn opt_in(value: Option<&OsStr>) -> bool {
    value.and_then(OsStr::to_str).is_some_and(|s| s.trim() == "1")
}

#[inline]
pub(crate) fn host_parts<'a, P: 'a, H: 'a>(
    earlier: &'a [P],
    tail: Option<&'a H>,
    host: impl FnMut(&'a P) -> &'a H,
) -> impl Iterator<Item = &'a H> {
    earlier.iter().map(host).chain(tail)
}

#[inline]
pub(super) fn quick_weight<L, H, Parts: IntoIterator<Item = H>>(
    lists: impl IntoIterator<Item = L>,
    threshold: u64,
    mut parts: impl FnMut(L) -> Parts,
    mut add_host: impl FnMut(H, u64, u64) -> u64,
) -> u64 {
    let mut total = 0;
    for list in lists {
        for host in parts(list) {
            total = add_host(host, total, threshold);
            if total >= threshold {
                return total;
            }
        }
    }
    total
}

#[inline]
pub(super) fn host_weight(
    mut total: u64,
    threshold: u64,
    steps: usize,
    copy_or_fill_bytes: impl Iterator<Item = usize>,
) -> u64 {
    total = total.saturating_add(1).saturating_add(steps as u64);
    if total >= threshold {
        return total;
    }
    for bytes in copy_or_fill_bytes {
        total = total.saturating_add((bytes >> 16) as u64);
        if total >= threshold {
            break;
        }
    }
    total
}

/// Keep the new temporary capacity bounded even when readbacks are sparse.
/// Larger batches use the 3.8 path. No storage is retained between drains.
const OWNED_PARTITION_LIMIT: usize = 256;

pub(super) struct Owned<T> {
    pub(super) ordinary: bool,
    pub(super) readbacks: Vec<T>,
    pub(super) uploads: Vec<T>,
}

#[inline]
pub(super) fn split_owned<T>(
    owned: Vec<T>,
    direct: bool,
    optimized: bool,
    is_readback: impl Fn(&T) -> bool,
) -> Owned<T> {
    split_owned_with(owned, direct, optimized, is_readback, |v, n| v.try_reserve_exact(n).is_ok())
}

#[inline]
fn split_owned_with<T>(
    mut owned: Vec<T>,
    direct: bool,
    optimized: bool,
    is_readback: impl Fn(&T) -> bool,
    reserve: impl FnOnce(&mut Vec<T>, usize) -> bool,
) -> Owned<T> {
    let candidate = optimized && owned.len() <= OWNED_PARTITION_LIMIT;
    // The usual direct-owned fast path is shared. The query sees immutable
    // metadata of each owner, never the contents of the upload.
    if direct || candidate {
        let Some(first) = owned.iter().position(&is_readback) else {
            return Owned { ordinary: direct && !owned.is_empty(), readbacks: Vec::new(), uploads: owned };
        };
        if candidate {
            let mut readbacks = Vec::new();
            if reserve(&mut readbacks, owned.len() - first) {
                // A failed reserve leaves the vector untouched. Otherwise,
                // extraction retains relative order in both output partitions.
                // We already classified the prefix and its first match.
                let mut first_match = true;
                readbacks.extend(owned.extract_if(first.., |value| {
                    std::mem::take(&mut first_match) || is_readback(value)
                }));
                return Owned { ordinary: false, readbacks, uploads: owned };
            }
        }
    }
    let (readbacks, uploads) = owned.into_iter().partition(is_readback);
    Owned { ordinary: false, readbacks, uploads }
}

/// A short list of distinct copies is faster to search linearly. Build an
/// index only when more copies already exist. Never reorder the spans:
/// merge_under_writes has one budget and may stop early.
const SPANS_LINEAR: usize = 24;
const SPANS_SLOTS: usize = 256;
const SPANS_PROBES: usize = 8;

pub(super) enum SpanIndex {
    Linear,
    Pending,
    Fast([u8; SPANS_SLOTS]),
}

impl SpanIndex {
    #[inline]
    pub(super) fn new(enabled: bool) -> Self {
        if enabled { Self::Pending } else { Self::Linear }
    }

    /// Keep the exact first-seen owner order. A copy stays alive in `spans`
    /// while the index exists, so allocator reuse cannot match another copy.
    /// No title-memory values are cached. Build it anew after every take.
    pub(super) fn record<T>(
        &mut self,
        spans: &mut Vec<(std::sync::Arc<T>, usize, usize)>,
        owner: &std::sync::Arc<T>,
        from: usize,
        to: usize,
    ) {
        use std::sync::Arc;
        fn slot<T>(
            keys: &[u8; SPANS_SLOTS],
            spans: &[(Arc<T>, usize, usize)],
            owner: &Arc<T>,
        ) -> Option<(usize, Option<usize>)> {
            let h = (((Arc::as_ptr(owner) as usize) as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
            for probe in 0..SPANS_PROBES {
                let key = (h + probe) & (SPANS_SLOTS - 1);
                match keys[key] {
                    0 => return Some((key, None)),
                    i if Arc::ptr_eq(&spans[usize::from(i - 1)].0, owner) => return Some((key, Some(usize::from(i - 1)))),
                    _ => {}
                }
            }
            None
        }

        if matches!(self, Self::Pending) && spans.len() == SPANS_LINEAR {
            let mut keys = [0; SPANS_SLOTS];
            *self = Self::Linear; // fallback if construction cannot place a key
            if spans.iter().enumerate().all(|(i, (arc, _, _))| {
                let Some((at, None)) = slot(&keys, spans, arc) else { return false };
                keys[at] = (i + 1) as u8; // at most SPANS_LINEAR
                true
            }) {
                *self = Self::Fast(keys);
            }
        }
        let merge = |entry: &mut (Arc<T>, usize, usize)| {
            entry.1 = entry.1.min(from);
            entry.2 = entry.2.max(to);
        };
        if let Self::Fast(keys) = self {
            match slot(keys, spans, owner) {
                Some((_, Some(index))) => return merge(&mut spans[index]),
                Some((at, None)) if spans.len() < SPANS_SLOTS / 2 => {
                    spans.push((owner.clone(), from, to));
                    keys[at] = spans.len() as u8;
                    return;
                }
                // Do not keep a partially indexed map: it could miss an
                // owner on a later update. Linear mode remains exact.
                _ => *self = Self::Linear,
            }
        }
        match spans.iter_mut().find(|s| Arc::ptr_eq(&s.0, owner)) {
            Some(entry) => merge(entry),
            None => spans.push((owner.clone(), from, to)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn owned_tuple<T>(o: Owned<T>) -> (bool, Vec<T>, Vec<T>) {
        (o.ordinary, o.readbacks, o.uploads)
    }

    #[test]
    fn only_explicit_opt_in() {
        for x in [None, Some(""), Some("on"), Some("0"), Some("true"), Some("01")] {
            assert!(!opt_in(x.map(OsStr::new)));
        }
        assert!(opt_in(Some(OsStr::new(" 1 "))));
    }

    #[test]
    fn weight_stops_at_same_step_and_preserves_cutoff_overshoot() {
        let steps = [65535, 65536, 65537, 131072, 9 << 16];
        for (total, cutoff, expected, reads) in [
            (0, 6, 6, 0), (0, 7, 7, 2), (0, 9, 10, 4), (0, 100, 19, 5), (u64::MAX - 2, u64::MAX, u64::MAX, 0),
        ] {
            let count = Cell::new(0);
            let result = host_weight(total, cutoff, steps.len(), steps.iter().copied().inspect(|_| count.set(count.get() + 1)));
            assert_eq!((result, count.get()), (expected, reads));
        }
    }

    #[test]
    fn classify_once_and_preserve_both_subsequence_orders() {
        let input = [0, 1, 2, 3, 4, 5];
        let count = Cell::new(0);
        let got = split_owned(input.to_vec(), true, true, |x| {
            count.set(count.get() + 1);
            x % 3 == 2
        });
        assert_eq!(count.get(), input.len());
        assert_eq!(owned_tuple(got), (false, vec![2, 5], vec![0, 1, 3, 4]));
    }

    #[test]
    fn mixed_partition_reserve_failure_returns_to_original_trace() {
        let input = vec![0, 2, 1, 1, 3, 2];
        let want = owned_tuple(split_owned(input.clone(), true, false, |x| *x == 1));
        let got = split_owned_with(input, true, true, |x| *x == 1, |_, n| {
            assert_eq!(n, 4);
            false
        });
        assert_eq!(owned_tuple(got), want);
    }

    #[test]
    fn empty_ordinary_mixed_and_large_fallback_are_stable() {
        for n in [0, 1, 2, 16, 63, 256, 257, 1024] {
            for direct in [false, true] {
                for period in [1, 2, 5, n + 1] {
                    let is_readback = |i: &usize| (*i + 1) % period == 0;
                    let got = split_owned((0..n).collect(), direct, true, is_readback);
                    let want = split_owned((0..n).collect(), direct, false, is_readback);
                    assert_eq!(owned_tuple(got), owned_tuple(want));
                }
            }
        }
    }
}
