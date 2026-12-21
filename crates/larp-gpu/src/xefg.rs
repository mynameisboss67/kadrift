//! Intel XeSS frame generation from Intel's `libxess_fg.dll` and `libxell.dll` (`LARP_XESS_PATH`, or `xess\` beside
//! `larp.exe`): named as the frame generator in the menu (`frame_generator = xess`, read at the start; the
//! multiplier is then the menu's frame generation, changed while it runs; after sousa's b81efec6 in
//! SousaTrashBin/larp), or `LARP_XESS_FG=<2..4>` (a fixed multiplier, over the menu); 2x to 4x within what the card
//! offers. Unlike [`crate::dlssfg`], whose own pacer shows
//! the frames it generates, XeSS FG is a swap chain: Intel's proxy is made in place of ours ([`swap_chain`]) and
//! generates and paces the frames itself at each present. It needs Intel's latency library (XeLL) beside it, whose
//! markers carry each frame's present id.
//!
//! Each frame's inputs are the ones the upscaler's dispatch gives frame generation ([`crate::dlssfg::dispatched`]:
//! our copies of its depth and motion vectors, its jitter and motion-vector scale, the camera), tagged on the list
//! that copies the frame into the back buffer ([`tag`]), with the picture before the title's interface planes as the
//! HUD-less picture: the interface is kept out of the generated frames. Works with any upscaler of the layer's (FSR,
//! XeSS, DLSS), not with the title's own (no dispatch of ours gives the inputs).
//!
//! Ported from MrEikka/jaxe (GPL-3.0, as larp), `crates/jaxe-gpu/src/xefg.rs`. While its swap chain presents,
//! FSR/DLSS frame generation ([`crate::dlssfg`]) and AMD's swap chain ([`crate::fsrfg`]) stay off: one generator.

use std::ffi::{CStr, c_char, c_void};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_STATES, ID3D12CommandQueue, ID3D12Device, ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::{DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain3, IDXGISwapChain4};
use windows::core::{GUID, Interface};

type Handle = *mut c_void;
type LogFn = unsafe extern "C" fn(*const c_char, u32, *mut c_void);

const SUCCESS: i32 = 0;
// xefg_swapchain.h, xefg_swapchain_d3d12.h, xell.h (XeSS SDK 3.0).
const INIT_INVERTED_DEPTH: u32 = 1 << 0;
const INIT_HIGH_RES_MV: u32 = 1 << 2;
const INIT_JITTERED_MV: u32 = 1 << 4;
const RES_HUDLESS_COLOR: u32 = 0;
const RES_DEPTH: u32 = 1;
const RES_MOTION_VECTOR: u32 = 2;
const RV_ONLY_NOW: u32 = 1;
const UI_MODE_BACKBUFFER_HUDLESS: u32 = 4;
const LOG_WARNING: u32 = 2;
const XELL_SIMULATION_START: u32 = 0;
const XELL_SIMULATION_END: u32 = 1;
const XELL_RENDERSUBMIT_START: u32 = 2;
const XELL_RENDERSUBMIT_END: u32 = 3;
const XELL_PRESENT_START: u32 = 4;
const XELL_PRESENT_END: u32 = 5;

#[repr(C)]
struct InitParams {
    application_swap_chain: *mut c_void,
    init_flags: u32,
    max_interpolated_frames: u32,
    creation_node_mask: u32,
    visible_node_mask: u32,
    temp_buffer_heap: *mut c_void,
    buffer_heap_offset: u64,
    temp_texture_heap: *mut c_void,
    texture_heap_offset: u64,
    pipeline_library: *mut c_void,
    ui_mode: u32,
}

#[repr(C)]
struct ResourceData {
    kind: u32,
    validity: u32,
    base: [u32; 2],
    size: [u32; 2],
    resource: *mut c_void,
    incoming_state: i32,
}

#[repr(C)]
struct FrameConstants {
    view: [f32; 16],
    projection: [f32; 16],
    jitter: [f32; 2],
    motion_scale: [f32; 2],
    reset_history: u32,
    frame_render_time: f32,
}

#[repr(C)]
#[derive(Default)]
struct PresentStatus {
    frames_presented: u32,
    frame_gen_result: i32,
    is_frame_gen_enabled: u32,
}

#[repr(C)]
#[derive(Default)]
struct Properties {
    required_descriptor_count: u32,
    temp_buffer_heap_size: u64,
    temp_texture_heap_size: u64,
    constant_buffer_size: u64,
    max_supported_interpolations: u32,
}

#[repr(C)]
#[derive(Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

#[repr(C)]
struct SleepParams {
    minimum_interval_us: u32,
    bits: u32,
}

const _: () = {
    assert!(size_of::<InitParams>() == 72);
    assert!(size_of::<ResourceData>() == 40);
    assert!(size_of::<FrameConstants>() == 152);
    assert!(size_of::<Properties>() == 40);
};

struct Api {
    destroy: unsafe extern "C" fn(Handle) -> i32,
    xell_destroy: unsafe extern "C" fn(Handle) -> i32,
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    set_logging: unsafe extern "C" fn(Handle, u32, LogFn, *mut c_void) -> i32,
    set_latency: unsafe extern "C" fn(Handle, Handle) -> i32,
    init_from_desc: unsafe extern "C" fn(Handle, HWND, *const DXGI_SWAP_CHAIN_DESC1, *const c_void, *mut c_void, *mut c_void, *const InitParams) -> i32,
    swap_chain_ptr: unsafe extern "C" fn(Handle, *const GUID, *mut *mut c_void) -> i32,
    properties: unsafe extern "C" fn(Handle, *mut Properties) -> i32,
    set_interpolated: unsafe extern "C" fn(Handle, u32) -> i32,
    set_enabled: unsafe extern "C" fn(Handle, u32) -> i32,
    tag_resource: unsafe extern "C" fn(Handle, *mut c_void, u32, *const ResourceData) -> i32,
    tag_constants: unsafe extern "C" fn(Handle, u32, *const FrameConstants) -> i32,
    set_present_id: unsafe extern "C" fn(Handle, u32) -> i32,
    last_status: unsafe extern "C" fn(Handle, *mut PresentStatus) -> i32,
    xell_create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    xell_sleep_mode: unsafe extern "C" fn(Handle, *const SleepParams) -> i32,
    xell_sleep: unsafe extern "C" fn(Handle, u32) -> i32,
    xell_marker: unsafe extern "C" fn(Handle, u32, u32) -> i32,
}

static API: OnceLock<Result<Api, String>> = OnceLock::new();
static VERSION: OnceLock<String> = OnceLock::new();
const MOST_MULTIPLIER: u32 = 6;
static EXTENDED: AtomicBool = AtomicBool::new(false);

/// `LARP_XESS_FG`'s multiplier: 2 to 6; anything else, 0 (the menu decides).
fn by_env() -> u32 {
    static ASKED: OnceLock<u32> = OnceLock::new();
    *ASKED.get_or_init(|| match std::env::var("LARP_XESS_FG") {
        Ok(v) if !v.trim().is_empty() => v
            .trim()
            .trim_end_matches(['x', 'X'])
            .parse()
            .ok()
            .filter(|n| (2..=MOST_MULTIPLIER).contains(n))
            .unwrap_or(0),
        _ => 0,
    })
}

/// The multiplier is fixed by `LARP_XESS_FG` (the menu's frame generation then changes nothing).
pub(crate) fn by_variable() -> bool {
    by_env() > 0
}

/// XeSS generates by what was asked: by `LARP_XESS_FG`, or as the menu's named generator.
pub(crate) fn generating_named() -> bool {
    by_variable() || crate::dlssfg::xess_named()
}

/// The multiplier asked for now: `LARP_XESS_FG`'s, else the menu's frame generation (1: off).
fn asked() -> u32 {
    match by_env() {
        0 => (crate::dlssfg::asked_count() + 1).min(MOST_MULTIPLIER),
        n => n,
    }
}

/// For the menu, with XeSS named but its swap chain not made: why.
pub(crate) fn why_not_live() -> String {
    if let Some(reason) = INIT_FAILURE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        return format!("XeSS FG unavailable: {reason}. No generated frames.");
    }
    match API.get() {
        Some(Err(why)) => format!("Intel XeSS frame generation is not there: {why}"),
        Some(Ok(_)) => "Intel XeSS frame generation could not make its swap chain (see the log).".to_owned(),
        None if CHAIN_DECIDED.load(Relaxed) => "XeSS FG is off: this run has no Intel proxy. Keep XeSS selected and restart the runner.".to_owned(),
        None => "XeSS FG is selected; its swap chain has not been created yet.".to_owned(),
    }
}

/// XeSS frame generation is asked for in this run (the upscaler dispatch then gathers its inputs): by
/// `LARP_XESS_FG` or by the menu's choice, or its swap chain was made for one of them.
pub(crate) fn on() -> bool {
    generating_named() || presents()
}

/// Intel's swap chain presents in this run (made at the swap chain's creation). Read without [`RUNNING`]'s lock: the
/// presenting thread holds it through XeLL's wait ([`sleep`]), and other threads ask this each frame.
pub(crate) fn presents() -> bool {
    PRESENTS.load(Relaxed)
}

static PRESENTS: AtomicBool = AtomicBool::new(false);
static CHAIN_DECIDED: AtomicBool = AtomicBool::new(false);
static RUNTIME_BLOCKED: AtomicBool = AtomicBool::new(false);
pub(crate) fn selection_reason() -> &'static str {
    if presents() {
        if RUNTIME_BLOCKED.load(Relaxed) { "sdk_refused_multiplier_restart" }
        else if asked() <= 1 { "disabled" }
        else if SHOWN_EACH.load(Relaxed) > 1 { "sdk_reports_generated_output" }
        else { "proxy_ready_no_confirmed_output" }
    } else if API.get().is_some() { "sdk_unavailable_or_proxy_init_refused" }
    else if CHAIN_DECIDED.load(Relaxed) { "existing_swap_chain_restart_required" }
    else { "awaiting_swap_chain_creation" }
}
static INIT_FAILURE: Mutex<Option<String>> = Mutex::new(None);

fn refused(step: &str, code: i32) {
    let why = format!("{step}: {code}");
    tracing::warn!(selected = "XeSS", active = "off", reason = %why, "FG startup refused");
    *INIT_FAILURE.lock().unwrap_or_else(|e| e.into_inner()) = Some(why);
}

// During startup only; no GPU frame has been submitted. A published live context is
// kept by Running for the session, not torn down by a menu toggle.
struct Unpublished<'a> { api: &'a Api, xell: Handle, fg: Handle }
impl Drop for Unpublished<'_> {
    fn drop(&mut self) {
        unsafe {
            if !self.fg.is_null() && (self.api.destroy)(self.fg) != SUCCESS {
                tracing::warn!("XeSS FG startup cleanup refused; retaining latency context");
                return;
            }
            if !self.xell.is_null() { (self.api.xell_destroy)(self.xell); }
        }
    }
}

pub(crate) fn wants_inputs() -> bool {
    presents() && !RUNTIME_BLOCKED.load(Relaxed) &&
        crate::fg_policy::wants_xess_inputs(true, generating_named(), asked())
}

/// The frames shown to each of the title's while XeSS FG generates now (0: not generating).
static SHOWN_EACH: AtomicU32 = AtomicU32::new(0);
/// If the user asked for a higher multiplier than Intel's SDK allows on this GPU
/// (e.g. 3x/4x on NVIDIA/AMD, where Intel caps `libxess_fg` to 2x), stores the
/// capped multiplier (`> 0`) so the overlay and logs can explain why.
static CAPPED_TO: AtomicU32 = AtomicU32::new(0);
static GENERATED: AtomicU64 = AtomicU64::new(0);

pub(super) fn generated_frames() -> u64 {
    GENERATED.load(Relaxed)
}

/// For the overlay: XeSS FG's version and the multiplier while it generates.
pub(crate) fn status() -> Option<(String, u32)> {
    let each = SHOWN_EACH.load(Relaxed);
    (each > 1).then(|| (VERSION.get().cloned().unwrap_or_default(), each))
}

fn load() -> Result<Api, String> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LOAD_WITH_ALTERED_SEARCH_PATH, LoadLibraryExW};
    // The folder named, else `xess` beside larp.exe (where the launcher puts Intel's files).
    let dir = std::env::var("LARP_XESS_PATH")
        .ok()
        .filter(|p| !p.trim().is_empty())
        .or_else(|| Some(std::env::current_exe().ok()?.parent()?.join("xess").to_string_lossy().into_owned()))
        .ok_or("LARP_XESS_PATH unset")?;
    let open = |name: &str| -> Result<_, String> {
        let path = format!(r"{}\{name}", dir.trim_end_matches(['\\', '/']));
        let wide: Vec<u16> = path.encode_utf16().chain([0]).collect();
        // SAFETY: a terminated path.
        let module = unsafe { LoadLibraryExW(wide.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH) };
        if module.is_null() { Err(format!("no {path}")) } else { Ok(module) }
    };
    let xell = open("libxell.dll")?;
    let fg = open("libxess_fg.dll")?;
    // Same provider and pacing integration as vodka-rdna v1.5.0-pre.2.
    // Apply before creating any SDK context. Unknown provider builds keep
    // their own limits and timing.
    if crate::xeunlock::enabled() {
        match crate::xeunlock::apply(fg, MOST_MULTIPLIER - 1) {
            Ok(build) => {
                EXTENDED.store(true, Relaxed);
                let paced = crate::xepacing::install(fg);
                tracing::info!(build, paced, "XeSS FG multi-frame integration initialized");
            }
            Err(why) => tracing::warn!(%why, "XeSS FG uses the provider's original frame limit"),
        }
    }
    let find = |m, name: &CStr| -> Result<usize, String> {
        // SAFETY: a loaded module and a terminated name.
        unsafe { GetProcAddress(m, name.as_ptr().cast()) }.map(|f| f as usize).ok_or_else(|| format!("no {}", name.to_string_lossy()))
    };
    macro_rules! f {
        ($m:expr, $n:literal) => {
            // SAFETY: the SDK's export of the field's signature.
            unsafe { std::mem::transmute::<usize, _>(find($m, $n)?) }
        };
    }
    let mut v = Version::default();
    let get_version: unsafe extern "C" fn(*mut Version) -> i32 = f!(fg, c"xefgSwapChainGetVersion");
    // SAFETY: room for the answer.
    if unsafe { get_version(&mut v) } == SUCCESS {
        let _ = VERSION.set(format!("{}.{}.{}", v.major, v.minor, v.patch));
    }
    Ok(Api {
        destroy: f!(fg, c"xefgSwapChainDestroy"),
        xell_destroy: f!(xell, c"xellDestroyContext"),
        create: f!(fg, c"xefgSwapChainD3D12CreateContext"),
        set_logging: f!(fg, c"xefgSwapChainSetLoggingCallback"),
        set_latency: f!(fg, c"xefgSwapChainSetLatencyReduction"),
        init_from_desc: f!(fg, c"xefgSwapChainD3D12InitFromSwapChainDesc"),
        swap_chain_ptr: f!(fg, c"xefgSwapChainD3D12GetSwapChainPtr"),
        properties: f!(fg, c"xefgSwapChainGetProperties"),
        set_interpolated: f!(fg, c"xefgSwapChainSetNumInterpolatedFrames"),
        set_enabled: f!(fg, c"xefgSwapChainSetEnabled"),
        tag_resource: f!(fg, c"xefgSwapChainD3D12TagFrameResource"),
        tag_constants: f!(fg, c"xefgSwapChainTagFrameConstants"),
        set_present_id: f!(fg, c"xefgSwapChainSetPresentId"),
        last_status: f!(fg, c"xefgSwapChainGetLastPresentStatus"),
        xell_create: f!(xell, c"xellD3D12CreateContext"),
        xell_sleep_mode: f!(xell, c"xellSetSleepMode"),
        xell_sleep: f!(xell, c"xellSleep"),
        xell_marker: f!(xell, c"xellAddMarkerData"),
    })
}

fn api() -> Option<&'static Api> {
    match API.get_or_init(load) {
        Ok(api) => Some(api),
        Err(why) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(why, "XeSS frame generation: not loaded; frames are presented as they are");
            }
            None
        }
    }
}

unsafe extern "C" fn log(message: *const c_char, level: u32, _: *mut c_void) {
    if message.is_null() {
        return;
    }
    // SAFETY: the SDK passes a terminated message for the call.
    let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
    if level >= 3 {
        tracing::warn!(%text, "XeSS frame generation");
    } else {
        tracing::info!(%text, "XeSS frame generation");
    }
}

/// The running context: XeSS FG's and XeLL's, the present id both carry, the flags it was made with.
struct Running {
    fg: Handle,
    xell: Handle,
    id: u32,
    slept: Option<u32>,
    simulation: Simulation,
    flags: u32,
    enabled: bool,
    tagged: bool,
    id_valid: bool,
    gathering: bool,
    present_count: Option<u32>,
    meter: Meter,
    /// The frames interpolated to each now (the multiplier less one), and the most the card offers.
    interpolated: u32,
    most: u32,
}

/// What a log line every 5 s says of the presents through Intel's swap chain: the times between them, the pictures
/// shown, XeLL's waits, and the frames generation paused for (no inputs, or switched off and on again).
struct Meter {
    start: std::time::Instant,
    last: Option<std::time::Instant>,
    presents: u32,
    shown: u64,
    unknown: u32,
    longest_ms: f32,
    over_50: u32,
    over_100: u32,
    untagged: u32,
    pauses: u32,
    suppressed: u32,
    last_suppressed_status: Option<i32>,
}

impl Meter {
    fn new() -> Meter {
        Meter {
            start: std::time::Instant::now(),
            last: None,
            presents: 0,
            shown: 0,
            unknown: 0,
            longest_ms: 0.0,
            over_50: 0,
            over_100: 0,
            untagged: 0,
            pauses: 0,
            suppressed: 0,
            last_suppressed_status: None,
        }
    }

    fn presented(&mut self, shown: Option<u32>, suppressed: Option<i32>) {
        let now = std::time::Instant::now();
        if let Some(last) = self.last {
            let ms = now.duration_since(last).as_secs_f32() * 1000.0;
            self.longest_ms = self.longest_ms.max(ms);
            self.over_50 += u32::from(ms > 50.0);
            self.over_100 += u32::from(ms > 100.0);
        }
        self.last = Some(now);
        self.presents += 1;
        if let Some(n) = shown { self.shown += u64::from(n); } else { self.unknown += 1; }
        if let Some(result) = suppressed {
            self.suppressed += 1;
            self.last_suppressed_status = Some(result);
        }
        let secs = now.duration_since(self.start).as_secs_f64();
        if secs >= 5.0 {
            tracing::info!(
                selected = if generating_named() { "XeSS" } else { "another/off" },
                active = if SHOWN_EACH.load(Relaxed)>1 { "XeSS" } else { "unconfirmed" },
                unknown_output_presents = self.unknown,
                tagged_without_generation = self.suppressed,
                last_suppressed_status = ?self.last_suppressed_status,
                "XeSS FG (Intel proxy): {:.1} base presents/s, {:.1} reported output pictures/s (lower bound if status missing); between presents longest {:.1} ms, {} over 50 ms, {} over 100 ms; {} without inputs, {} paused",
                f64::from(self.presents) / secs,
                self.shown as f64 / secs,
                self.longest_ms,
                self.over_50,
                self.over_100,
                self.untagged,
                self.pauses,
            );
            let last = self.last;
            *self = Meter::new();
            self.last = last;
        }
    }
}

// SAFETY: used under the presenter's lock, one thread at a time.
unsafe impl Send for Running {}

static RUNNING: Mutex<Option<Running>> = Mutex::new(None);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Simulation {
    Pending,
    Started,
    Ended,
}

fn early_input() -> bool {
    static EARLY: OnceLock<bool> = OnceLock::new();
    *EARLY.get_or_init(|| std::env::var("KADRIFT_XELL_EARLY").map_or(true, |v| v == "1"))
}

fn early_ready() -> bool {
    // Keep the established swap-chain pacing through loading and initial presents.
    early_input() && GENERATED.load(Relaxed) >= 120
}

/// A game tick takes the current present ID only if rendering has not claimed it.
pub fn early_tick_begin() -> Option<u32> {
    if !presents() || !early_ready() || !generating_named() || asked() < 2 { return None }
    let mut lock = RUNNING.try_lock().ok()?;
    let r = lock.as_mut()?;
    if !r.enabled || r.slept == Some(r.id) { return None }
    let api = api()?;
    sleep(api, r);
    // SAFETY: this is the live XeLL context and its current present ID.
    unsafe { (api.xell_marker)(r.xell, r.id, XELL_SIMULATION_START) };
    r.simulation = Simulation::Started;
    static SAID: OnceLock<()> = OnceLock::new();
    SAID.get_or_init(|| tracing::info!("XeLL: waiting at the start of the game tick"));
    Some(r.id)
}

pub fn early_tick_end(id: u32) {
    let Ok(mut lock) = RUNNING.try_lock() else { return };
    let Some(r) = lock.as_mut().filter(|r| r.id == id && r.simulation == Simulation::Started) else { return };
    if let Some(api) = api() {
        // SAFETY: simulation started with this same ID on the live context.
        unsafe { (api.xell_marker)(r.xell, id, XELL_SIMULATION_END) };
        r.simulation = Simulation::Ended;
    }
}

fn held() -> std::sync::MutexGuard<'static, Option<Running>> {
    RUNNING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Intel's proxy swap chain for `hwnd` in place of a plain one, when XeSS FG is asked for; `None` (asked for or
/// not) leaves the plain one to the caller. Depth inverted, motion vectors at render size without jitter: the
/// title's (1.0.2.1); a frame of another kind is presented without generation.
pub(crate) fn swap_chain(
    factory: &IDXGIFactory2,
    device: &ID3D12Device,
    queue: &ID3D12CommandQueue,
    hwnd: HWND,
    desc: &DXGI_SWAP_CHAIN_DESC1,
) -> Option<IDXGISwapChain3> {
    // Read at the start: the menu's file is applied before the title makes its swap chain.
    CHAIN_DECIDED.store(true, Relaxed);
    if !generating_named() {
        return None;
    }
    let api = api()?;
    let mut pending = Unpublished { api, fg: null_mut(), xell: null_mut() };
    let mut xell = null_mut();
    let code = unsafe { (api.xell_create)(device.as_raw(), &mut xell) };
    if code != SUCCESS || xell.is_null() {
        refused("xellD3D12CreateContext", code);
        return None;
    }
    pending.xell = xell;
    let code = unsafe { (api.xell_sleep_mode)(xell, &SleepParams { minimum_interval_us: 0, bits: 1 }) };
    if code != SUCCESS { refused("xellSetSleepMode", code); return None; }
    let mut fg = null_mut();
    let code = unsafe { (api.create)(device.as_raw(), &mut fg) };
    if code != SUCCESS || fg.is_null() {
        refused("xefgSwapChainD3D12CreateContext", code);
        return None;
    }
    pending.fg = fg;
    let flags = INIT_INVERTED_DEPTH;
    let params = InitParams {
        application_swap_chain: null_mut(),
        init_flags: flags,
        // The most the card offers (a fixed number past it is refused: "invalid argument" off Intel cards, which
        // offer one); the multiplier asked is set below within it.
        max_interpolated_frames: u32::MAX,
        creation_node_mask: 0,
        visible_node_mask: 0,
        temp_buffer_heap: null_mut(),
        buffer_heap_offset: 0,
        temp_texture_heap: null_mut(),
        texture_heap_offset: 0,
        pipeline_library: null_mut(),
        ui_mode: UI_MODE_BACKBUFFER_HUDLESS,
    };
    let mut chain = null_mut();
    unsafe { (api.set_logging)(fg, LOG_WARNING, log, null_mut()); }
    let code = unsafe { (api.set_latency)(fg, xell) };
    if code != SUCCESS { refused("xefgSwapChainSetLatencyReduction", code); return None; }
    let code = unsafe { (api.init_from_desc)(fg, hwnd, desc, null(), queue.as_raw(), factory.as_raw(), &params) };
    if code != SUCCESS { refused("xefgSwapChainD3D12InitFromSwapChainDesc", code); return None; }
    let code = unsafe { (api.swap_chain_ptr)(fg, &IDXGISwapChain4::IID, &mut chain) };
    if code != SUCCESS || chain.is_null() { refused("xefgSwapChainD3D12GetSwapChainPtr", code); return None; }
    // Local references drop before Unpublished on failure. No live proxy is advertised until the cast succeeds.
    let chain4 = unsafe { IDXGISwapChain4::from_raw(chain) };
    let chain3: IDXGISwapChain3 = match chain4.cast() {
        Ok(v) => v,
        Err(e) => { refused("QueryInterface IDXGISwapChain3", e.code().0); return None; }
    };
    let mut props = Properties::default();
    let code = unsafe { (api.properties)(fg, &mut props) };
    if code != SUCCESS || props.max_supported_interpolations == 0 {
        refused("xefgSwapChainGetProperties / zero supported interpolations", code);
        return None;
    }
    let most = if EXTENDED.load(Relaxed) {
        props.max_supported_interpolations.max(MOST_MULTIPLIER - 1)
    } else {
        props.max_supported_interpolations
    };
    let interpolated = (asked().max(2) - 1).min(most);
    let code = unsafe { (api.set_interpolated)(fg, interpolated) };
    if code != SUCCESS { refused("xefgSwapChainSetNumInterpolatedFrames", code); return None; }
    *INIT_FAILURE.lock().unwrap_or_else(|e| e.into_inner()) = None;
    RUNTIME_BLOCKED.store(false, Relaxed);
    pending.fg = null_mut();
    pending.xell = null_mut();
    tracing::info!(
        version = VERSION.get().map_or("?", String::as_str),
        asked = asked(),
        most = most.saturating_add(1),
        multiplier = interpolated + 1,
        "XeSS frame generation: its swap chain presents"
    );
    // SAFETY: a live swap-chain proxy.
    let present_count = unsafe { chain3.GetLastPresentCount().ok() };
    *held() = Some(Running { fg, xell, id: 0, slept: None, simulation: Simulation::Pending, flags, enabled: false, tagged: false, id_valid: false, gathering: false, present_count, meter: Meter::new(), interpolated, most });
    PRESENTS.store(true, Relaxed);
    SHOWN_EACH.store(0, Relaxed);
    Some(chain3)
}

fn flat(m: [[f32; 4]; 4]) -> [f32; 16] {
    let mut out = [0.0; 16];
    for (i, row) in m.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(row);
    }
    out
}

const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Tags the frame about to be presented, on `list` (the one that copies it into the back buffer): its depth and
/// motion vectors, `hudless` (the picture before the interface planes, in `hudless_state`, `size`) and constants.
/// Without inputs (no dispatch of the layer's upscaler this frame) generation pauses.
///
/// Returns the depth and motion vector copies tagged: the caller holds them on the list until it has run. Intel's
/// swap chain records its reads of them into `list` (valid only now), and the copies' other holders (the layer's
/// slot, the title's list that wrote them) may let go of them before this list runs: a new pair is made when the
/// title's textures change size, and the title's list is reset once it has landed, while this one may still wait
/// on the card. Without this hold the card could read freed memory.
#[must_use]
pub(crate) fn tag(
    list: &ID3D12GraphicsCommandList,
    hudless: &ID3D12Resource,
    hudless_state: D3D12_RESOURCE_STATES,
    size: [u32; 2],
) -> Option<[ID3D12Resource; 2]> {
    let mut running = held();
    let r = running.as_mut()?;
    let api = api()?;
    let id = r.id;
    sleep(api, r);
    // SAFETY: a live XeLL context and this present's frame id.
    unsafe {
        if r.simulation == Simulation::Pending {
            (api.xell_marker)(r.xell, id, XELL_SIMULATION_START);
        }
        if r.simulation != Simulation::Ended {
            (api.xell_marker)(r.xell, id, XELL_SIMULATION_END);
        }
        (api.xell_marker)(r.xell, id, XELL_RENDERSUBMIT_START);
    }
    r.simulation = Simulation::Ended;
    r.tagged = false;
    if !wants_inputs() {
        if std::mem::take(&mut r.gathering) { crate::dlssfg::forget_inputs(); }
        set_enabled(api, r, false);
        return None;
    }
    r.gathering = true;
    let Some(input) = crate::dlssfg::take_for_xefg() else {
        r.meter.untagged += 1;
        set_enabled(api, r, false);
        return None;
    };
    // Off in the menu (frame generation off, or another generator named): presented as it is.
    let multiplier = asked();
    if !generating_named() || multiplier < 2 {
        set_enabled(api, r, false);
        return None;
    }
    let interpolated = (multiplier - 1).min(r.most);
    let retuned = interpolated != r.interpolated;
    if retuned {
        // SAFETY: a live context.
        let code = unsafe { (api.set_interpolated)(r.fg, interpolated) };
        if code == SUCCESS {
            tracing::info!(multiplier = interpolated + 1, "XeSS frame generation: multiplier changed");
            r.interpolated = interpolated;
        } else {
            // A non-argument error can internally disable the SDK. No live swap-chain rebuild:
            // stop generation and keep the SDK-owned queue/resources until the end of the session.
            tracing::warn!(selected = "XeSS", code, interpolated, "XeSS FG multiplier refused; restart required");
            RUNTIME_BLOCKED.store(true, Relaxed);
            set_enabled(api, r, false);
            return None;
        }
    }
    let want = (if input.depth_inverted { INIT_INVERTED_DEPTH } else { 0 })
        | (if input.vectors_jittered { INIT_JITTERED_MV } else { 0 })
        | (if input.vectors_at_output { INIT_HIGH_RES_MV } else { 0 });
    if want != r.flags {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(made = r.flags, frame = want, "XeSS frame generation: the frame's motion vectors or depth are of another kind; presented as they are (said once)");
        }
        set_enabled(api, r, false);
        return None;
    }
    let tag = |kind: u32, res: &ID3D12Resource, size: [u32; 2], state: D3D12_RESOURCE_STATES| ResourceData {
        kind,
        validity: RV_ONLY_NOW,
        base: [0, 0],
        size,
        resource: res.as_raw(),
        incoming_state: state.0,
    };
    let rest = crate::dlssfg::XEFG_INPUT_STATE;
    let (view, projection) = input.camera.map_or((IDENTITY, IDENTITY), |(v, p)| (flat(v), flat(p)));
    let frame_render_time = crate::xepacing::render_time_ms() as f32;
    crate::xepacing::note_fed_frame_time(f64::from(frame_render_time));
    let constants = FrameConstants {
        view,
        projection,
        jitter: input.jitter,
        motion_scale: input.vectors_scale,
        reset_history: u32::from(input.reset || !r.enabled || retuned),
        frame_render_time,
    };
    let raw = list.as_raw();
    // SAFETY: a live context and an open list; the resources live until the list has run (the frame's copies are
    // kept by the next frame's dispatch only after this present).
    let code = unsafe {
        let mut code = (api.tag_resource)(r.fg, raw, id, &tag(RES_DEPTH, &input.depth, input.vectors_size, rest));
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &tag(RES_MOTION_VECTOR, &input.vectors, input.vectors_size, rest));
        }
        if code == SUCCESS {
            code = (api.tag_resource)(r.fg, raw, id, &tag(RES_HUDLESS_COLOR, hudless, size, hudless_state));
        }
        if code == SUCCESS {
            code = (api.tag_constants)(r.fg, id, &constants);
        }
        code
    };
    if code != SUCCESS {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(code, "XeSS frame generation: a frame could not be tagged; presented as it is (said once)");
        }
        set_enabled(api, r, false);
        // Some may have been tagged (recorded into the list) before the failure.
        return Some([input.depth, input.vectors]);
    }
    r.tagged = true;
    set_enabled(api, r, true);
    Some([input.depth, input.vectors])
}

/// Keep XeLL's sleep and markers on the proxy's sequential present IDs.
fn sleep(api: &Api, r: &mut Running) {
    if r.slept != Some(r.id) {
        // SAFETY: a live XeLL context.
        unsafe { (api.xell_sleep)(r.xell, r.id) };
        r.slept = Some(r.id);
    }
}

fn set_enabled(api: &Api, r: &mut Running, on: bool) {
    if r.enabled != on {
        // SAFETY: a live context.
        let result = unsafe { (api.set_enabled)(r.fg, u32::from(on)) };
        r.enabled = crate::fg_policy::acknowledged_enabled(r.enabled, on, result);
        if result != SUCCESS {
            static ERRORS: AtomicU32 = AtomicU32::new(0);
            if ERRORS.fetch_add(1, Relaxed)<4 { tracing::warn!(result, requested = on, "XeSS FG SDK refused SetEnabled"); }
            SHOWN_EACH.store(0, Relaxed);
            return;
        }
        if !on {
            r.meter.pauses += 1;
            SHOWN_EACH.store(0, Relaxed);
        }
    }
}

/// Right before the present call: the frame's id handed to the swap chain.
pub(crate) fn before_present() {
    if !presents() { return; }
    let mut running = held();
    // Not running: nothing to load (the loader's "not loaded" line is for a run that asked).
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    if early_ready() {
        // Loading or a frame without inputs may miss both the tick and tag hooks.
        sleep(api, r);
        // SAFETY: each marker belongs to this live context's current frame.
        unsafe {
            if r.simulation == Simulation::Pending {
                (api.xell_marker)(r.xell, r.id, XELL_SIMULATION_START);
            }
            if r.simulation != Simulation::Ended {
                (api.xell_marker)(r.xell, r.id, XELL_SIMULATION_END);
            }
        }
        r.simulation = Simulation::Ended;
    }
    // SAFETY: live contexts.
    unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_RENDERSUBMIT_END);
        r.id_valid = (api.set_present_id)(r.fg, r.id) == SUCCESS;
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_START);
    }
}

/// Right after the present call: what the present showed.
pub(crate) fn after_present(chain: &IDXGISwapChain3, dxgi_ok: bool) {
    if !presents() { return; }
    let mut running = held();
    let Some(r) = running.as_mut() else { return };
    let Some(api) = api() else { return };
    let mut status = PresentStatus::default();
    // SAFETY: live contexts and room for the answer.
    let queried = unsafe {
        (api.xell_marker)(r.xell, r.id, XELL_PRESENT_END);
        dxgi_ok && r.id_valid && (api.last_status)(r.fg, &mut status) == SUCCESS
    };
    let sdk_count = crate::fg_policy::observed_multiplier(dxgi_ok, r.tagged, r.enabled, queried,
        status.is_frame_gen_enabled != 0, status.frame_gen_result, status.frames_presented);
    // SAFETY: the live proxy counts DXGI presents, including generated ones.
    let count = unsafe { chain.GetLastPresentCount().ok() };
    let delta = count.zip(r.present_count).map(|(new, old)| new.wrapping_sub(old));
    r.present_count = count;
    let eligible = dxgi_ok && r.id_valid && r.tagged && r.enabled;
    let actual = crate::fg_policy::xess_output_count(eligible, r.interpolated + 1, sdk_count, delta);
    r.tagged = false;
    r.id_valid = false;
    SHOWN_EACH.store(actual, Relaxed);
    let output = if actual > 1 { Some(actual) } else { queried.then_some(status.frames_presented.min(1)) };
    if tracing::enabled!(tracing::Level::INFO) {
        let suppressed = (eligible && queried && actual <= 1).then_some(status.frame_gen_result);
        r.meter.presented(output, suppressed);
    }
    crate::dlssfg::trace_xess_result(output);
    r.id = r.id.wrapping_add(1);
    r.simulation = Simulation::Pending;
    if !early_ready() || actual <= 1 {
        sleep(api, r);
    }
    if actual > 1 && GENERATED.fetch_add(u64::from(actual - 1), Relaxed) == 0 {
        tracing::info!(shown = actual, "XeSS frame generation: generating");
    }
    if queried && r.enabled && status.frame_gen_result < 0 {
        // Said for the first few: generation is enabled again at the next tagged frame, so a lasting failure would
        // otherwise say it every other frame.
        static SAID: AtomicU32 = AtomicU32::new(0);
        if SAID.fetch_add(1, Relaxed) < 20 {
            tracing::warn!(result = status.frame_gen_result, "XeSS frame generation: generating failed; paused for this frame");
        }
        set_enabled(api, r, false);
        return;
    }
}
