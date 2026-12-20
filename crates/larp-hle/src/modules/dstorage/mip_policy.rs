//! Same-class priority at lane heads. The title's FIFO and status order
//! stay unchanged; the existing staging-pressure winner always wins.
const MAX_PROMOTIONS: u8 = 2;
pub(super) const JOIN_WINDOW: std::time::Duration = std::time::Duration::from_millis(2);

#[derive(Default)]
pub(super) struct Priority(u8);

impl Priority {
    pub(super) fn can_promote(&self, stock_is_detail: bool) -> bool {
        !stock_is_detail && self.0 < MAX_PROMOTIONS
    }

    pub(super) fn choose<T: Copy>(
        &mut self,
        stock: T,
        stock_class: usize,
        alternatives: impl Iterator<Item = (T, usize, bool)>,
    ) -> T {
        if let Some((id, _, _)) = alternatives
            .take_while(|_| self.0 < MAX_PROMOTIONS)
            .find(|&(_, class, fits)| class == stock_class && fits)
        {
            self.0 += 1;
            id
        } else {
            self.stock_started();
            stock
        }
    }

    pub(super) fn stock_started(&mut self) {
        self.0 = 0;
    }
}

/// A file-backed zlib decode is identical only for the same open-file
/// generation, full compressed range and requested decoded size. File
/// paths, data/texture pointers and memory sources do not prove identity.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(super) struct FileRead {
    pub(super) generation: u64,
    pub(super) offset: u64,
    pub(super) source_bytes: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn must_fit_same_class_no_more_than_two_promotions() {
        let mut p = Priority::default();
        for expected in [4, 4, 1, 4, 4, 1] {
            assert_eq!(p.choose(1, 1, [(2, 2, true), (3, 1, false), (4, 1, true)].into_iter()), expected);
        }
        assert!(!p.can_promote(true));
        p.stock_started();
        assert_eq!(p.choose(1, 1, [(2, 0, true), (3, 2, true)].into_iter()), 1);
    }

    #[test]
    fn generations_and_ranges_never_alias() {
        let input = FileRead { generation: 1, offset: 2, source_bytes: 4096 };
        assert_ne!(input, FileRead { generation: 2, ..input });
        assert_ne!(input, FileRead { offset: 3, ..input });
        assert_ne!(input, FileRead { source_bytes: 4095, ..input });
    }
}
