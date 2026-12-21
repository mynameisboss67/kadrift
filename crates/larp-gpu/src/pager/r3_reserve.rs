use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};

const MIB: usize = 1 << 20;
// Follow VODKA's smaller reserve for returned pages, only under measured RAM pressure.
const PRESSURED_KEEP: u32 = ((64 * MIB) / super::PAGE) as u32;
// Bound both OS calls and touched bitmap words on each maintenance wake.
const MAX_CALLS: usize = 8;
const MAX_PAGES: u32 = ((16 * MIB) / super::PAGE) as u32;
const MAX_WORDS: usize = 128;

static PRESSURED: AtomicBool = AtomicBool::new(false);
static RELEASED_PAGES: AtomicU32 = AtomicU32::new(0);
static FAILURES: AtomicU32 = AtomicU32::new(0);

pub(super) fn effective_limit(stock: u32) -> u32 {
    if PRESSURED.load(Relaxed) {
        stock.min(PRESSURED_KEEP)
    } else {
        stock
    }
}

pub(super) fn update_pressure(available_ram: Option<u64>) -> bool {
    let active = crate::staging::low_physical_ram(available_ram, PRESSURED.load(Relaxed));
    PRESSURED.store(active, Relaxed);
    active
}

pub(super) fn kick(work: fn(Option<u64>, bool)) {
    use std::{
        sync::{OnceLock, mpsc},
        time::{Duration, Instant},
    };
    static TX: OnceLock<Option<mpsc::SyncSender<()>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        if std::env::var("LARP_R3_RAM_RESERVE").as_deref() != Ok("1") {
            return None;
        }
        let (tx, rx) = mpsc::sync_channel(0);
        std::thread::Builder::new()
            .name("larp-ram-reserve".into())
            .spawn(move || {
                // Fixed delay gate keeps release work at most once per second
                // even if the caller's periodic window restarts early.
                let mut last_work: Option<Instant> = None;
                let mut last_log: Option<Instant> = None;
                for () in rx {
                    let now = Instant::now();
                    if last_work.is_some_and(|t| now.duration_since(t) < Duration::from_secs(1)) {
                        continue;
                    }
                    last_work = Some(now);
                    let log =
                        last_log.is_none_or(|t| now.duration_since(t) >= Duration::from_secs(15));
                    if log {
                        last_log = Some(now);
                    }
                    work(crate::host::available_physical_ram(), log);
                    if PRESSURED.load(Relaxed) || crate::cardmem::settings_trim_active() {
                        crate::host::trim_system_list_scratch();
                    }
                    // The callback has released STATE. Only touch idle read
                    // blocks here, never while holding the pager lock.
                    crate::cardmem::stream_ram_sample(PRESSURED.load(Relaxed));
                }
            })
            .ok()?;
        Some(tx)
    });
    if let Some(tx) = tx {
        let _ = tx.try_send(());
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct Trimmed {
    pages: u32,
    failed: u32,
}

pub(super) fn note_trim(trim: Trimmed) {
    if trim.pages != 0 {
        RELEASED_PAGES.fetch_add(trim.pages, Relaxed);
    }
    if trim.failed != 0 {
        FAILURES.fetch_add(trim.failed, Relaxed);
    }
}

pub(super) fn counts() -> (u32, u32) {
    (RELEASED_PAGES.load(Relaxed), FAILURES.load(Relaxed))
}

/// Only inspect pages already known free and committed. Keep that state if
/// decommit fails; normal allocation may use those pages without recommit.
pub(super) fn trim(
    bits: &mut [u64],
    kept: &mut u32,
    cursor: &mut usize,
    limit: u32,
    mut decommit: impl FnMut(u32, u32) -> bool,
) -> Trimmed {
    let mut out = Trimmed::default();
    if bits.is_empty() || *kept <= limit {
        return out;
    }
    let pages = bits.len() * 64;
    *cursor %= pages;
    let mut left = MAX_PAGES;
    let mut scan = (bits.len() + 1).min(MAX_WORDS);
    for _ in 0..MAX_CALLS {
        if *kept <= limit || left == 0 || scan == 0 {
            break;
        }
        let at = loop {
            let from = *cursor;
            let word = bits[from / 64] >> (from % 64);
            scan -= 1;
            if word != 0 {
                break from + word.trailing_zeros() as usize;
            }
            *cursor = ((from / 64 + 1) * 64) % pages;
            if scan == 0 {
                return out;
            }
        };
        let maximum = left.min(*kept - limit) as usize;
        let mut len = 0usize;
        while len < maximum && at + len < pages {
            let end = at + len;
            let bit = end % 64;
            let run = ((bits[end / 64] >> bit).trailing_ones() as usize).min(64 - bit);
            let take = run.min(maximum - len);
            len += take;
            if run < 64 - bit {
                break;
            }
        }
        *cursor = (at + len) % pages;
        left -= len as u32;
        if !decommit(at as u32, len as u32) {
            out.failed += 1;
            continue;
        }
        // Change only successfully returned pages. Whole-word masks
        // shorten the time the allocator lock stays held during trimming.
        let mut p = at;
        while p < at + len {
            let first = p % 64;
            let n = (at + len - p).min(64 - first);
            let mask = (u64::MAX >> (64 - n)) << first;
            bits[p / 64] &= !mask;
            p += n;
        }
        *kept -= len as u32;
        out.pages += len as u32;
    }
    out
}

#[cfg(test)]
mod trim_tests {
    use super::*;
    #[test]
    fn holes_keep_owners_and_failed_pages_never_disappear() {
        let mut bits = [0x8000000000000001, u64::MAX, 0x3, 0x11111111];
        let before = bits;
        let mut shadow = before;
        let mut kept = bits.iter().map(|x| x.count_ones()).sum::<u32>();
        let mut cursor = 0;
        let mut calls = 0;
        let x = trim(&mut bits, &mut kept, &mut cursor, 2, |start,len| {
            calls += 1;
            if start == 0 { return false; }
            for p in start as usize..(start + len) as usize {
                let b = &mut shadow[p/64];
                assert_ne!(*b & (1u64 << (p%64)),0);
                *b &= !(1u64 << (p%64));
            }
            true
        });
        assert!(calls <= MAX_CALLS && x.failed == 1 && x.pages > 0);
        assert_eq!(bits,shadow);
        assert_eq!(kept,bits.iter().map(|x| x.count_ones()).sum::<u32>());
        assert_ne!(bits[0]&1,0);
    }
    #[test]
    fn fragmented_cache_makes_bounded_progress_and_stops_at_limit() {
        let mut bits = [0x5555555555555555; 32];
        let mut cursor = 0;
        let mut kept = 32 * 32;
        for _ in 0..200 {
            let x = trim(&mut bits, &mut kept, &mut cursor, 77, |_,_| true);
            assert!(x.pages <= 8 && kept >= 77);
        }
        assert_eq!(kept,77);
    }
}
