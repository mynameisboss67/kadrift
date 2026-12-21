//! A private high-resolution Windows timer for Radeon frame pacing.

use std::cell::Cell;
use std::ptr::null;
use std::sync::OnceLock;
use std::time::Instant;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SYNCHRONIZATION_SYNCHRONIZE,
    SetWaitableTimer, TIMER_MODIFY_STATE, WaitForSingleObject,
};

const MIN_SLEEP_NS: i64 = 700_000;
const INITIAL_GUARD_NS: i64 = 500_000;
const MIN_GUARD_NS: i64 = 250_000;
const MAX_GUARD_NS: i64 = 1_800_000;

struct Timer {
    handle: HANDLE,
    guard_ns: Cell<i64>,
}

impl Timer {
    fn new() -> Option<Self> {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        let host = crate::host::host()?;
        if !*ENABLED.get_or_init(|| host.is_amd() && std::env::var("LARP_AMD_HIRES_PACING").as_deref() != Ok("0")) {
            return None;
        }
        // SAFETY: this unnamed timer is owned by the current thread. No APC is installed.
        let handle = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_MODIFY_STATE | SYNCHRONIZATION_SYNCHRONIZE,
            )
        };
        (!handle.is_null()).then(|| Self { handle, guard_ns: Cell::new(INITIAL_GUARD_NS) })
    }

    fn sleep(&self, remaining_ns: i64) -> bool {
        let guard = self.guard_ns.get();
        let Some((due, timeout_ms)) = relative_wait(remaining_ns, guard) else { return false };
        let started = Instant::now();
        // SAFETY: the handle is live and valid for a synchronous wait.
        let woken = unsafe {
            SetWaitableTimer(self.handle, &due, 0, None, null(), 0) != 0
                && WaitForSingleObject(self.handle, timeout_ms) == WAIT_OBJECT_0
        };
        if woken {
            let elapsed_ns = started.elapsed().as_nanos().min(i64::MAX as u128) as i64;
            self.guard_ns.set(updated_guard(guard, elapsed_ns, -due * 100));
        }
        woken
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        // SAFETY: the current thread owns the handle and closes it exactly once.
        unsafe { CloseHandle(self.handle) };
    }
}

fn relative_wait(remaining_ns: i64, guard_ns: i64) -> Option<(i64, u32)> {
    const MAX_SLEEP_NS: i64 = 12_000_000;
    if remaining_ns < MIN_SLEEP_NS + guard_ns {
        return None;
    }
    // Reserve room for recent wake-up jitter before the final QPC wait.
    let sleep_ns = (remaining_ns - guard_ns).min(MAX_SLEEP_NS);
    let timeout_ms = ((sleep_ns + 999_999) / 1_000_000) as u32 + 2;
    Some((-sleep_ns / 100, timeout_ms))
}

fn updated_guard(previous_ns: i64, elapsed_ns: i64, requested_ns: i64) -> i64 {
    let overshoot = elapsed_ns.saturating_sub(requested_ns).max(0);
    let needed = overshoot.saturating_add(100_000).clamp(MIN_GUARD_NS, MAX_GUARD_NS);
    if needed >= previous_ns {
        needed
    } else {
        (previous_ns * 7 + needed) / 8
    }
}

pub(crate) fn sleep(remaining_ns: i64) -> bool {
    thread_local! { static TIMER: Option<Timer> = Timer::new(); }
    TIMER.try_with(|timer| timer.as_ref().is_some_and(|timer| timer.sleep(remaining_ns)))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_wait_leaves_room_for_the_deadline_and_bounds_the_timeout() {
        assert_eq!(relative_wait(0, INITIAL_GUARD_NS), None);
        assert_eq!(relative_wait(1_199_999, INITIAL_GUARD_NS), None);
        assert_eq!(relative_wait(1_200_000, INITIAL_GUARD_NS), Some((-7_000, 3)));
        assert_eq!(relative_wait(4_000_000, INITIAL_GUARD_NS), Some((-35_000, 6)));
        assert_eq!(relative_wait(2_000_000, MAX_GUARD_NS), None);
        assert_eq!(relative_wait(i64::MAX, INITIAL_GUARD_NS), Some((-120_000, 14)));
    }

    #[test]
    fn guard_reacts_to_late_wakes_and_decays_gradually() {
        assert_eq!(updated_guard(INITIAL_GUARD_NS, 4_300_000, 3_500_000), 900_000);
        assert_eq!(updated_guard(900_000, 3_500_000, 3_500_000), 818_750);
        assert_eq!(updated_guard(INITIAL_GUARD_NS, i64::MAX, 1_000_000), MAX_GUARD_NS);
    }
}
