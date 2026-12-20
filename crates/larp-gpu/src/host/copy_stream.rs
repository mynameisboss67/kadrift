//! Bypass the copy-span planner when uploads are already disjoint.

use super::{CopySpan, copy_spans};

pub(super) struct Upload {
    pub(super) to: usize,
    pub(super) from: usize,
    pub(super) at: u64,
    pub(super) offset: u64,
    pub(super) len: u64,
    pub(super) class: usize,
}

// Only the burst case needs the extra path. High cardinality caps work and stack.
const WHOLE_DESTINATIONS: usize = 16;
const MAX_WHOLE_INPUTS: usize = 512;

/// Consumes no owners. Descending upload index makes each first encounter
/// the last writer. All writes to a destination must cover the SAME prefix;
/// unlike the general sweep, no partially covered segment can survive.
/// Only choose this path when we see a repeat (the baseline then sorts its
/// output by destination too). Competing resource generations have distinct
/// live COM identities; all the source/destination owners remain in the
/// input batch until the unchanged queue/fence retirement.
pub(super) fn whole_owned(n: usize, upload: &impl Fn(usize) -> Upload) -> Option<Plan> {
    if !(4..=MAX_WHOLE_INPUTS).contains(&n) { return None; }
    let mut dst = [(0usize, 0u64, 0usize); WHOLE_DESTINATIONS];
    let mut used = 0;
    let mut repeated = false;
    for (depth, index) in (0..n).rev().enumerate() {
        let c = upload(index);
        if c.at != 0 || c.len == 0 || c.offset.checked_add(c.len).is_none() { return None; }
        if let Some(&(_, len, _)) = dst[..used].iter().find(|&(key, ..)| *key == c.to) {
            if len != c.len { return None; }
            repeated = true;
        } else {
            *dst.get_mut(used)? = (c.to, c.len, index);
            used += 1;
        }
        // Unique destinations dominate ordinary arrivals; do not make a full extra pass.
        if depth == 7 && !repeated { return None; }
    }
    if !repeated { return None; }
    dst[..used].sort_unstable_by_key(|&(key, ..)| key);
    let mut winners = [0; WHOLE_DESTINATIONS];
    for (to, &(_, _, index)) in winners.iter_mut().zip(&dst[..used]) { *to = index; }
    Some(Plan::Whole(winners, used))
}

/// Whole uploads to distinct owned resources do not require sorting,
/// allocating spans, or a sweep. A bounded stack index is sufficient for
/// medium batches, and every collision is checked against the real COM key.
/// A duplicate, unusual range, or long probe uses the normal planner.
pub(super) fn separate_owned(n: usize, upload: &impl Fn(usize) -> Upload) -> Option<Plan> {
    if !(17..=96).contains(&n) { return None; }
    let mut keys = [0usize; 256];
    for i in 0..n {
        let c = upload(i);
        if c.to == 0 || c.at != 0 || c.len == 0 || c.offset.checked_add(c.len).is_none() {
            return None;
        }
        let base = ((c.to as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 56) as usize;
        let mut inserted = false;
        for offset in 0..6 {
            let slot = &mut keys[(base + offset) & 255];
            if *slot == c.to { return None; }
            if *slot == 0 {
                *slot = c.to;
                inserted = true;
                break;
            }
        }
        if !inserted { return None; }
    }
    Some(Plan::Direct(n))
}

#[cfg(test)]
#[test]
fn separate_owners_only_when_proven_disjoint() {
    let get = |i:usize| Upload { to:((i*37)%61+1)*256, at:0, from:2, offset:64*i as u64, len:64, class:0 };
    assert!(matches!(separate_owned(61,&get), Some(Plan::Direct(61))));
    assert!(separate_owned(62,&get).is_none());
    for idx in 1..61 {
        assert!(separate_owned(61,&|i|get(if i==idx {0} else {i})).is_none());
    }
    assert!(separate_owned(61,&|i|Upload {at:1,..get(i)}).is_none());
    assert!(separate_owned(61,&|i|Upload {offset:u64::MAX,..get(i)}).is_none());
}

pub(super) enum Plan {
    Direct(usize),
    Whole([usize; WHOLE_DESTINATIONS], usize),
    Spans(Vec<CopySpan>),
}

/// The common case is grouped by destination, with increasing offsets.
fn linear(n: usize, upload: &impl Fn(usize) -> Upload) -> bool {
    let mut previous = None;
    for index in 0..n {
        let c = upload(index);
        let Some(end) = c.at.checked_add(c.len) else { return false };
        if c.len == 0 || previous.is_some_and(|(to, end)| c.to < to || (c.to == to && c.at < end)) {
            return false;
        }
        previous = Some((c.to, end));
    }
    true
}

/// Also accept interleaved uploads when each destination is ordered on its
/// own. Keep the number of comparisons per upload bounded.
fn interleaved(n: usize, upload: &impl Fn(usize) -> Upload) -> bool {
    let mut ends = [(0usize, 0u64); 8];
    let mut used = 0;
    for index in 0..n {
        let c = upload(index);
        let Some(end) = c.at.checked_add(c.len) else { return false };
        if c.len == 0 {
            return false;
        }
        if let Some((_, last)) = ends[..used].iter_mut().find(|(to, _)| *to == c.to) {
            if c.at < *last {
                return false;
            }
            *last = end;
        } else {
            if used == ends.len() {
                return false;
            }
            ends[used] = (c.to, end);
            used += 1;
        }
    }
    true
}

pub(super) fn prepare(n: usize, upload: impl Fn(usize) -> Upload) -> Plan {
    if linear(n, &upload) || (n >= 16 && interleaved(n, &upload)) {
        Plan::Direct(n)
    } else {
        Plan::Spans(copy_spans((0..n).map(|i| {
            let c = upload(i);
            (c.to, c.at, c.len)
        })))
    }
}

impl Plan {
    pub(super) fn is_empty(&self) -> bool {
        match self {
            Self::Direct(n) | Self::Whole(_, n) => *n == 0,
            Self::Spans(spans) => spans.is_empty(),
        }
    }

    /// Emit (upload index, destination offset, source offset, length).
    pub(super) fn emit(
        &self,
        upload: impl Fn(usize) -> Upload,
        copy: impl FnMut(usize, u64, u64, u64),
    ) {
        match self {
            Self::Direct(n) => emit(
                (0..*n).map(|i| (i, upload(i))),
                copy,
            ),
            Self::Whole(winners, n) => emit(winners[..*n].iter().copied().map(|i| (i, upload(i))), copy),
            Self::Spans(spans) => emit(
                spans.iter().map(|span| {
                    let mut c = upload(span.copy);
                    c.offset += span.from - c.at;
                    c.at = span.from;
                    c.len = span.to - span.from;
                    (span.copy, c)
                }),
                copy,
            ),
        }
    }
}

fn emit(
    mut uploads: impl Iterator<Item = (usize, Upload)>,
    mut copy: impl FnMut(usize, u64, u64, u64),
) {
    let Some((mut first, mut current)) = uploads.next() else { return };
    for (index, next) in uploads {
        if (current.to, current.from, current.class) == (next.to, next.from, next.class)
            && current.at.checked_add(current.len) == Some(next.at)
            && current.offset.checked_add(current.len) == Some(next.offset)
            && let Some(length) = current.len.checked_add(next.len)
        {
            current.len = length;
        } else {
            copy(first, current.at, current.offset, current.len);
            first = index;
            current = next;
        }
    }
    copy(first, current.at, current.offset, current.len);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_uploads_fold_only_matching_adjacent_ranges() {
        let info = |index| Upload {
            to: 0,
            from: 1,
            at: (index * 4) as u64,
            offset: (index * 4) as u64,
            len: 4,
            class: usize::from(index == 2),
        };
        let plan = prepare(3, info);
        assert!(matches!(plan, Plan::Direct(3)));
        let mut sent = Vec::new();
        plan.emit(info, |index, at, offset, len| sent.push((index, at, offset, len)));
        assert_eq!(sent, [(0, 0, 0, 8), (2, 8, 8, 4)]);
    }

    #[test]
    fn interleaved_uploads_need_disjoint_preordered_destinations() {
        let info = |index: usize| Upload {
            to: index % 2,
            from: 2,
            at: (index / 2 * 4) as u64,
            offset: (index * 4) as u64,
            len: 4,
            class: 0,
        };
        assert!(matches!(prepare(16, info), Plan::Direct(16)));
        let overlapping = |index| {
            let mut c = info(index);
            if index == 14 {
                c.at -= 2;
            }
            c
        };
        let plan = prepare(16, overlapping);
        assert!(matches!(plan, Plan::Spans(_)));
        let mut sent = Vec::new();
        plan.emit(overlapping, |index, at, offset, len| {
            if index == 12 || index == 14 {
                sent.push((index, at, offset, len));
            }
        });
        assert_eq!(sent, [(12, 24, 48, 2), (14, 26, 56, 4)]);
    }
}
