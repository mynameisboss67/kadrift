//! Optional streamed-mip policy. This module has no game or D3D12 types.
//! Frame limits meter optional work, never title reads/copies or GPU memory.
use std::sync::Arc;

const MIB: u64 = 1 << 20;
pub(super) const AHEAD_QUEUE: usize = 8;
const AHEAD_TOTAL: (u8, u64) = (4, 16 * MIB);
const AHEAD_COLD: (u8, u64) = (2, 8 * MIB);
const HEADROOM_CLOSE: u64 = 96 * MIB;
const HEADROOM_OPEN: u64 = 192 * MIB;
const RECOVER_FRAMES: u8 = 12;

/// The title wants finer levels than a texture it already holds. This is
/// current demand, not a prediction from an inferred world position.
pub(super) fn detail(requested: u32, available: Option<u32>, cpu_read: bool) -> bool {
    !cpu_read && available.is_some_and(|first| requested < first)
}

/// Charged in estimated source-layout bytes (with a 64 KiB minimum);
/// the actual allocator still enforces the system budget.
#[derive(Default)]
pub(super) struct AheadBudget {
    frame: Option<u64>,
    all: (u8, u64),
    cold: (u8, u64),
}

impl AheadBudget {
    pub(super) const NEW: Self = Self { frame: None, all: (0, 0), cold: (0, 0) };

    pub(super) fn admit(&mut self, frame: u64, bytes: u64, detail: bool) -> bool {
        if self.frame.is_some_and(|last| frame < last) {
            return false; // A late worker must not reopen an old frame.
        }
        if self.frame != Some(frame) {
            *self = Self { frame: Some(frame), ..Self::default() };
        }
        let bytes = bytes.max(64 << 10);
        let room = |used: (u8, u64), limit: (u8, u64)| {
            used.0 < limit.0 && bytes <= limit.1.saturating_sub(used.1)
        };
        if !room(self.all, AHEAD_TOTAL) || (!detail && !room(self.cold, AHEAD_COLD)) {
            return false;
        }
        self.all.0 += 1;
        self.all.1 += bytes;
        if !detail {
            self.cold.0 += 1;
            self.cold.1 += bytes;
        }
        true
    }
}

/// Hysteresis for additional protection of *idle* mip cache entries.
/// Headroom that isn't measured is never treated as room; a gap or stale
/// observation cannot generate twelve good consecutive samples.
#[derive(Default)]
pub(super) struct Headroom {
    previous_frame: Option<u64>,
    qualifying: u8,
    warm: bool,
}

impl Headroom {
    pub(super) const NEW: Self = Self { previous_frame: None, qualifying: 0, warm: false };

    pub(super) fn observe(&mut self, frame: u64, usage_target: Option<(u64, u64)>, pressured: bool) -> bool {
        let room = usage_target.map_or(0, |(used, target)| target.saturating_sub(used));
        if pressured || room <= HEADROOM_CLOSE {
            *self = Self { previous_frame: Some(frame), ..Self::default() };
            return false;
        }
        if self.previous_frame.is_some_and(|prev| prev >= frame) {
            return self.warm;
        }
        if room < HEADROOM_OPEN || self.previous_frame.and_then(|prev| prev.checked_add(1)) != Some(frame) {
            self.qualifying = 0;
        }
        self.previous_frame = Some(frame);
        if room >= HEADROOM_OPEN {
            self.qualifying = self.qualifying.saturating_add(1);
            self.warm |= self.qualifying >= RECOVER_FRAMES;
        }
        self.warm
    }
}

/// An upload belongs not just to the packed handle/change numbers, but
/// to the exact allocation that the worker started with. A cancelled
/// logical change may not publish to a new record after number reuse.
pub(super) fn owns_upload<T>(expected: &Arc<T>, active: Option<&Arc<T>>) -> bool {
    active.is_some_and(|active| Arc::ptr_eq(active, expected))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_current_finer_request_can_receive_detail_credit() {
        assert!(detail(2, Some(4), false));
        assert!(!detail(4, Some(4), false));
        assert!(!detail(5, Some(4), false));
        assert!(!detail(0, None, false));
        assert!(!detail(0, Some(4), true));
    }

    #[test]
    fn optional_background_cannot_exhaust_detail_admission() {
        let mut b = AheadBudget::default();
        assert!(b.admit(9, 4 * MIB, false));
        assert!(b.admit(9, 4 * MIB, false));
        assert!(!b.admit(9, 0, false));
        assert!(b.admit(9, 8 * MIB, true));
        assert!(!b.admit(9, 0, true));
        assert!(b.admit(10, 4 * MIB, false));
        assert!(!b.admit(9, 0, false));
    }

    #[test]
    fn hard_limits_survive_single_oversized_and_tiny_offers() {
        let mut b = AheadBudget::default();
        assert!(!b.admit(0, u64::MAX, true));
        for n in 0..10 {
            assert_eq!(b.admit(0, 0, true), n < 4);
        }
        assert!(b.admit(u64::MAX, 16 * MIB, true));
        assert!(!b.admit(u64::MAX, 1, true));
    }

    #[test]
    fn recover_after_sustained_room_not_threshold_noise_or_missing_data() {
        let mut h = Headroom::default();
        let plenty = Some((0, 220 * MIB));
        let near = Some((130 * MIB, 250 * MIB));
        for frame in 0..11 {
            assert!(!h.observe(frame, plenty, false));
        }
        assert!(!h.observe(11, near, false));
        for frame in 12..23 {
            assert!(!h.observe(frame, plenty, false));
        }
        assert!(h.observe(23, plenty, false));
        assert!(h.observe(24, near, false));
        assert!(!h.observe(25, None, false));
        assert!(!h.observe(26, Some((1, 0)), false));
        assert!(!h.observe(27, plenty, true));
        assert!(!h.observe(u64::MAX, plenty, false));
    }

    #[test]
    fn cancellation_and_reused_numbers_never_adopt_old_payload() {
        let first = Arc::new(vec![1]);
        let alias = first.clone();
        let new_generation = Arc::new(vec![1]);
        assert!(owns_upload(&first, Some(&alias)));
        assert!(!owns_upload(&first, Some(&new_generation)));
        assert!(!owns_upload(&first, None));
    }
}
