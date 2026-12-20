//! Coalesce only eligible identical reads already being decoded by a worker.
//! The caller opts file-backed requests in; memory-backed requests never wait.
use std::collections::{HashMap, VecDeque};
use std::hash::Hash;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

const MAX_ENTRIES: usize = 4096;
const MAX_PENDING: usize = 8;
const SWEEP: usize = 16;
type Bytes = Arc<Vec<u8>>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Path {
    Cached,
    Shared,
    Own,
    Timeout,
    Released,
    Full,
}

pub(super) struct Bucket<K> {
    state: Mutex<Shard<K>>,
    ready: Condvar,
}

impl<K> Default for Bucket<K> {
    fn default() -> Self {
        Self {
            state: Mutex::new(Shard::default()),
            ready: Condvar::new(),
        }
    }
}

struct Shard<K> {
    used: usize,
    order: VecDeque<K>,
    data: HashMap<K, (Bytes, bool)>,
    pending: HashMap<K, Pending>,
}

// Each pending key names a currently executing worker, never queued work.
#[derive(Default)]
struct Pending {
    waiting: bool,
    detail: bool,
}

impl<K> Default for Shard<K> {
    fn default() -> Self {
        Self {
            used: 0,
            order: VecDeque::new(),
            data: HashMap::new(),
            pending: HashMap::new(),
        }
    }
}

impl<K: Eq + Hash + Copy> Shard<K> {
    fn get(&mut self, key: &K) -> Option<Bytes> {
        let (value, used) = self.data.get_mut(key)?;
        *used = true;
        Some(Arc::clone(value))
    }

    // When the RAM budget drops, don't sweep thousands of entries on
    // one worker. Move the last references out of the lock before freeing.
    fn trim(&mut self, budget: usize, inserting: bool) -> [Option<Bytes>; SWEEP] {
        let mut retired = [const { None }; SWEEP];
        for slot in &mut retired {
            if self.used <= budget && (!inserting || self.order.len() < MAX_ENTRIES) {
                break;
            }
            let Some(old) = self.order.pop_front() else { break };
            if let Some((_, referenced)) = self.data.get_mut(&old)
                && std::mem::take(referenced)
            {
                self.order.push_back(old);
                continue;
            }
            if let Some((old, _)) = self.data.remove(&old) {
                self.used -= old.capacity();
                *slot = Some(old);
            }
        }
        retired
    }

    fn insert(&mut self, key: K, value: Bytes, budget: usize) -> [Option<Bytes>; SWEEP] {
        let cost = value.capacity();
        if cost > budget || self.used > budget || self.data.contains_key(&key) {
            return [const { None }; SWEEP];
        }
        // Avoid evicting a full sweep of small blocks for an outlier
        // that cannot fit even if all those blocks are cold. Only inspect
        // the queue for misses much larger than the mean resident block.
        let need = self.used.saturating_sub(budget - cost);
        if self.order.len() > SWEEP && need > (self.used / self.order.len()) * SWEEP {
            let possible: usize = self.order.iter().take(SWEEP)
                .filter_map(|k| self.data.get(k))
                .map(|(data, _)| data.capacity()).sum();
            if possible < need {
                return [const { None }; SWEEP];
            }
        }
        let retired = self.trim(budget - cost, true);
        // Admission is optional. The worker always returns the complete
        // decoded payload even if making room would take another sweep.
        if self.used <= budget - cost && self.order.len() < MAX_ENTRIES {
            self.order.push_back(key);
            self.used += cost;
            self.data.insert(key, (value, false));
        }
        retired
    }
}

struct Owner<'a, K: Eq + Hash> {
    bucket: &'a Bucket<K>,
    key: K,
    armed: bool,
}

impl<K: Eq + Hash + Copy> Owner<'_, K> {
    fn complete(mut self, value: Option<&Bytes>, budget: usize) {
        let (waiting, _retired) = {
            let mut s = self.bucket.lock();
            let retired = value.map(|v| s.insert(self.key, Arc::clone(v), budget));
            self.armed = false;
            (s.pending.remove(&self.key), retired)
        };
        if waiting.is_some_and(|p| p.waiting) {
            self.bucket.ready.notify_all();
        }
    }
}

impl<K: Eq + Hash> Drop for Owner<'_, K> {
    fn drop(&mut self) {
        if self.armed && self.bucket.lock().pending.remove(&self.key).is_some_and(|p| p.waiting) {
            self.bucket.ready.notify_all();
        }
    }
}

impl<K> Bucket<K> {
    fn lock(&self) -> MutexGuard<'_, Shard<K>> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl<K: Eq + Hash + Copy> Bucket<K> {
    #[cfg(test)]
    pub(super) fn load<E>(
        &self,
        key: K,
        budget: usize,
        wait: Option<Duration>,
        fetch: impl FnOnce() -> Result<Bytes, E>,
    ) -> (Path, Result<Bytes, E>) {
        self.load_with_wait_span(key, budget, wait, false, || (), fetch)
    }

    pub(super) fn load_with_wait_span<E, S>(
        &self,
        key: K,
        budget: usize,
        wait: Option<Duration>,
        detail: bool,
        wait_span: impl FnOnce() -> S,
        fetch: impl FnOnce() -> Result<Bytes, E>,
    ) -> (Path, Result<Bytes, E>) {
        let mut state = self.lock();
        let hit = state.get(&key);
        if state.used > budget {
            let retired = state.trim(budget, false);
            drop(state);
            drop(retired);
            if let Some(value) = hit {
                return (Path::Cached, Ok(value));
            }
            state = self.lock();
            if let Some(value) = state.get(&key) {
                return (Path::Cached, Ok(value));
            }
        } else if let Some(hit) = hit {
            return (Path::Cached, Ok(hit));
        }
        let mut owner = None;
        let mut path = Path::Own;
        if let Some(wait) = wait {
            if let Some(pending) = state.pending.get_mut(&key) {
                // The first current detail request never waits for a
                // cold reader of that key. Only followers of an already
                // running detail decode may use the timed wait.
                if !detail || pending.detail {
                    pending.waiting = true;
                    let span = wait_span();
                    let (guard, expired) = self
                        .ready
                        .wait_timeout_while(state, wait, |s| {
                            s.pending.contains_key(&key) && !s.data.contains_key(&key)
                        })
                        .unwrap_or_else(|e| e.into_inner());
                    drop(span);
                    state = guard;
                    if let Some(hit) = state.get(&key) {
                        return (Path::Shared, Ok(hit));
                    }
                    path = if expired.timed_out() {
                        Path::Timeout
                    } else {
                        Path::Released
                    };
                }
            } else if state.pending.len() < MAX_PENDING {
                state.pending.insert(key, Pending { waiting: false, detail });
                owner = Some(Owner {
                    bucket: self,
                    key,
                    armed: true,
                });
            } else {
                path = Path::Full;
            }
        }
        drop(state);
        // No cache/scheduler/file lock during the owner's read or decompression.
        // On expiry or failure a follower independently takes the original path.
        let result = fetch();
        if let Some(owner) = owner {
            owner.complete(result.as_ref().ok(), budget);
        } else if let Ok(ref value) = result {
            let mut g = self.lock();
            let _retired = g.insert(key, Arc::clone(value), budget);
            // A timed-out follower may finish before the original reader.
            let wake = wait.is_some() && g.pending.get(&key).is_some_and(|p| p.waiting);
            drop(g);
            if wake {
                self.ready.notify_all();
            }
        }
        (path, result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Barrier, mpsc};
    use std::thread;
    use std::time::Instant;

    fn bytes(n: u8) -> Bytes {
        Arc::new(vec![n; 8])
    }

    #[test]
    fn first_detail_request_does_not_wait_behind_a_cold_owner() {
        let b = Bucket::default();
        let (started, owner_started) = mpsc::channel();
        let (cold_may_finish, finish) = mpsc::channel();
        thread::scope(|scope| {
            let cache = &b;
            let worker = scope.spawn(move || cache.load(8, 64, Some(Duration::from_secs(3)), || {
                started.send(()).unwrap();
                finish.recv_timeout(Duration::from_secs(3)).unwrap();
                Ok::<_, ()>(bytes(8))
            }));
            owner_started.recv_timeout(Duration::from_secs(3)).unwrap();
            let (path, result) = b.load_with_wait_span(8, 64, Some(Duration::from_secs(3)), true,
                || panic!("first detail reader must not wait on a cold producer"),
                || Ok::<_, ()>(bytes(8)));
            assert_eq!(path, Path::Own);
            assert_eq!(result.unwrap().as_slice(), &[8; 8]);
            assert!(!b.lock().pending[&8].waiting);
            cold_may_finish.send(()).unwrap();
            assert!(worker.join().unwrap().1.is_ok());
        });
        assert!(b.lock().pending.is_empty());
    }

    #[test]
    fn lone_detail_request_starts_without_a_wait_span() {
        let b = Bucket::default();
        let (path, result) = b.load_with_wait_span(12, 64, Some(Duration::from_millis(2)), true,
            || panic!("first detail reader already owns the work"), || {
                assert!(b.lock().pending[&12].detail);
                Ok::<_, ()>(bytes(12))
            });
        assert_eq!(path, Path::Own);
        assert_eq!(result.unwrap().as_slice(), &[12; 8]);
        assert!(b.lock().pending.is_empty());
    }
    fn lookup(b: &Bucket<u32>, k: u32) -> Option<Bytes> {
        b.lock().get(&k)
    }
    fn await_pending_waiter(b: &Bucket<u32>, key: u32) {
        let end = Instant::now() + Duration::from_secs(3);
        loop {
            if b.lock().pending.get(&key).is_some_and(|p| p.waiting) {
                return;
            }
            assert!(Instant::now() < end, "no waiter");
            thread::yield_now();
        }
    }

    #[test]
    fn clock_keeps_hot_entries_and_active_copies_survive_eviction() {
        let b = Bucket::default();
        for k in 0..2 {
            b.lock().insert(k, bytes(k as u8), 16);
        }
        let hold = lookup(&b, 0).unwrap();
        b.lock().insert(2, bytes(2), 16);
        assert!(lookup(&b, 1).is_none());
        assert!(lookup(&b, 0).is_some());
        for k in 3..9 {
            b.lock().insert(k, bytes(k as u8), 16);
        }
        assert_eq!(hold.as_slice(), &[0; 8]);
        assert_eq!(b.lock().used, 16);
    }

    #[test]
    fn smaller_budget_reclaims_in_steps_and_preserves_a_readers_bytes() {
        let b = Bucket::default();
        for k in 0..64 {
            b.lock().insert(k, bytes(k as u8), 512);
        }
        let hold = lookup(&b, 0).unwrap();
        let (_, first) = b.load(63, 64, None, || Err::<Bytes, _>(()));
        assert_eq!(first.unwrap().as_slice(), &[63; 8]);
        assert!(b.lock().used >= (64 - SWEEP) * 8);
        for k in 0..10 {
            let (_, result) = b.load(100 + k, 64, None, || Ok::<_, ()>(bytes(99)));
            assert_eq!(result.unwrap().as_slice(), &[99; 8]);
        }
        assert!(b.lock().used <= 64);
        assert_eq!(hold.as_slice(), &[0; 8]);
    }

    #[test]
    fn oversized_miss_preserves_small_blocks_and_returns_the_entire_read() {
        let b = Bucket::default();
        for k in 0..64 {
            b.lock().insert(k, bytes(k as u8), 512);
        }
        let (_, result) = b.load(70, 512, None, || Ok::<_, ()>(Arc::new(vec![77; 512])));
        assert_eq!(result.unwrap().as_slice(), &[77; 512]);
        assert!(lookup(&b, 70).is_none());
        let s = b.lock();
        assert_eq!(s.data.len(), 64);
        assert_eq!(s.used, 512);
        assert!(s.pending.is_empty());
    }

    #[test]
    fn concurrent_inserts_charge_once_and_reject_oversized_values() {
        let b = Bucket::default();
        for _ in 0..4 {
            b.lock().insert(1, bytes(3), 8);
        }
        assert!(lookup(&b, 2).is_none());
        b.lock().insert(3, Arc::new(vec![0; 9]), 8);
        let mut s = b.lock();
        assert_eq!((s.used, s.order.len()), (8, 1));
        assert_eq!(s.get(&1).unwrap().as_slice(), &[3; 8]);
        assert!(!s.data.contains_key(&3));
    }

    #[test]
    fn exact_concurrent_miss_loads_once_and_future_requests_hit() {
        let b = Bucket::default();
        thread::scope(|s| {
            let (go, ok) = mpsc::channel::<()>();
            let owner = s.spawn(|| {
                b.load(5, 16, Some(Duration::ZERO), move || {
                    ok.recv().unwrap();
                    Ok::<_, ()>(bytes(8))
                })
            });
            while !b.lock().pending.contains_key(&5) {
                thread::yield_now();
            }
            let follower = s.spawn(|| {
                b.load(5, 16, Some(Duration::from_secs(6)), || {
                    panic!("duplicate read")
                })
            });
            await_pending_waiter(&b, 5);
            go.send(()).unwrap();
            let (p, a) = owner.join().unwrap();
            let (q, v): (_, Result<_, ()>) = follower.join().unwrap();
            assert_eq!(p, Path::Own);
            assert_eq!(q, Path::Shared);
            assert!(Arc::ptr_eq(&a.unwrap(), &v.unwrap()));
        });
        let (path, x): (_, Result<_, ()>) = b.load(5, 16, None, || panic!("cache miss"));
        assert_eq!(path, Path::Cached);
        assert_eq!(&**x.unwrap(), &[8; 8]);
        assert!(b.lock().pending.is_empty());
    }

    #[test]
    fn slow_owner_timeout_does_not_cancel_owner_or_steal_its_slot() {
        let b = Bucket::default();
        let gate = Barrier::new(2);
        thread::scope(|s| {
            let worker = || {
                b.load(9, 8, Some(Duration::ZERO), || {
                    gate.wait();
                    Ok::<_, ()>(bytes(1))
                })
            };
            let h = s.spawn(worker);
            while !b.lock().pending.contains_key(&9) {
                thread::yield_now();
            }
            let (p, result) = b.load(9, 8, Some(Duration::ZERO), || Ok::<_, ()>(bytes(1)));
            assert_eq!(p, Path::Timeout);
            assert!(result.is_ok());
            assert!(b.lock().pending.contains_key(&9));
            gate.wait();
            assert!(h.join().unwrap().1.is_ok());
        });
        let state = b.lock();
        assert!(state.pending.is_empty());
        assert_eq!(state.used, 8);
    }

    #[test]
    fn read_failure_and_unwind_release_waiter_without_caching_an_error() {
        for abort in [false, true] {
            let b = Bucket::default();
            thread::scope(|s| {
                let (go, ok) = mpsc::channel::<()>();
                let owner = s.spawn(|| {
                    b.load(5, 16, Some(Duration::ZERO), move || {
                        ok.recv().unwrap();
                        if abort {
                            panic!("injected owner failure");
                        }
                        Err::<Bytes, _>("EOF")
                    })
                });
                while !b.lock().pending.contains_key(&5) {
                    thread::yield_now();
                }
                let fallback = s.spawn(|| {
                    b.load(5, 16, Some(Duration::from_secs(6)), || {
                        Err::<Bytes, _>("own EOF")
                    })
                });
                await_pending_waiter(&b, 5);
                go.send(()).unwrap();
                let result = owner.join();
                if abort {
                    assert!(result.is_err());
                } else {
                    assert_eq!(result.unwrap().1.unwrap_err(), "EOF");
                }
                let (p, v) = fallback.join().unwrap();
                assert_eq!(p, Path::Released);
                assert_eq!(v.unwrap_err(), "own EOF");
            });
            assert!(b.lock().pending.is_empty());
            assert!(lookup(&b, 5).is_none());
        }
    }

    #[test]
    fn pending_budget_overflow_does_not_wait_or_drop_reads_and_rollback_bypasses_gate() {
        let b = Bucket::default();
        for k in 0..MAX_PENDING {
            b.lock().pending.insert(k as u32, Pending::default());
        }
        let (p, result) = b.load(999, 64, Some(Duration::from_secs(1)), || {
            Ok::<_, ()>(bytes(7))
        });
        assert_eq!(p, Path::Full);
        assert_eq!(*result.unwrap(), vec![7; 8]);
        let (p, result) = b.load(0, 64, None, || Ok::<_, ()>(bytes(3)));
        assert_eq!(p, Path::Own);
        assert_eq!(*result.unwrap(), vec![3; 8]);
        assert_eq!(b.lock().pending.len(), MAX_PENDING);
    }
}
