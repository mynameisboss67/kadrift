use std::collections::HashSet;
use std::sync::OnceLock;

const LINEAR_LIMIT: usize = 128;

#[derive(Default)]
enum Lookup {
    #[default]
    Linear,
    Indexed {
        ids: HashSet<usize>,
        recent: usize,
    },
    NoCapacity,
}

pub(super) fn index_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FRAMESET_RESOURCE_INDEX").as_deref() == Ok("1"))
}

pub(super) fn profile_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_FRAMESET_CPU_TIMES").as_deref() == Ok("1"))
}

pub(super) struct Holds<T> {
    owners: Vec<T>,
    lookup: Lookup,
}

impl<T> Default for Holds<T> {
    fn default() -> Self {
        Self {
            owners: Vec::new(),
            lookup: Lookup::Linear,
        }
    }
}

impl<T> Holds<T> {
    // All keys are non-owning identities of values still owned by this set; the
    // authoritative vector retains its insertion order, including for retirement.
    pub(super) fn hold(&mut self, value: T, key: impl Fn(&T) -> usize, indexed: bool) {
        let id = key(&value);
        if let Lookup::Indexed { ids, recent } = &mut self.lookup {
            if *recent == id {
                return;
            }
            if ids.len() == ids.capacity() && ids.contains(&id) {
                *recent = id;
                return;
            }
            if ids.len() < ids.capacity() || ids.try_reserve(1).is_ok() {
                *recent = id;
                if ids.insert(id) {
                    self.owners.push(value);
                }
                return;
            }
            // The acceleration index is optional. Leave ownership untouched and
            // use the reference path for the rest of this set if it cannot grow.
            self.lookup = Lookup::NoCapacity;
        }
        if self.owners.iter().any(|r| key(r) == id) {
            return;
        }
        if indexed && self.owners.len() >= LINEAR_LIMIT && matches!(self.lookup, Lookup::Linear) {
            let mut ids = HashSet::new();
            if ids.try_reserve(self.owners.len() + 1).is_ok() {
                ids.extend(self.owners.iter().map(key));
                ids.insert(id);
                self.lookup = Lookup::Indexed { ids, recent: id };
            } else {
                self.lookup = Lookup::NoCapacity;
            }
        }
        self.owners.push(value);
    }

    pub(super) fn above_threshold(&self) -> bool {
        self.owners.len() > LINEAR_LIMIT
    }

    pub(super) fn into_owners(self) -> Vec<T> {
        self.owners
    }
}

#[derive(Default)]
pub(super) struct Sample {
    pub sets: u64,
    pub large_sets: u64,
    pub calls: u64,
    pub with_resource: u64,
    pub lock_wait_ns: u64,
    pub work_ns: u64,
}

impl Sample {
    pub(super) fn add(&mut self, s: &Self) {
        self.sets = self.sets.saturating_add(s.sets);
        self.large_sets = self.large_sets.saturating_add(s.large_sets);
        self.calls = self.calls.saturating_add(s.calls);
        self.with_resource = self.with_resource.saturating_add(s.with_resource);
        self.lock_wait_ns = self.lock_wait_ns.saturating_add(s.lock_wait_ns);
        self.work_ns = self.work_ns.saturating_add(s.work_ns);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Barrier, Mutex};

    #[test]
    fn small_sets_do_not_allocate_an_index_and_the_first_owner_is_kept() {
        let mut h = Holds::default();
        for serial in 0..200 {
            h.hold((serial % LINEAR_LIMIT, serial), |r| r.0, true);
        }
        assert!(matches!(h.lookup, Lookup::Linear));
        assert_eq!(
            h.into_owners(),
            (0..LINEAR_LIMIT).map(|id| (id, id)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn independent_reference_matches_order_at_boundaries_and_with_repeated_and_distinct_handles() {
        let mut schedules = 0;
        for enabled in [false, true] {
            for n in [0, 1, 15, 16, 64, 127, 128, 129, 130, 1024] {
                for seed in 0..12usize {
                    let mut h = Holds::default();
                    let mut expected = Vec::new();
                    let mut seen = std::collections::BTreeSet::new();
                    let keys: Vec<usize> = (0..n * 7)
                        .map(|j| {
                            if j < n {
                                j
                            } else {
                                (j * 513 + seed * 31 + (j >> 2)) % n
                            }
                        })
                        .collect();
                    for (order, &k) in keys.iter().enumerate() {
                        h.hold((k, order), |r| r.0, enabled);
                        if seen.insert(k) {
                            expected.push((k, order));
                        }
                    }
                    assert_eq!(h.above_threshold(), n > LINEAR_LIMIT);
                    assert_eq!(
                        matches!(h.lookup, Lookup::Indexed { .. }),
                        enabled && n > LINEAR_LIMIT
                    );
                    assert_eq!(h.into_owners(), expected);
                    schedules += 1;
                }
            }
        }
        assert_eq!(schedules, 240);
    }

    #[test]
    fn missing_index_capacity_keeps_reference_path_correct() {
        let mut h = Holds {
            lookup: Lookup::NoCapacity,
            ..Default::default()
        };
        for serial in 0..1000 {
            h.hold((serial % 181, serial), |r| r.0, true);
        }
        assert!(matches!(h.lookup, Lookup::NoCapacity));
        assert_eq!(
            h.into_owners(),
            (0..181).map(|id| (id, id)).collect::<Vec<_>>()
        );
    }

    #[derive(Debug)]
    struct DropTicket(usize, usize, Rc<Cell<usize>>);
    impl Drop for DropTicket {
        fn drop(&mut self) {
            self.2.set(self.2.get() + 1);
        }
    }

    #[test]
    fn no_double_release_on_cancel_and_slot_reuse_keeps_new_owner_separate() {
        for enabled in [false, true] {
            let count = Rc::new(Cell::new(0));
            let mut first = Holds::default();
            let mut next = Holds::default();
            for i in 0..384 {
                first.hold(DropTicket(i % 192, 0, Rc::clone(&count)), |r| r.0, enabled);
            }
            assert_eq!(count.get(), 192);
            let held_until_fence = first.into_owners();
            for i in 0..192 {
                next.hold(DropTicket(i, 1, Rc::clone(&count)), |r| r.0, enabled);
            }
            assert_eq!(count.get(), 192);
            drop(next);
            assert_eq!(count.get(), 384);
            assert!(
                held_until_fence
                    .iter()
                    .enumerate()
                    .all(|(i, r)| r.0 == i && r.1 == 0)
            );
            drop(held_until_fence);
            assert_eq!(count.get(), 576);
        }
    }

    #[test]
    fn racing_holds_use_the_same_mutex_and_keep_one_live_owner_until_release() {
        let holds = Arc::new(Mutex::new(Holds::default()));
        let start = Arc::new(Barrier::new(8));
        std::thread::scope(|s| {
            for t in 0..8 {
                let (h, b) = (holds.clone(), start.clone());
                s.spawn(move || {
                    b.wait();
                    for i in 0..1024 {
                        let id = (i + t * 11) % 197;
                        h.lock().unwrap().hold((id, t), |r| r.0, true);
                    }
                });
            }
        });
        let owners = Arc::try_unwrap(holds)
            .ok()
            .unwrap()
            .into_inner()
            .unwrap()
            .into_owners();
        assert_eq!(owners.len(), 197);
        assert_eq!(
            owners.iter().map(|r| r.0).collect::<HashSet<_>>().len(),
            197
        );
    }

    #[test]
    fn flags_default_off_unless_exactly_one() {
        assert_eq!(
            index_enabled(),
            std::env::var("LARP_FRAMESET_RESOURCE_INDEX").as_deref() == Ok("1")
        );
        assert_eq!(
            profile_enabled(),
            std::env::var("LARP_FRAMESET_CPU_TIMES").as_deref() == Ok("1")
        );
        let mut s = Sample {
            calls: u64::MAX - 1,
            ..Default::default()
        };
        s.add(&Sample {
            sets: 2,
            large_sets: 1,
            calls: 5,
            with_resource: 3,
            lock_wait_ns: 22,
            work_ns: 71,
        });
        assert_eq!(
            (
                s.sets,
                s.large_sets,
                s.calls,
                s.with_resource,
                s.lock_wait_ns,
                s.work_ns
            ),
            (2, 1, u64::MAX, 3, 22, 71)
        );
    }

    #[test]
    fn key_reads_count_remove_repeated_vector_walks() {
        fn run(enabled: bool) -> (usize, Vec<usize>) {
            let reads = Cell::new(0);
            let mut h = Holds::default();
            for k in (0..1024).chain((0..1024).rev()) {
                h.hold(
                    k,
                    |r| {
                        reads.set(reads.get() + 1);
                        *r
                    },
                    enabled,
                );
            }
            (reads.get(), h.into_owners())
        }
        let (off, baseline) = run(false);
        let (on, next) = run(true);
        assert_eq!(baseline, next);
        assert_eq!(off, 1_050_624); // 2,048 new keys plus 1,048,576 existing-owner comparisons.
        assert_eq!(on, 10_432); // 2,048 new keys plus 8,256 prefix comparisons and 128 promoted owners.
        println!(
            "synthetic 1,024 unique resources then 1,024 repeats: owner identity reads {off} -> {on}; same ordered owners, hash operations not counted"
        );
    }
}
