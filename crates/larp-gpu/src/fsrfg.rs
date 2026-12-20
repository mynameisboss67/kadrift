//! AMD FSR frame generation: the second of [`crate::dlssfg`]'s two
//! generators, through AMD's runtime ([`crate::ffx`]), which runs the newest
//! version the card has (FSR 4's frame generation on the cards that have
//! it, else FSR 3.1's frame interpolation). It generates one frame to each
//! of the title's.
//!
//! It is driven by hand (`frame-interpolation-api.md`, "Dispatch frame
//! generation"): AMD's replacement swap chain is not made, since
//! [`crate::dlssfg`] shows and paces the pictures itself. The configuration
//! and the preparation name `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`
//! (the generation has no flags), which keeps the
//! context off the swap chain, as AMD's sample does where it has no
//! replacement swap chain (`fsrapirendermodule.cpp`).
//!
//! A frame of the title's is given to it by three calls, in the order FSR 4
//! requires (`frame-interpolation-ml.md`, "Call order"), all recorded at the
//! title's present on [`crate::dlssfg`]'s list, on the graphics queue
//! (no asynchronous work): the configuration; the preparation, with the
//! frame's depth, motion vectors, jitter and camera, as the title gives
//! them to its own FidelityFX upscaler; and the generation, with the
//! title's picture in and the frame before it out. The three name one
//! frame number, one more than the last frame's: any other step, or a
//! reset, starts the generation anew.
//!
//! The context is not thread-safe (`frame-interpolation-api.md`, "Thread
//! safety"): it is made, used and destroyed under [`crate::dlssfg`]'s lock
//! of its presenting side.
//!
//! **AMD's swap chain** (`LARP_FSR_FG_PROXY=1`, launcher `FSR_FG_PROXY=1`):
//! the layer's swap chain is wrapped by AMD's frame generation swap chain
//! ([`wrap`]) when it is made. The context is then configured onto it, with
//! a generation callback and without `NO_SWAPCHAIN_CONTEXT_NOTIFY`; a frame
//! is given by the configuration and the preparation only, and the title's
//! own picture is presented at once: AMD's swap chain generates the frame
//! before it and shows both, paced by its own thread, as on Windows.

use std::ffi::c_void;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

use windows::Win32::Graphics::Direct3D12::{ID3D12GraphicsCommandList, ID3D12Resource};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT,
};
use windows::core::Interface;

use crate::ffx::{self, Header, OK, Resource};

/// `FfxApiCreateContextFramegenerationFlags`.
const MOTION_VECTORS_AT_OUTPUT: u32 = 1 << 1;
const MOTION_VECTORS_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;
const HIGH_DYNAMIC_RANGE: u32 = 1 << 5;

/// `FFX_FRAMEGENERATION_FLAG_NO_SWAPCHAIN_CONTEXT_NOTIFY`.
const NO_SWAP_CHAIN: u32 = 1 << 3;

/// `FFX_FRAMEGENERATION_VERSION`: the headers these descriptions are from
/// (4.0.2).
const HEADERS_VERSION: u32 = (4 << 22) | 2;

/// `FfxApiBackbufferTransferFunction`.
const TRANSFER_SRGB: u32 = 0;
const TRANSFER_PQ: u32 = 1;
const TRANSFER_SCRGB: u32 = 2;

/// `ffxCreateContextDescFrameGeneration`.
#[repr(C)]
struct CreateDesc {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

/// `ffxCreateContextDescFrameGenerationVersion`.
#[repr(C)]
struct CreateVersion {
    header: Header,
    version: u32,
}

/// `ffxOverrideVersion`.
#[repr(C)]
struct OverrideVersion {
    header: Header,
    id: u64,
}

/// The version id `LARP_FSR_FG_VERSION` asks for (`3.1`, `4.0`, `3.1.6`: the first version
/// the runtime offers whose name holds it), if it names one the card has. `None`: the
/// runtime picks the newest, as without the switch.
fn pinned_version() -> Option<(u64, String)> {
    static PINNED: std::sync::OnceLock<Option<(u64, String)>> = std::sync::OnceLock::new();
    PINNED
        .get_or_init(|| {
            let asked = std::env::var("LARP_FSR_FG_VERSION").ok().map(|v| v.trim().to_owned()).unwrap_or_default();
            if asked.is_empty() || asked.eq_ignore_ascii_case("default") {
                return None;
            }
            let offered = ffx::versions(ffx::CREATE_FRAMEGENERATION);
            let found = offered.iter().find(|(_, name)| name.contains(asked.as_str())).cloned();
            match &found {
                Some((_, name)) => tracing::info!(asked, version = %name, "FSR frame generation: version pinned by LARP_FSR_FG_VERSION"),
                None => tracing::warn!(
                    asked,
                    offered = ?offered.iter().map(|(_, n)| n.as_str()).collect::<Vec<_>>(),
                    "FSR frame generation: LARP_FSR_FG_VERSION names no version the card offers; the newest is taken"
                ),
            }
            found
        })
        .clone()
}

/// The version a context is made of: the newest of major version `line` the card offers (3 or 4,
/// the menu's choice), else [`pinned_version`]'s. `None`: the runtime picks the newest.
pub(crate) fn version_of(line: u32) -> Option<u64> {
    if line != 0 {
        let offered = ffx::versions(ffx::CREATE_FRAMEGENERATION);
        if let Some((id, _)) = offered.iter().find(|(_, name)| of_line(name, line)) {
            return Some(*id);
        }
    }
    pinned_version().map(|(id, _)| id)
}

/// Whether the version `name` is of major version `line`.
pub(crate) fn of_line(name: &str, line: u32) -> bool {
    name.split('.').next().and_then(|major| major.parse().ok()) == Some(line)
}

/// `ffxConfigureDescFrameGeneration`.
#[repr(C)]
struct Configure {
    header: Header,
    swap_chain: *mut c_void,
    present_callback: *const c_void,
    present_callback_context: *mut c_void,
    generation_callback: *const c_void,
    generation_callback_context: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    frame: u64,
}

/// `ffxConfigureDescFrameGenerationRegisterDistortionFieldResource`.
#[repr(C)]
struct RegisterDistortion {
    header: Header,
    resource: Resource,
}

const REGISTER_DISTORTION: u64 = 0x0002_0008;

/// `ffxDispatchDescFrameGenerationPrepareV2`.
#[repr(C)]
struct Prepare {
    header: Header,
    frame: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    frame_ms: f32,
    reset: bool,
    near: f32,
    far: f32,
    fov: f32,
    meters: f32,
    depth: Resource,
    vectors: Resource,
    position: [f32; 3],
    up: [f32; 3],
    right: [f32; 3],
    forward: [f32; 3],
}

/// `ffxDispatchDescFrameGeneration`.
#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    picture: Resource,
    outputs: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame: u64,
}

/// `FfxApiEffectMemoryUsage` and `ffxQueryDescFrameGenerationGetGPUMemoryUsage`.
#[repr(C)]
#[derive(Default)]
struct MemoryUsage {
    total: u64,
    aliasable: u64,
}

#[repr(C)]
struct MemoryQuery {
    header: Header,
    usage: *mut MemoryUsage,
}

// The headers' layouts on x64.
const _: () = {
    assert!(std::mem::size_of::<Resource>() == 48);
    assert!(std::mem::size_of::<CreateDesc>() == 40);
    assert!(std::mem::size_of::<Configure>() == 144);
    assert!(std::mem::size_of::<RegisterDistortion>() == 64);
    assert!(std::mem::offset_of!(RegisterDistortion, resource) == 16);
    assert!(std::mem::size_of::<Prepare>() == 232);
    assert!(std::mem::size_of::<Generate>() == 312);
};

/// The context's creation flags for these inputs and pictures; a context
/// is made again when they change.
pub(crate) fn flags(depth_inverted: bool, vectors_jittered: bool, vectors_at_output: bool, picture: DXGI_FORMAT) -> u32 {
    let mut flags = 0;
    for (on, flag) in [
        (depth_inverted, DEPTH_INVERTED),
        (vectors_jittered, MOTION_VECTORS_JITTERED),
        (vectors_at_output, MOTION_VECTORS_AT_OUTPUT),
        (hdr(picture), HIGH_DYNAMIC_RANGE),
    ] {
        if on {
            flags |= flag;
        }
    }
    flags
}

/// The swap chain's colour space is left at DXGI's default, which for a
/// half-float picture is linear scRGB: the one picture format of ours that
/// is high dynamic range.
fn hdr(picture: DXGI_FORMAT) -> bool {
    picture == DXGI_FORMAT_R16G16B16A16_FLOAT
        || (picture == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active())
}

fn transfer_and_luminance(picture: DXGI_FORMAT) -> (u32, [f32; 2]) {
    if picture == DXGI_FORMAT_R10G10B10A2_UNORM && crate::hdr::hdr_active() {
        (TRANSFER_PQ, [0.0, 10000.0])
    } else if picture == DXGI_FORMAT_R16G16B16A16_FLOAT {
        (TRANSFER_SCRGB, [0.0, 80.0])
    } else {
        (TRANSFER_SRGB, [0.0, 0.0])
    }
}

/// `ffxCreateContextDescFrameGenerationSwapChainWrapDX12`.
#[repr(C)]
struct WrapDx12 {
    header: Header,
    swap_chain: *mut *mut c_void,
    queue: *mut c_void,
}

/// `ffxCreateContextDescFrameGenerationSwapChainVersionDX12`.
#[repr(C)]
struct SwapChainVersion {
    header: Header,
    version: u32,
}

/// `ffxDispatchDescFrameGenerationSwapChainWaitForPresentsDX12`.
#[repr(C)]
struct WaitForPresents {
    header: Header,
}

/// `FFX_FRAMEGENERATION_SWAPCHAIN_DX12_VERSION` (4.0.0).
const SWAP_CHAIN_VERSION: u32 = 4 << 22;

/// AMD's swap chain was asked for (`LARP_FSR_FG_PROXY=1`).
pub(crate) fn proxy_asked() -> bool {
    static ASKED: OnceLock<bool> = OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("LARP_FSR_FG_PROXY").is_ok_and(|v| v.trim() == "1"))
}

/// The context of AMD's swap chain, once [`wrap`] made it (0: none). Kept
/// for the run: it owns the swap chain the layer presents to.
static SWAP_CONTEXT: AtomicUsize = AtomicUsize::new(0);

/// Whether the layer's swap chain is AMD's: FSR frame generation is then
/// given to it rather than generated and paced by the layer.
pub(crate) fn proxy() -> bool {
    SWAP_CONTEXT.load(Relaxed) != 0
}

/// Which of the swap chain versions `offered` goes with frame generation
/// `version`: the first of the same major version, else the first 3.
fn same_line(version: &str, offered: &[&str]) -> Option<usize> {
    let major = |name: &str| name.split('.').next().unwrap_or_default().to_owned();
    let of = |wanted: &str| offered.iter().position(|name| major(name) == wanted);
    of(&major(version)).or_else(|| of("3"))
}

/// Hands `swap_chain`, presenting on `queue`, to AMD's frame generation swap chain when it
/// was asked for and the runtime has one. AMD's runtime does not wrap: it releases the swap
/// chain it is given and makes a new one for the same window (FidelityFX SDK,
/// `ffxReplaceSwapchainForFrameinterpolationDX12`), which Windows allows only once no other
/// swap chain of the window lives. So the layer keeps no reference of its own: `Ok` is AMD's
/// swap chain; `Err(Some(_))` gives the layer's back untouched (not asked for, no runtime);
/// `Err(None)`: the runtime took it and failed, and the caller makes its own again.
pub(crate) fn wrap(
    swap_chain: windows::Win32::Graphics::Dxgi::IDXGISwapChain3,
    queue: &windows::Win32::Graphics::Direct3D12::ID3D12CommandQueue,
) -> Result<windows::Win32::Graphics::Dxgi::IDXGISwapChain3, Option<windows::Win32::Graphics::Dxgi::IDXGISwapChain3>> {
    use windows::Win32::Graphics::Dxgi::{IDXGISwapChain3, IDXGISwapChain4};
    if !proxy_asked() || proxy() {
        return Err(Some(swap_chain));
    }
    let Some(api) = ffx::api() else {
        tracing::warn!("FSR frame generation: AMD's swap chain was asked for, but there is no FidelityFX runtime");
        return Err(Some(swap_chain));
    };
    let Ok(four) = swap_chain.cast::<IDXGISwapChain4>() else { return Err(Some(swap_chain)) };
    drop(swap_chain);
    let offered = ffx::versions(ffx::CREATE_FGSWAPCHAIN_WRAP_DX12);
    let wanted = std::env::var("LARP_FSR_SWAPCHAIN_VERSION").ok().filter(|v| !v.trim().is_empty());
    let pick = match &wanted {
        Some(w) => offered.iter().find(|(_, name)| name.contains(w.trim())),
        // Of the line of the newest frame generation the card offers: the menu changes the version
        // while the swap chain stays, and 4's carries 3.1 too, but 3's not 4.
        None => {
            let generation = ffx::versions(ffx::CREATE_FRAMEGENERATION).into_iter().next();
            let names: Vec<&str> = offered.iter().map(|(_, name)| name.as_str()).collect();
            same_line(generation.as_ref().map_or("3", |(_, name)| name), &names).map(|at| &offered[at])
        }
    };
    tracing::info!(
        offered = ?offered.iter().map(|(_, name)| name.as_str()).collect::<Vec<_>>(),
        picked = pick.map_or("the runtime's", |(_, name)| name.as_str()),
        "FSR frame generation: AMD's swap chain versions"
    );
    // The layer's only reference goes in; the runtime releases it, and on success leaves
    // its own swap chain there with one reference for us.
    let mut raw = four.into_raw();
    let mut version = SwapChainVersion {
        header: Header::new(ffx::CREATE_FGSWAPCHAIN_VERSION_DX12),
        version: SWAP_CHAIN_VERSION,
    };
    let mut override_version = OverrideVersion {
        header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut version.header },
        id: pick.map_or(0, |(id, _)| *id),
    };
    let chained: *mut Header = if pick.is_some() { &mut override_version.header } else { &mut version.header };
    let mut desc = WrapDx12 {
        header: Header { kind: ffx::CREATE_FGSWAPCHAIN_WRAP_DX12, next: chained },
        swap_chain: &mut raw,
        queue: queue.as_raw(),
    };
    let mut handle: ffx::Context = std::ptr::null_mut();
    // SAFETY: descriptions that live until the call returns; a live swap chain and queue.
    let result = { let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Ffx); unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) } };
    if result != OK || handle.is_null() || raw.is_null() {
        // What `raw` holds now is not ours: the runtime released the layer's swap chain.
        tracing::warn!(result, "FSR frame generation: AMD's swap chain could not be made; the layer makes its own again");
        return Err(None);
    }
    // SAFETY: the one reference of ours, to the swap chain the call left there.
    let back = unsafe { IDXGISwapChain4::from_raw(raw) };
    SWAP_CONTEXT.store(handle as usize, Relaxed);
    let provider = ffx::provider(&mut handle).unwrap_or_else(|| "?".to_owned());
    tracing::info!(provider, "FSR frame generation: AMD's swap chain presents and paces the frames");
    back.cast::<IDXGISwapChain3>().map_err(|_| None)
}

/// Whether AMD's swap chain's present callback puts the pictures into the buffer that is
/// presented ([`present_callback`]): a context is configured onto it and not paused. While
/// it does, the callback fits each picture to the window's shape and gives it the exposure
/// (`crate::planes::record_to`'s `last`), and what goes into the swap chain's buffer before
/// goes in whole. AMD's generation reads that buffer with the depth and motion vectors of
/// the whole picture: one drawn smaller between black bars lies beside them, more the
/// further from the middle (ghosting in every window of another shape than the picture's,
/// worst over a 21:9 screen).
static FITS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// See [`FITS`].
pub(crate) fn fits() -> bool {
    FITS.load(Relaxed)
}

/// AMD's swap chain calls this from its own thread to record a frame's
/// generation (`FfxApiFrameGenerationDispatchFunc`): passed on to the
/// context, whose handle is the user context.
unsafe extern "C" fn generation_callback(params: *mut Header, context: *mut c_void) -> u32 {
    let Some(api) = ffx::api() else { return ffx::ERROR };
    let mut handle: ffx::Context = context;
    // SAFETY: the runtime's description and a live context of ours (the
    // swap chain is told to stop calling before it is destroyed).
    unsafe { (api.dispatch)(&mut handle, params) }
}

/// The planes the layer draws over the title's picture (its interface),
/// for AMD's swap chain's present callback to draw over every picture it
/// shows: copies of the title's last ones, kept by `crate::dlssfg`.
#[derive(Clone)]
pub(crate) struct UiPlanes {
    /// The frame they are of, as it was given to the runtime.
    pub frame: u64,
    pub planes: Vec<(ID3D12Resource, DXGI_FORMAT)>,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
}

/// The last frames' interfaces, the newest last: AMD's swap chain shows a
/// frame while the next one is already given to it.
static INTERFACES: std::sync::Mutex<Vec<UiPlanes>> = std::sync::Mutex::new(Vec::new());

/// The interface drawn over AMD's swap chain's pictures of its frame.
pub(crate) fn add_interface(interface: UiPlanes) {
    let mut held = INTERFACES.lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|i| i.frame != interface.frame);
    if held.len() >= 3 {
        held.remove(0);
    }
    held.push(interface);
}

/// No interface is drawn over AMD's swap chain's pictures from now on.
fn forget_interfaces() {
    INTERFACES.lock().unwrap_or_else(|e| e.into_inner()).clear();
}

/// The interface of `frame`; of the newest frame if its own is not there.
fn interface_of(interfaces: &[UiPlanes], frame: u64) -> Option<&UiPlanes> {
    interfaces.iter().find(|i| i.frame == frame).or(interfaces.last())
}

/// `ffxCallbackDescFrameGenerationPresent`.
#[repr(C)]
struct PresentParams {
    header: Header,
    device: *mut c_void,
    command_list: *mut c_void,
    current: Resource,
    current_ui: Resource,
    output: Resource,
    generated: bool,
    frame: u64,
}

const _: () = assert!(std::mem::size_of::<PresentParams>() == 192);

/// A D3D12 state for an `FfxApiResourceState`.
fn d3d12_state(state: u32) -> windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_STATES {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut out = D3D12_RESOURCE_STATE_COMMON.0;
    for (bit, d3d) in [
        (1 << 1, D3D12_RESOURCE_STATE_UNORDERED_ACCESS),
        (1 << 2, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE),
        (1 << 3, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE),
        (1 << 4, D3D12_RESOURCE_STATE_COPY_SOURCE),
        (1 << 5, D3D12_RESOURCE_STATE_COPY_DEST),
        (1 << 6, D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT),
        (1 << 8, D3D12_RESOURCE_STATE_RENDER_TARGET),
    ] {
        if state & bit != 0 {
            out |= d3d.0;
        }
    }
    D3D12_RESOURCE_STATES(out)
}

/// Render target views of our own for the present callback, which runs on
/// AMD's swap chain's thread and must not share the host's: a ring.
struct Views {
    heap: windows::Win32::Graphics::Direct3D12::ID3D12DescriptorHeap,
    start: usize,
    step: usize,
    next: AtomicUsize,
}

const VIEW_RING: usize = 16;

fn views(host: &crate::host::Host) -> Option<&'static Views> {
    use windows::Win32::Graphics::Direct3D12::*;
    static VIEWS: OnceLock<Option<Views>> = OnceLock::new();
    VIEWS
        .get_or_init(|| {
            let desc = D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: VIEW_RING as u32,
                Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
                NodeMask: 0,
            };
            // SAFETY: plain object creation on the host device.
            let heap: ID3D12DescriptorHeap = unsafe { host.device.CreateDescriptorHeap(&desc) }.ok()?;
            // SAFETY: as above.
            let start = unsafe { heap.GetCPUDescriptorHandleForHeapStart() }.ptr;
            let step = unsafe { host.device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) } as usize;
            Some(Views { heap, start, step, next: AtomicUsize::new(0) })
        })
        .as_ref()
}

/// Every picture AMD's swap chain shows, real and generated alike (its present callback):
/// a line every 5 s with how many a second, the one count of the generated pictures there
/// is under it (the layer presents only the title's own).
fn count_shown() {
    static SINCE: std::sync::Mutex<Option<(std::time::Instant, u32)>> = std::sync::Mutex::new(None);
    let now = std::time::Instant::now();
    let mut held = SINCE.lock().unwrap_or_else(|e| e.into_inner());
    let (start, n) = held.get_or_insert((now, 0));
    *n += 1;
    let seconds = now.duration_since(*start).as_secs_f64();
    if seconds >= 5.0 {
        tracing::info!(
            "FSR frame generation: AMD's swap chain showed {:.1} pictures a second (real and generated)",
            f64::from(*n) / seconds
        );
        *held = Some((now, 0));
    }
}

/// Keeps the panels' buffers a list of AMD's copies from until it has run:
/// for the next [`VIEW_RING`] pictures, far more than its swap chain has on
/// the way (its fence is not ours to ask).
fn keep_panels(buffers: Vec<ID3D12Resource>) {
    static KEPT: std::sync::Mutex<std::collections::VecDeque<Vec<ID3D12Resource>>> =
        std::sync::Mutex::new(std::collections::VecDeque::new());
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    kept.push_back(buffers);
    if kept.len() > VIEW_RING {
        kept.pop_front();
    }
}

/// AMD's swap chain calls this for every picture it shows, real or
/// generated (`FfxApiPresentCallbackFunc`), to put it into the buffer that
/// is presented: copied, with the interface drawn over it. Without it the
/// swap chain copies the picture as it is.
unsafe extern "C" fn present_callback(params: *mut PresentParams, _context: *mut c_void) -> u32 {
    use windows::Win32::Graphics::Direct3D12::*;
    count_shown();
    let Some(host) = crate::host::host() else { return ffx::ERROR };
    // SAFETY: the runtime's description, live through the call.
    let p = unsafe { &*params };
    // SAFETY: borrowed pointers the runtime gives for the call.
    let (Some(list), Some(current), Some(output)) = (unsafe {
        (
            ID3D12GraphicsCommandList::from_raw_borrowed(&p.command_list),
            ID3D12Resource::from_raw_borrowed(&p.current.resource),
            ID3D12Resource::from_raw_borrowed(&p.output.resource),
        )
    }) else {
        return ffx::ERROR;
    };
    let (current_state, output_state) = (d3d12_state(p.current.state), d3d12_state(p.output.state));
    let interface = {
        let held = INTERFACES.lock().unwrap_or_else(|e| e.into_inner());
        let found = interface_of(&held, p.frame).cloned();
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if let Some(found) = &found
            && !SAID.swap(true, Relaxed)
        {
            tracing::info!(shown = p.frame, interface = found.frame, "FSR frame generation: the first picture with the interface over it");
        }
        found
    };
    let out_size = [p.output.description.width, p.output.description.height];
    let interface = interface.filter(|i| i.size == out_size);
    let format = interface.as_ref().map(|i| i.format);
    let interface = interface.filter(|i| !i.planes.is_empty());
    let step = |resource: &ID3D12Resource, state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
        if *state != next {
            // SAFETY: an open list the runtime gave and its resources.
            unsafe { list.ResourceBarrier(&[crate::host::transition(resource, *state, next)]) };
            *state = next;
        }
    };
    let (mut read, mut last) = (current_state, output_state);
    // The picture is whole in `current` ([`fits`]): here, after AMD's generation has read it,
    // it is fitted to the window's shape and given the exposure; copied where neither is asked
    // (or the runtime's texture cannot be read by a pixel shader).
    let fit = crate::planes::aspect_viewport(out_size).is_some() || crate::planes::exposure_active();
    let mut drawn = false;
    if fit && let Some(views) = views(host) {
        // SAFETY: live textures of the runtime's.
        let (from, into) = unsafe { (current.GetDesc(), output.GetDesc()) };
        if (from.Flags & D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE).0 == 0 {
            step(current, &mut read, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE);
            step(output, &mut last, D3D12_RESOURCE_STATE_RENDER_TARGET);
            let slot = views.next.fetch_add(1, Relaxed) % VIEW_RING;
            let target = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.start + slot * views.step };
            // SAFETY: a slot of our own heap and the runtime's live buffer.
            unsafe { host.device.CreateRenderTargetView(output, None, target) };
            drawn = crate::planes::record_to(host, list, target, out_size, into.Format, current, from.Format, false, true);
        } else {
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    "FSR frame generation: AMD's swap chain's picture cannot be read by a pixel shader; it is shown \
                     stretched to the window, not fitted to its shape (said once)"
                );
            }
        }
    }
    if !drawn {
        step(current, &mut read, D3D12_RESOURCE_STATE_COPY_SOURCE);
        step(output, &mut last, D3D12_RESOURCE_STATE_COPY_DEST);
        // SAFETY: as above.
        unsafe { list.CopyResource(output, current) };
    }
    #[cfg(test)]
    tests::note_picture(list, output, out_size, p.generated);
    if let (Some(interface), Some(views)) = (interface, views(host)) {
        step(output, &mut last, D3D12_RESOURCE_STATE_RENDER_TARGET);
        let slot = views.next.fetch_add(1, Relaxed) % VIEW_RING;
        let target = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: views.start + slot * views.step };
        // SAFETY: a slot of our own heap and the runtime's live buffer.
        unsafe { host.device.CreateRenderTargetView(output, None, target) };
        let _ = &views.heap;
        for (plane, viewed) in &interface.planes {
            crate::planes::record_to(host, list, target, interface.size, interface.format, plane, *viewed, true, true);
        }
    }
    // The layer's panels (F9, F10) over it, as they are: in the title's picture they would be
    // moved with the scene behind them.
    if let Some(format) = format.filter(|_| crate::overlay::shown()) {
        step(output, &mut last, D3D12_RESOURCE_STATE_COPY_DEST);
        if let Some(buffers) = crate::overlay::record(host, list, output, format, out_size[0], out_size[1]) {
            keep_panels(buffers);
        }
    }
    step(output, &mut last, output_state);
    step(current, &mut read, current_state);
    if p.generated { crate::dlssfg::amd_generated_callback(); }
    OK
}

/// A frame generation context of the runtime's.
pub(crate) struct Context {
    handle: ffx::Context,
    /// The swap chain it was configured onto under AMD's swap chain (0: none).
    configured_onto: AtomicUsize,
    /// The number of the next frame given to it.
    next: AtomicU64,
    /// Generation is off under AMD's swap chain until the next frame given ([`Context::pause`]).
    paused: std::sync::atomic::AtomicBool,
    /// The version the runtime runs for it, as it names it.
    pub(crate) provider: String,
    /// The card memory it took, in bytes (0: not said).
    pub(crate) memory: u64,
    /// Its passes that are ours ([`crate::fgcar`]).
    pub(crate) patched: crate::fgcar::swap::Passes,
}

// SAFETY: the runtime's handle, used under [`crate::dlssfg`]'s lock.
unsafe impl Send for Context {}
// SAFETY: as above.
unsafe impl Sync for Context {}

impl Drop for Context {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else { return };
        // Under AMD's swap chain: generation off first, and its presents
        // waited for, so it calls this context no more.
        let onto = self.configured_onto.load(Relaxed);
        self.pause();
        forget_interfaces();
        if onto != 0 {
            let mut swap: ffx::Context = SWAP_CONTEXT.load(Relaxed) as ffx::Context;
            if !swap.is_null() {
                let wait = WaitForPresents { header: Header::new(ffx::DISPATCH_FGSWAPCHAIN_WAIT_FOR_PRESENTS_DX12) };
                // SAFETY: the swap chain's context, kept for the run.
                unsafe { (api.dispatch)(&mut swap, &wait.header) };
            }
        }
        // Every list of ours that named the context has run (as for NGX's
        // feature, `crate::dlssfg`). The SDK's shutdown configures the
        // context off first to flush its replacement swap chain's work,
        // which there is none of here.
        // SAFETY: a context the runtime made.
        let result = { let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Ffx); unsafe { (api.destroy)(&mut self.handle, std::ptr::null()) } };
        if result != OK {
            tracing::warn!(result, "FSR frame generation: the context could not be destroyed");
        }
    }
}

/// What one generation is given.
pub(crate) struct Frame<'a> {
    /// The swap chain the pictures are shown on.
    pub swap_chain: *mut c_void,
    /// Our copies of the frame's depth and motion vectors, in the state of
    /// a shader's read outside the pixel stage.
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    /// The title's picture, in the same state; and the generated one's
    /// texture, in the state of unordered access. Each is left as it was.
    pub picture: &'a ID3D12Resource,
    pub output: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub format: DXGI_FORMAT,
    pub render: [u32; 2],
    /// As the title gives them to its upscaler: jitter in render pixels,
    /// the motion vectors' scale to pixels, the two plane distances in its
    /// order and the vertical field of view in radians.
    pub jitter: [f32; 2],
    pub vectors_scale: [f32; 2],
    pub planes: [f32; 2],
    pub fov: f32,
    pub frame_ms: f32,
    pub reset: bool,
    /// The camera in the world: its position and its unit axes.
    pub position: [f32; 3],
    pub up: [f32; 3],
    pub right: [f32; 3],
    pub forward: [f32; 3],
    /// The colour without the interface (`crate::hudless`), read by the
    /// configuration; none: the input stays empty.
    pub hudless: Option<&'a ID3D12Resource>,
    /// The car's marks ([`crate::fgcar`]), in a non-pixel shader read state.
    pub distortion: Option<&'a ID3D12Resource>,
}

impl Context {
    /// The number of the frame given last.
    pub(crate) fn last(&self) -> u64 {
        self.next.load(Relaxed).saturating_sub(1)
    }

    /// Under AMD's swap chain: the next presents are shown as they are,
    /// nothing generated before them and no interface laid over them, until
    /// a frame is given again ([`Context::generate`]).
    pub(crate) fn pause(&self) { let _ = self.try_pause(); }

    pub(crate) fn try_pause(&self) -> bool {
        let onto = self.configured_onto.load(Relaxed);
        if onto == 0 || self.paused.swap(true, Relaxed) {
            return true;
        }
        // No callback from the next present on: what goes into the buffer is fitted there again.
        let Some(api) = ffx::api() else { self.paused.store(false, Relaxed); return false; };
        let off = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: onto as *mut c_void,
            present_callback: std::ptr::null(),
            present_callback_context: std::ptr::null_mut(),
            generation_callback: std::ptr::null(),
            generation_callback_context: std::ptr::null_mut(),
            enabled: false,
            allow_async: false,
            hudless: Resource::NONE,
            flags: 0,
            only_generated: false,
            rect: [0; 4],
            frame: self.next.load(Relaxed),
        };
        let mut handle = self.handle;
        // SAFETY: a context the runtime made; the description lives until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &off.header) };
        if result != OK {
            self.paused.store(false, Relaxed); // Refusal is not an acknowledgement; retry before releasing.
            static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) { tracing::warn!(result, "FSR frame generation: AMD's swap chain could not be told to pause"); }
            return false;
        }
        FITS.store(false, Relaxed);
        true
    }

    /// A context for pictures of `size` and `format`, from inputs of
    /// `render` at most, with creation `flags` ([`flags`]), of `pinned` version ([`version_of`]).
    pub(crate) fn make(
        size: [u32; 2],
        format: DXGI_FORMAT,
        render: [u32; 2],
        flags: u32,
        pinned: Option<u64>,
    ) -> Result<Context, String> {
        let api = ffx::api().ok_or("no FidelityFX runtime")?;
        // One creation, with the chain made anew for it: the version of the headers, the
        // pinned version if any, the backend.
        let create = |pin: Option<u64>| -> Result<(u32, ffx::Context), String> {
            let mut backend = ffx::backend().ok_or("no host device")?;
            let mut over = OverrideVersion { header: Header { kind: ffx::OVERRIDE_VERSION, next: &mut backend.header }, id: pin.unwrap_or(0) };
            let after: *mut Header = if pin.is_some() { &mut over.header } else { &mut backend.header };
            let mut version = CreateVersion { header: Header { kind: ffx::CREATE_FRAMEGENERATION_VERSION, next: after }, version: HEADERS_VERSION };
            let mut desc = CreateDesc {
                header: Header { kind: ffx::CREATE_FRAMEGENERATION, next: &mut version.header },
                flags,
                display: size,
                max_render: render,
                format: ffx::surface_format(format),
            };
            let mut handle: ffx::Context = std::ptr::null_mut();
            // SAFETY: a chain of descriptions that live until the call returns;
            // no allocation callbacks.
            let result = { let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Ffx); unsafe { (api.create)(&mut handle, &mut desc.header, std::ptr::null()) } };
            Ok((result, handle))
        };
        // The runtime makes its pipelines in these calls: those of AMD's passes that `crate::fgcar`
        // has its own for are swapped as they are made.
        let wanted = crate::fgcar::wanted();
        let host = crate::host::host().filter(|_| wanted.any());
        let mut swapped = crate::fgcar::swap::Passes::default();
        let mut create = |pin: Option<u64>| match &host {
            Some(host) => {
                let (made, passes) = crate::fgcar::swap::creating(&host.device, flags & DEPTH_INVERTED != 0, wanted, || create(pin));
                swapped = passes;
                made
            }
            None => create(pin),
        };
        let (mut result, mut handle) = create(pinned)?;
        if pinned.is_some() && (result != OK || handle.is_null()) {
            // The pin refused: the runtime's own pick, as without the switch.
            tracing::warn!(result, "FSR frame generation: the pinned version was refused; made with the newest instead");
            (result, handle) = create(None)?;
        }
        if result != OK || handle.is_null() {
            return Err(format!("the context could not be made (FidelityFX {result})"));
        }
        let provider = ffx::provider(&mut handle).unwrap_or_else(|| "?".to_owned());
        let mut usage = MemoryUsage::default();
        let mut query = MemoryQuery { header: Header::new(ffx::QUERY_FRAMEGENERATION_GPU_MEMORY_USAGE), usage: &mut usage };
        // SAFETY: a context the runtime made; it writes the usage.
        let memory = if unsafe { (api.query)(&mut handle, &mut query.header) } == OK { usage.total } else { 0 };
        if host.is_some() {
            let shadow = crate::fgcar::shadow_on();
            if swapped.interpolation && (swapped.disocclusion || !wanted.car) {
                tracing::info!(provider, ?wanted, shadow, "FSR frame generation fixes: AMD's passes swapped for ours");
            } else {
                tracing::warn!(provider, ?wanted, ?swapped, "FSR frame generation fixes: AMD's passes not found; off");
            }
        }
        Ok(Context { handle, configured_onto: AtomicUsize::new(0), next: AtomicU64::new(0), paused: Default::default(), provider, memory, patched: swapped })
    }

    /// Records the generation of the frame before `f`'s picture on `list`;
    /// Err: the call that failed and its code.
    pub(crate) fn generate(&self, list: &ID3D12GraphicsCommandList, f: &Frame) -> Result<(), String> {
        let api = ffx::api().ok_or("no FidelityFX runtime")?;
        let frame = self.next.fetch_add(1, Relaxed);
        let rect = [0, 0, f.size[0] as i32, f.size[1] as i32];
        let mut handle = self.handle;
        let mut distortion = f.distortion.map(|field| RegisterDistortion {
            header: Header::new(REGISTER_DISTORTION),
            resource: ffx::resource(field, ffx::STATE_COMPUTE_READ),
        });
        // Under AMD's swap chain it generates and shows the frame itself:
        // the context goes onto it, with the callback that records the
        // generation, and only the configuration and preparation are ours.
        let onto = proxy();
        let own_flags = if onto { 0 } else { NO_SWAP_CHAIN };
        let mut configure = Configure {
            header: Header::new(ffx::CONFIGURE_FRAMEGENERATION),
            swap_chain: f.swap_chain,
            // Under AMD's swap chain: the interface drawn over every
            // picture it shows, real or generated.
            present_callback: if onto { present_callback as *const c_void } else { std::ptr::null() },
            present_callback_context: std::ptr::null_mut(),
            generation_callback: if onto { generation_callback as *const c_void } else { std::ptr::null() },
            generation_callback_context: if onto { self.handle } else { std::ptr::null_mut() },
            enabled: true,
            allow_async: false,
            // AMD's swap chain reads it after the caller's list, which leaves it a copy's
            // destination.
            hudless: f.hudless.map_or(Resource::NONE, |t| {
                ffx::resource(t, if onto { ffx::STATE_COPY_DEST } else { ffx::STATE_COMPUTE_READ })
            }),
            flags: own_flags,
            only_generated: false,
            rect,
            frame,
        };
        if onto {
            self.configured_onto.store(f.swap_chain as usize, Relaxed);
            self.paused.store(false, Relaxed);
        }
        if let Some(d) = &mut distortion {
            configure.header.next = &mut d.header;
        }
        // SAFETY: a context the runtime made and a chain of descriptions that
        // live until the call returns.
        let result = unsafe { (api.configure)(&mut handle, &configure.header) };
        if result != OK {
            return Err(format!("configuring returned FidelityFX {result}"));
        }
        if onto {
            // From this frame's present on the callback puts the pictures into the buffer.
            FITS.store(true, Relaxed);
        }
        let prepare = Prepare {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION_PREPARE_V2),
            frame,
            flags: own_flags,
            list: list.as_raw(),
            render: f.render,
            jitter: f.jitter,
            vectors_scale: f.vectors_scale.map(|v| if v == 0.0 { 1.0 } else { v }),
            frame_ms: f.frame_ms,
            reset: f.reset,
            near: f.planes[0],
            far: f.planes[1],
            fov: f.fov,
            // As AMD's sample: the runtime's own unit. (Run through `frames_from_files` with 0.01, 1 and
            // 100 here, FSR 3.1.6 generated the same pictures.)
            meters: 0.0,
            depth: ffx::resource(f.depth, ffx::STATE_COMPUTE_READ),
            vectors: ffx::resource(f.vectors, ffx::STATE_COMPUTE_READ),
            position: f.position,
            up: f.up,
            right: f.right,
            forward: f.forward,
        };
        // SAFETY: as above; an open list of ours and live textures.
        let result = unsafe { (api.dispatch)(&mut handle, &prepare.header) };
        if crate::fsr::trace_frames() {
            tracing::info!(frame = crate::frame::current(), fg_id = frame, proxy = onto, result,
                reset = f.reset, frame_ms = f.frame_ms, render = ?f.render, display = ?f.size,
                jitter = ?f.jitter, raw_mv = ?f.vectors_scale, effective_mv = ?prepare.vectors_scale,
                planes = ?f.planes, distortion = f.distortion.is_some(), hudless = f.hudless.is_some(),
                "round3.6 FSR FG prepare");
        }
        if result != OK {
            return Err(format!("the preparation returned FidelityFX {result}"));
        }
        if onto {
            return Ok(());
        }
        let mut outputs = [Resource::NONE; 4];
        outputs[0] = ffx::resource(f.output, ffx::STATE_UNORDERED_ACCESS);
        let (transfer, luminance) = transfer_and_luminance(f.format);
        let generate = Generate {
            header: Header::new(ffx::DISPATCH_FRAMEGENERATION),
            list: list.as_raw(),
            picture: ffx::resource(f.picture, ffx::STATE_COMPUTE_READ),
            outputs,
            count: 1,
            reset: f.reset,
            transfer,
            luminance,
            rect,
            frame,
        };
        // SAFETY: as above.
        let result = unsafe { (api.dispatch)(&mut handle, &generate.header) };
        if result != OK {
            return Err(format!("the generation returned FidelityFX {result}"));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_picture_gets_its_own_frames_interface() {
        let of = |frame| UiPlanes { frame, planes: Vec::new(), size: [0; 2], format: DXGI_FORMAT(28) };
        forget_interfaces();
        for frame in 4..=8 {
            add_interface(of(frame));
        }
        let held = INTERFACES.lock().unwrap();
        assert_eq!(held.iter().map(|i| i.frame).collect::<Vec<_>>(), [6, 7, 8]);
        // The frame on the screen is behind the newest one given.
        assert_eq!(interface_of(&held, 7).map(|i| i.frame), Some(7));
        assert_eq!(interface_of(&held, 2).map(|i| i.frame), Some(8));
        assert!(interface_of(&[], 7).is_none());
    }

    #[test]
    fn the_swap_chain_is_of_the_generations_line() {
        assert_eq!(same_line("4.0.2", &["4.0.0", "3.1.7"]), Some(0));
        assert_eq!(same_line("3.1.6", &["4.0.0", "3.1.7"]), Some(1));
        assert_eq!(same_line("4.0.2", &["3.1.7"]), Some(0));
        assert_eq!(same_line("4.0.2", &[]), None);
    }

    /// The middle pixel of every picture AMD's swap chain shows, read back
    /// for [`frames_are_generated_on_the_card`]: the buffer, and for each
    /// picture whether it was generated.
    static PIXELS: std::sync::Mutex<Option<(ID3D12Resource, Vec<bool>)>> = std::sync::Mutex::new(None);
    const PIXELS_MOST: usize = 1024;

    /// `output`, a copy's destination, is the picture about to be shown.
    pub(super) fn note_picture(list: &ID3D12GraphicsCommandList, output: &ID3D12Resource, size: [u32; 2], generated: bool) {
        use windows::Win32::Graphics::Direct3D12::*;
        let mut held = PIXELS.lock().unwrap();
        let Some((buffer, kinds)) = held.as_mut().filter(|(_, kinds)| kinds.len() < PIXELS_MOST) else { return };
        let at = kinds.len() as u64 * 256;
        kinds.push(generated);
        // SAFETY: an open list of the runtime's, its buffer and ours, with room at `at`.
        unsafe {
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(output),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            let footprint = D3D12_SUBRESOURCE_FOOTPRINT { Format: DXGI_FORMAT(28), Width: 1, Height: 1, Depth: 1, RowPitch: 256 };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT { Offset: at, Footprint: footprint },
                },
            };
            let [x, y] = size.map(|n| n / 2);
            let pixel = D3D12_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
            let there = crate::host::transition(output, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let back = crate::host::transition(output, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST);
            list.ResourceBarrier(&[there]);
            list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&pixel));
            list.ResourceBarrier(&[back]);
        }
    }

    /// AMD's swap chain and frame generation as in the game, on a hidden
    /// window with a grey picture: the card stays, and no picture is black.
    /// `LARP_FSR_PATH` names AMD's files; `LARP_FSR_FG_PROXY=1`, and
    /// `LARP_FSR_FG_VERSION` / `LARP_FSR_SWAPCHAIN_VERSION` as wanted. The
    /// version is changed on the way, as in the F10 menu.
    #[test]
    #[ignore = "needs an AMD card, FidelityFX's files and no game running"]
    fn frames_are_generated_on_the_card() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        use windows::Win32::Graphics::Dxgi::*;
        use windows::Win32::UI::WindowsAndMessaging::*;
        println!("{}", ffx::prepare().unwrap());
        assert!(proxy_asked());
        let host = crate::host::host().unwrap();
        let device = &host.device;
        // SAFETY: plain object creation.
        let queue: &ID3D12CommandQueue = &unsafe { device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()) }.unwrap();
        let (size, render, format) = ([2560u32, 1440u32], [1712u32, 960u32], DXGI_FORMAT_R8G8B8A8_UNORM);
        // SAFETY: plain object creation and calls on live objects of this test, each list run to its end.
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                windows::core::w!("STATIC"),
                windows::core::w!("larp test"),
                WS_POPUP,
                0, 0, size[0] as i32, size[1] as i32,
                None, None, None, None,
            )
            .unwrap();
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)).unwrap();
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: size[0],
                Height: size[1],
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                ..Default::default()
            };
            let chain = factory.CreateSwapChainForHwnd(queue, hwnd, &desc, None, None).unwrap().cast().unwrap();
            let Ok(chain) = wrap(chain, queue) else { panic!("AMD's swap chain was not made") };
            let mut swap: ffx::Context = SWAP_CONTEXT.load(Relaxed) as ffx::Context;
            println!("swap chain {:?}", ffx::provider(&mut swap));
            let texture = |size: [u32; 2], format, flags, state| {
                let desc = D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: u64::from(size[0]),
                    Height: size[1],
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: flags,
                    ..Default::default()
                };
                crate::dlssfg::texture(&desc, state).unwrap()
            };
            let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
            let depth = texture(render, DXGI_FORMAT_R32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, read);
            let vectors = texture(render, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, read);
            let picture = texture(size, format, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, read);
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
            let buffer = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: 256 * PIXELS_MOST as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut pixels: Option<ID3D12Resource> = None;
            device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut pixels)
                .unwrap();
            let pixels = pixels.unwrap();
            *PIXELS.lock().unwrap() = Some((pixels.clone(), Vec::new()));
            let make = |line| {
                let made = Context::make(size, format, render, flags(true, false, false, format), version_of(line)).unwrap();
                println!("frame generation {} {} MB", made.provider, made.memory >> 20);
                made
            };
            let mut context = make(0);
            // The one before, until lists that named it have run.
            let mut before = None;
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let finish = |value: u64| {
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while fence.GetCompletedValue() < value {
                    assert!(std::time::Instant::now() < until, "the card does not answer: {:?}", device.GetDeviceRemovedReason());
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
            };
            for n in 1..=300u64 {
                // A menu in between, and the world again.
                let menu = (100..120).contains(&n);
                // The version changed in the menu, as `crate::dlssfg` does it.
                if let Some(line) = [(60, 3), (150, 4), (200, 3), (250, 4)].iter().find(|(at, _)| *at == n).map(|(_, line)| *line) {
                    context.pause();
                    before = Some(std::mem::replace(&mut context, make(line)));
                }
                if [63, 153, 203, 253].contains(&n) {
                    drop(before.take());
                }
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                if menu {
                    context.pause();
                } else {
                    let frame = Frame {
                        swap_chain: chain.as_raw(),
                        depth: &depth,
                        vectors: &vectors,
                        picture: &picture,
                        output: &picture,
                        size,
                        format,
                        render,
                        jitter: [0.0; 2],
                        vectors_scale: [1.0; 2],
                        planes: [f32::MAX, 0.1],
                        fov: 1.0,
                        frame_ms: 20.0,
                        reset: [1, 60, 120, 150, 200, 250].contains(&n),
                        position: [0.0; 3],
                        up: [0.0, 1.0, 0.0],
                        right: [1.0, 0.0, 0.0],
                        forward: [0.0, 0.0, 1.0],
                        hudless: None,
                        distortion: None,
                    };
                    context.generate(&list, &frame).unwrap();
                    add_interface(UiPlanes { frame: context.last(), planes: Vec::new(), size, format });
                }
                let back: ID3D12Resource = chain.GetBuffer(chain.GetCurrentBackBufferIndex()).unwrap();
                let (present, target) = (D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
                list.ResourceBarrier(&[crate::host::transition(&back, present, target)]);
                list.ClearRenderTargetView(host.rtv(0, Some(&back), None), &[0.5, 0.5, 0.5, 1.0], None);
                list.ResourceBarrier(&[crate::host::transition(&back, target, present)]);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                drop(back);
                chain.Present(0, DXGI_PRESENT(0)).ok().unwrap_or_else(|e| panic!("{e}: {:?}", device.GetDeviceRemovedReason()));
                queue.Signal(&fence, n).unwrap();
                finish(n);
                let mut message = MSG::default();
                while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&message);
                }
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            drop(context);
            std::thread::sleep(std::time::Duration::from_millis(300));
            device.GetDeviceRemovedReason().unwrap();
            let (_, kinds) = PIXELS.lock().unwrap().take().unwrap();
            let mut data = std::ptr::null_mut();
            pixels.Map(0, None, Some(&mut data)).unwrap();
            let shown: Vec<(bool, u8)> =
                kinds.iter().enumerate().map(|(i, &generated)| (generated, *data.cast::<u8>().add(i * 256))).collect();
            for generated in [false, true] {
                let of: Vec<u8> = shown.iter().filter(|s| s.0 == generated).map(|s| s.1).collect();
                println!("generated {generated}: {} pictures, darkest {:?}, brightest {:?}", of.len(), of.iter().min(), of.iter().max());
                assert!(of.len() > 200);
                assert!(of.iter().all(|v| (100..=156).contains(v)), "a black or wrong picture: {of:?}");
            }
        }
    }

    /// Frames from files through the frame generation, without a swap chain: `LARP_FG_FILES` names a
    /// folder of `frames.txt` (`width height render_width render_height`, then a line for each frame:
    /// jitter x y, vectors' scale x y, the two planes, fov, ms, reset, position, up, right, forward)
    /// and for frame `n` `picture-n.bin` (RGBA8), `depth-n.bin` (R32F), `vectors-n.bin` (RG16F), rows
    /// tight. Each generated picture goes to `generated-n.bin`. With `stencil-n.bin` (R8, the title's
    /// stencil) the depth is given with it, as the game's, and the car is marked (`crate::fgcar`).
    /// `LARP_FSR_PATH` and
    /// `LARP_FSR_FG_VERSION` as in the game.
    #[test]
    #[ignore = "needs FidelityFX's files, a folder of frames and no game running"]
    fn frames_from_files() {
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::*;
        let folder = std::path::PathBuf::from(std::env::var("LARP_FG_FILES").unwrap());
        println!("{}", ffx::prepare().unwrap());
        let text = std::fs::read_to_string(folder.join("frames.txt")).unwrap();
        let mut lines = text.lines().map(|l| l.split_whitespace().map(|v| v.parse::<f32>().unwrap()).collect::<Vec<_>>());
        let sizes = lines.next().unwrap();
        let (size, render) = ([sizes[0] as u32, sizes[1] as u32], [sizes[2] as u32, sizes[3] as u32]);
        let format = DXGI_FORMAT_R8G8B8A8_UNORM;
        let host = crate::host::host().unwrap();
        let device = &host.device;
        let read = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let written = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
        let texture = |size: [u32; 2], format, state| {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(size[0]),
                Height: size[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                ..Default::default()
            };
            crate::dlssfg::texture(&desc, state).unwrap()
        };
        let kinds = [
            ("picture", size, format, 4usize),
            ("depth", render, DXGI_FORMAT_R32_FLOAT, 4),
            ("vectors", render, DXGI_FORMAT_R16G16_FLOAT, 4),
        ];
        let mut inputs = kinds.map(|(_, size, format, _)| texture(size, format, read));
        let with_stencil = folder.join("stencil-0.bin").exists();
        if with_stencil {
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Width: u64::from(render[0]),
                Height: render[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R32G8X24_TYPELESS,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Flags: D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL,
                ..Default::default()
            };
            let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation.
            unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, read, None, &mut made).unwrap() };
            inputs[1] = made.unwrap();
        }
        let output = texture(size, format, written);
        let pitch = |width: u32, bytes: usize| (width as usize * bytes).next_multiple_of(256);
        let buffer = |bytes: usize, heap, state| {
            let heap = D3D12_HEAP_PROPERTIES { Type: heap, ..Default::default() };
            let desc = D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: bytes as u64,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            };
            let mut made: Option<ID3D12Resource> = None;
            // SAFETY: plain object creation; a buffer of these heaps may stay mapped.
            unsafe {
                device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut made).unwrap();
                let made = made.unwrap();
                let mut at = std::ptr::null_mut();
                made.Map(0, None, Some(&mut at)).unwrap();
                (made, at.cast::<u8>())
            }
        };
        let ups = kinds.map(|(_, size, _, bytes)| {
            buffer(pitch(size[0], bytes) * size[1] as usize, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ)
        });
        let back = buffer(pitch(size[0], 4) * size[1] as usize, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let stencil_up = buffer(pitch(render[0], 1) * render[1] as usize, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        // `LARP_FG_TEST_FLAGS=<bits>`: further creation flags (16: the depth's far plane is infinite), to try them.
        let more = std::env::var("LARP_FG_TEST_FLAGS").ok().and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(0);
        let context = Context::make(size, format, render, flags(true, false, false, format) | more, version_of(0)).unwrap();
        println!("frame generation {} passes of ours: {:?}", context.provider, context.patched);
        // SAFETY: plain object creation and calls on live objects of this test, each list run to its end; the mapped
        // buffers hold the rows copied.
        unsafe {
            let in_plane = |texture: &ID3D12Resource, plane: u32| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
            };
            let in_texture = |texture: &ID3D12Resource| in_plane(texture, 0);
            let in_buffer = |buffer: &ID3D12Resource, size: [u32; 2], format, bytes| D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: format,
                            Width: size[0],
                            Height: size[1],
                            Depth: 1,
                            RowPitch: pitch(size[0], bytes) as u32,
                        },
                    },
                },
            };
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC::default()).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList =
                device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None).unwrap();
            list.Close().unwrap();
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            let mut car: Option<crate::fgcar::mask::Mask> = None;
            for (n, v) in lines.enumerate() {
                allocator.Reset().unwrap();
                list.Reset(&allocator, None).unwrap();
                for ((kind, input), up) in kinds.iter().zip(&inputs).zip(&ups) {
                    let (name, size, format, bytes) = *kind;
                    let rows = std::fs::read(folder.join(format!("{name}-{n}.bin"))).unwrap();
                    let row = size[0] as usize * bytes;
                    assert_eq!(rows.len(), row * size[1] as usize);
                    for (y, line) in rows.chunks(row).enumerate() {
                        std::ptr::copy_nonoverlapping(line.as_ptr(), up.1.add(y * pitch(size[0], bytes)), row);
                    }
                    list.ResourceBarrier(&[crate::host::transition(input, read, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    // (A depth-stencil texture's planes are copied by their typeless formats.)
                    let stenciled = with_stencil && name == "depth";
                    let format = if stenciled { DXGI_FORMAT_R32_TYPELESS } else { format };
                    list.CopyTextureRegion(&in_texture(input), 0, 0, 0, &in_buffer(&up.0, size, format, bytes), None);
                    if stenciled {
                        let rows = std::fs::read(folder.join(format!("stencil-{n}.bin"))).unwrap();
                        assert_eq!(rows.len(), (size[0] * size[1]) as usize);
                        for (y, line) in rows.chunks(size[0] as usize).enumerate() {
                            std::ptr::copy_nonoverlapping(line.as_ptr(), stencil_up.1.add(y * pitch(size[0], 1)), size[0] as usize);
                        }
                        list.CopyTextureRegion(&in_plane(input, 1), 0, 0, 0, &in_buffer(&stencil_up.0, size, DXGI_FORMAT_R8_TYPELESS, 1), None);
                    }
                    list.ResourceBarrier(&[crate::host::transition(input, D3D12_RESOURCE_STATE_COPY_DEST, read)]);
                }
                let three = |at: usize| [v[at], v[at + 1], v[at + 2]];
                // The car's marks, as the game's present records them (`crate::dlssfg`'s `car_field`), where the
                // context's passes are ours.
                // (Without the stencil there are no marks: the passes are ours all the same.)
                let distortion = if context.patched.disocclusion && with_stencil {
                    let from = crate::fgcar::mask::Inputs {
                        depth: &inputs[1],
                        vectors: &inputs[2],
                        render,
                        vectors_size: render,
                        vectors_scale: [v[2], v[3]],
                        depth_inverted: true,
                        reset: v[8] != 0.0,
                        shadow: context.patched.interpolation && crate::fgcar::shadow_on(),
                        fov: v[6],
                    };
                    let mask = car.get_or_insert_with(|| crate::fgcar::mask::Mask::new(render).unwrap());
                    Some(mask.record(&list, &from).unwrap())
                } else {
                    None
                };
                let frame = Frame {
                    swap_chain: std::ptr::null_mut(),
                    depth: &inputs[1],
                    vectors: &inputs[2],
                    picture: &inputs[0],
                    output: &output,
                    size,
                    format,
                    render,
                    jitter: [v[0], v[1]],
                    vectors_scale: [v[2], v[3]],
                    planes: [v[4], v[5]],
                    fov: v[6],
                    frame_ms: v[7],
                    reset: v[8] != 0.0,
                    position: three(9),
                    up: three(12),
                    right: three(15),
                    forward: three(18),
                    hudless: None,
                    distortion,
                };
                context.generate(&list, &frame).unwrap();
                list.ResourceBarrier(&[crate::host::transition(&output, written, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                list.CopyTextureRegion(&in_buffer(&back.0, size, format, 4), 0, 0, 0, &in_texture(&output), None);
                list.ResourceBarrier(&[crate::host::transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, written)]);
                list.Close().unwrap();
                queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
                queue.Signal(&fence, n as u64 + 1).unwrap();
                let until = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while fence.GetCompletedValue() < n as u64 + 1 {
                    assert!(std::time::Instant::now() < until, "the card does not answer: {:?}", device.GetDeviceRemovedReason());
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                let row = size[0] as usize * 4;
                let mut out = Vec::with_capacity(row * size[1] as usize);
                for y in 0..size[1] as usize {
                    out.extend_from_slice(std::slice::from_raw_parts(back.1.add(y * pitch(size[0], 4)), row));
                }
                std::fs::write(folder.join(format!("generated-{n}.bin")), out).unwrap();
            }
        }
    }
}
