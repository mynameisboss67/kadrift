//! Platform-independent bounds and association policy used by the GPU facade capture.
use std::sync::atomic::{
    AtomicU8, AtomicU32, AtomicUsize,
    Ordering::{AcqRel, Acquire, Relaxed},
};

pub(super) const BASES: usize = 6;
pub(super) const DISPATCHES: usize = 12;
pub(super) const SLOTS: usize = 16;
pub(super) const COPIES: usize = 80;
pub(super) const MAX_BYTES: usize = 128 * 96 * 8;
pub(super) const REFERENCE: [u32; 2] = [1920, 1080];
pub(super) const DEFAULT_RECT: [u32; 4] = [1442, 345, 66, 43];
const FULL: u32 = (1 << SLOTS) - 1;
const FSR_COLOUR_SLOTS: usize = 2 * BASES;
const FSR_COLOUR_MASK: u32 = (1 << FSR_COLOUR_SLOTS) - 1;

/// One trigger per process. Sealing stops new bases, not already queued views.
pub(super) struct OneShot(AtomicU8);

impl OneShot {
    pub(super) const fn new() -> Self { Self(AtomicU8::new(0)) }

    pub(super) fn arm(&self) -> bool {
        self.0.compare_exchange(0, 1, AcqRel, Acquire).is_ok()
    }

    pub(super) fn active(&self) -> bool { self.0.load(Acquire) == 1 }

    pub(super) fn seal(&self) { self.0.store(2, std::sync::atomic::Ordering::Release); }
}

pub(super) struct Limits {
    live: AtomicU32,
    total: AtomicUsize,
    colour_total: AtomicUsize,
}

pub(super) struct Credit<'a> {
    limits: &'a Limits,
    bit: u32,
}

impl Limits {
    pub(super) const fn new() -> Self {
        Self { live: AtomicU32::new(0), total: AtomicUsize::new(0), colour_total: AtomicUsize::new(0) }
    }

    /// The caller holds the credit through GPU completion and CPU copy.
    /// Leave room for six colour pairs even when auxiliary reads are held
    /// until list reset. Colour uses the reserved bits first and can also
    /// use free auxiliary slots. No live buffer is ever evicted.
    pub(super) fn take(&self, stage: &str) -> Option<(usize, Credit<'_>)> {
        let colour = matches!(stage, "pre-fsr-colour" | "after-fsr");
        let slots = if colour { FULL } else { FULL & !FSR_COLOUR_MASK };
        let old = self.live.fetch_update(AcqRel, Relaxed, |old| {
            let free = slots & !old;
            (free != 0).then(|| old | (1 << free.trailing_zeros()))
        }).ok()?;
        let credit = Credit { limits: self, bit: 1 << (slots & !old).trailing_zeros() };
        let number = self.total.fetch_update(Relaxed, Relaxed, |n| {
            // Preserve the first six pairs' copy budget even if auxiliary
            // slots have already been reused many times.
            let reserved = if colour { 0 } else {
                FSR_COLOUR_SLOTS.saturating_sub(self.colour_total.load(Relaxed))
            };
            (n < COPIES - reserved).then_some(n + 1)
        }).ok()?;
        if colour { self.colour_total.fetch_add(1, Relaxed); }
        Some((number + 1, credit))
    }
}

impl Drop for Credit<'_> {
    fn drop(&mut self) { self.limits.live.fetch_and(!self.bit, AcqRel); }
}

pub(super) fn valid_rect([x, y, w, h]: [u32; 4]) -> bool {
    w > 0 && h > 0 && x.checked_add(w).is_some_and(|v| v <= REFERENCE[0])
        && y.checked_add(h).is_some_and(|v| v <= REFERENCE[1])
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Region {
    pub rect: [u32; 4], // left, top, width, height in this surface
    pub row: usize,
    pub pitch: usize,
    pub bytes: usize,
}

/// Maps the reference region into the resource's *active* image, including a
/// six pixel guard around it for alignment. The result is a search region,
/// not a per-pixel correspondence or a camera reprojection.
pub(super) fn region(
    reference: [u32; 4],
    active: [u32; 2],
    texture: [u32; 2],
    pixel: usize,
) -> Option<Region> {
    if !valid_rect(reference) || !matches!(pixel, 1 | 2 | 4 | 8)
        || active.into_iter().zip(texture).any(|(v, n)| v == 0 || v > n)
    {
        return None;
    }
    let bound = |axis: usize| {
        let [v, n] = [u64::from(reference[axis]), u64::from(reference[axis + 2])];
        let sz = u64::from(active[axis]);
        let denom = u64::from(REFERENCE[axis]);
        let left = ((v * sz) / denom) as u32;
        let right = ((v + n) * sz).div_ceil(denom) as u32;
        (left.saturating_sub(6), right.saturating_add(6).min(active[axis]))
    };
    let ((x, r), (y, b)) = (bound(0), bound(1));
    let (w, h) = (r - x, b - y);
    if w == 0 || h == 0 || w > 128 || h > 96 { return None; }
    let row = w as usize * pixel;
    let pitch = row.next_multiple_of(256);
    let bytes = h as usize * pitch;
    (bytes <= MAX_BYTES).then_some(Region { rect: [x, y, w, h], row, pitch, bytes })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Link {
    #[default]
    Missing,
    Unique(u64),
    Ambiguous,
}

impl Link {
    pub(super) fn add(&mut self, dispatch: u64) {
        *self = match *self {
            Self::Missing => Self::Unique(dispatch),
            _ => Self::Ambiguous,
        };
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Fence { Pending, Ready, Removed }

pub(super) fn fence_state(done: u64, need: u64) -> Fence {
    if done == u64::MAX { Fence::Removed }
    else if done >= need { Fence::Ready }
    else { Fence::Pending }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn one_shot_and_seal() {
        let one = OneShot::new();
        assert!(!one.active());
        let successes = std::thread::scope(|s| {
            (0..16).map(|_| s.spawn(|| one.arm())).collect::<Vec<_>>().into_iter()
                .map(|t| t.join().unwrap()).filter(|&won| won).count()
        });
        assert_eq!(successes, 1);
        assert!(one.active());
        assert!(!one.arm());
        one.seal();
        assert!(!one.active());
        assert!(!one.arm());
    }

    #[test]
    fn pending_slots_are_not_reused_before_completion_and_total_is_capped() {
        let limits = Limits::new();
        let mut held = (1..=SLOTS).map(|i| {
            let (n, credit) = limits.take("pre-fsr-colour").unwrap();
            assert_eq!(n, i);
            credit
        }).collect::<Vec<_>>();
        let bits = held.iter().map(|c| c.bit).collect::<BTreeSet<_>>();
        assert_eq!(bits.len(), SLOTS);
        for _ in 0..10 { assert!(limits.take("pre-fsr-colour").is_none()); }
        let bit = held.pop().unwrap().bit;
        for i in SLOTS + 1..=COPIES {
            let (n, credit) = limits.take("pre-fsr-colour").unwrap();
            assert_eq!(n, i);
            assert_eq!(credit.bit, bit);
        }
        drop(held);
        assert!(limits.take("pre-fsr-colour").is_none());
        assert_eq!(limits.live.load(Relaxed), 0);
    }

    #[test]
    fn six_fsr_colour_pairs_fit_while_auxiliary_lists_stay_live() {
        let limits = Limits::new();
        let mut held = Vec::new();
        for _ in 0..BASES {
            held.push(limits.take("pre-fsr-colour").unwrap().1);
            for stage in ["pre-fsr-motion", "pre-fsr-reactivity", "pre-fsr-transparency"] {
                held.extend(limits.take(stage).map(|(_, credit)| credit));
            }
            held.push(limits.take("after-fsr").unwrap().1);
            for stage in ["post-title", "present-output"] {
                held.extend(limits.take(stage).map(|(_, credit)| credit));
            }
        }
        assert_eq!(held.len(), SLOTS);
        assert!(limits.take("after-fsr").is_none());
        drop(held);
        assert!(limits.take("present-output").is_some());
    }

    #[test]
    fn reused_auxiliary_slots_leave_budget_for_six_fsr_colour_pairs() {
        let limits = Limits::new();
        for id in 1..=COPIES - FSR_COLOUR_SLOTS {
            assert_eq!(limits.take("present-output").unwrap().0, id);
        }
        assert!(limits.take("present-output").is_none());
        for _ in 0..BASES {
            assert!(limits.take("pre-fsr-colour").is_some());
            assert!(limits.take("after-fsr").is_some());
        }
        assert!(limits.take("pre-fsr-colour").is_none());
        assert!(limits.take("present-output").is_none());
        assert_eq!(limits.live.load(Relaxed), 0);
    }

    #[test]
    fn concurrent_credits_preserve_the_fixed_limit() {
        let limits = Limits::new();
        let rendezvous = std::sync::Barrier::new(SLOTS * 2);
        let limits = &limits;
        let rendezvous = &rendezvous;
        let admitted = std::thread::scope(|s| {
            (0..SLOTS*2).map(|_| s.spawn(move || {
                let read = limits.take("pre-fsr-colour");
                rendezvous.wait();
                read.is_some()
            })).collect::<Vec<_>>().into_iter()
                .map(|t| t.join().unwrap()).filter(|&ok| ok).count()
        });
        assert_eq!(admitted, SLOTS);
        assert_eq!(limits.live.load(Relaxed), 0);
    }

    #[test]
    fn only_a_known_completed_fence_is_mapped() {
        assert_eq!(fence_state(6, 7), Fence::Pending);
        assert_eq!(fence_state(7, 7), Fence::Ready);
        assert_eq!(fence_state(8, 7), Fence::Ready);
        assert_eq!(fence_state(u64::MAX, 7), Fence::Removed);
    }

    #[test]
    fn invalid_or_oversized_regions_do_not_reach_gpu() {
        assert!(region([u32::MAX, 1, 7, 4], REFERENCE, REFERENCE, 4).is_none());
        assert!(region(DEFAULT_RECT, [0, 0], REFERENCE, 4).is_none());
        assert!(region(DEFAULT_RECT, REFERENCE, [1200, 672], 4).is_none());
        assert!(region(DEFAULT_RECT, REFERENCE, REFERENCE, 5).is_none());
        assert!(region(DEFAULT_RECT, [3840, 2160], [3840, 2160], 4).is_none());
    }

    #[test]
    fn mapped_region_uses_active_image_and_has_aligned_rows() {
        let low = region(DEFAULT_RECT, [1200, 672], [1216, 704], 8).unwrap();
        assert_eq!(low.rect, [895, 208, 54, 40]);
        assert_eq!((low.row, low.pitch, low.bytes), (432, 512, 20480));
        let high = region(DEFAULT_RECT, REFERENCE, REFERENCE, 4).unwrap();
        assert_eq!(high.rect, [1436, 339, 78, 55]);
        assert_eq!((high.row, high.pitch, high.bytes), (312, 512, 28160));
        let edge = region([1919, 1079, 1, 1], REFERENCE, REFERENCE, 1).unwrap();
        assert_eq!(edge.rect, [1913, 1073, 7, 7]);
    }

    #[test]
    fn no_guessed_join_across_multiple_or_missing_dispatches() {
        let mut link = Link::default();
        assert_eq!(std::mem::take(&mut link), Link::Missing);
        link.add(4);
        assert_eq!(std::mem::take(&mut link), Link::Unique(4));
        link.add(7);
        link.add(8);
        assert_eq!(std::mem::take(&mut link), Link::Ambiguous);
        assert_eq!(link, Link::Missing);
        link.add(1);
        link.add(1);
        assert_eq!(link, Link::Ambiguous);
    }
}
