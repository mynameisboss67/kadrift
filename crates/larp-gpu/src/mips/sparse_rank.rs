const MIN_KEYS: usize = 12;
const MAX_KEYS: usize = 64;
const WIDTH: usize = 256;
const PROBES: usize = 8;

type Index = [u8; WIDTH];

pub(super) struct SparseRanks<'a> {
    keys: &'a [u64],
    index: Option<Index>,
}

impl<'a> SparseRanks<'a> {
    pub(super) fn new(keys: &'a [u64], indexed: bool) -> Self {
        let index = if indexed && (MIN_KEYS..=MAX_KEYS).contains(&keys.len()) {
            make_index(keys)
        } else {
            None
        };
        Self { keys, index }
    }

    /// Keep the allocator's rank, not hash-table order. Even a degenerate
    /// table must answer the original first-occurrence search.
    #[inline]
    pub(super) fn find(&self, heap: u64) -> Option<usize> {
        if let Some(index) = &self.index {
            let at = bucket(heap);
            for offset in 0..PROBES {
                let rank = index[(at + offset) & (WIDTH - 1)];
                if rank == 0 { return None; }
                let rank = usize::from(rank - 1);
                if self.keys[rank] == heap { return Some(rank); }
            }
        }
        self.keys.iter().position(|&id| id == heap)
    }
}

fn bucket(heap: u64) -> usize {
    // Heap identities on Windows can be aligned pointers. Fold high bits
    // and take the high bits of the product, not the aligned low bits.
    let mixed = (heap ^ (heap >> 29)).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    (mixed >> 56) as usize
}

fn make_index(keys: &[u64]) -> Option<Index> {
    let mut index = [0; WIDTH];
    'insert: for (rank, &key) in keys.iter().enumerate() {
        let at = bucket(key);
        for offset in 0..PROBES {
            let slot = &mut index[(at + offset) & (WIDTH - 1)];
            if *slot == 0 {
                *slot = (rank + 1) as u8;
                continue 'insert;
            }
            if keys[usize::from(*slot - 1)] == key { continue 'insert; }
        }
        // Do not pay a long probe chain on every lookup if the
        // allocator happens to hand out a poor set of identities.
        return None;
    }
    Some(index)
}
