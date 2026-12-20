//! Gates only reusable arena backing, not the bytes of live uploads.
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use super::Lane;
static HOME: [AtomicUsize; super::HEAPFEED_SHARDS + 3] =
    [const { AtomicUsize::new(0) }; super::HEAPFEED_SHARDS + 3];
static OVERFLOW: AtomicUsize = AtomicUsize::new(0);

/// Acquire before making the mapped resource, not after. Other shards
/// racing to create one see this reservation. Drop also covers failure.
pub(super) struct Lease(&'static AtomicUsize);
impl Lease {
    pub(super) fn acquire(lane: Option<Lane>, limit: usize) -> Option<(Self, bool)> {
        if let Some(home) = lane.and_then(|lane| HOME.get(lane.slot()))
            && let Some(lease) = Self::take(home, 1)
        {
            return Some((lease, true));
        }
        Self::take(&OVERFLOW, limit).map(|lease| (lease, false))
    }
    fn take(n: &'static AtomicUsize, limit: usize) -> Option<Self> {
        n.fetch_update(Relaxed, Relaxed, |used| {
            if used < limit {
                used.checked_add(1)
            } else {
                None
            }
        })
        .ok()?;
        Some(Self(n))
    }
}
impl Drop for Lease {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Relaxed);
    }
}
pub(super) fn reserved() -> usize {
    OVERFLOW.load(Relaxed) + HOME.iter().map(|n| n.load(Relaxed)).sum::<usize>()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_overcommit_concurrent_alloc_and_failure() {
        let slots: &'static AtomicUsize = Box::leak(Box::default());
        let barriers = std::sync::Barrier::new(32);
        std::thread::scope(|s| {
            let mut workers = Vec::new();
            for _ in 0..32 {
                workers.push(s.spawn(|| {
                    barriers.wait();
                    let got = Lease::take(slots, 4);
                    barriers.wait();
                    got
                }));
            }
            let got: Vec<_> = workers
                .into_iter()
                .filter_map(|t| t.join().unwrap())
                .collect();
            assert_eq!(got.len(), 4);
            assert_eq!(slots.load(Relaxed), 4);
            assert!(Lease::take(slots, 2).is_none());
            drop(got);
            assert_eq!(slots.load(Relaxed), 0);
            let failed = Lease::take(slots, 2);
            drop(failed);
            let a = Lease::take(slots, 2).unwrap();
            let b = Lease::take(slots, 2).unwrap();
            assert!(Lease::take(slots, 2).is_none());
            drop((a, b));
            assert_eq!(slots.load(Relaxed), 0);
        });
    }
}
