//! Pressure policy for newly allocated card/brief heaps; no existing address changes.
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const MIB: u64 = 1 << 20;
static PRESSURE: AtomicBool = AtomicBool::new(false);
static LOW_RAM: AtomicBool = AtomicBool::new(false);
static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static DIAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();

pub(crate) fn enabled() -> bool {
    *ON.get_or_init(|| std::env::var("LARP_R2_MEMORY").as_deref() == Ok("1"))
}

pub(crate) fn trace() -> bool {
    *DIAG.get_or_init(|| std::env::var("LARP_R2_MEMORY_TRACE").as_deref() == Ok("1"))
}

// Unknown samples may not activate or sustain a pressure policy. This is
// reset from once-per-second maintenance. Hysteresis covers DXGI budget jitter.
fn pressure_now(was: bool, usage_budget: Option<(u64, u64)>) -> bool {
    usage_budget.is_some_and(|(usage, budget)| {
        budget != 0 && budget.saturating_sub(usage) < if was { 384 * MIB } else { 256 * MIB }
    })
}

// Only adjust the pressure signal used by new/reclaimable heaps.
// No allocation, reduction of the game's texture pool, or DXGI budget change.
fn heap_pressure(was: bool, sample: Option<(u64, u64)>, fg: bool) -> bool {
    let extra = if fg { 128 * MIB } else { 0 };
    pressure_now(was, sample.map(|(used, budget)| (used.saturating_add(extra), budget)))
}

fn supported() -> bool {
    if !enabled() {
        return false;
    }
    if let Some(&v) = SUPPORTED.get() {
        return v;
    }
    let Some(h) = crate::host::host() else {
        return false;
    };
    *SUPPORTED.get_or_init(|| h.is_amd() && (1..=(8u64 << 30)).contains(&h.adapter_memory()))
}

pub(crate) fn refresh() {
    if !supported() {
        return;
    }
    let f = crate::cardmem::figures().map(|f| (f.used, f.budget));
    PRESSURE.store(heap_pressure(PRESSURE.load(Relaxed), f, crate::dlssfg::asked_count() > 0), Relaxed);
    let low = crate::staging::low_physical_ram(
        crate::host::available_physical_ram(),
        LOW_RAM.load(Relaxed),
    );
    LOW_RAM.store(low, Relaxed);
}

pub(crate) fn pressured() -> bool {
    PRESSURE.load(Relaxed)
}
pub(crate) struct StagingBudget {
    pub(crate) overflow: usize,
    pub(crate) low_ram: bool,
}
pub(crate) fn staging_budget() -> Option<StagingBudget> {
    static STAGING: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*STAGING.get_or_init(|| std::env::var("LARP_R2_STAGING").as_deref() == Ok("1")) {
        return None;
    }
    supported().then(|| {
        let low_ram = LOW_RAM.load(Relaxed);
        StagingBudget { overflow: if low_ram { 2 } else { 4 }, low_ram }
    })
}

/// Both nominal and request sizes have been validated by the caller. Choose
/// 16/32/64 MiB bands; nonmatching heap classes retain their original sizes.
pub(super) fn size(normal: u64, need: u64, small: bool) -> u64 {
    if small && normal == 64 * MIB && need > 0 && need <= 32 * MIB {
        if need <= 16 * MIB { 16 * MIB } else { 32 * MIB }
    } else {
        normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fg_slack_preserves_hysteresis_and_absence() {
        let sample = |free: u64| Some(((7350 - free) * MIB, 7350 * MIB));
        assert!(!heap_pressure(false, sample(300), false));
        assert!(heap_pressure(false, sample(300), true));
        assert!(!heap_pressure(false, sample(384), true));
        assert!(heap_pressure(true, sample(511), true));
        assert!(!heap_pressure(true, sample(512), true));
        assert!(!heap_pressure(true, None, true));
        assert!(!heap_pressure(true, Some((u64::MAX, 0)), true));
    }
    #[test]
    fn hysteresis_and_absence() {
        let b = 7300 * MIB;
        let mut active = false;
        for (u, expected) in [
            (b - 300 * MIB, false),
            (b - 255 * MIB, true),
            (b - 300 * MIB, true),
            (b + 500 * MIB, true),
            (b - 384 * MIB, false),
        ] {
            active = pressure_now(active, Some((u, b)));
            assert_eq!(active, expected);
        }
        assert!(!pressure_now(true, None));
        assert!(!pressure_now(true, Some((u64::MAX, 0))));
        assert!(pressure_now(false, Some((u64::MAX, u64::MAX))));
    }
    #[test]
    fn fresh_heap_fits_every_accepted_size() {
        for i in 1..=512 {
            let n = i * 65536;
            assert_eq!(size(64 * MIB, n, false), 64 * MIB);
            assert!(size(64 * MIB, n, true) >= n);
            assert!(size(64 * MIB, n, true).is_multiple_of(65536));
        }
        for n in [1, 16 * MIB, 16 * MIB + 65536, 32 * MIB, 33 * MIB, 64 * MIB] {
            assert_eq!(size(4 * MIB, n, false), 4 * MIB);
        }
        assert_eq!(size(64 * MIB, 16 * MIB, true), 16 * MIB);
        assert_eq!(size(64 * MIB, 16 * MIB + 65536, true), 32 * MIB);
        assert_eq!(size(64 * MIB, 33 * MIB, true), 64 * MIB);
    }
}

/// Only remove a stale cache owner. A clone held by a recorded but not
/// submitted list or pending GPU work is deliberately not consulted/freed.
pub(crate) fn detach_stale<T>(cache: &mut Option<(u64, T)>, epoch: u64) -> Option<(u64, T)> {
    if cache.as_ref().is_some_and(|(version, _)| *version != epoch) {
        cache.take()
    } else {
        None
    }
}
#[cfg(test)]
mod stale_tests {
    use super::*;
    #[test]
    fn stale_owner_is_not_a_fence() {
        let v = std::sync::Arc::new(1);
        let weak = std::sync::Arc::downgrade(&v);
        let mut c = Some((11, v.clone()));
        assert!(detach_stale(&mut c, 11).is_none());
        let stale = detach_stale(&mut c, 12).unwrap();
        drop(stale);
        assert!(c.is_none() && weak.upgrade().is_some());
        assert!(detach_stale(&mut c, 13).is_none());
        drop(v);
        assert!(weak.upgrade().is_none());
    }
}

/// A pressure sweep may expedite at most one entirely empty card heap per
/// five seconds. The stock expiry policy is independent of this allowance.
pub(super) fn may_expedite(
    pressure: bool,
    is_card: bool,
    empty_age: Option<u64>,
    stock_secs: u64,
    now: u64,
    previous: u64,
) -> bool {
    pressure
        && is_card
        && stock_secs != 0
        && empty_age.is_some_and(|age| age >= 6 && age < stock_secs)
        && now.saturating_sub(previous) >= 5
}
#[cfg(test)]
mod expiry_tests {
    use super::*;
    #[test]
    fn fragmented_idle_disabled_and_cooldown() {
        assert!(!may_expedite(true, true, None, 30, 18, 0)); // holes in a live heap
        assert!(!may_expedite(true, true, Some(5), 30, 18, 0));
        assert!(may_expedite(true, true, Some(6), 30, 18, 0));
        assert!(!may_expedite(true, true, Some(9), 30, 21, 18));
        assert!(may_expedite(true, true, Some(11), 30, 23, 18));
        for (p, c, s) in [(false, true, 30), (true, false, 30), (true, true, 0)] {
            assert!(!may_expedite(p, c, Some(10), s, 18, 0));
        }
        assert!(!may_expedite(true, true, Some(30), 30, 200, 0));
    }
}
