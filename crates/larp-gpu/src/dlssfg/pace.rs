//! Bounded scheduling for the built-in presenter.
use std::time::{Duration, Instant};

/// Do not turn a single resource stall into a long delay on the next pair.
/// Track changes of cadence, including returning to a 60 Hz loading screen.
pub(super) fn estimate(old: Duration, sample: Duration) -> Duration {
    let ms = Duration::from_millis;
    let base = old.clamp(ms(16), ms(60));
    // The presenter uses the first frame after this gap to prime FSR.
    // Keep the cadence from before the gap for the next pair.
    if interrupted(sample) {
        return base;
    }
    let limited = sample.clamp(base * 3 / 5, base * 7 / 5);
    // Short/long pairs are common when streaming. Avoid copying this
    // alternation into the scheduled position of the real picture.
    ((base * 6 + limited) / 7).clamp(ms(16), ms(60))
}

/// For stable input, give each image half a frame. With very uneven
/// arrivals, avoid making the real frame wait an extra 40-50 ms.
pub(super) fn half(estimate: Duration) -> Duration {
    (estimate / 2).clamp(Duration::from_millis(8), Duration::from_millis(28))
}

/// Damp the measured error rather than amplifying a late-then-early
/// arrival. Never predict more than 2.4 ms away from the midpoint.
pub(super) fn split(interval: Duration, step: Duration) -> Duration {
    let center = half(interval);
    let correction = (interval.abs_diff(step) / 5).min(Duration::from_micros(2400));
    let offset = if step > interval { center - correction } else { center + correction };
    offset.clamp(Duration::from_millis(8), Duration::from_millis(28))
}

/// Two faster arrivals indicate a shorter available window. A single short
/// arrival often follows a long one and should not bunch the next group.
pub(super) fn multi_interval(estimate: Duration, last: Duration, previous: Duration) -> Duration {
    let recent = last.max(previous);
    estimate.min(recent.max(estimate * 4 / 5))
}

/// Drop only a redundant intermediate picture. Never postpone the real one
/// to make a visibly separate present out of a late interpolation.
pub(super) fn too_late(now: Instant, real: Instant, cadence: Duration) -> bool {
    real.saturating_duration_since(now) <= (half(cadence) / 4).min(Duration::from_millis(4))
}

pub(super) fn interrupted(step: Duration) -> bool {
    step >= Duration::from_millis(125)
}

/// A just-completed Present should not be followed by two back-to-back
/// presents. Re-phase from its actual return, with a small maximum slip.
/// Always allow the owner to advance the outstanding real frame.
pub(super) fn due(planned: Instant, previous: Option<Instant>, interval: Duration, urgent: bool) -> Instant {
    if urgent { return planned; }
    let Some(last) = previous else { return planned };
    // Give bursts room to spread, while keeping stable cadence at
    // zero added latency. Deadlines are always relative to this pair,
    // never accumulated on the producer or over a series of slow frames.
    let slot = half(interval);
    let gap = slot * 19 / 20;
    let slip = (slot / 2).clamp(Duration::from_millis(8), Duration::from_millis(10));
    planned.max(last + gap).min(planned + slip)
}

#[derive(Clone, Copy)]
pub(super) struct MultiSpacing {
    pub(super) before_synthetic: Duration,
    pub(super) before_real: Duration,
}

impl MultiSpacing {
    fn strict(gap: Duration) -> Self {
        Self { before_synthetic: gap, before_real: gap }
    }
}

/// Minimum spacing between synthetic calls and between a synthetic call and its real frame.
/// The safety margin allows modest timer jitter without throwing away every late picture.
pub(super) fn multi_spacing(interval: Duration, generated: u32, allow_tail: bool) -> MultiSpacing {
    let gap = (interval / (generated + 1) * 3 / 4)
        .clamp(Duration::from_millis(2), Duration::from_millis(12));
    let mut spacing = MultiSpacing::strict(gap);
    if allow_tail {
        // A slightly shorter final slot can keep an intermediate frame
        // without moving the real frame or compressing consecutive synthetics.
        spacing.before_real = (gap * 3 / 4).max(Duration::from_millis(4)).min(gap);
    }
    spacing
}

/// Spend part of the final slot's slack on displaying the input-bearing frame
/// sooner. Even the last scheduled interpolation keeps its minimum gap.
pub(super) fn multi_real_offset(step: Duration, generated: u32, spacing: MultiSpacing) -> Duration {
    if generated < 2 {
        return step * generated;
    }
    let advance = (step / 3).min(Duration::from_millis(5))
        .min(step.saturating_sub(spacing.before_real));
    step * generated - advance
}

/// Give the real frame its original deadline. A synthetic frame may slide later
/// only if there is room for it between the previous Present and that deadline.
pub(super) fn multi_due(
    planned: Instant,
    earliest: Instant,
    previous: Option<Instant>,
    real_at: Instant,
    spacing: MultiSpacing,
) -> Option<Instant> {
    let at = planned.max(earliest);
    let at = previous.map_or(at, |last| at.max(last + spacing.before_synthetic));
    (real_at.saturating_duration_since(at) >= spacing.before_real).then_some(at)
}

/// When several scheduled poses are overdue, choose the newest one that
/// should already have been shown. Waiting for the next planned picture
/// still preserves the real picture's deadline.
pub(super) fn multi_rephase(
    due: Instant,
    next: Instant,
    now: Instant,
    previous: Option<Instant>,
    real_at: Instant,
    spacing: MultiSpacing,
) -> bool {
    next > due && next <= now
        && multi_due(next, now, previous, real_at, spacing) == Some(now)
}

#[cfg(test)]
mod multi_tests {
    use super::*;
    use std::time::Duration as D;

    #[test]
    fn two_faster_frames_bring_the_next_real_deadline_forward() {
        let last_estimate = D::from_millis(50);
        assert_eq!(multi_interval(last_estimate, D::from_millis(28), D::from_millis(57)), last_estimate);
        assert_eq!(multi_interval(last_estimate, D::from_millis(56), D::from_millis(26)), last_estimate);
        assert_eq!(multi_interval(last_estimate, D::from_millis(41), D::from_millis(43)), D::from_millis(43));
        assert_eq!(multi_interval(last_estimate, D::from_millis(16), D::from_millis(18)), D::from_millis(40));
    }

    #[test]
    fn keeps_even_spacing_from_2x_through_6x() {
        let start = Instant::now();
        for ms in [17, 33, 45, 59] {
            for generated in 1..=5 {
                let frame = D::from_millis(ms);
                let slot = frame / (generated + 1);
                let spacing = multi_spacing(frame, generated, true);
                let real_at = start + slot * generated;
                let mut previous = Some(start - slot);
                for i in 0..generated {
                    let planned = start + slot * i;
                    assert_eq!(multi_due(planned, planned, previous, real_at, spacing), Some(planned));
                    previous = Some(planned);
                }
            }
        }
    }

    #[test]
    fn chooses_only_a_due_newer_pose_when_it_can_fit() {
        let start = Instant::now();
        let gap = MultiSpacing::strict(D::from_millis(6));
        let next = start + D::from_millis(10);
        let deadline = start + D::from_millis(30);
        assert!(!multi_rephase(start, next, start, None, deadline, gap));
        assert!(multi_rephase(start, next, next, Some(start), deadline, gap));
        assert!(!multi_rephase(start, next, next, Some(next), deadline, gap));
        assert!(!multi_rephase(start, next, deadline, None, deadline, gap));
    }

    #[test]
    fn permits_the_last_slot_only_if_a_visible_gap_remains() {
        let start = Instant::now();
        let strict = multi_spacing(D::from_millis(48), 3, false);
        let padded = multi_spacing(D::from_millis(48), 3, true);
        let real_at = start + D::from_millis(36);
        let ready = start + D::from_millis(28);
        assert_eq!(strict.before_synthetic, padded.before_synthetic);
        assert_eq!(multi_due(ready, ready, None, real_at, strict), None);
        assert_eq!(multi_due(ready, ready, None, real_at, padded), Some(ready));
        assert_eq!(multi_due(ready, ready, Some(ready), real_at, padded), None);
        let too_late = real_at - D::from_millis(3);
        assert_eq!(multi_due(ready, too_late, None, real_at, padded), None);
    }

    #[test]
    fn spreads_close_calls_and_skips_a_late_synthetic_without_delaying_real() {
        let start = Instant::now();
        let gap = MultiSpacing::strict(D::from_millis(8));
        let real_at = start + D::from_millis(33);
        let last = start + D::from_millis(10);
        let queued = start + D::from_millis(12);
        assert_eq!(
            multi_due(queued, queued, Some(last), real_at, gap),
            Some(start + D::from_millis(18)),
        );
        let wake = start + D::from_millis(28);
        assert_eq!(multi_due(queued, wake, Some(last), real_at, gap), None);
        assert_eq!(multi_due(queued, real_at, None, real_at, gap), None);
    }
}

/// Only compare the two intervals R(n-1) -> G(n) -> R(n) for adjacent
/// successful DXGI calls. Never pair across a failed Present or a missing real.
#[derive(Default)]
pub(super) struct PairHistory {
    real: Option<(u64, Instant)>,
    generated: Option<(u64, Instant, Duration)>,
}

impl PairHistory {
    pub(super) fn observe(&mut self, id: u64, synthetic: bool, at: Instant, ok: bool)
        -> Option<(Duration, Duration)> {
        let real = self.real.take();
        let generated = self.generated.take();
        if !ok {
            return None;
        }
        if synthetic {
            if let Some((prev, start)) = real && prev.wrapping_add(1) == id {
                self.generated = Some((id, at, at.saturating_duration_since(start)));
            }
            return None;
        }
        self.real = Some((id, at));
        let (other, middle, first) = generated?;
        (id == other).then(|| (first, at.saturating_duration_since(middle)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn earlier_real_slot_preserves_minimum_spacing_and_native_pair() {
        let step = D::from_millis(10);
        let gap = MultiSpacing::strict(D::from_millis(8));
        assert_eq!(multi_real_offset(step, 3, gap), D::from_millis(28));
        assert_eq!(multi_real_offset(step, 1, gap), step);
        assert_eq!(multi_real_offset(D::from_millis(2), 3, gap), D::from_millis(6));
    }

    #[test]
    fn native_pair_gaps_include_hitches_but_never_join_unrelated_presents() {
        let mut h = PairHistory::default();
        let t = Instant::now();
        let ms = D::from_millis;
        for (i, gap) in [28, 25, 20, 12, 10, 300].into_iter().enumerate() {
            let id = (i as u64 + 1) * 2;
            let start = t + ms(id * 1000);
            assert_eq!(h.observe(id - 1, false, start, true), None);
            assert_eq!(h.observe(id, true, start + ms(gap), true), None);
            assert_eq!(h.observe(id, false, start + ms(gap + 9), true), Some((ms(gap), ms(9))));
        }
        let at = t + ms(15000);
        assert_eq!(h.observe(13, true, at, false), None);
        assert_eq!(h.observe(13, false, at, true), None);
        assert_eq!(h.observe(15, true, at, true), None);
        assert_eq!(h.observe(15, false, at, true), None);
        assert_eq!(h.observe(16, true, at, true), None);
        assert_eq!(h.observe(17, false, at, true), None);
    }

    use super::*;
    use std::time::Duration as D;
    #[test]
    fn real_frame_wins_after_a_stall_but_not_at_normal_cadence() {
        let now = Instant::now();
        for ms in [16, 33, 42, 60] {
            let frame = D::from_millis(ms);
            assert!(!too_late(now, now + half(frame), frame));
            assert!(too_late(now, now - frame, frame));
            assert!(too_late(now, now + D::from_millis(2), frame));
        }
        assert!(!interrupted(D::from_millis(80)));
        assert!(interrupted(D::from_millis(125)));
    }

    #[test]
    fn stable_real_frames_are_evenly_split() {
        for us in [16666, 33334, 37038, 40000, 50000, 55554] {
            let frame = D::from_micros(us);
            let mut when = Instant::now();
            let mut previous = None;
            for _ in 0..400 {
                assert_eq!(estimate(frame,frame), frame);
                let gen_at = due(when, previous, frame, false);
                let real_at = due(when + half(frame), Some(gen_at), frame, false);
                assert_eq!(gen_at,when);
                assert_eq!(real_at-gen_at,frame/2);
                previous = Some(real_at);
                when+=frame;
            }
        }
    }

    #[test]
    fn hitch_does_not_double_the_next_delay() {
        let mut interval = D::from_millis(40);
        for span in [437, 181, 120, 742, 1, 0, 5] {
            interval=estimate(interval,D::from_millis(span));
            assert!(half(interval)<=D::from_millis(28));
            assert!(half(interval)>=D::from_millis(8));
        }
        let base=D::from_millis(40);
        assert!(half(estimate(base,D::from_millis(437)))<D::from_millis(23));
    }

    #[test]
    fn interrupted_arrival_does_not_shift_the_next_pair() {
        let steady = D::from_millis(40);
        assert!(estimate(steady, D::from_millis(124)) > steady);
        for gap in [125, 437] {
            let after_gap = estimate(steady, D::from_millis(gap));
            assert_eq!(after_gap, steady);
            let resumed = estimate(after_gap, steady);
            assert_eq!(split(resumed, steady), steady / 2);
        }
    }

    #[test]
    fn short_and_long_arrivals_are_bounded_and_do_not_drag_the_next_deadline() {
        let t = Instant::now();
        for ms in 16..=60 {
            let frame = D::from_millis(ms);
            assert_eq!(split(frame, frame), half(frame));
            for arrival in [0, 7, 18, 30, 40, 77, 1000] {
                let step = D::from_millis(arrival);
                let d = split(frame, step);
                assert!((D::from_millis(8)..=D::from_millis(28)).contains(&d));
                assert!(d.abs_diff(half(frame)) <= D::from_micros(2400));
                if step > frame { assert!(d <= half(frame)); } else { assert!(d >= half(frame)); }
                let actual = due(t + d, Some(t + step), frame, false);
                assert!((t + d..=t + d + D::from_millis(10)).contains(&actual));
                assert_eq!(due(t + d, Some(t + step), frame, true), t + d);
            }
        }
    }

    #[test]
    fn bounded_spacing_no_drift_or_urgent_delays() {
        let now=Instant::now();
        let frame=D::from_millis(50);
        assert_eq!(due(now,Some(now),frame,false),now+D::from_millis(10));
        assert_eq!(due(now,Some(now),frame,true),now);
        assert_eq!(due(now,None,frame,false),now);
        assert_eq!(due(now,Some(now-D::from_millis(60)),frame,false),now);
    }
}
