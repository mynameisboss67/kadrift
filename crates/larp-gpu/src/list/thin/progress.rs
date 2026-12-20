//! FIFO chunk progress, protected by the recording mutex. A broadcast
//! satisfies the earliest snapshot. Later waiters re-arm under that mutex.
#[derive(Default)]
pub(super) struct Progress {
    issued: u64,
    completed: u64,
    wake_at: Option<u64>,
}

impl Progress {
    pub(super) fn issue(&mut self) {
        self.issued += 1;
    }

    pub(super) fn pending(&self) -> Option<u64> {
        (self.completed < self.issued).then_some(self.issued)
    }

    pub(super) fn arm(&mut self, target: u64) -> bool {
        if self.completed >= target {
            return false;
        }
        self.wake_at = Some(self.wake_at.map_or(target, |old| old.min(target)));
        true
    }

    pub(super) fn complete(&mut self) -> bool {
        self.completed += 1;
        debug_assert!(self.completed <= self.issued);
        if self.wake_at == Some(self.completed) {
            self.wake_at = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_snapshots_finish_even_if_worker_runs_ahead() {
        use std::sync::{Condvar, Mutex, mpsc};
        use std::time::Duration;

        let mut p = Progress::default();
        for _ in 0..128 {
            p.issue();
        }
        let lock = Mutex::new(p);
        let moved = Condvar::new();
        let (tx, rx) = mpsc::channel();
        std::thread::scope(|scope| {
            for target in [16, 64, 128, 128] {
                let (lock, moved, tx) = (&lock, &moved, tx.clone());
                scope.spawn(move || {
                    let mut p = lock.lock().unwrap();
                    assert!(p.arm(target));
                    tx.send(()).unwrap();
                    while p.arm(target) {
                        let (guard, result) = moved.wait_timeout(p, Duration::from_secs(3)).unwrap();
                        p = guard;
                        assert!(!result.timed_out(), "missing notification for {target}");
                    }
                });
            }
            for _ in 0..4 {
                rx.recv_timeout(Duration::from_secs(3)).unwrap();
            }
            let mut wakes = 0;
            for _ in 0..128 {
                let wake = lock.lock().unwrap().complete();
                if wake {
                    moved.notify_all();
                    wakes += 1;
                }
            }
            assert!((1..=3).contains(&wakes));
        });
    }

    #[test]
    fn only_wake_at_the_earliest_snapshot() {
        let mut p = Progress::default();
        for _ in 0..128 {
            p.issue();
        }
        assert!(p.arm(128));
        assert!(p.arm(32));
        assert!(p.arm(128));
        let mut wakes = Vec::new();
        for i in 1..=128 {
            if p.complete() {
                wakes.push(i);
                assert!(!p.arm(32));
                assert_eq!(p.arm(128), i < 128);
            }
        }
        assert_eq!(wakes, [32, 128]);
        assert_eq!(p.pending(), None);
    }

    #[test]
    fn completion_before_registration_and_between_wake_and_rearm() {
        let mut p = Progress::default();
        p.issue();
        let first = p.pending().unwrap();
        p.issue();
        let last = p.pending().unwrap();
        assert!(p.arm(first) && p.arm(last));
        assert!(p.complete());
        assert!(!p.complete());
        assert!(!p.arm(first) && !p.arm(last));
        p.issue();
        assert!(p.arm(3));
        assert!(p.complete());
    }
}
