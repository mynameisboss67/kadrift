/// Non-preemptible speculative PSO builds occupying workers. Queue ownership
/// and the work bit change together under the same queue mutex.
#[derive(Default)]
pub(super) struct WarmAdmission {
    in_flight: u32,
    compact: bool,
}

impl WarmAdmission {
    pub(super) const fn new() -> Self {
        Self { in_flight: 0, compact: false }
    }

    pub(super) fn set_compact(&mut self, compact: bool) {
        self.compact = compact;
    }

    pub(super) fn limit(&self, workers: usize) -> usize {
        if self.compact { 1 } else { warm_limit(workers) }
    }

    pub(super) fn may_take(&self, play: bool, workers: usize) -> bool {
        !play || self.running() < self.limit(workers) as u32
    }

    pub(super) fn claimed(&mut self, worker: usize) {
        debug_assert_eq!(self.in_flight & (1 << worker), 0);
        self.in_flight |= 1 << worker;
    }

    /// True exactly once for each speculative slot returned.
    pub(super) fn finished(&mut self, worker: usize) -> bool {
        let bit = 1 << worker;
        let occupied = self.in_flight & bit != 0;
        self.in_flight &= !bit;
        occupied
    }

    pub(super) fn running(&self) -> u32 {
        self.in_flight.count_ones()
    }
}

pub(super) fn warm_limit(workers: usize) -> usize {
    // When only one worker started, do not strand a speculative job. There
    // is no spare worker to reserve then; the original fallback stays.
    workers.saturating_sub(1).clamp(1, 2)
}

/// A short grace for a real in-play demand, layered over the old worker
/// cap. A sustained demand does not starve speculative work: after the
/// grace a free slot may admit one job per interval. Deadlines are not
/// restarted by overlapping requests. The queue lock protects this state.
pub(super) struct Urgency {
    waiters: usize,
    allow_us: u64,
}

pub(super) const GRACE_US: u64 = 50_000;

impl Urgency {
    pub(super) const fn new() -> Self {
        Self { waiters: 0, allow_us: 0 }
    }

    pub(super) fn entered(&mut self, now_us: u64) {
        if self.waiters == 0 {
            self.allow_us = now_us.saturating_add(GRACE_US);
        }
        self.waiters = self.waiters.checked_add(1).expect("one waiter per live demand");
    }

    pub(super) fn left(&mut self) -> bool {
        debug_assert_ne!(self.waiters, 0);
        self.waiters = self.waiters.saturating_sub(1);
        self.waiters == 0
    }

    pub(super) fn pause_us(&self, now_us: u64) -> u64 {
        if self.waiters == 0 { 0 } else { self.allow_us.saturating_sub(now_us) }
    }

    pub(super) fn speculative_start(&mut self, now_us: u64) {
        if self.waiters != 0 {
            self.allow_us = now_us.saturating_add(GRACE_US);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urgent_grace_is_bounded_even_with_overlapping_demands() {
        let mut gate = Urgency::new();
        assert_eq!(gate.pause_us(0), 0);
        gate.entered(10);
        gate.entered(10 + GRACE_US / 2);
        assert_eq!(gate.pause_us(10 + GRACE_US - 1), 1);
        assert_eq!(gate.pause_us(10 + GRACE_US), 0);
        gate.speculative_start(10 + GRACE_US);
        assert_eq!(gate.pause_us(10 + GRACE_US), GRACE_US);
        assert!(!gate.left());
        assert_eq!(gate.pause_us(10 + 2 * GRACE_US - 1), 1);
        assert!(gate.left());
        assert_eq!(gate.pause_us(10 + GRACE_US), 0);
        gate.entered(u64::MAX - 10);
        assert_eq!(gate.pause_us(u64::MAX - 10), 10);
        assert_eq!(gate.pause_us(u64::MAX), 0);
        assert!(gate.left());
    }

    // A one-slot warm cap, as in the supplied profile. Both sides execute
    // exactly the same jobs. Fake clock overlap is a count of modeled
    // interference opportunities, NOT actual scheduling latency.
    fn model(guard: bool, demand_end_us: u64, warm_us: u64, jobs: usize) -> (u64, u64, usize) {
        let mut urgent = Urgency::new();
        let mut cap = WarmAdmission::new();
        cap.set_compact(true);
        if guard { urgent.entered(0); }
        let mut overlap = 0;
        let mut now = 0;
        let mut completed = 0;
        let mut pending = guard;
        for _ in 0..jobs {
            if pending {
                let allowed = now + urgent.pause_us(now);
                if allowed >= demand_end_us {
                    now = now.max(demand_end_us);
                    assert!(urgent.left());
                    pending = false;
                } else {
                    now = allowed;
                    urgent.speculative_start(now);
                }
            }
            assert!(cap.may_take(true, 8));
            cap.claimed(0);
            let finish = now + warm_us;
            overlap += finish.min(demand_end_us).saturating_sub(now);
            now = finish;
            assert!(cap.finished(0));
            completed += 1;
        }
        (overlap, now, completed)
    }

    #[test]
    fn urgent_grace_reduces_overlap_but_finishes_the_same_work() {
        println!("case,series,mode,demand_us,warm_atom_us,overlap_us,all_done_us,completed");
        for seed in 0..20u64 {
            for (name, demand) in [("brief", 38_000 + seed * 101), ("sustained", 480_000 + seed * 197)] {
                let warm_us = 30_000 + seed * 37;
                for b in if seed % 2 == 0 { [false, true] } else { [true, false] } {
                    let (overlap, done, completed) = model(b, demand, warm_us, 32);
                    assert_eq!(completed, 32);
                    if !b { assert_eq!(overlap, demand); }
                    if b && name == "brief" { assert_eq!(overlap, 0); }
                    if b && name == "sustained" { assert!(overlap > 0 && overlap < demand); }
                    println!("{name},{seed},{},{demand},{warm_us},{overlap},{done},{completed}", if b { "B" } else { "A" });
                }
            }
        }
    }

    #[test]
    fn cold_loading_can_fill_all_workers_then_play_waits_for_existing_jobs() {
        let mut a = WarmAdmission::new();
        for i in 0..4 {
            assert!(a.may_take(false, 4));
            a.claimed(i);
        }
        assert!(!a.may_take(true, 4));
        for i in 0..2 {
            assert!(a.finished(i));
            assert!(!a.may_take(true, 4));
        }
        assert!(a.finished(2));
        assert!(a.may_take(true, 4));
        a.claimed(31);
        assert!(!a.may_take(true, 4));
        assert!(!a.finished(2));
        assert!(a.finished(31));
        assert!(a.finished(3));
        assert_eq!(a.running(), 0);
    }

    #[test]
    fn compact_play_drains_startup_and_keeps_one_warm_lane() {
        let mut a = WarmAdmission::new();
        a.set_compact(true);
        for i in 0..8 {
            assert!(a.may_take(false, 8));
            a.claimed(i);
        }
        for i in 0..8 {
            assert!(!a.may_take(true, 8));
            assert!(a.finished(i));
        }
        assert!(a.may_take(true, 1));
        a.claimed(7);
        assert!(!a.may_take(true, 8));
        assert!(a.may_take(false, 8));
    }

    #[test]
    fn cap_reserves_a_worker_for_two_or_more_and_never_strands_single_worker() {
        for workers in 1..=32 {
            let mut a = WarmAdmission::new();
            for i in 0..warm_limit(workers) {
                assert!(a.may_take(true, workers));
                a.claimed(i);
            }
            assert!(!a.may_take(true, workers));
            assert!(warm_limit(workers) < workers || workers == 1);
            assert!(a.finished(0));
            assert!(a.may_take(true, workers));
        }
    }
}
