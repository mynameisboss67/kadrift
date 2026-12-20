//! Diagnostic only: a counter is incremented once, at the CPU decision, not on the GPU.
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

#[derive(Clone, Copy)]
pub(crate) enum Path { Constants, Indirect, Targets, Mips }

static BINS: [[AtomicU64; 3]; 4] = [const { [const { AtomicU64::new(0) }; 3] }; 4];

#[inline]
pub(crate) fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_HOTPATH_COUNTS").as_deref() == Ok("1"))
}

/// One outcome per observed decision. No clock reads, locks or atomic writes when disabled.
/// Ineligible, eligible but on stock, eligible and taken, respectively.
#[inline]
pub(crate) fn note(path: Path, eligible: bool, taken: bool) {
    if enabled() {
        debug_assert!(!taken || eligible);
        let bin = usize::from(eligible) + usize::from(taken);
        BINS[path as usize][bin].fetch_add(1, Relaxed);
    }
}

/// Cumulative, sampled once at the normal frame meter, not a simultaneous cross-thread snapshot.
/// Deriving eligible from the two outcomes guarantees taken+fallback=eligible within each row.
pub(crate) fn snapshot() -> [[u64; 4]; 4] {
    BINS.each_ref().map(|bins| {
        let [outside, fallback, taken] = bins.each_ref().map(|v| v.load(Relaxed));
        [fallback.saturating_add(taken), taken, fallback, outside]
    })
}
