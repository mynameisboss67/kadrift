use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Clone, Copy, Default)]
struct Counts {
    calls: u64,
    failed: u64,
    nanos: u64,
}
impl Counts {
    const ZERO: Self = Self {
        calls: 0,
        failed: 0,
        nanos: 0,
    };
    fn add(&mut self, failed: bool, nanos: u64) {
        self.calls = self.calls.saturating_add(1);
        self.failed = self.failed.saturating_add(u64::from(failed));
        self.nanos = self.nanos.saturating_add(nanos);
    }
}

static RECORD: Mutex<[Counts; 2]> = Mutex::new([Counts::ZERO; 2]);
fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_SHADER_PROFILE").ok().as_deref() == Some("1"))
}

pub(crate) fn begin(converter: &str) -> Option<(usize, Instant)> {
    (enabled() && matches!(converter, "shader.dxil" | "shader-quad-mask.dxil")).then(|| {
        (
            usize::from(larp_core::crashctx::world_entered()),
            Instant::now(),
        )
    })
}

pub(crate) fn finish(timer: Option<(usize, Instant)>, failed: bool) {
    if let Some((phase, began)) = timer {
        let nanos = u64::try_from(began.elapsed().as_nanos()).unwrap_or(u64::MAX);
        RECORD.lock().unwrap_or_else(|e| e.into_inner())[phase].add(failed, nanos);
    }
}

/// Process totals on completed shader conversions, assigned to the phase in
/// which the conversion began. No timing of disk hits, waits or driver PSOs.
pub fn log_shader_profile() {
    if enabled() {
        let [before, after] = *RECORD.lock().unwrap_or_else(|e| e.into_inner());
        tracing::info!(
            world_mark_seen = larp_core::crashctx::world_entered(),
            before_world_calls = before.calls,
            before_world_failed = before.failed,
            before_world_worker_us = before.nanos / 1_000,
            after_world_calls = after.calls,
            after_world_failed = after.failed,
            after_world_worker_us = after.nanos / 1_000,
            "shader cache: translation and encoding, cumulative; phase at conversion start"
        );
    }
}
