//! Diagnostic sampler for the exact build's render-phase detour. Inclusive
//! thread CPU and wall time are kept apart and can overlap across phase IDs.
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, GetThreadTimes};

static ENABLED: AtomicBool = AtomicBool::new(false);
static TOTALS: Mutex<Window> = Mutex::new(Window::new());

pub(super) fn enable() { ENABLED.store(true, Relaxed); }

fn thread_ticks() -> Option<u64> {
    let (mut created, mut exited, mut kernel, mut user) = (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    // SAFETY: pseudo-handle for this thread and four writable FILETIMEs.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exited, &mut kernel, &mut user) };
    let get = |x: FILETIME| (u64::from(x.dwHighDateTime) << 32) | u64::from(x.dwLowDateTime);
    (ok != 0).then(|| get(kernel).saturating_add(get(user)))
}

#[derive(Clone, Copy, Default)]
struct Totals {
    calls: u64,
    wall_us: u64,
    cpu_valid: u64,
    cpu_100ns: u64,
    max_us: u64,
}
impl Totals {
    fn add(&mut self, wall_us: u64, cpu: Option<u64>) {
        self.calls += 1;
        self.wall_us = self.wall_us.saturating_add(wall_us);
        self.max_us = self.max_us.max(wall_us);
        if let Some(ticks) = cpu {
            self.cpu_valid += 1;
            self.cpu_100ns = self.cpu_100ns.saturating_add(ticks);
        }
    }
}

struct Window {
    began: Option<Instant>,
    first: u64,
    last: u64,
    phase: [Totals; 96],
}
impl Window {
    const fn new() -> Self {
        Self { began: None, first: 0, last: 0, phase: [Totals {calls:0, wall_us:0, cpu_valid:0, cpu_100ns:0, max_us:0}; 96] }
    }

    fn record(&mut self, id: usize, frame: u64, began: Instant, wall: u64, cpu: Option<u64>) {
        if self.began.is_none() {
            self.began = Some(began);
            self.first = frame;
            self.last = frame;
        }
        self.first = self.first.min(frame);
        self.last = self.last.max(frame);
        self.phase[id].add(wall,cpu);
    }
}

pub(super) struct Sample {
    id: usize,
    frame: u64,
    began: Instant,
    cpu: Option<u64>,
}

impl Sample {
    pub(super) fn begin(id: u32) -> Option<Self> {
        if !ENABLED.load(Relaxed) || id >= 96 {
            return None;
        }
        let frame = larp_gpu::frame::current();
        if frame <= 1 || frame % 4 != 0 {
            return None;
        }
        Some(Self { id: id as usize, frame, began: Instant::now(), cpu: thread_ticks() })
    }

    pub(super) fn finish(self) {
        let wall = self.began.elapsed().as_micros().try_into().unwrap_or(u64::MAX);
        let cpu = self.cpu.zip(thread_ticks()).and_then(|(a,b)| b.checked_sub(a));
        let window = {
            let mut w = TOTALS.lock().unwrap_or_else(|e| e.into_inner());
            w.record(self.id,self.frame,self.began,wall,cpu);
            if !w.began.is_some_and(|t| t.elapsed() >= Duration::from_secs(5)) {
                return;
            }
            std::mem::replace(&mut *w,Window::new())
        };
        let report_tid = unsafe { GetCurrentThreadId() };
        for (phase,t) in window.phase.iter().enumerate().filter(|(_,t)| t.calls != 0) {
            tracing::info!(phase, frame_first=window.first, frame_last=window.last, report_tid,
                samples=t.calls, cpu_samples=t.cpu_valid, wall_us=t.wall_us, max_us=t.max_us,
                cpu_100ns=t.cpu_100ns, "kto310 render phase CPU");
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn missing_cpu_is_counted_only_in_elapsed_time() {
        let mut total=super::Totals::default();
        total.add(150,None);
        total.add(80,Some(300));
        assert_eq!((total.calls,total.wall_us,total.max_us),(2,230,150));
        assert_eq!((total.cpu_valid,total.cpu_100ns),(1,300));
    }
}
