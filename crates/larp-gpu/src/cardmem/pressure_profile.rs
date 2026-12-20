use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_KEPT_PROFILE").as_deref() == Ok("1"))
}

#[derive(Default, Debug)]
pub(super) struct Samples {
    pub(super) seen: u64,
    pub(super) gaps: u64,
    pub(super) peak_usage: u64,
    pub(super) peak_excess: u64,
    pub(super) completed: u64,
    pub(super) max_recovery_ms: u64,
    since: Option<u64>,
}

impl Samples {
    pub(super) fn push(&mut self, data: Option<(u64, u64)>, ms: u64) {
        if let Some((usage, target)) = data {
            self.seen = self.seen.saturating_add(1);
            self.peak_usage = self.peak_usage.max(usage);
            self.peak_excess = self.peak_excess.max(usage.saturating_sub(target));
            if usage > target {
                self.since.get_or_insert(ms);
            } else if let Some(begin) = self.since.take() {
                self.completed = self.completed.saturating_add(1);
                self.max_recovery_ms = self.max_recovery_ms.max(ms.saturating_sub(begin));
            }
        } else {
            self.gaps = self.gaps.saturating_add(1);
            self.since = None;
        }
    }
}

static FAILED: AtomicU64 = AtomicU64::new(0);
static SAMPLES: Mutex<Samples> = Mutex::new(Samples {
    seen: 0,
    gaps: 0,
    peak_usage: 0,
    peak_excess: 0,
    completed: 0,
    max_recovery_ms: 0,
    since: None,
});

pub(crate) fn failed_placement() {
    if enabled() {
        FAILED.fetch_add(1, Relaxed);
    }
}

pub(super) fn observe(data: Option<(u64, u64)>) {
    static START: OnceLock<Instant> = OnceLock::new();
    if enabled() {
        let ms = START
            .get_or_init(Instant::now)
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX)) as u64;
        SAMPLES
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(data, ms);
    }
}

pub(crate) fn snapshot() -> [u64; 8] {
    let v = SAMPLES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    [
        v.seen,
        v.gaps,
        v.peak_usage,
        v.peak_excess,
        v.completed,
        v.max_recovery_ms,
        u64::from(v.since.is_some()),
        FAILED.load(Relaxed),
    ]
}

#[cfg(test)]
mod tests {
    use super::Samples;
    #[test]
    fn changed_budget_is_an_observation_and_unknown_is_not_recovery() {
        let mut v = Samples::default();
        v.push(Some((60, 80)), 10);
        v.push(Some((60, 40)), 13);
        v.push(None, 16);
        v.push(Some((55, 60)), 28);
        assert_eq!(v.completed, 0);
        v.push(Some((80, 60)), 31);
        v.push(Some((65, 60)), 50);
        v.push(Some((60, 60)), 64);
        assert_eq!(
            (
                v.seen,
                v.gaps,
                v.peak_usage,
                v.peak_excess,
                v.completed,
                v.max_recovery_ms,
                v.since
            ),
            (6, 1, 80, 20, 1, 33, None)
        );
    }
}
