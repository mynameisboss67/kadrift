use std::cell::Cell;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::hash::Hash;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

type Completion = OnceLock<Result<(), String>>;

#[derive(Debug)]
pub(super) struct Flights<K>(Mutex<HashMap<K, (Arc<Completion>, usize)>>);

impl<K> Default for Flights<K> {
    fn default() -> Self {
        Self(Mutex::new(HashMap::new()))
    }
}

struct Lease<'a, K: Eq + Hash> {
    flights: &'a Flights<K>,
    key: K,
    cell: Arc<Completion>,
}

impl<K: Eq + Hash> Drop for Lease<'_, K> {
    fn drop(&mut self) {
        let mut table = self.flights.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cell, n)) = table.get_mut(&self.key)
            && Arc::ptr_eq(cell, &self.cell)
        {
            *n -= 1;
            if *n == 0 {
                table.remove(&self.key);
            }
        }
    }
}

thread_local! { static INSIDE: Cell<bool> = const { Cell::new(false) }; }

struct InConverter;
impl Drop for InConverter {
    fn drop(&mut self) {
        INSIDE.set(false);
    }
}

impl<K: Copy + Eq + Hash> Flights<K> {
    fn lease(&self, key: K) -> Lease<'_, K> {
        let mut table = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let (cell, n) = table
            .entry(key)
            .or_insert_with(|| (Arc::new(OnceLock::new()), 0));
        if cell.get().is_some() {
            // Old waiters keep their result. After a new miss, retry even when
            // a descheduled waiter still holds a lease on the old cohort (failure
            // or an unreadable published entry since removed by the decoder).
            *cell = Arc::new(OnceLock::new());
            *n = 0;
        }
        *n += 1;
        Lease {
            flights: self,
            key,
            cell: cell.clone(),
        }
    }

    /// The table lock never spans conversion, disk I/O, or a waiter. Nested
    /// dependencies bypass the gate rather than form a cycle across converters.
    pub(super) fn run(
        &self,
        key: K,
        produce: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        if INSIDE.get() {
            return produce();
        }
        let lease = self.lease(key);
        lease
            .cell
            .get_or_init(|| {
                INSIDE.set(true);
                let _guard = InConverter;
                produce()
            })
            .clone()
    }
}

struct Unpublished(Option<PathBuf>);
impl Drop for Unpublished {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A leftover from a stopped process must never be treated as published data.
/// Do not truncate or remove another writer's temporary file on a collision.
pub(super) fn publish(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("cache entry has no parent"))?;
    std::fs::create_dir_all(dir)?;
    let (mut tmp, mut file) = loop {
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".tmp-{}-{n}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&tmp) {
            Ok(f) => break (Unpublished(Some(tmp)), f),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    };
    let written = write(&mut file);
    drop(file);
    written?;
    std::fs::rename(tmp.0.as_ref().expect("unpublished path"), path)?;
    // Nothing remains at the temporary name after a successful rename.
    // Avoid re-opening that name for deletion after success.
    tmp.0.take();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::Barrier;
    use std::sync::atomic::AtomicUsize;
    use std::thread;
    use std::time::{Duration, Instant};

    fn wait_count(g: &Flights<u64>, key: u64, n: usize) {
        let until = Instant::now() + Duration::from_secs(8);
        while g.0.lock().unwrap().get(&key).map(|p| p.1) != Some(n) {
            assert!(
                Instant::now() < until,
                "workers did not arrive at the cache gate"
            );
            thread::yield_now();
        }
    }

    #[test]
    fn concurrent_misses_share_one_producer_and_prune_completed_entries() {
        let g = Flights::default();
        let starts = AtomicUsize::new(0);
        let b = Barrier::new(12);
        thread::scope(|s| {
            let jobs: Vec<_> = (0..12)
                .map(|_| {
                    s.spawn(|| {
                        b.wait();
                        g.run(1, || {
                            starts.fetch_add(1, Ordering::SeqCst);
                            wait_count(&g, 1, 12);
                            Ok(())
                        })
                    })
                })
                .collect();
            for job in jobs {
                assert_eq!(job.join().unwrap(), Ok(()));
            }
        });
        assert_eq!(starts.load(Ordering::SeqCst), 1);
        assert!(g.0.lock().unwrap().is_empty());
    }

    #[test]
    fn different_keys_make_progress_in_parallel() {
        let g = Flights::default();
        let (arrive, arrived) = std::sync::mpsc::channel();
        thread::scope(|s| {
            let mut releases = Vec::new();
            for key in 0..6 {
                let (release, gate) = std::sync::mpsc::channel();
                releases.push(release);
                let g = &g;
                let arrive = arrive.clone();
                s.spawn(move || {
                    g.run(key, || {
                        arrive.send(key).unwrap();
                        gate.recv_timeout(Duration::from_secs(8)).unwrap();
                        Ok(())
                    })
                    .unwrap();
                });
            }
            let mut keys: Vec<_> = (0..6)
                .map(|_| arrived.recv_timeout(Duration::from_secs(6)).unwrap())
                .collect();
            keys.sort_unstable();
            assert_eq!(keys, vec![0, 1, 2, 3, 4, 5]);
            for tx in releases {
                tx.send(()).unwrap();
            }
        });
        assert!(g.0.lock().unwrap().is_empty());
    }

    #[test]
    fn a_failed_cohort_wakes_everyone_and_next_request_can_retry() {
        let g = Flights::default();
        let n = AtomicUsize::new(0);
        thread::scope(|s| {
            let jobs: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        g.run(17, || {
                            n.fetch_add(1, Ordering::SeqCst);
                            wait_count(&g, 17, 8);
                            Err("write failed".into())
                        })
                    })
                })
                .collect();
            for j in jobs {
                assert_eq!(j.join().unwrap(), Err("write failed".to_owned()));
            }
        });
        assert_eq!(n.load(Ordering::SeqCst), 1);
        assert!(g.run(17, || Ok(())).is_ok());
        assert!(g.0.lock().unwrap().is_empty());
    }

    #[test]
    fn new_request_can_retry_even_when_a_waiter_of_the_failed_cohort_is_suspended() {
        let g = Flights::default();
        let stale = g.lease(1u64);
        stale.cell.set(Err("first failure".to_owned())).unwrap();
        let fresh = g.lease(1);
        assert!(!Arc::ptr_eq(&stale.cell, &fresh.cell));
        drop(stale);
        assert_eq!(g.0.lock().unwrap().get(&1).unwrap().1, 1);
        assert!(g.run(1, || Ok(())).is_ok());
        assert_eq!(fresh.cell.get(), Some(&Ok(())));
        drop(fresh);
        assert!(g.0.lock().unwrap().is_empty());
    }

    #[test]
    fn deleted_successful_entry_is_rebuilt_despite_a_suspended_previous_waiter() {
        let g = Flights::default();
        let d = TestDir::new();
        let path = d.0.join("key");
        let stale = g.lease(1u64);
        std::fs::write(&path, b"unreadable-cache-encoding").unwrap();
        stale.cell.set(Ok(())).unwrap();
        std::fs::remove_file(&path).unwrap();
        assert_eq!(
            g.run(1, || publish(&path, |f| f.write_all(b"valid"))
                .map_err(|e| e.to_string())),
            Ok(())
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"valid");
        drop(stale);
        assert!(g.0.lock().unwrap().is_empty());
    }

    #[test]
    fn panic_during_one_conversion_does_not_leave_a_stuck_flight() {
        let g = Flights::default();
        let began = std::sync::Barrier::new(2);
        thread::scope(|s| {
            let h = s.spawn(|| {
                g.run(4, || {
                    began.wait();
                    wait_count(&g, 4, 2);
                    panic!("injected panic")
                })
            });
            began.wait();
            assert!(g.run(4, || Ok(())).is_ok());
            assert!(h.join().is_err());
        });
        assert!(g.0.lock().unwrap().is_empty());
        assert!(g.run(4, || Ok(())).is_ok());
    }

    #[test]
    fn nested_requests_do_not_wait_on_a_gate_held_by_their_caller() {
        let g = Flights::default();
        assert_eq!(g.run(4, || g.run(4, || Ok(()))), Ok(()));
        assert!(g.0.lock().unwrap().is_empty());
    }

    static TEMPS: AtomicU64 = AtomicU64::new(0);
    struct TestDir(PathBuf);
    impl TestDir {
        fn new() -> Self {
            let d = std::env::temp_dir().join(format!(
                "larp-shader-test-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos(),
                TEMPS.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir(&d).unwrap();
            Self(d)
        }
    }
    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn readers_see_only_published_complete_bytes_not_partial_writes() {
        let dir = TestDir::new();
        let path = dir.0.join("key");
        publish(&path, |f| f.write_all(b"old")).unwrap();
        publish(&path, |f| {
            f.write_all(b"first")?;
            f.flush()?;
            assert_eq!(std::fs::read(&path)?, b"old");
            f.write_all(b" second")?;
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first second");
        assert_eq!(std::fs::read_dir(&dir.0).unwrap().count(), 1);
    }

    #[test]
    fn interrupted_writes_never_publish_and_an_existing_entry_survives() {
        let dir = TestDir::new();
        for old in [false, true] {
            let path = dir.0.join(if old { "old" } else { "new" });
            if old {
                std::fs::write(&path, b"complete-before").unwrap();
            }
            assert!(
                publish(&path, |f| {
                    f.write_all(b"incomplete")?;
                    Err(std::io::Error::other("injected interrupt"))
                })
                .is_err()
            );
            if old {
                assert_eq!(std::fs::read(&path).unwrap(), b"complete-before");
            } else {
                assert!(!path.exists());
            }
            assert!(std::fs::read_dir(&dir.0).unwrap().all(|e| {
                !e.unwrap()
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".tmp-")
            }));
        }
    }

    #[test]
    fn orphan_is_ignored_even_if_it_reuses_a_pid() {
        let dir = TestDir::new();
        let orphan = dir.0.join(format!(".tmp-{}-0", std::process::id()));
        std::fs::write(&orphan, b"partial from old process").unwrap();
        let path = dir.0.join("key");
        publish(&path, |f| f.write_all(b"fresh")).unwrap();
        let mut v = Vec::new();
        File::open(&path).unwrap().read_to_end(&mut v).unwrap();
        assert_eq!(v, b"fresh");
        assert_eq!(std::fs::read(orphan).unwrap(), b"partial from old process");
    }
}
