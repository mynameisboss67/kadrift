//! Accounting only. Resources themselves are still retired by the host.
use std::collections::VecDeque;

const MAX_BATCHES: usize = 256;

#[derive(Default)]
pub(super) struct Retiring {
    batches: VecDeque<(u64, u64, u64)>,
    bytes: u64,
}

impl Retiring {
    pub(super) fn note(&mut self, started: u64, frame: u64, bytes: u64) {
        if let Some((s, f, total)) = self.batches.back_mut()
            && (*s, *f) == (started, frame)
        {
            *total += bytes;
        } else {
            // A stalled fence must not grow the estimate without bound.
            // Omitting credit is conservative: it can only trim more idle entries.
            if self.batches.len() == MAX_BATCHES {
                return;
            }
            self.batches.push_back((started, frame, bytes));
        }
        self.bytes += bytes;
    }

    pub(super) fn pending(&mut self, finished: u64, frame: u64, linger: u64) -> u64 {
        // Both counters advance in order under the handles lock.
        while let Some(&(started, at, bytes)) = self.batches.front() {
            if finished < started || frame.saturating_sub(at) < linger {
                break;
            }
            self.batches.pop_front();
            self.bytes -= bytes;
        }
        self.bytes
    }
}

// Only discretionary compaction is paced. Over target, and on an explicit
// "always" run, keep the full recovery rate. No drain or upload is skipped.
pub(super) fn scan(frame: u64, over: bool, forced: bool, level: u32) -> bool {
    forced || over || level != 0 || frame % 3 == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bursts_charge_once_per_submission_and_frame_and_need_both_clocks() {
        let mut r = Retiring::default();
        for _ in 0..5000 {
            r.note(7, 10, 4);
        }
        r.note(8, 10, 8);
        r.note(8, 11, 16);
        assert_eq!(r.batches.len(), 3);
        assert_eq!(r.pending(6, 13, 3), 20024);
        assert_eq!(r.pending(7, 13, 3), 24);
        assert_eq!(r.pending(8, 13, 3), 16);
        assert_eq!(r.pending(8, 14, 3), 0);
    }

    #[test]
    fn stalled_retirement_has_a_fixed_metadata_ceiling() {
        let mut r = Retiring::default();
        for i in 1..=10000 {
            r.note(i, i, 4);
        }
        assert_eq!(r.batches.len(), MAX_BATCHES);
        assert_eq!(r.pending(0, 10010, 3), MAX_BATCHES as u64 * 4);
        assert_eq!(r.pending(10000, 10010, 3), 0);
    }

    #[test]
    fn urgent_and_forced_scans_always_run() {
        for frame in 0..9 {
            assert!(scan(frame, true, false, 0));
            assert!(scan(frame, false, true, 0));
            assert!(scan(frame, false, false, 1));
        }
        assert_eq!((0..90).filter(|&f| scan(f, false, false, 0)).count(), 30);
    }
}
