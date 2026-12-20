use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub(super) struct Wake {
    lock: Mutex<()>,
    changed: Condvar,
}

impl Wake {
    const fn new() -> Self {
        Self { lock: Mutex::new(()), changed: Condvar::new() }
    }

    pub(super) fn signal(&self) {
        let _held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        self.changed.notify_all();
    }

    pub(super) fn wait(
        &self,
        started: Instant,
        budget: Option<Duration>,
        ready: impl Fn() -> bool,
        mut on_wake: impl FnMut(bool),
    ) {
        let mut held = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        while !ready() {
            let rest = budget.map_or(Duration::from_secs(1), |left| left.saturating_sub(started.elapsed()));
            if rest.is_zero() {
                break;
            }
            let (next, wake) = self.changed.wait_timeout(held, rest).unwrap_or_else(|e| e.into_inner());
            held = next;
            // "Not timeout" may also be a spurious or unrelated wake.
            on_wake(wake.timed_out());
        }
    }
}

const CHANNELS: usize = 64;
static WAKES: [Wake; CHANNELS] = [const { Wake::new() }; CHANNELS];

pub(super) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_R3_PSO_KEYED_WAIT").is_ok_and(|v| v.trim() == "1"))
}

fn hex(b: u8) -> usize {
    match b {
        b'0'..=b'9' => usize::from(b - b'0'),
        b'a'..=b'f' => usize::from(b - b'a' + 10),
        _ => usize::from(b),
    }
}

fn shard(key: &str) -> usize {
    match key.as_bytes() {
        [a, b, ..] => ((hex(*a) << 4) | hex(*b)) & (CHANNELS - 1),
        _ => 0,
    }
}

#[inline]
pub(super) fn of(key: &str) -> &'static Wake {
    &WAKES[if enabled() { shard(key) } else { 0 }]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU8, Ordering};
    use std::sync::mpsc;

    #[test]
    fn stable_bucket_for_the_same_canonical_key() {
        let key = "a22a34744";
        assert_eq!(shard(key), shard(&key.to_owned()));
        assert_ne!(shard("a22"), shard("a32"));
        assert_eq!(shard("a22"), shard("e22"));
    }

    #[test]
    fn completed_before_registration_returns_without_waiting() {
        let w = Wake::new();
        let made = OnceLock::new();
        made.set(None::<u8>).unwrap();
        w.signal();
        w.wait(Instant::now(), None, || made.get().is_some(), |_| panic!("already complete"));
    }

    #[test]
    fn a_colliding_wakeup_does_not_consume_result_or_restart_a_deadline() {
        let w = Wake::new();
        let n = AtomicU8::new(0);
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::scope(|s| {
            let w = &w;
            let n = &n;
            let t = s.spawn(move || {
                let sent = Cell::new(false);
                let at = Instant::now();
                w.wait(
                    at,
                    Some(Duration::from_millis(60)),
                    || {
                        if !sent.replace(true) {
                            ready_tx.send(()).unwrap();
                        }
                        n.load(Ordering::Acquire) == 2
                    },
                    |_| {},
                );
                assert!(at.elapsed() >= Duration::from_millis(59));
            });
            ready_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            for _ in 0..5 {
                w.signal();
            }
            t.join().unwrap();
        });
        assert_eq!(n.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn first_warm_failure_does_not_unblock_before_demanded_retry() {
        let w = Wake::new();
        let made = OnceLock::new();
        let (armed_tx, armed_rx) = mpsc::channel();
        let (woke_tx, woke_rx) = mpsc::channel();
        std::thread::scope(|s| {
            let w = &w;
            let made = &made;
            let t = s.spawn(move || {
                let sent = Cell::new(false);
                w.wait(
                    Instant::now(),
                    Some(Duration::from_secs(3)),
                    || {
                        if !sent.replace(true) {
                            armed_tx.send(()).unwrap();
                        }
                        made.get().is_some()
                    },
                    |_| { let _ = woke_tx.send(()); },
                );
                assert_eq!(made.get(), Some(&Some(1234)));
            });
            armed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            // The first attempt is deferred (not terminal); a signal is not a result.
            w.signal();
            woke_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(made.get().is_none());
            made.set(Some(1234)).unwrap();
            w.signal();
            t.join().unwrap();
        });
    }

    fn wake_burst(global: bool) -> usize {
        const EVENTS: usize = 128;
        let wanted = Wake::new();
        let other = Wake::new();
        let sending = if global { &wanted } else { &other };
        let made = OnceLock::new();
        let (armed_tx, armed_rx) = mpsc::channel();
        let (woke_tx, woke_rx) = mpsc::channel();
        std::thread::scope(|s| {
            let w = &wanted;
            let made = &made;
            let t = s.spawn(move || {
                let sent = Cell::new(false);
                w.wait(
                    Instant::now(),
                    Some(Duration::from_secs(3)),
                    || {
                        if !sent.replace(true) {
                            armed_tx.send(()).unwrap();
                        }
                        made.get().is_some()
                    },
                    |_| { let _ = woke_tx.send(()); },
                );
                assert_eq!(made.get(), Some(&Some(7)));
            });
            armed_rx.recv_timeout(Duration::from_secs(2)).unwrap();
            let mut count = 0;
            for _ in 0..EVENTS {
                sending.signal();
                if global {
                    woke_rx.recv_timeout(Duration::from_secs(2)).unwrap();
                    count += 1;
                }
            }
            made.set(Some(7)).unwrap();
            wanted.signal();
            t.join().unwrap();
            count + woke_rx.try_iter().count()
        })
    }

    #[test]
    fn unrelated_completions_do_not_wake_a_mandatory_wait_on_another_bucket() {
        let global = wake_burst(true);
        let partitioned = wake_burst(false);
        eprintln!("128 other completions + same result, observed wake callbacks: {global} -> {partitioned}");
        assert!(global >= 129);
        assert!(partitioned < 16);
    }
}
