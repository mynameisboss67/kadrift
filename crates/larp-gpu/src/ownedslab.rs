//! Host copies of memory the GPU owns outside the title's alias pool
//! (`crate::shadow`'s owned copies), placed in heaps shared by many.
//!
//! Each such copy was a committed buffer of its own. Making one is a call
//! into the kernel, 1 to 3 ms on an RTX 5060, on the title's render thread
//! that binds the view asking for it. A frame reset made about 210 of them
//! in one frame (190 to 370 ms of the reset's stall), and the world's entry
//! 2,320 (640 ms). Placing a buffer in a heap made already takes
//! microseconds.
//!
//! A copy is placed at the next free offset of the heap made last, and a
//! range is never placed twice: a heap is zeroed when it is made, so a copy
//! starts with zeroed bytes, as a committed buffer did. When a copy does not
//! fit, a new heap is made and the last one is let go here: each placed copy
//! holds its heap (`crate::poolheap::hold`), so a heap goes with the last
//! copy in it, after the card is done with that copy. A copy larger than
//! [`LARGEST`] is committed as before, and so is one whose heap or placement
//! the host refuses.
//!
//! **What heaps keep.** A copy that lives on keeps its whole heap, with the
//! ranges of copies gone before it. So the bytes of the copies alive
//! (`Counts::live`) and of the heaps they keep (`Counts::kept`) are
//! counted, and a heap is made only while the heaps kept, with it, stay
//! within twice the copies alive and [`SLACK`] ([`may_grow`]). Past that a
//! copy is committed on its own until copies are let go. So the heaps
//! kept never pass twice the most bytes of copies alive at once, the slack
//! and the heap being filled; a committed buffer each kept the bytes alive.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_DESC, D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, ID3D12Heap,
};

/// The bytes of a heap.
const HEAP: u64 = 16 << 20;
/// A smaller GPU heap when the card is pressured and another full heap would
/// exceed the growth allowance or leave room in already fragmented heaps.
const PRESSURED_HEAP: u64 = 8 << 20;
const PRESSURED_IDLE: Duration = Duration::from_secs(6);
/// The largest copy placed: one heap holds 16 of them at least.
const LARGEST: u64 = 1 << 20;
/// A buffer's placement alignment.
const ALIGN: u64 = 1 << 16;
/// What the heaps kept may hold past twice the copies alive.
const SLACK: u64 = 64 << 20;

/// The bytes of copies placed and alive, and of the heaps that hold them
/// (with the one placed in now).
#[derive(Default)]
struct Counts {
    live: AtomicU64,
    kept: AtomicU64,
}

static COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};

/// A heap's share of `Counts::kept`, given back when the last copy in it
/// and the heap's turn as the one placed in are over.
struct Book {
    counts: &'static Counts,
    size: u64,
}

impl Drop for Book {
    fn drop(&mut self) {
        self.counts.kept.fetch_sub(self.size, Relaxed);
    }
}

/// A copy's place: kept with the copy, it counts the copy's bytes as alive
/// and its heap as kept until the copy is let go.
pub(crate) struct Placed {
    book: Arc<Book>,
    bytes: u64,
}

impl Drop for Placed {
    fn drop(&mut self) {
        self.book.counts.live.fetch_sub(self.bytes, Relaxed);
    }
}

/// Where in a heap whose next free offset is `next` a buffer of `size`
/// bytes goes (the offset, and the next free one after it); `None` if it
/// does not fit.
fn fit(heap_size: u64, next: u64, size: u64) -> Option<(u64, u64)> {
    let at = next.checked_next_multiple_of(ALIGN)?;
    let end = at.checked_add(size.checked_next_multiple_of(ALIGN)?)?;
    (end <= heap_size).then_some((at, end))
}

/// Whether one more heap may be made for a copy of `size` bytes, with
/// `live` bytes of copies alive and `kept` bytes of heaps kept.
fn may_grow(live: u64, kept: u64, size: u64, heap_size: u64) -> bool {
    kept.saturating_add(heap_size)
        <= live
            .saturating_add(size)
            .saturating_mul(2)
            .saturating_add(SLACK)
}

fn next_heap_size(live: u64, kept: u64, size: u64, pressured: bool) -> Option<u64> {
    let fits_normal = may_grow(live, kept, size, HEAP);
    if pressured && (!fits_normal || kept.saturating_sub(live) >= HEAP) {
        may_grow(live, kept, size, PRESSURED_HEAP).then_some(PRESSURED_HEAP)
    } else {
        fits_normal.then_some(HEAP)
    }
}

/// The heap placed in now, and its next free offset.
struct Now<H> {
    heap: H,
    next: u64,
    book: Arc<Book>,
    idle_since: Option<Instant>,
}

/// The heaps copies are placed in, of `H` (a host heap; a stand-in in the
/// tests).
struct Slabs<H> {
    counts: &'static Counts,
    now: Option<Now<H>>,
}

impl<H: Clone> Slabs<H> {
    /// A heap and an offset in it, never placed before, for a buffer of
    /// `size` bytes, made by `make` if the last does not hold it; `None`
    /// for a copy to commit on its own.
    fn place(
        &mut self,
        size: u64,
        pressured: bool,
        make: impl FnOnce(u64) -> Option<H>,
    ) -> Option<(H, u64, Placed)> {
        if size == 0 || size > LARGEST {
            return None;
        }
        let bytes = size.next_multiple_of(ALIGN);
        let counts = self.counts;
        if let Some(n) = self.now.as_mut()
            && let Some((at, end)) = fit(n.book.size, n.next, bytes)
        {
            n.next = end;
            n.idle_since = None;
            counts.live.fetch_add(bytes, Relaxed);
            let placed = Placed {
                book: n.book.clone(),
                bytes,
            };
            return Some((n.heap.clone(), at, placed));
        }
        // The last heap is let go here: the copies in it hold it.
        self.now = None;
        let heap_size = next_heap_size(
            counts.live.load(Relaxed),
            counts.kept.load(Relaxed),
            bytes,
            pressured,
        )?;
        let (at, end) = fit(heap_size, 0, bytes)?;
        let heap = make(heap_size)?;
        counts.kept.fetch_add(heap_size, Relaxed);
        let book = Arc::new(Book { counts, size: heap_size });
        counts.live.fetch_add(bytes, Relaxed);
        let placed = Placed {
            book: book.clone(),
            bytes,
        };
        self.now = Some(Now {
            heap: heap.clone(),
            next: end,
            book,
            idle_since: None,
        });
        Some((heap, at, placed))
    }

    fn take_idle(&mut self, now: Instant, pressured: bool) -> Option<Now<H>> {
        let current = self.now.as_mut()?;
        if !pressured || Arc::strong_count(&current.book) != 1 {
            current.idle_since = None;
            return None;
        }
        let idle_since = *current.idle_since.get_or_insert(now);
        if now.duration_since(idle_since) < PRESSURED_IDLE {
            return None;
        }
        // Never reuse the old ranges. A resource that outlives its logical
        // placement independently holds a COM reference to the original heap.
        self.now.take()
    }
}

// The two heap types have different budgets and mapping requirements.
// Do not let system memory occupancy prevent a VRAM allocation or vice
// versa. A slab never reuses a range, so a partial copy still starts zeroed.
static SHARED_COUNTS: Counts = Counts {
    live: AtomicU64::new(0),
    kept: AtomicU64::new(0),
};
static SLABS: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &COUNTS, now: None });
static SHARED: Mutex<Slabs<ID3D12Heap>> = Mutex::new(Slabs { counts: &SHARED_COUNTS, now: None });

/// Logical aligned live bytes and heap-book ownership for card and PC slabs.
pub(crate) fn r2_counts() -> [u64; 4] {
    [COUNTS.live.load(Relaxed),COUNTS.kept.load(Relaxed),SHARED_COUNTS.live.load(Relaxed),SHARED_COUNTS.kept.load(Relaxed)]
}

/// A fresh range for an owned copy, or None to commit on its own.
pub(crate) fn place(size: u64) -> Option<(ID3D12Heap, u64, Placed)> {
    let pressured = crate::heaps::round2::pressured();
    SLABS.lock().unwrap_or_else(|e| e.into_inner()).place(size, pressured, |bytes| make(false, bytes))
}

/// Allow the current card heap to go back after a sustained idle interval.
/// Run on the existing maintenance cadence. Release outside the allocator
/// lock and on the reaper rather than stalling the presenting thread.
pub(crate) fn pressure_sweep(pressured: bool) {
    let slot = SLABS.try_lock().ok().and_then(|mut slabs| slabs.take_idle(Instant::now(), pressured));
    if let Some(slot) = slot {
        tracing::debug!(bytes = slot.book.size, "host copies: retiring an idle card slab");
        crate::host::reap_now(0, slot);
    }
}

/// Adapted from larpcity/larp#5400. Retain the heap on the resource
/// itself before publishing it, including when it is a staging buffer
/// whose lifetime can extend past the shadow's.
pub(crate) fn shadow_buffer(size: u64, shared: bool) -> Option<(windows::Win32::Graphics::Direct3D12::ID3D12Resource, Placed)> {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if size == 0 || size > LARGEST || !crate::perf_flags::env_bool(&ON, "LARP_SHADOW_SLABS", "pool small shadow buffers") {
        return None;
    }
    let (heap, offset, placed) = if shared {
        SHARED.lock().unwrap_or_else(|e| e.into_inner()).place(size, false, |bytes| make(true, bytes))?
    } else {
        place(size)?
    };
    let buffer = crate::host::host()?.uav_buffer_from(&heap, offset, size)?;
    if !crate::poolheap::hold_plain(&buffer, &heap) {
        return None;
    }
    crate::host::note_buffer(if shared { "shared" } else { "unordered access" }, &buffer, size);
    Some((buffer, placed))
}

fn properties(shared: bool) -> D3D12_HEAP_PROPERTIES {
    use windows::Win32::Graphics::Direct3D12::{
        D3D12_CPU_PAGE_PROPERTY_WRITE_BACK, D3D12_HEAP_TYPE_CUSTOM, D3D12_MEMORY_POOL_L0,
    };
    if shared {
        D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_CUSTOM,
            CPUPageProperty: D3D12_CPU_PAGE_PROPERTY_WRITE_BACK,
            MemoryPoolPreference: D3D12_MEMORY_POOL_L0,
            ..Default::default()
        }
    } else {
        D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() }
    }
}

fn make(shared: bool, bytes: u64) -> Option<ID3D12Heap> {
    let host = crate::host::host()?;
    let counts = if shared { &SHARED_COUNTS } else { &COUNTS };
    let desc = D3D12_HEAP_DESC {
        SizeInBytes: bytes,
        Properties: properties(shared),
        Alignment: 0,
        Flags: D3D12_HEAP_FLAG_ALLOW_ONLY_BUFFERS,
    };
    let mut heap: Option<ID3D12Heap> = None;
    // SAFETY: plain creation.
    let made = unsafe { host.device.CreateHeap(&desc, &mut heap) };
    let Some(heap) = made.as_ref().ok().and(heap) else {
        static SAID: [std::sync::Once; 2] = [const { std::sync::Once::new() }; 2];
        SAID[usize::from(shared)].call_once(|| {
            tracing::warn!(error = ?made.err(), shared, "host copies: no heap to place them in: each is made on its own (said once)")
        });
        return None;
    };
    crate::hostmem::heap(crate::hostmem::Pool::Copies, &heap);
    crate::host::name(&heap, || if shared { "shared buffer copies".to_owned() } else { "GPU buffer copies".to_owned() });
    tracing::debug!(
        shared,
        live_mb = counts.live.load(Relaxed) >> 20,
        slab_mb = bytes >> 20,
        kept_mb = (counts.kept.load(Relaxed) + bytes) >> 20,
        "host copies: a heap made for buffer copies"
    );
    Some(heap)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counts() -> &'static Counts {
        Box::leak(Box::default())
    }

    #[test]
    fn shared_placements_match_the_committed_buffer_mapping_and_have_their_own_budget() {
        use windows::Win32::Graphics::Direct3D12::*;
        let shared = properties(true);
        assert_eq!(shared.Type, D3D12_HEAP_TYPE_CUSTOM);
        assert_eq!(shared.CPUPageProperty, D3D12_CPU_PAGE_PROPERTY_WRITE_BACK);
        assert_eq!(shared.MemoryPoolPreference, D3D12_MEMORY_POOL_L0);
        assert_eq!(properties(false).Type, D3D12_HEAP_TYPE_DEFAULT);
        assert!(!std::ptr::eq(&COUNTS, &SHARED_COUNTS));
        assert!(shadow_buffer(0, true).is_none());
        assert!(shadow_buffer(LARGEST + 1, false).is_none());
    }

    #[test]
    fn copies_are_placed_one_after_another_on_64_kib() {
        assert_eq!(fit(HEAP, 0, 1), Some((0, ALIGN)));
        assert_eq!(fit(HEAP, ALIGN, 3 * ALIGN), Some((ALIGN, 4 * ALIGN)));
        assert_eq!(fit(HEAP, ALIGN + 1, ALIGN), Some((2 * ALIGN, 3 * ALIGN)));
    }

    #[test]
    fn a_copy_that_does_not_fit_asks_for_a_new_heap() {
        assert_eq!(fit(HEAP, HEAP - ALIGN, ALIGN), Some((HEAP - ALIGN, HEAP)));
        assert_eq!(fit(HEAP, HEAP - ALIGN, ALIGN + 1), None);
        assert_eq!(fit(HEAP, HEAP, 1), None);
        assert_eq!(fit(HEAP, u64::MAX - 1, ALIGN), None);
    }

    #[test]
    fn the_largest_copy_fits_a_fresh_heap_many_times() {
        const { assert!(LARGEST <= HEAP / 16) };
        assert_eq!(fit(HEAP, 0, LARGEST), Some((0, LARGEST)));
    }

    #[test]
    fn copies_and_heaps_are_counted_until_let_go() {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let a = slabs.place(1, false, |_| Some(1)).unwrap();
        let b = slabs.place(ALIGN + 1, false, |_| unreachable!()).unwrap();
        assert_eq!((a.0, a.1, b.0, b.1), (1, 0, 1, ALIGN));
        assert_eq!(
            (c.live.load(Relaxed), c.kept.load(Relaxed)),
            (3 * ALIGN, HEAP)
        );
        assert!(slabs.place(LARGEST + 1, false, |_| unreachable!()).is_none());
        drop((a, b));
        assert_eq!(c.live.load(Relaxed), 0);
        // The heap placed in now is still kept.
        assert_eq!(c.kept.load(Relaxed), HEAP);
        slabs.now = None;
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    #[test]
    fn smaller_slab_can_fit_the_budget_when_the_normal_one_does_not() {
        let live = HEAP;
        let kept = 5 * HEAP + PRESSURED_HEAP;
        assert_eq!(next_heap_size(live, kept, ALIGN, false), None);
        assert_eq!(next_heap_size(live, kept, ALIGN, true), Some(PRESSURED_HEAP));
        assert_eq!(next_heap_size(live, kept + HEAP, ALIGN, true), None);
        assert_eq!(next_heap_size(live, live, ALIGN, true), Some(HEAP));
        assert_eq!(fit(PRESSURED_HEAP, PRESSURED_HEAP - ALIGN, ALIGN + 1), None);
    }

    #[test]
    fn idle_return_preserves_live_placements_and_resets_after_reuse() {
        let c = counts();
        let mut slabs = Slabs::<u32> { counts: c, now: None };
        let now = Instant::now();
        let (_, _, first) = slabs.place(ALIGN, true, |_| Some(1)).unwrap();
        assert!(slabs.take_idle(now, true).is_none());
        drop(first);
        assert!(slabs.take_idle(now, true).is_none());
        let (_, offset, next) = slabs.place(ALIGN, true, |_| unreachable!()).unwrap();
        assert_eq!(offset, ALIGN);
        drop(next);
        let later = now + PRESSURED_IDLE;
        assert!(slabs.take_idle(later, true).is_none());
        assert!(slabs.take_idle(later + PRESSURED_IDLE, false).is_none());
        assert!(slabs.take_idle(later + PRESSURED_IDLE, true).is_none());
        let returned = slabs.take_idle(later + 2 * PRESSURED_IDLE, true).unwrap();
        assert!(slabs.now.is_none());
        drop(returned);
        assert_eq!(c.kept.load(Relaxed), 0);
    }

    /// Places 200,000 copies of 64 KiB, the `n`th let go `life(n)` copies
    /// later (never for `None`), and checks after each that the heaps kept
    /// stay within twice the most copies alive so far, the slack and the
    /// heap being filled. Returns the copies placed, those left to commit,
    /// and the bytes of copies alive and of heaps kept at the end.
    fn churn(life: impl Fn(u32) -> Option<u32>) -> (u32, u32, u64, u64) {
        let c = counts();
        let mut slabs = Slabs::<u32> {
            counts: c,
            now: None,
        };
        let mut alive: std::collections::BTreeMap<u32, Vec<Placed>> = Default::default();
        let mut forever = Vec::new();
        let (mut placed, mut committed, mut most) = (0, 0, 0);
        for n in 0..200_000u32 {
            alive.remove(&n);
            match slabs.place(ALIGN, false, |_| Some(n)) {
                Some((_, _, p)) => {
                    placed += 1;
                    match life(n) {
                        Some(l) => alive.entry(n + l.max(1)).or_default().push(p),
                        None => forever.push(p),
                    }
                }
                None => committed += 1,
            }
            let (live, kept) = (c.live.load(Relaxed), c.kept.load(Relaxed));
            most = most.max(live);
            assert!(
                kept <= 2 * most + SLACK + HEAP,
                "kept {kept} most alive {most} at {n}"
            );
        }
        (
            placed,
            committed,
            c.live.load(Relaxed),
            c.kept.load(Relaxed),
        )
    }

    /// Copies let go after a few hundred others, as a frame's are: all are
    /// placed.
    #[test]
    fn short_lived_copies_are_all_placed() {
        let (placed, committed, _, kept) = churn(|n| Some(200 + n % 300));
        assert_eq!((placed, committed), (200_000, 0));
        // The copies of about two heaps alive at the end.
        assert!(kept <= 3 * HEAP, "kept {kept}");
    }

    /// Lifetimes from one copy to about 100,000, spread: the heaps kept stay
    /// within the bound, and every copy is placed or committed.
    #[test]
    fn staggered_lifetimes_stay_within_the_bound() {
        let (placed, committed, _, _) = churn(|n| Some(n.wrapping_mul(2_654_435_761) % 100_000));
        assert_eq!(placed + committed, 200_000);
    }

    /// One copy in seven kept for good pins every heap: past the bound the
    /// rest are committed on their own, and the heaps kept stay within it.
    #[test]
    fn copies_kept_for_good_fall_back_to_their_own_buffers() {
        let (placed, committed, _, _) = churn(|n| (n % 7 != 0).then_some(300));
        assert!(
            placed > 0 && committed > 0,
            "placed {placed} committed {committed}"
        );
    }
}
