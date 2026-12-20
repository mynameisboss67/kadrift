use std::collections::BTreeMap;

/// Protect a slice of the existing budget, never extra VRAM. All terms are bytes.
pub(super) fn share(ceiling: u64, target: u64, usage: u64) -> u64 {
    (ceiling / 4)
        .min(target / 64)
        .min(target.saturating_sub(usage))
}

const MIN_AGE: u64 = 16;
const MAX_AGE: u64 = 512;

pub(super) struct KeptOrder<N> {
    cold: BTreeMap<u64, N>,
    warm: BTreeMap<u64, (N, u64)>,
    pub(super) warm_bytes: u64,
    pub(super) allowance: u64,
}

impl<N> Default for KeptOrder<N> {
    fn default() -> Self {
        Self {
            cold: BTreeMap::new(),
            warm: BTreeMap::new(),
            warm_bytes: 0,
            allowance: 0,
        }
    }
}

impl<N> KeptOrder<N> {
    pub(super) fn len(&self) -> usize {
        self.cold.len() + self.warm.len()
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = (&u64, &N)> {
        self.cold
            .iter()
            .chain(self.warm.iter().map(|(i, (name, _))| (i, name)))
    }

    pub(super) fn configure(&mut self, allowance: u64, now: u64) {
        self.allowance = allowance;
        self.cool(now);
    }

    fn cool(&mut self, now: u64) {
        let age_limit = (self.len() as u64)
            .saturating_mul(2)
            .clamp(MIN_AGE, MAX_AGE);
        while let Some((&oldest, _)) = self.warm.first_key_value() {
            if self.warm_bytes <= self.allowance && now.saturating_sub(oldest) < age_limit {
                break;
            }
            let (id, (name, bytes)) = self.warm.pop_first().expect("oldest entry exists");
            self.warm_bytes -= bytes;
            self.cold.insert(id, name);
        }
    }

    pub(super) fn insert(&mut self, id: u64, name: N, bytes: u64, reused: bool) {
        if self.allowance != 0 {
            self.cool(id);
            if reused && bytes != 0 && bytes <= self.allowance {
                // Both the existing warm total and this entry fit allowance (<= u64::MAX / 4).
                self.warm.insert(id, (name, bytes));
                self.warm_bytes += bytes;
                self.cool(id);
                return;
            }
        }
        self.cold.insert(id, name);
    }

    pub(super) fn remove(&mut self, id: &u64) -> Option<N> {
        self.cold.remove(id).or_else(|| {
            let (name, bytes) = self.warm.remove(id)?;
            self.warm_bytes -= bytes;
            Some(name)
        })
    }

    pub(super) fn pop(&mut self) -> Option<N> {
        self.cold.pop_first().map(|(_, n)| n).or_else(|| {
            let (_, (name, bytes)) = self.warm.pop_first()?;
            self.warm_bytes -= bytes;
            Some(name)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_is_a_bound_not_a_reservation() {
        assert_eq!(share(8 << 20, 6 << 30, 0), 2 << 20);
        assert_eq!(share(1 << 30, 4 << 30, 0), 64 << 20);
        assert_eq!(share(1 << 30, 4 << 30, (4 << 30) - 5), 5);
        assert_eq!(share(u64::MAX, 1, u64::MAX), 0);
        assert_eq!(share(u64::MAX, u64::MAX, 0), u64::MAX / 64);
    }

    #[test]
    fn oversized_and_never_used_do_not_qualify() {
        let mut order = KeptOrder::default();
        order.configure(10, 0);
        order.insert(1, "too big", 11, true);
        order.insert(2, "reused", 10, true);
        order.insert(3, "one hit", 1, false);
        assert_eq!(order.warm_bytes, 10);
        assert_eq!(order.pop(), Some("too big"));
        assert_eq!(order.pop(), Some("one hit"));
        assert_eq!(order.pop(), Some("reused"));
        assert_eq!(order.warm_bytes, 0);
    }

    #[test]
    fn shrink_restores_original_age_not_newest() {
        let mut order = KeptOrder::default();
        order.configure(10, 0);
        order.insert(1, 'a', 5, true);
        order.insert(2, 'b', 1, false);
        order.insert(3, 'c', 5, true);
        order.configure(5, 3);
        assert_eq!(order.pop(), Some('a'));
        order.configure(0, 3);
        assert_eq!(order.warm_bytes, 0);
        assert_eq!(order.pop(), Some('b'));
        assert_eq!(order.pop(), Some('c'));
    }

    #[test]
    fn stale_reuse_returns_to_probation() {
        let mut order = KeptOrder::default();
        order.configure(7, 0);
        order.insert(1, 123, 7, true);
        for id in 2..600 {
            order.insert(id, 456, 1, false);
            order.remove(&id);
        }
        assert_eq!(order.warm_bytes, 0);
        assert_eq!(order.pop(), Some(123));
    }

    #[test]
    fn randomized_removals_preserve_exact_ownership_and_bounds() {
        use std::collections::BTreeSet;
        let mut order = KeptOrder::default();
        let mut expected = BTreeSet::new();
        let mut rng = 9911u64;
        for tick in 1..=35_000 {
            rng = rng.wrapping_mul(6364136223846793005).wrapping_add(1);
            let budget = share((rng >> 29) % 512, (rng >> 37) % 10000, (rng >> 43) % 4000);
            order.configure(budget, tick);
            if rng % 3 != 0 {
                order.insert(tick, tick, (rng >> 15) % 36, rng & 0x8000 != 0);
                assert!(expected.insert(tick));
            }
            if rng & 2 != 0
                && let Some(n) = order.pop()
            {
                assert!(expected.remove(&n));
            }
            if rng & 4 != 0 {
                let key = tick.saturating_sub((rng >> 47) % 15);
                assert_eq!(order.remove(&key).is_some(), expected.remove(&key));
            }
            if expected.len() > 30
                && let Some(n) = order.pop()
            {
                assert!(expected.remove(&n));
            }
            assert!(order.warm_bytes <= budget);
            assert_eq!(
                order.warm.values().map(|(_, b)| *b).sum::<u64>(),
                order.warm_bytes
            );
            assert_eq!(
                order.iter().map(|(_, n)| *n).collect::<BTreeSet<_>>(),
                expected
            );
            assert_eq!(order.len(), expected.len());
        }
    }
}
