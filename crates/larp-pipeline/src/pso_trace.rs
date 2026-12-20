//! Optional, current-thread accounting for one host PSO construction.
use std::cell::Cell;
use std::marker::PhantomData;
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Debug, Default, Copy, Clone)]
pub struct Stats {
    pub hits: u64,
    pub misses: u64,
    pub us: [u64; 5],
    // First start and last end of each phase on a common monotonic clock.
    // Parallel callers keep their own scopes; these spans are not additive.
    pub first_us: [u64; 5],
    pub last_us: [u64; 5],
}
#[repr(usize)]
#[derive(Copy, Clone)]
pub enum Phase { ShaderConvert, ShaderPeer, BlobLookup, DriverWithBlob, DriverFresh }

thread_local! { static LOCAL: Cell<Option<Stats>> = const { Cell::new(None) }; }
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_R2_PSO_TRACE").is_ok_and(|v| v.trim() == "1"))
}
/// Shared monotonic clock for build scopes and the graphics queue. Zero
/// means a mark was unavailable. Never compare with timestamps from another run.
pub fn clock_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    let us: u64 = EPOCH.get_or_init(Instant::now).elapsed().as_micros().try_into().unwrap_or(u64::MAX);
    us.saturating_add(1)
}

pub struct Scope {
    old: Option<Stats>,
    _thread: PhantomData<Rc<()>>,
}
impl Scope {
    pub fn begin() -> Option<Self> { enabled().then(Self::open) }
    fn open() -> Self {
        Self { old: LOCAL.replace(Some(Stats::default())), _thread: PhantomData }
    }
    pub fn finish(self) -> Stats { LOCAL.get().unwrap_or_default() }
}
impl Drop for Scope {
    fn drop(&mut self) { LOCAL.set(self.old); }
}
pub fn cache_probe(id: &str, found: bool) {
    if !enabled() || !matches!(id, "shader.dxil" | "shader-quad-mask.dxil") { return; }
    if let Some(mut s) = LOCAL.get() {
        if found { s.hits = s.hits.saturating_add(1); } else { s.misses = s.misses.saturating_add(1); }
        LOCAL.set(Some(s));
    }
}
pub fn add(p: Phase, elapsed: Duration) {
    if let Some(mut s) = LOCAL.get() {
        let i = p as usize;
        let elapsed: u64 = elapsed.as_micros().try_into().unwrap_or(u64::MAX);
        let end_us = clock_us();
        let start_us = end_us.saturating_sub(elapsed).max(1);
        s.us[i] = s.us[i].saturating_add(elapsed);
        if s.first_us[i] == 0 { s.first_us[i] = start_us; }
        s.last_us[i] = end_us;
        LOCAL.set(Some(s));
    }
}
pub fn phase<R>(p: Phase, op: impl FnOnce() -> R) -> R {
    if !enabled() || LOCAL.get().is_none() { return op(); }
    let at = Instant::now();
    let result = op();
    add(p, at.elapsed());
    result
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn nested_restoration() {
        let outer = Scope::open();
        add(Phase::DriverWithBlob, Duration::from_micros(81));
        let inner = Scope::open();
        add(Phase::DriverFresh, Duration::from_micros(37));
        assert_eq!(inner.finish().us, [0,0,0,0,37]);
        assert_eq!(outer.finish().us, [0,0,0,81,0]);
        assert!(LOCAL.get().is_none());
    }
    #[test] fn isolated_threads_and_unwind() {
        let root = Scope::open();
        add(Phase::ShaderPeer, Duration::from_micros(13));
        std::thread::spawn(|| { assert!(LOCAL.get().is_none()); }).join().unwrap();
        let _ = std::panic::catch_unwind(|| {
            let _nested = Scope::open(); add(Phase::BlobLookup,Duration::from_secs(5)); panic!("test");
        });
        assert_eq!(root.finish().us, [0,13,0,0,0]);
    }
    #[test] fn optional_probes() {
        if !enabled() { return; }
        let scoped = Scope::begin().unwrap();
        cache_probe("shader.dxil",true); cache_probe("shader-quad-mask.dxil", false);
        cache_probe("unrelated",false);
        assert_eq!(phase(Phase::DriverFresh,|| 42),42);
        let s = scoped.finish();
        assert_eq!((s.hits,s.misses),(1,1));
        assert!(s.first_us[4] > 0 && s.last_us[4] >= s.first_us[4]);
        assert_eq!(s.first_us[..4], [0; 4]);
    }
}
