//! AMD Radeon Anti-Lag 2 (the F10 menu's option, or `LARP_ANTILAG2=1`; off
//! by default): asks the AMD driver (`amdxc64.dll`,
//! `AmdExtD3DCreateInterface`) to start each frame as late as the card
//! can take it.
//!
//! Ported from `eikkapine/jaxe` snapshot `amd` `09023980`, via RedHex
//! `9ef8e0d3`.
//!
//! The delay is asked for once per frame of the title, where the frame
//! begins ([`crate::frame`]'s origin wait), before the title reads its
//! controls: [`frame_begins`]. Called at the game tick instead (2026-12-06)
//! it held ticks 25-50 ms each on an RDNA 4 card and halved the frame rate:
//! the ticks do not follow the presents. As in the SDK, the mode is given
//! only when it changes, and a call with no state inserts the delay.
//!
//! - Off by default: nothing is looked for, loaded or called until the
//!   option is asked for ([`set`], from the settings at start or from the
//!   menu while the title runs). The ask reaches the driver at the next
//!   frame; turning it off gives the driver `MODE_OFF` at that frame,
//!   once, and then nothing more (the interface stays, unused).
//! - Runs together with FSR frame generation through AMD's swap chain
//!   ([`crate::fsrfg::proxy`]), as the SDK describes: the swap chain is handed
//!   the [`Context`] as private data, by which it tells the driver which
//!   pictures it generated, and the end of each frame's rendering is marked
//!   before the present ([`before_present`]).
//! - Paused while another way generates: the layer's own pacing and DLSS
//!   (the driver could not tell the pictures apart) and Intel's swap chain
//!   (which has XeLL). The driver is told off once, and on again once that
//!   stops.
//! - A silent no-op, logged once, when the AMD driver extension is
//!   unavailable: a card of another make (`amdxc64.dll` not loaded) or a
//!   driver that does not export `AmdExtD3DCreateInterface`/refuses the
//!   interface. A frame then costs one atomically-loaded flag.
//!
//! Windows only; on other targets the module is empty (the caller,
//! [`crate::frame`], asks for it there only).

#![cfg(windows)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock, PoisonError};

use windows::core::{GUID, HRESULT, Interface};

/// `IAmdExtAntiLagApi` (`44085fbe-e839-40c5-bf38-0ebc5ab4d0a6`).
const IID_ANTI_LAG: GUID = GUID::from_u128(0x44085fbe_e839_40c5_bf38_0ebc5ab4d0a6);

/// SDK `APIData_v1`: 32 bytes.
#[repr(C)]
struct ApiDataV1 {
    size: u32,
    version: u32,
    /// [`MODE_ON`] or [`MODE_OFF`].
    mode: u32,
    control: *const u8,
    control_len: u32,
    max_fps: u32,
}
const _: () = assert!(std::mem::size_of::<ApiDataV1>() == 32);

/// The SDK's modes (`ffx_antilag2_dx12.h`: 0 quiet, 1 on, 2 off).
const MODE_ON: u32 = 1;
const MODE_OFF: u32 = 2;

impl ApiDataV1 {
    fn mode(mode: u32) -> ApiDataV1 {
        ApiDataV1 { size: 32, version: 1, mode, control: std::ptr::null(), control_len: 0, max_fps: 0 }
    }
}

/// `IUnknown` + `Update`.
#[repr(C)]
struct Vtbl {
    _query: usize,
    _add_ref: usize,
    release: unsafe extern "system" fn(this: *mut c_void) -> u32,
    update: unsafe extern "system" fn(this: *mut c_void, data: *mut c_void) -> HRESULT,
}

/// `APIData_v2`: marks in a frame's course, for frame generation.
#[repr(C)]
struct ApiDataV2 {
    size: u32,
    version: u32,
    flags: u32,
    frame: u64,
    reserved: [u64; 19],
}
const _: () = assert!(std::mem::size_of::<ApiDataV2>() == 176);

/// `APIData_v2::Flags::signalEndOfFrameIdx`.
const END_OF_FRAME: u32 = 1 << 5;

/// The SDK's `Context`, at one address for the run: AMD's frame generation
/// reads it through the swap chain's private data.
#[repr(C)]
struct Context {
    api: AtomicPtr<c_void>,
    enabled: AtomicBool,
    max_fps: AtomicU32,
}
static CONTEXT: Context =
    Context { api: AtomicPtr::new(std::ptr::null_mut()), enabled: AtomicBool::new(false), max_fps: AtomicU32::new(0) };

/// The private data FSR 3.1.1 and later read (`IID_IFfxAntiLag2Data`).
const IID_FFX_ANTI_LAG2_DATA: GUID = GUID::from_u128(0x5083ae5b_8070_4fca_8ee5_3582dd367d13);

#[repr(C)]
struct FgData {
    context: *const Context,
    enabled: bool,
}
const _: () = assert!(std::mem::size_of::<FgData>() == 16);

struct Api(*mut c_void);
// SAFETY: driver interface is invoked serially at frame_begins(), matching SDK rules.
unsafe impl Send for Api {}
// SAFETY: shared through the OnceLock; the mode is given with GIVING held.
// The delay and the end of a frame come from the title's and the presenting
// thread, as the SDK has them called.
unsafe impl Sync for Api {}

impl Api {
    /// The mode (and no frame cap), given when it changes.
    fn update(&self, mode: u32) -> HRESULT {
        let mut data = ApiDataV1::mode(mode);
        // SAFETY: live interface returned by AmdExtD3DCreateInterface; first word is its vtable;
        // `data` lives through the call.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, (&raw mut data).cast())
        }
    }

    /// The SDK's `MarkEndOfFrameRendering`: the frame's own work is sent.
    fn end_of_frame(&self) -> HRESULT {
        let mut data = ApiDataV2 { size: 176, version: 2, flags: END_OF_FRAME, frame: 0, reserved: [0; 19] };
        // SAFETY: as `update`; a version 2 state that lives through the call.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, (&raw mut data).cast())
        }
    }

    /// The delay, once per frame while the mode is on: no state given.
    fn delay(&self) -> HRESULT {
        // SAFETY: as `update`; a null state inserts the delay.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).update)(self.0, std::ptr::null_mut())
        }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        // SAFETY: `Api` owns the one reference AmdExtD3DCreateInterface handed
        // out; releasing it once here frees an interface `create()` refused.
        unsafe {
            let vtbl = *(self.0 as *const *const Vtbl);
            ((*vtbl).release)(self.0);
        }
    }
}

/// What the layer's settings ask for: off until they give a value (the
/// file, `LARP_ANTILAG2`, or the F10 menu, through `larp_hle::settings`).
static WANTED: AtomicBool = AtomicBool::new(false);
/// The mode last given to the driver ([`MODE_ON`] or [`MODE_OFF`]),
/// [`NONE`] before the first frame that gave one.
static GIVEN: AtomicU32 = AtomicU32::new(NONE);
/// The ask the driver was last given [`GIVEN`] for: whether the layer was
/// asked for Anti-Lag 2 at that call, which tells a change of the option
/// from one of frame generation in the log.
static ASKED: AtomicBool = AtomicBool::new(false);
/// Frames the driver paced with Anti-Lag 2 on (delays asked for), for the F9 panel.
static PACED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How Anti-Lag 2 stands while it is asked for, for the F9 panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// The driver runs it.
    On,
    /// Off while frame generation paces the queue.
    Paused,
    /// The driver gave no Anti-Lag 2 interface (the log says why).
    Unavailable,
    /// Not running yet, with no frame generation (no game tick since it was asked for).
    Waiting,
}

/// How Anti-Lag 2 stands, for the F9 panel: `None` while it is not asked for; else its
/// [`State`] and the frames it paced. Paused only when frame generation took it off: a
/// driver without the interface or no tick yet is not frame generation's doing (issue 615).
pub fn status() -> Option<(State, u64)> {
    if !WANTED.load(Relaxed) {
        return None;
    }
    // Frame generation from the first frame on never lets the driver hear MODE_ON: it is
    // paused all the same (seen with XeSS 2x on 8 December), so ask frame generation first.
    let state = match (API.get(), GIVEN.load(Relaxed)) {
        (Some(Err(_)), _) => State::Unavailable,
        (_, MODE_ON) => State::On,
        _ if fg_enabled() => State::Paused,
        _ => State::Waiting,
    };
    Some((state, PACED.load(Relaxed)))
}
const NONE: u32 = u32::MAX;
/// Serializes the changes of mode. Never held through the delay: the
/// presenting thread has to go on while the driver holds a frame back.
static GIVING: Mutex<()> = Mutex::new(());

/// Asks for Anti-Lag 2 (`on`) or for it off, from any thread at any time:
/// the settings do this at start and the menu while the title runs. The
/// driver hears it at the next frame; while off, nothing is loaded.
pub fn set(on: bool) {
    WANTED.store(on, Relaxed);
}

pub(crate) fn should_run(wanted: bool, fg_enabled: bool) -> bool {
    wanted && !fg_enabled
}

fn wanted() -> bool {
    WANTED.load(Relaxed)
}

/// Whether FSR's frames are generated and shown by AMD's swap chain now.
fn fsr_by_amd() -> bool {
    crate::fsrfg::proxy()
        && crate::dlssfg::generated_each() != 0
        && crate::dlssfg::running() == Some(crate::dlssfg::Generator::Fsr)
}

/// Whether frames are being generated in a way Anti-Lag 2 does not run
/// with: by the layer's own pacing ([`crate::dlssfg`]) or by Intel's swap
/// chain. Not AMD's swap chain, which works with it.
fn fg_enabled() -> bool {
    pauses(crate::dlssfg::generated_each() != 0, fsr_by_amd(), crate::xefg::presents())
}

fn pauses(generating: bool, by_amd: bool, intel: bool) -> bool {
    intel || (generating && !by_amd)
}

/// The driver's interface, or why there is none; looked for at the first
/// frame that asks for it, and never while the option is off.
static API: OnceLock<Result<Api, String>> = OnceLock::new();

/// The driver's interface: `make` allows the first call to create it.
fn api(make: bool) -> Option<&'static Api> {
    let loaded = if make {
        API.get_or_init(|| {
            let made = crate::host::host()
                .map(|h| h.device.clone())
                .ok_or_else(|| "no host device".to_owned())
                .and_then(|device| create(&device));
            match &made {
                Ok(_) => tracing::info!("Anti-Lag 2 active"),
                Err(why) => tracing::info!("Anti-Lag 2 requested but unavailable: {why}"),
            }
            made
        })
    } else {
        API.get()?
    };
    loaded.as_ref().ok()
}

fn create(device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<Api, String> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
    use windows::core::s;
    type Create = unsafe extern "system" fn(
        outer: *mut c_void,
        riid: *const GUID,
        out: *mut *mut c_void,
    ) -> HRESULT;
    // SAFETY: queries already-loaded AMD D3D12 user-mode driver DLL.
    let module = unsafe { GetModuleHandleA(s!("amdxc64.dll")) }
        .map_err(|_| "amdxc64.dll not loaded".to_owned())?;
    // SAFETY: resolves documented AMD extension factory export.
    let proc = unsafe { GetProcAddress(module, s!("AmdExtD3DCreateInterface")) }
        .ok_or_else(|| "driver does not export AmdExtD3DCreateInterface".to_owned())?;
    // SAFETY: matches AMD Anti-Lag 2 SDK factory signature.
    let create_fn: Create = unsafe { std::mem::transmute(proc) };
    let mut out = std::ptr::null_mut();
    // SAFETY: host D3D12 device passed as outer IUnknown; out is local stack storage.
    let hr = unsafe { create_fn(device.as_raw(), &IID_ANTI_LAG, &mut out) };
    if hr.is_err() || out.is_null() {
        return Err(format!("driver returned no IAmdExtAntiLagApi ({hr:?})"));
    }
    let api = Api(out);
    let hr = api.update(MODE_ON);
    if hr.is_err() {
        return Err(format!("driver refused Anti-Lag 2 initialization ({hr:?})"));
    }
    Ok(api)
}

/// A frame of the title begins (the origin wait), before it reads its
/// controls: the driver may hold it back here. On while no frame is
/// generated, told off once when generation starts or the option goes off.
pub(crate) fn frame_begins() {
    let wanted = wanted();
    // Off, and the driver is not on (never told, or already told off):
    // nothing to load or take back. This is all a frame costs without the
    // option, before and after it was ever on.
    if !wanted && GIVEN.load(Relaxed) != MODE_ON {
        return;
    }
    let run = should_run(wanted, fg_enabled());
    let one = GIVING.lock().unwrap_or_else(PoisonError::into_inner);
    let given = GIVEN.load(Relaxed);
    if !run && given != MODE_ON {
        return;
    }
    // Only a frame that runs Anti-Lag 2 may create the interface (which
    // gives it MODE_ON).
    let fresh = run && API.get().is_none();
    let Some(api) = api(run) else {
        return;
    };
    let mode = if run { MODE_ON } else { MODE_OFF };
    if given != mode {
        let hr = if fresh { HRESULT(0) } else { api.update(mode) };
        if hr.is_err() {
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| tracing::warn!(?hr, run, "Anti-Lag 2: the driver refused the mode (said once)"));
            return;
        }
        if given != NONE {
            if wanted != ASKED.load(Relaxed) {
                tracing::info!(on = run, "Anti-Lag 2 {}", if run { "on" } else { "off" });
            } else {
                tracing::info!(on = run, "Anti-Lag 2: frame generation {}", if run { "stopped, on again" } else { "started, off" });
            }
        }
        ASKED.store(wanted, Relaxed);
        GIVEN.store(mode, Relaxed);
    }
    drop(one);
    if run {
        let _zone = larp_tracy::zone!("Anti-Lag 2: the driver's delay before the title's frame");
        if api.delay().is_ok() {
            PACED.fetch_add(1, Relaxed);
        }
    }
}

/// Before each present of the title's picture on `swap_chain`, once its work
/// is sent: while AMD's swap chain generates and Anti-Lag 2 is on, the swap
/// chain is handed the context and the driver hears that the frame's own
/// rendering ends here. Told once when that stops.
pub(crate) fn before_present(swap_chain: &windows::Win32::Graphics::Dxgi::IDXGISwapChain3) {
    /// The swap chain was last told that Anti-Lag 2 is on.
    static TOLD: AtomicBool = AtomicBool::new(false);
    let api = API.get().and_then(|a| a.as_ref().ok());
    let on = api.is_some() && GIVEN.load(Relaxed) == MODE_ON && fsr_by_amd();
    if !on && !TOLD.load(Relaxed) {
        return;
    }
    if let Some(api) = api {
        CONTEXT.api.store(api.0, Relaxed);
        CONTEXT.enabled.store(on, Relaxed);
        if on {
            let _ = api.end_of_frame();
        }
    }
    let data = FgData { context: &raw const CONTEXT, enabled: on };
    // SAFETY: the swap chain copies the 16 bytes; the context is static.
    let told = unsafe {
        swap_chain.SetPrivateData(&IID_FFX_ANTI_LAG2_DATA, std::mem::size_of::<FgData>() as u32, (&raw const data).cast())
    };
    if let Err(e) = &told {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::warn!(error = %e, "Anti-Lag 2: AMD's swap chain did not take the context (said once)"));
    } else if TOLD.swap(on, Relaxed) != on {
        tracing::info!(on, "Anti-Lag 2: with FSR frame generation through AMD's swap chain");
    }
}

/// How Anti-Lag 2 stands, for the F10 menu: empty with nothing to say.
pub fn menu_status() -> String {
    if !wanted() {
        return String::new();
    }
    match API.get() {
        Some(Err(why)) => format!("Not there: {why}."),
        _ if fg_enabled() => "Paused: it runs with FSR frame generation through AMD's swap chain only.".to_owned(),
        Some(Ok(_)) if GIVEN.load(Relaxed) == MODE_ON => "On: each frame starts as late as the card allows.".to_owned(),
        _ => "Taken at the next frame.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Context, pauses, set, should_run, wanted};

    #[test]
    fn antilag2_starts_off_is_asked_and_yields_to_framegen() {
        // Off until the settings ask; asking loads nothing.
        assert!(!wanted());
        set(true);
        assert!(wanted());
        set(false);
        assert!(!wanted());

        assert!(!should_run(false, false));
        assert!(!should_run(false, true));
        assert!(should_run(true, false));
        assert!(!should_run(true, true));
    }

    #[test]
    fn only_amds_swap_chain_generates_beside_it() {
        assert!(!pauses(false, false, false));
        assert!(!pauses(true, true, false), "FSR through AMD's swap chain");
        assert!(pauses(true, false, false), "the layer's own pacing, or DLSS");
        assert!(pauses(false, false, true), "Intel's swap chain");
    }

    #[test]
    fn the_context_is_the_sdks() {
        assert_eq!(std::mem::offset_of!(Context, enabled), 8);
        assert_eq!(std::mem::offset_of!(Context, max_fps), 12);
        assert_eq!(size_of::<Context>(), 16);
        assert_eq!(std::mem::offset_of!(super::ApiDataV2, frame), 16);
    }
}
