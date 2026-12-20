use std::num::NonZeroUsize;

/// Exact pointer matches suppress redundant AddRef calls. A collision can
/// add another pin, and each pin is still released exactly once.
#[derive(Default)]
pub(super) struct Retained {
    recent: [usize; 8],
    pending: Vec<usize>,
}

impl Retained {
    #[inline]
    pub(super) fn pin(&mut self, addr: NonZeroUsize, add_ref: impl FnOnce()) {
        let addr = addr.get();
        let slot = ((addr >> 4) ^ (addr >> 12)) & (self.recent.len() - 1);
        if self.recent[slot] == addr {
            return;
        }
        add_ref();
        self.pending.push(addr);
        self.recent[slot] = addr;
    }

    /// The recording owns these pins through CLOSE or drop. Keep the recent
    /// pointers across chunks and reuse the producer's pending allocation.
    pub(super) fn hand_over(&mut self, refs: &mut Vec<usize>) {
        refs.append(&mut self.pending);
    }

    pub(super) fn reset(&mut self, release: impl FnMut(usize)) {
        self.recent.fill(0);
        self.pending.drain(..).for_each(release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn alternating_objects_are_pinned_once_across_chunks() {
        let mut refs = Retained::default();
        let mut handed = Vec::new();
        let pins = Cell::new(0);
        let add_ref = || pins.set(pins.get() + 1);
        let a = NonZeroUsize::new(0x1000).unwrap();
        let b = NonZeroUsize::new(0x1010).unwrap();
        for _ in 0..8 {
            for _ in 0..384 {
                refs.pin(a, add_ref);
                refs.pin(b, add_ref);
            }
            refs.hand_over(&mut handed);
        }
        assert_eq!(pins.get(), 2);
        assert_eq!(handed, [a.get(), b.get()]);
        refs.reset(|_| panic!("a handed-over pin must only be released by its recording"));

        // Both must be retained again even when the previous recording still
        // owns its pins or a later object uses the same address.
        refs.pin(a, add_ref);
        refs.pin(b, add_ref);
        assert_eq!(pins.get(), 4);
        let mut released = Vec::new();
        let capacity = refs.pending.capacity();
        refs.reset(|addr| released.push(addr));
        assert_eq!(released, handed);
        assert_eq!(refs.pending.capacity(), capacity);
    }

    #[test]
    fn collisions_preserve_every_acquired_pin() {
        let mut refs = Retained::default();
        let mut handed = Vec::new();
        let mut acquired = Vec::new();
        // These two addresses map to the same slot.
        for addr in [0x1000, 0x1080, 0x1000] {
            refs.pin(NonZeroUsize::new(addr).unwrap(), || acquired.push(addr));
        }
        refs.hand_over(&mut handed);
        for addr in [0x1000, 0x1080, 0x1080] {
            refs.pin(NonZeroUsize::new(addr).unwrap(), || acquired.push(addr));
        }

        assert_eq!(acquired, [0x1000, 0x1080, 0x1000, 0x1080]);
        assert_eq!(handed, acquired[..3]);
        let mut released = Vec::new();
        refs.reset(|addr| released.push(addr));
        assert_eq!(released, acquired[3..]);
    }
}
