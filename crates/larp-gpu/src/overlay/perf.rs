//! Kadrift F9: compact → expanded → hidden. Both skins and F10 consume
//! the same completed output windows. These are backend counters, not scan-out.
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, OnceLock};
use std::time::{Duration, Instant};
mod rates;
mod readout;
use super::painted::{self, layout::View};
use rates::{Counts, Route};
pub use readout::{VideoMemory, queue_percent};
const UNKNOWN: &str = "—";

static VIDEO: LazyLock<readout::Latest> = LazyLock::new(Default::default);
/// Consume the existing DXGI memory sample; never query the driver while painting.
pub(crate) fn publish_video(groups: Option<[[u64; 4]; 2]>) {
    if !want_memory() {
        return;
    }
    static CAPACITY: OnceLock<Option<u64>> = OnceLock::new();
    let dedicated = crate::host::host().and_then(|h| {
        *CAPACITY.get_or_init(|| {
            std::num::NonZeroU64::new(h.adapter_memory()).map(std::num::NonZeroU64::get)
        })
    });
    VIDEO.set(VideoMemory::sample(groups, dedicated, |budget, used| {
        crate::cardmem::Figures::from_dxgi(budget, used).target()
    }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}
impl Size {
    pub fn of(n: u32) -> Self {
        match n % 3 {
            1 => Self::Small,
            2 => Self::Medium,
            _ => Self::Off,
        }
    }
    pub fn token(self) -> &'static str {
        match self {
            Self::Off => "0",
            Self::Small => "mini",
            Self::Medium => "1",
        }
    }
    fn initial(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mini" | "small" | "compact" => Self::Small,
            "1" | "medium" | "expanded" => Self::Medium,
            _ => Self::Off,
        }
    }
}
static SIZE: AtomicU32 = AtomicU32::new(u32::MAX);
static EPOCH: AtomicU64 = AtomicU64::new(0);
static OVERVIEW: AtomicBool = AtomicBool::new(false);
static ON_KEY: OnceLock<fn(Size)> = OnceLock::new();
pub fn on_size_key(f: fn(Size)) {
    let _ = ON_KEY.set(f);
}
pub fn size() -> Size {
    let v = SIZE.load(Ordering::Acquire);
    if v != u32::MAX {
        return Size::of(v);
    }
    let s = Size::initial(&std::env::var("LARP_PERF_OVERLAY").unwrap_or_default());
    match SIZE.compare_exchange(u32::MAX, s as u32, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => s,
        Err(n) => Size::of(n),
    }
}
/// Cheap gate at completion hooks; prevents collecting output stats for a closed UI.
pub(crate) fn counting() -> bool {
    matches!(SIZE.load(Ordering::Relaxed), 1 | 2) || OVERVIEW.load(Ordering::Relaxed)
}
pub fn dashboard_visible(on: bool) {
    if OVERVIEW.swap(on, Ordering::AcqRel) == on {
        return;
    }
    *LAST_DASH.lock().unwrap_or_else(|e| e.into_inner()) = None;
    if !on && size() == Size::Off {
        let mut r = RECORD.lock().unwrap_or_else(|e| e.into_inner());
        *r = None;
    }
}

static HELD: AtomicBool = AtomicBool::new(false);
pub fn key(held: bool) {
    if !HELD.swap(held, Ordering::AcqRel) && held {
        toggle();
    }
}
/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
#[cfg(any(not(windows), test))]
fn poll_key() {}
#[cfg(all(windows, not(test)))]
fn poll_key() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START
        .get_or_init(std::time::Instant::now)
        .elapsed()
        .as_millis() as u64
        + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid()
            && GetWindowThreadProcessId(window, Some(&mut pid)) != 0
            && pid == std::process::id()
    };
    if ours {
        // With Ctrl the key is another's (`crate::fgrecord` records frames at Ctrl+F9): not a press
        // for the panel.
        // SAFETY: as above.
        let (f9, ctrl) = unsafe {
            (
                GetAsyncKeyState(0x78) as u16 & 0x8000 != 0,
                GetAsyncKeyState(0x11) as u16 & 0x8000 != 0,
            )
        };
        key(f9 && !ctrl);
    }
}

const POLL_EVERY_MS: u64 = 50;
fn change(explicit: Option<Size>) -> Option<Size> {
    let mut r = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    let old = size();
    let new = explicit.unwrap_or_else(|| Size::of(old as u32 + 1));
    if old == new {
        return None;
    }
    SIZE.store(new as u32, Ordering::Release);
    EPOCH.fetch_add(1, Ordering::AcqRel);
    *r = None; // drop worker sender and its histories; a stale picture cannot publish
    super::hide_corner();
    Some(new)
}
pub fn toggle() {
    if let Some(new) = change(None)
        && let Some(f) = ON_KEY.get()
    {
        f(new);
    }
}
/// F10 calls this while it owns its state. It persists the preference there.
pub fn set_size(s: Size) {
    let _ = change(Some(s));
}

static TEST_ROW: Mutex<Option<(String, String)>> = Mutex::new(None);
pub fn test_row(label: &str, value: &str) {
    *TEST_ROW.lock().unwrap_or_else(|e| e.into_inner()) = Some((label.into(), value.into()));
}

static ORD_CALLS: AtomicU64 = AtomicU64::new(0);
static ORD_OK: AtomicU64 = AtomicU64::new(0);
static AMD: AtomicU64 = AtomicU64::new(0);
static NATIVE_EXTRA: AtomicU64 = AtomicU64::new(0);
static INTEL_CALLS: AtomicU64 = AtomicU64::new(0);
static INTEL_REPORTS: AtomicU64 = AtomicU64::new(0);
static INTEL_PICTURES: AtomicU64 = AtomicU64::new(0);
static INTEL_EXTRA: AtomicU64 = AtomicU64::new(0);
static INTEL_UNKNOWN: AtomicU64 = AtomicU64::new(0);
pub(crate) fn presented(hr: i32, intel: bool) {
    if intel {
        INTEL_CALLS.fetch_add(1, Ordering::Relaxed);
    } else {
        ORD_CALLS.fetch_add(1, Ordering::Relaxed);
        if hr == 0 {
            ORD_OK.fetch_add(1, Ordering::Relaxed);
        }
    }
}
pub(crate) fn native_generated() {
    NATIVE_EXTRA.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn amd_callback() {
    AMD.fetch_add(1, Ordering::Relaxed);
}
pub(crate) fn intel_report(pictures: Option<u32>) {
    if let Some(n) = pictures {
        INTEL_PICTURES.fetch_add(n.into(), Ordering::Relaxed);
        if n > 1 {
            INTEL_EXTRA.fetch_add(u64::from(n - 1), Ordering::Relaxed);
        }
    } else {
        INTEL_UNKNOWN.fetch_add(1, Ordering::Relaxed);
    }
    INTEL_REPORTS.fetch_add(1, Ordering::Release);
}
fn counts() -> Counts {
    let read = |a: &AtomicU64| a.load(Ordering::Acquire);
    Counts {
        ordinary_calls: read(&ORD_CALLS),
        ordinary_ok: read(&ORD_OK),
        amd_callbacks: read(&AMD),
        native_generated: read(&NATIVE_EXTRA),
        intel_reports: read(&INTEL_REPORTS),
        intel_pictures: read(&INTEL_PICTURES),
        intel_calls: read(&INTEL_CALLS),
        intel_generated: read(&INTEL_EXTRA),
        intel_unknown: read(&INTEL_UNKNOWN),
    }
}

static BUSY: AtomicU32 = AtomicU32::new(f32::NAN.to_bits());
static PROC_RAM: AtomicU64 = AtomicU64::new(u64::MAX);
fn want_memory() -> bool {
    OVERVIEW.load(Ordering::Relaxed)
        || (SIZE.load(Ordering::Relaxed) == Size::Medium as u32
            && super::panels::enabled(super::panels::Part::Memory))
}
/// Existing meter window, not a per-frame driver or memory query. A failed
/// working-set sample is distinct from a measured zero.
pub(crate) fn second(busy: Option<f64>, _copied_mb: f64) {
    BUSY.store(
        busy.map_or(f32::NAN, |n| n as f32).to_bits(),
        Ordering::Relaxed,
    );
    if want_memory() {
        PROC_RAM.store(
            crate::host::process_working_set().unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    } else {
        PROC_RAM.store(u64::MAX, Ordering::Relaxed);
    }
}
fn busy() -> Option<f32> {
    let n = f32::from_bits(BUSY.load(Ordering::Relaxed));
    (0.0..=100.0).contains(&n).then_some(n)
}
#[derive(Clone, Default)]
pub struct Dashboard {
    pub graph: Vec<f32>,
    pub fps: Option<f32>,
    pub low: Option<f32>,
    pub output_fps: Option<f32>,
    pub video: VideoMemory,
    pub queue_busy: Option<f32>,
    pub ram: Option<u64>,
    pub test_row: Option<(String, String)>,
}
static LAST_DASH: Mutex<Option<Dashboard>> = Mutex::new(None);
pub fn dashboard() -> Dashboard {
    LAST_DASH
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    route: Route,
    menu: u64,
    generator: Option<crate::dlssfg::Generator>,
    count: u32,
}
fn identity() -> Identity {
    use crate::{dlssfg, fsrfg, xefg};
    Identity {
        route: if xefg::presents() {
            Route::Intel
        } else if fsrfg::proxy() && dlssfg::running() == Some(dlssfg::Generator::Fsr) {
            Route::AmdProxy
        } else {
            Route::Native
        },
        menu: dlssfg::menu_epoch(),
        generator: dlssfg::running(),
        count: dlssfg::generated_each(),
    }
}
fn t(key: &'static str) -> &'static str {
    larp_core::i18n::text(key)
}
fn localized(s: String) -> String {
    if larp_core::i18n::language() == "ru" {
        s.replace('.', ",")
    } else {
        s
    }
}
fn number(f: Option<f32>) -> String {
    f.filter(|n| n.is_finite() && *n >= 0.)
        .map_or_else(|| UNKNOWN.into(), |n| localized(format!("{n:.1}")))
}
fn generator(i: Identity, extra: bool, complete: bool) -> String {
    use crate::{dlssfg, xefg};
    let labelled = |g: &str, key| format!("{g} · {}", t(key));
    let active = |g: &str, n: u32| format!("{g} · {} ×{n}", t("k9.active"));
    if i.route == Route::Intel {
        if i.menu != dlssfg::menu_epoch() {
            return labelled("XeSS", "k9.waiting");
        }
        if xefg::selection_reason() == "sdk_refused_multiplier_restart" {
            return labelled("XeSS", "k9.unavailable");
        }
        if !xefg::wants_inputs() {
            return t("k9.off").into();
        }
        if extra && let Some((_, n)) = xefg::status() {
            return active("XeSS", n);
        }
        return labelled("XeSS", if complete { "k9.paused" } else { "k9.waiting" });
    }
    let asked = dlssfg::asked_count() > 0;
    if xefg::generating_named() && (asked || xefg::by_variable()) {
        return labelled(
            "XeSS",
            if xefg::selection_reason() == "awaiting_swap_chain_creation" {
                "k9.waiting"
            } else {
                "k9.unavailable"
            },
        );
    }
    if let Some(g) = i.generator {
        if extra && i.count > 0 && dlssfg::observed_running() == Some(g) {
            return active(g.name(), i.count + 1);
        }
        return labelled(g.name(), if complete { "k9.paused" } else { "k9.waiting" });
    }
    if asked {
        return labelled(dlssfg::selection_name(), "k9.waiting");
    }
    t("k9.off").into()
}
fn dims(w: u32, h: u32) -> String {
    if w > 0 && h > 0 {
        format!("{w} × {h}")
    } else {
        UNKNOWN.into()
    }
}
const PERIOD: Duration = Duration::from_millis(500);
const MAX_INTERVALS: usize = 16_384;
struct Recorder {
    last: Instant,
    at: Instant,
    frames: u64,
    from: Counts,
    identity: Identity,
    up_count: u64,
    history: VecDeque<(Instant, f32)>,
    scratch: Vec<f32>,
    details: bool,
    to_paint: Option<painted::Sink>,
    last_view: Option<Arc<View>>,
}
static RECORD: Mutex<Option<Recorder>> = Mutex::new(None);

pub(crate) fn frame(now: Instant, interval: Duration) {
    poll_key();
    let _ = size();
    if !counting() {
        return;
    }
    let mut held = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    let size = size();
    let overview = OVERVIEW.load(Ordering::Acquire);
    if size == Size::Off && !overview {
        return;
    }
    let detail = size == Size::Medium || overview;
    let r = held.get_or_insert_with(|| Recorder {
        last: now,
        at: now,
        frames: 0,
        from: counts(),
        identity: identity(),
        up_count: crate::dlss::last_upscale().0,
        history: VecDeque::new(),
        scratch: Vec::new(),
        details: detail,
        to_paint: None,
        last_view: None,
    });
    // The host meter/frametime CSV and F9 use exactly the same title-frame interval.
    // The interval that ended as this view was opened is not in this window.
    let first = now == r.last;
    r.last = now;
    if !first && !interval.is_zero() {
        r.frames += 1;
        if r.details != detail {
            r.history.clear();
            r.scratch.clear();
            r.details = detail;
        } else if detail {
            if r.history.len() == MAX_INTERVALS {
                r.history.pop_front();
            }
            r.history.push_back((now, interval.as_secs_f32() * 1000.));
            while r
                .history
                .front()
                .is_some_and(|(at, _)| now.saturating_duration_since(*at) > Duration::from_secs(60))
            {
                r.history.pop_front();
            }
        }
    }
    let elapsed = now.saturating_duration_since(r.at);
    if elapsed < PERIOD {
        return;
    }
    let after = counts();
    let id = identity();
    let secs = elapsed.as_secs_f32();
    let (out, extra) = after.window(r.from, id.route, secs, id == r.identity);
    let base = (r.frames > 0).then(|| r.frames as f32 / secs);
    (r.at, r.frames, r.from, r.identity) = (now, 0, after, id);
    let (dispatches, kind, [rw, rh, ow, oh]) = crate::dlss::last_upscale();
    let up_live = dispatches > r.up_count;
    r.up_count = dispatches;
    let up = if up_live {
        match kind {
            crate::dlss::FSR => "FSR",
            crate::dlss::XESS => "XeSS",
            crate::dlss::DLSS => "DLSS",
            _ => t("k9.own"),
        }
    } else if crate::dlss::told() == crate::dlss::OWN {
        t("k9.own")
    } else {
        UNKNOWN
    };
    let parts = if size == Size::Medium {
        painted::sections()
    } else {
        painted::layout::Parts::ALL
    };
    let mut data = Dashboard {
        fps: base,
        output_fps: out,
        ..Default::default()
    };
    if detail {
        if overview || parts.graph {
            data.graph.extend(
                r.history
                    .iter()
                    .skip(r.history.len().saturating_sub(144))
                    .map(|(_, ms)| *ms),
            );
        }
        data.low = rates::one_percent(r.history.iter().map(|(_, ms)| *ms), &mut r.scratch);
        if overview || parts.memory {
            data.video = VIDEO.get();
            let bytes = PROC_RAM.load(Ordering::Relaxed);
            data.ram = (bytes != u64::MAX).then_some(bytes >> 20);
        }
        if overview || parts.queue {
            data.queue_busy = busy();
        }
        if overview {
            data.test_row = TEST_ROW.lock().unwrap_or_else(|e| e.into_inner()).clone();
        }
    }
    if overview {
        *LAST_DASH.lock().unwrap_or_else(|e| e.into_inner()) = Some(data.clone());
    }
    if size == Size::Off {
        return;
    }
    let source = if out.is_none() {
        "k9.unknown"
    } else {
        match id.route {
            Route::Native => "k9.dxgi",
            Route::AmdProxy => "k9.amd",
            Route::Intel => "k9.intel",
        }
    };
    let expanded = size == Size::Medium;
    let mut v = View {
        base: number(base),
        output: number(out),
        source: t(source).into(),
        fg: generator(id, extra, out.is_some()),
        up: up.into(),
        frame: UNKNOWN.into(),
        low: UNKNOWN.into(),
        queue: UNKNOWN.into(),
        vram: UNKNOWN.into(),
        ram: UNKNOWN.into(),
        render: UNKNOWN.into(),
        display: UNKNOWN.into(),
        graph_ms: Vec::new(),
    };
    if expanded {
        v.frame = base.map_or_else(
            || UNKNOWN.into(),
            |f| format!("{} {}", number(Some(1000. / f)), t("k9.ms")),
        );
        v.low = number(data.low);
        if parts.queue {
            v.queue = queue_percent(data.queue_busy);
        }
        if parts.memory {
            v.vram = data.video.used_budget();
            v.ram = data.ram.map_or_else(
                || UNKNOWN.into(),
                |n| format!("{} {}", number(Some(n as f32 / 1024.)), t("perf.gib")),
            );
        }
        if parts.resolutions {
            v.render = if up_live {
                dims(rw, rh)
            } else {
                UNKNOWN.into()
            };
            v.display = painted::output().map_or_else(
                || {
                    if up_live {
                        dims(ow, oh)
                    } else {
                        UNKNOWN.into()
                    }
                },
                |(w, h)| dims(w, h),
            );
        }
        if parts.graph {
            v.graph_ms = data.graph;
        }
    }
    let view = Arc::new(v);
    r.last_view = Some(view.clone());
    let tx = r.to_paint.get_or_insert_with(painted::worker);
    tx.send(painted::Job {
        view,
        expanded,
        epoch: EPOCH.load(Ordering::Relaxed),
    });
}
/// Live F10 knobs repaint the last *completed* window immediately; they
/// never reset the meter, query the driver or resume hidden collection.
pub(crate) fn redraw() {
    if size() == Size::Off {
        return;
    }
    let held = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(r) = held.as_ref()
        && let (Some(tx), Some(view)) = (&r.to_paint, &r.last_view)
    {
        let epoch = EPOCH.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
        tx.send(painted::Job {
            view: view.clone(),
            expanded: size() == Size::Medium,
            epoch,
        });
    }
}
pub(super) fn current(epoch: u64) -> bool {
    EPOCH.load(Ordering::Acquire) == epoch && size() != Size::Off
}
pub(super) fn publish(epoch: u64, painter: super::Painter) {
    let _held = RECORD.lock().unwrap_or_else(|e| e.into_inner());
    if size() != Size::Off && EPOCH.load(Ordering::Acquire) == epoch {
        super::show_painted_in_corner(painter);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profile_tokens_restore_cycle() {
        let mut s = Size::Off;
        for next in [Size::Small, Size::Medium, Size::Off, Size::Small] {
            s = Size::of(s as u32 + 1);
            assert_eq!(s, next);
            assert_eq!(Size::initial(s.token()), s);
        }
        assert_eq!(Size::initial("small"), Size::Small);
        assert_eq!(Size::initial("medium"), Size::Medium);
    }
}
