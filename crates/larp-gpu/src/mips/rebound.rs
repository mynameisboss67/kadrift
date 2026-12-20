//! A brief opportunity to reuse an exact finer mip set after a downshift.
//! This only affects idle entries. A pressure trim can always reclaim them.
use std::sync::OnceLock;

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_MIPS_REBOUND").as_deref() == Ok("1"))
}

const FRAMES: u64 = 8;

pub(super) fn recent(frame: u64, downshift: Option<u64>) -> bool {
    downshift.is_some_and(|at| frame.checked_sub(at).is_some_and(|age| age < FRAMES))
}

/// Allow at most one sparse heap to wait, only with another candidate
/// and at least two blocks of local headroom. Forced compaction wins.
pub(super) fn allow_grace(
    figures: Option<(u64, u64)>,
    block: u64,
    heaps: usize,
    pressure: u32,
    forced: bool,
) -> bool {
    !forced && pressure == 0 && heaps > 1 && block != 0
        && figures.is_some_and(|(used, target)| target.saturating_sub(used) / 2 >= block)
}

/// Prefer the largest eligible recent release. Break ties by recency.
/// Keep no reference to a resource across scans.
#[derive(Default)]
pub(super) struct Candidate(Option<(u64, u64, usize)>);

impl Candidate {
    pub(super) fn consider(&mut self, rank: usize, bytes: u64, tick: u64, allowance: u64) {
        if bytes != 0 && bytes <= allowance {
            self.0 = self.0.max(Some((bytes, tick, rank)));
        }
    }

    pub(super) fn rank(&self) -> Option<usize> {
        self.0.map(|(_, _, rank)| rank)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downshift_window_is_half_open() {
        assert!(!recent(0, None));
        assert!(!recent(9, Some(10)));
        assert!(recent(10, Some(10)));
        assert!(recent(17, Some(10)));
        assert!(!recent(18, Some(10)));
        assert!(recent(u64::MAX, Some(u64::MAX - 1)));
    }

    #[test]
    fn compaction_still_runs_under_pressure_or_without_room() {
        let room = Some((80, 100));
        assert!(allow_grace(room, 10, 2, 0, false));
        assert!(!allow_grace(Some((81, 100)), 10, 2, 0, false));
        assert!(!allow_grace(Some((101, 100)), 10, 2, 0, false));
        assert!(!allow_grace(None, 10, 2, 0, false));
        assert!(!allow_grace(room, 0, 2, 0, false));
        assert!(!allow_grace(room, 10, 1, 0, false));
        assert!(!allow_grace(room, 10, 2, 1, false));
        assert!(!allow_grace(room, 10, 2, 0, true));
    }

    #[test]
    fn at_most_one_eligible_heap_wins() {
        let mut pick = Candidate::default();
        pick.consider(0, 1, 1, 0);
        pick.consider(1, 11, 2, 10);
        pick.consider(2, 0, 3, 10);
        assert_eq!(pick.rank(), None);
        pick.consider(3, 10, 4, 10);
        pick.consider(4, 8, 5, 10);
        assert_eq!(pick.rank(), Some(3));
        pick.consider(5, 10, 6, 10);
        assert_eq!(pick.rank(), Some(5));
    }
}
