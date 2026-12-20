//! Payload ownership of the optional decoded-result disk writer, not a limit
//! on requests that provide texture data to the title.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub(super) const DEFAULT_BYTES: u64 = 256 << 20;

pub(super) fn limit(raw: Option<&str>) -> u64 {
    raw.and_then(|s| s.trim().parse::<u64>().ok())
        .filter(|&mib| mib <= DEFAULT_BYTES >> 20)
        .map_or(DEFAULT_BYTES, |mib| mib << 20)
}

pub(super) struct Budget {
    bytes: AtomicU64,
}

impl Budget {
    pub(super) const fn new() -> Self {
        Self {
            bytes: AtomicU64::new(0),
        }
    }

    fn reserve(&self, len: u64, limit: u64) -> Option<Charge<'_>> {
        if limit == 0 {
            return None;
        }
        self.bytes
            .fetch_update(Relaxed, Relaxed, |used| {
                used.checked_add(len).filter(|&next| next <= limit)
            })
            .ok()?;
        Some(Charge { budget: self, len })
    }

    pub(super) fn copy(&self, src: &[u8], limit: u64) -> Option<Held<'_>> {
        let charge = self.reserve(src.len() as u64, limit)?;
        let mut bytes = Vec::new();
        // This is a cache copy, inessential after the title's destination
        // has been decoded. An allocation refusal must not fail the request.
        bytes.try_reserve_exact(src.len()).ok()?;
        bytes.extend_from_slice(src);
        Some(Held {
            bytes,
            _charge: charge,
        })
    }

    #[cfg(any(test, feature = "diagnostics"))]
    pub(super) fn used(&self) -> u64 {
        self.bytes.load(Relaxed)
    }
}

struct Charge<'a> {
    budget: &'a Budget,
    len: u64,
}

impl Drop for Charge<'_> {
    fn drop(&mut self) {
        self.budget.bytes.fetch_sub(self.len, Relaxed);
    }
}

pub(super) struct Held<'a> {
    // Drop the copied bytes before returning their room to other workers.
    bytes: Vec<u8>,
    _charge: Charge<'a>,
}

impl Held<'_> {
    pub(super) fn as_slice(&self) -> &[u8] {
        &self.bytes
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Barrier, thread};

    #[test]
    fn unset_preserves_256_mib_and_only_lower_limits_are_accepted() {
        for (v, want) in [
            (None, 256),
            (Some(""), 256),
            (Some("-1"), 256),
            (Some("257"), 256),
            (Some("18446744073709551616"), 256),
            (Some("0"), 0),
            (Some(" 64 "), 64),
            (Some("256"), 256),
        ] {
            assert_eq!(limit(v), want << 20);
        }
    }

    #[test]
    fn backlog_smaller_under_pressure_and_all_room_returns_when_drained() {
        let run = |cap| {
            let b = Budget::new();
            let pending: Vec<_> = (0..96).filter_map(|_| b.reserve(4 << 20, cap)).collect();
            let actual = b.used();
            assert!(actual <= cap);
            drop(pending);
            assert_eq!(b.used(), 0);
            actual
        };
        let baseline = run(DEFAULT_BYTES);
        let reduced = run(limit(Some("64")));
        assert_eq!((baseline, reduced), (256 << 20, 64 << 20));
        println!(
            "synthetic reserved payload backlog: {} → {} MiB; drained back to zero",
            baseline >> 20,
            reduced >> 20
        );
    }

    #[test]
    fn reject_before_copy_leave_source_unchanged_and_reuse_released_room() {
        let budget = Budget::new();
        let data = [11, 33, 99, 101, 202];
        assert!(budget.copy(&data, 0).is_none());
        let written = budget.copy(&data, 8).unwrap();
        assert_eq!(written.as_slice(), data);
        assert!(budget.copy(&data, 8).is_none());
        assert_eq!(budget.used(), 5);
        assert_eq!(written.as_slice(), data);
        drop(written);
        assert_eq!(budget.used(), 0);
        assert_eq!(budget.copy(&data, 8).unwrap().as_slice(), data);
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn concurrent_producers_never_admit_more_than_the_limit() {
        const BYTES: usize = 1701;
        const PRODUCERS: usize = 16;
        let budget = Budget::new();
        let admitted = AtomicU64::new(0);
        let ready = Barrier::new(PRODUCERS + 1);
        let done = Barrier::new(PRODUCERS + 1);
        thread::scope(|s| {
            for i in 0..PRODUCERS {
                let (ready, done, budget, admitted) = (&ready, &done, &budget, &admitted);
                s.spawn(move || {
                    let original = [i as u8; BYTES];
                    let copy = budget.copy(&original, (BYTES * 4 + 20) as u64);
                    if let Some(copy) = &copy {
                        admitted.fetch_add(1, Relaxed);
                        assert_eq!(copy.as_slice(), &original);
                    }
                    ready.wait();
                    done.wait();
                    drop(copy);
                });
            }
            ready.wait();
            assert_eq!(admitted.load(Relaxed), 4);
            assert_eq!(budget.used(), (BYTES * 4) as u64);
            done.wait();
        });
        assert_eq!(budget.used(), 0);
    }

    #[test]
    fn overflow_and_unwind_cannot_leak_charged_space() {
        let b = Budget::new();
        let overflow = b.reserve(u64::MAX, u64::MAX).unwrap();
        assert!(b.reserve(1, u64::MAX).is_none());
        drop(overflow);
        let result = std::panic::catch_unwind(|| {
            let copy = b.copy(&[1, 2, 3], 8).unwrap();
            assert_eq!(copy.as_slice(), &[1, 2, 3]);
            panic!("simulated consumer abandonment");
        });
        assert!(result.is_err());
        assert_eq!(b.used(), 0);
    }
}
