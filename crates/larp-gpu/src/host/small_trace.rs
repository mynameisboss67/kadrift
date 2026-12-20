//! Opt-in CPU-side trace of small uploads. No D3D query or file I/O.
//! Durations on this thread are elapsed QPC time, not GPU or CPU service time.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

#[repr(usize)]
#[derive(Clone, Copy)]
pub(super) enum Phase {
    TakeLock,
    Take,
    Partition,
    Mapping,
    TileDependency,
    CopyPlan,
    CopyList,
    CopyNative,
    CopyBookkeeping,
    OwnedRetain,
    ReadbackDependency,
    ReadbackList,
    ReadbackNative,
    ReadbackRetain,
    Signal,
}

const PHASES: usize = Phase::Signal as usize + 1;
const NAMES: [&str; PHASES] = [
    "take_lock", "take_and_mark", "partition_and_reserve", "tile_mapping",
    "tile_dependency", "copy_plan", "copy_list", "copy_native",
    "copy_bookkeeping", "owned_retain", "readback_dependency", "readback_list",
    "readback_native", "readback_retain", "copy_signal",
];

const CAPACITY: usize = 64;
const SHORT_LIMIT: usize = 8;
const LONG_US: u64 = 1000;
const SHORT_STRIDE: u64 = 128;

fn qpc() -> Option<i64> {
    let mut at = 0;
    // SAFETY: valid output pointer on this thread.
    let ok = unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut at) };
    (ok != 0).then_some(at)
}

fn rate() -> u64 {
    static HZ: OnceLock<u64> = OnceLock::new();
    *HZ.get_or_init(|| {
        let mut hz = 0;
        // SAFETY: valid output pointer on this thread.
        let ok = unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut hz) };
        if ok != 0 && hz > 0 { hz as u64 } else { 0 }
    })
}

fn cpu_100ns() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: thread pseudo-handle and valid output pointers.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exit, &mut kernel, &mut user) };
    let count = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
    (ok != 0).then(|| count(kernel).saturating_add(count(user)))
}

#[derive(Clone, Copy)]
struct Row {
    begin: i64,
    end: i64,
    ticks: [u64; PHASES],
    begin_frame: u64,
    end_frame: u64,
    submit: u64,
    tid: u32,
    early: bool,
    signal: bool,
    cpu_100ns: Option<u64>,
    uploads: usize,
    readbacks: usize,
    fence: Option<u64>,
    sent_bytes: u64,
}

struct Window<T> {
    rows: [Option<T>; CAPACITY],
    len: usize,
    short: usize,
}

impl<T> Window<T> {
    const fn new() -> Self {
        Self { rows: [const { None }; CAPACITY], len: 0, short: 0 }
    }

    fn keep(&mut self, row: T, long: bool) -> bool {
        if self.len == CAPACITY || (!long && self.short == SHORT_LIMIT) {
            return false;
        }
        self.rows[self.len] = Some(row);
        self.len += 1;
        self.short += usize::from(!long);
        true
    }
}

static WINDOW: Mutex<Window<Row>> = Mutex::new(Window::new());
static LOST: AtomicU64 = AtomicU64::new(0);
static SEEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// A new opt-in only. Timing overhead is not part of a clean gameplay run.
pub(super) struct Probe {
    row: Row,
    last: i64,
    started_cpu: Option<u64>,
}

impl Probe {
    pub(super) fn start(submit: u64, early: bool, signal: bool) -> Option<Self> {
        if rate() == 0 { return None; }
        let started_cpu = cpu_100ns();
        let begin = qpc()?;
        let begin_frame = crate::frame::current();
        Some(Self {
            row: Row {
                begin, end: begin, ticks: [0; PHASES], begin_frame, end_frame: begin_frame, submit,
                tid: super::thread_id(), early, signal, cpu_100ns: None, uploads: 0, readbacks: 0,
                fence: None, sent_bytes: 0,
            },
            last: begin,
            started_cpu,
        })
    }

    pub(super) fn mark(&mut self, phase: Phase) {
        if let Some(now) = qpc() {
            let duration = now.saturating_sub(self.last).max(0) as u64;
            let tick = &mut self.row.ticks[phase as usize];
            *tick = tick.saturating_add(duration);
            self.last = now;
        }
    }

    pub(super) fn items(&mut self, uploads: usize, readbacks: usize) {
        self.row.uploads = uploads;
        self.row.readbacks = readbacks;
    }

    pub(super) fn fence(&mut self, fence: Option<u64>) {
        self.row.fence = fence;
    }

    pub(super) fn bytes(&mut self, sent_bytes: u64) {
        self.row.sent_bytes = sent_bytes;
    }
}

fn micros(ticks: u64, hz: u64) -> u64 {
    ((u128::from(ticks) * 1_000_000) / u128::from(hz)).min(u128::from(u64::MAX)) as u64
}

impl Drop for Probe {
    fn drop(&mut self) {
        let Some(end) = qpc() else { return };
        let duration = end.saturating_sub(self.row.begin).max(0) as u64;
        let long = micros(duration, rate()) >= LONG_US;
        let lane = 2 * usize::from(self.row.signal) + usize::from(self.row.early);
        if !long && SEEN[lane].fetch_add(1, Relaxed) % SHORT_STRIDE != 0 { return; }
        self.row.end = end;
        self.row.end_frame = crate::frame::current();
        self.row.cpu_100ns = self.started_cpu.zip(cpu_100ns()).and_then(|(a, b)| b.checked_sub(a));
        // Not a wait on the submission thread. If the diagnostic reader or
        // another trace writer has the window, only this diagnostic is lost.
        if !WINDOW.try_lock().is_ok_and(|mut w| w.keep(self.row, long)) {
            LOST.fetch_add(1, Relaxed);
        }
    }
}

/// Called by the existing slow report loop, not every submit or draw.
pub(super) fn flush() {
    let Ok(mut window) = WINDOW.try_lock() else { return };
    let rows = std::mem::replace(&mut *window, Window::new());
    drop(window);
    let loss = LOST.swap(0, Relaxed);
    if loss > 0 {
        tracing::info!(lost = loss, "Kto 3.9 small-send trace drops");
    }
    for r in rows.rows.into_iter().flatten() {
        let phase_us = r.ticks.map(|x| micros(x, rate()));
        tracing::info!(frame_first = r.begin_frame, frame_last = r.end_frame, submit = r.submit,
            tid = r.tid, early = r.early, signal = r.signal, qpc_start = r.begin, qpc_end = r.end,
            qpc_hz = rate(), cpu_100ns = ?r.cpu_100ns, uploads = r.uploads, readbacks = r.readbacks,
            copy_fence = ?r.fence, sent_bytes = r.sent_bytes, phase_us = ?phase_us,
            "Kto 3.9 small-send trace");
    }
}

pub(super) fn init() {
    tracing::info!(qpc_hz = rate(), phases = ?NAMES, "Kto 3.9 small-send phase order");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_slots_cannot_exclude_long_rows() {
        let mut w = Window::new();
        for row in 0..SHORT_LIMIT { assert!(w.keep(row, false)); }
        assert!(!w.keep(SHORT_LIMIT, false));
        for row in SHORT_LIMIT..CAPACITY { assert!(w.keep(row, true)); }
        assert!(!w.keep(CAPACITY, true));
        assert_eq!(w.rows.into_iter().flatten().collect::<Vec<_>>(), (0..CAPACITY).collect::<Vec<_>>());
    }

    #[test]
    fn elapsed_conversion_has_no_integer_overflow() {
        assert_eq!(micros(2500, 10_000_000), 250);
        assert_eq!(micros(u64::MAX, 1), u64::MAX);
    }
}
