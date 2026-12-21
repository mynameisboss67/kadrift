//! AMD FSR in place of the title's FidelityFX upscaler: the second answer
//! of [`crate::dlss`], whose four entry points pass a context made for FSR
//! here. The title's descriptions are FidelityFX's public API, the same
//! structures AMD's PC runtime takes ([`crate::ffx`]), so FSR is the title's
//! own calls passed on with what names the console replaced by the host's:
//! the backend description, the command list and the resources.
//!
//! The runtime picks the newest upscaler the card has (FSR 4 on the AMD
//! cards that have it, else FSR 3.1); [`version`] says which.
//!
//! AMD's documents ask that every input be readable by a compute shader
//! when the dispatch is recorded, and the output writable
//! (`super-resolution-upscaler.md`, "Input resources"). A title texture's
//! host texture is driven by enhanced barriers alone (`crate::barriers`),
//! and is in the layout the title's barriers leave it in: the state the
//! title states in the description. So each resource is stated as the
//! title states it where that holds the read or unordered access the
//! runtime needs; one stated without (the title's reactive and
//! transparency masks, left as its mask pass wrote them,
//! `gctx_ffx_dispatch_pass_q`) is moved for the
//! dispatch and back by a transition of the title's kind
//! ([`crate::barriers::title_transition`]). Not known, the SDK having no
//! backend source: whether the runtime records barriers of its own on what
//! it is handed.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex, OnceLock};

use windows::core::Interface;

use crate::ffx::{self, Header};
use crate::object::This;

#[cfg(test)]
mod tests;

/// `ffxCreateContextDescUpscale`.
#[repr(C)]
#[derive(Clone, Copy)]
struct CreateUpscale {
    header: Header,
    flags: u32,
    max_render: [u32; 2],
    max_upscale: [u32; 2],
    message: Option<Message>,
}

/// `ffxCreateContextDescUpscaleVersion`: the version of the headers the
/// descriptions' layout is from.
#[repr(C)]
struct UpscaleVersion {
    header: Header,
    version: u32,
}

/// `ffxApiMessage`.
type Message = unsafe extern "C" fn(kind: u32, text: *const u16);

/// `ffxDispatchDescUpscale` (its booleans as bytes, as the title writes
/// them).
#[repr(C)]
#[derive(Clone, Copy)]
struct DispatchUpscale {
    header: Header,
    command_list: *mut c_void,
    /// Colour, depth, motion vectors, exposure, reactive, transparency and
    /// composition, output.
    resources: [ffx::Resource; 7],
    jitter: [f32; 2],
    vectors_scale: [f32; 2],
    render: [u32; 2],
    upscale: [u32; 2],
    sharpen: u8,
    sharpness: f32,
    frame_ms: f32,
    pre_exposure: f32,
    reset: u8,
    planes: [f32; 2],
    fov: f32,
    meters: f32,
    flags: u32,
}

const _: () = {
    assert!(std::mem::size_of::<ffx::Resource>() == 0x30);
    assert!(std::mem::size_of::<CreateUpscale>() == 0x30);
    assert!(std::mem::offset_of!(DispatchUpscale, jitter) == 0x168);
    assert!(std::mem::offset_of!(DispatchUpscale, sharpness) == 0x18C);
    assert!(std::mem::offset_of!(DispatchUpscale, reset) == 0x198);
    assert!(std::mem::size_of::<DispatchUpscale>() == 0x1B0);
};

const OUTPUT: usize = 6;
/// The inputs the dispatch cannot do without: colour, depth, motion
/// vectors.
const REQUIRED: [usize; 3] = [0, 1, 2];

/// `FFX_UPSCALE_ENABLE_*` create flags the frame generation is told.
const DISPLAY_RESOLUTION_MV: u32 = 1 << 1;
const MV_JITTERED: u32 = 1 << 2;
const DEPTH_INVERTED: u32 = 1 << 3;

impl DispatchUpscale {
    /// Use the exact parameters recorded for FSR, but keep the title texture
    /// handles for state tracking when FG copies depth and motion.
    fn fg_inputs(&self, named: &[This; 7], flags: u32) -> crate::dlssfg::Dispatched {
        crate::dlssfg::Dispatched {
            depth: named[1],
            vectors: named[2],
            render: self.render,
            upscale: self.upscale,
            vectors_scale: self.vectors_scale,
            jitter: self.jitter,
            reset: self.reset != 0,
            planes: self.planes,
            fov: self.fov,
            depth_inverted: flags & DEPTH_INVERTED != 0,
            vectors_jittered: flags & MV_JITTERED != 0,
            vectors_at_output: flags & DISPLAY_RESOLUTION_MV != 0,
        }
    }
}

/// The runtime's answer, at the first ask.
static PREPARED: OnceLock<Result<String, String>> = OnceLock::new();

/// Makes the runtime ready ([`crate::ffx::prepare`]) and checks that it
/// offers an upscaler on the host device. Ok: the line to print; Err: why
/// FSR is not used.
pub fn prepare() -> Result<String, String> {
    PREPARED
        .get_or_init(|| {
            let line = ffx::prepare()?;
            if ffx::versions(ffx::CREATE_UPSCALE).is_empty() {
                return Err(format!("the FidelityFX runtime offers no upscaler on this device ({line})"));
            }
            Ok(line)
        })
        .clone()
}

/// FSR can answer: [`prepare`] found the runtime and an upscaler.
pub fn ready() -> bool {
    PREPARED.get().is_some_and(Result::is_ok)
}

/// The version the last context made runs, as the runtime names it.
static RUNNING: Mutex<Option<String>> = Mutex::new(None);

/// F10 reports a successful creation only, never the first available provider.
pub(crate) fn created_version() -> Option<String> {
    RUNNING.try_lock().ok()?.clone()
}

/// The FSR version that answers: the one the last context made runs, else
/// the newest the runtime offers (the one it picks).
pub fn version() -> Option<String> {
    let running = RUNNING.lock().unwrap_or_else(|e| e.into_inner()).clone();
    running.or_else(|| if ready() { ffx::versions(ffx::CREATE_UPSCALE).into_iter().next().map(|v| v.1) } else { None })
}

/// The runtime's context. Destroyed when the last share goes: the title's
/// context's, and each host list's that recorded a dispatch of it
/// ([`crate::host::HostList::hold`]), let go once it has run: the runtime
/// releases its resources at once.
struct Runtime {
    /// One caller at a time (`crate::ffx::Api`).
    context: Mutex<Upscaler>,
}

/// Motion vectors refer to the preceding render, even when its dispatch was
/// skipped. Keep the discontinuity with the SDK handle, in dispatch order.
struct Upscaler {
    handle: ffx::Context,
    reset_pending: bool,
    render_epoch: Option<u64>,
}

impl Upscaler {
    fn skip(&mut self) {
        self.reset_pending = true;
    }

    fn record(
        &mut self,
        d: &mut DispatchUpscale,
        render_epoch: u64,
        dispatch: impl FnOnce(&mut ffx::Context, &DispatchUpscale) -> u32,
    ) -> u32 {
        let render_changed = self.render_epoch != Some(render_epoch);
        d.reset = u8::from(d.reset != 0 || self.reset_pending || render_changed);
        let result = dispatch(&mut self.handle, d);
        // A failed attempt cannot consume a reset, including a camera cut.
        self.reset_pending = result != ffx::OK;
        if render_changed && result == ffx::OK {
            self.render_epoch = Some(render_epoch);
            tracing::info!(render_epoch, "FSR: reset temporal history after a render reset or first dispatch");
        }
        result
    }
}

impl Runtime {
    fn skipped(&self) {
        self.context.lock().unwrap_or_else(|e| e.into_inner()).skip();
        SKIPPED.fetch_add(1, Relaxed);
    }
}

// SAFETY: the runtime's handle, used under its lock.
unsafe impl Send for Runtime {}
// SAFETY: as above.
unsafe impl Sync for Runtime {}

impl Drop for Runtime {
    fn drop(&mut self) {
        let Some(api) = ffx::api() else {
            DESTROY_UNAVAILABLE.fetch_add(1, Relaxed);
            return;
        };
        let context = &mut self.context.get_mut().unwrap_or_else(|e| e.into_inner()).handle;
        // SAFETY: a context the runtime made, used by nothing still to run.
        // Traced as its making is, so the tracer's sum for the contexts is what they hold now.
        let result = { let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Ffx); unsafe { (api.destroy)(context, std::ptr::null()) } };
        if result == ffx::OK {
            DESTROYED.fetch_add(1, Relaxed);
        } else {
            DESTROY_FAILED.fetch_add(1, Relaxed);
            tracing::warn!(result, "FSR: a context could not be destroyed");
        }
    }
}

/// The FSR side of a context the title made: the runtime's, if it made one.
pub(crate) struct Context {
    runtime: Option<Arc<Runtime>>,
}

/// Since the start: contexts made and destroyed, and refused.
static CREATED: AtomicU64 = AtomicU64::new(0);
static DESTROYED: AtomicU64 = AtomicU64::new(0);
static DESTROY_FAILED: AtomicU64 = AtomicU64::new(0);
static DESTROY_UNAVAILABLE: AtomicU64 = AtomicU64::new(0);
static REFUSED: AtomicU64 = AtomicU64::new(0);
/// Since the last report: dispatches recorded, failed, and with nothing
/// recorded (no host list, resource or context).
static EVALUATED: AtomicU64 = AtomicU64::new(0);
static FAILED: AtomicU64 = AtomicU64::new(0);
static SKIPPED: AtomicU64 = AtomicU64::new(0);

/// The runtime's messages, the first 50.
unsafe extern "C" fn message(kind: u32, text: *const u16) {
    static SAID: AtomicU64 = AtomicU64::new(0);
    if text.is_null() || SAID.fetch_add(1, Relaxed) >= 50 {
        return;
    }
    let mut len = 0;
    // SAFETY: the runtime passes a terminated string, valid for the call.
    while unsafe { text.add(len).read() } != 0 {
        len += 1;
    }
    // SAFETY: `len` characters, read above.
    let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(text, len) });
    let kind = if kind == 0 { "error" } else { "warning" };
    tracing::warn!(kind, "FSR: the runtime says: {}", text.trim_end());
}

/// The version description in the chain of the title's creation, if it has
/// one.
fn title_version(desc: *const u8) -> Option<u32> {
    // SAFETY: the title's description, its header first.
    let mut next = unsafe { desc.cast::<Header>().read_unaligned() }.next;
    // (The title chains two: its console backend's and the version.)
    for _ in 0..8 {
        if next.is_null() {
            return None;
        }
        // SAFETY: a description of the title's chain.
        let header = unsafe { next.read_unaligned() };
        if header.kind == ffx::CREATE_UPSCALE_VERSION {
            // SAFETY: `ffxCreateContextDescUpscaleVersion`.
            return Some(unsafe { next.cast::<UpscaleVersion>().read_unaligned() }.version);
        }
        next = header.next;
    }
    None
}

/// The title's `ffxCreateContextDescUpscale` made on the PC runtime: its
/// flags and sizes, its version description, the host device's backend in
/// place of its console's, and a message callback of ours (the title gives
/// none). Returns the context and the runtime's result; a refused context
/// has no runtime, and its dispatches record nothing.
pub(crate) fn create(desc: *const u8) -> (Context, u32) {
    let _zone = larp_tracy::zone!("upscaler: FSR context");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<CreateUpscale>().read_unaligned() };
    let refused = |why: &str, result: u32| {
        REFUSED.fetch_add(1, Relaxed);
        tracing::error!(
            result,
            "FSR: the title's upscaler context was not made: {why}; its dispatches record nothing and the output keeps \
             what it had"
        );
        (Context { runtime: None }, if result == ffx::OK { ffx::ERROR } else { result })
    };
    let Some(api) = ffx::api() else { return refused("no FidelityFX runtime", ffx::ERROR) };
    let Some(mut backend) = ffx::backend() else { return refused("no host device", ffx::ERROR) };
    let version = title_version(desc);
    let mut version_desc = UpscaleVersion { header: Header::new(ffx::CREATE_UPSCALE_VERSION), version: version.unwrap_or(0) };
    let mut override_desc = std::env::var("LARP_FSR_VERSION")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .and_then(|want| {
            ffx::versions(ffx::CREATE_UPSCALE)
                .into_iter()
                .find(|(_, name)| name == &want || name.starts_with(&format!("{want}.")))
                .map(|(id, name)| {
                    tracing::info!(requested = %want, selected = %name, id = format_args!("{id:#x}"), "FSR: overriding upscaler version (LARP_FSR_VERSION)");
                    ffx::OverrideVersion {
                        header: Header::new(ffx::OVERRIDE_VERSION),
                        version_id: id,
                    }
                })
        });
    if version.is_some() {
        backend.header.next = &mut version_desc.header;
        if let Some(ref mut ov) = override_desc {
            version_desc.header.next = &mut ov.header;
        }
    } else if let Some(ref mut ov) = override_desc {
        backend.header.next = &mut ov.header;
    }
    let mut create = CreateUpscale {
        header: Header { kind: ffx::CREATE_UPSCALE, next: &mut backend.header },
        flags: title.flags,
        max_render: title.max_render,
        max_upscale: title.max_upscale,
        message: Some(message as Message),
    };
    let mut context: ffx::Context = std::ptr::null_mut();
    // (What the context takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the FSR context is made");
    let result = {
        let _vt = crate::vramtrace::scope(crate::vramtrace::Site::Ffx);
        // SAFETY: the title and backend descriptions stay live through both attempts.
        let first = unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) };
        // Some earlier Radeon drivers enumerate an FSR 4 provider but cannot
        // create it on the active adapter. A failed override with no context
        // can safely retry the software upscaler at the same render scale.
        if context.is_null()
            && let Some(requested) = override_desc.as_mut()
            && let Some((fallback, _)) = ffx::versions(ffx::CREATE_UPSCALE)
                .into_iter()
                .find(|(id, name)| *id != requested.version_id && name == "3.1.6")
        {
            requested.version_id = fallback;
            // Reattach the same descriptor after the mutable reborrow.
            if version.is_some() {
                version_desc.header.next = &mut requested.header;
                backend.header.next = &mut version_desc.header;
            } else {
                backend.header.next = &mut requested.header;
            }
            create.header.next = &mut backend.header;
            tracing::info!(first, "FSR: retrying the context with the FSR 3.1.6 provider");
            // SAFETY: the retry replaces only the provider descriptor.
            unsafe { (api.create)(&mut context, &mut create.header, std::ptr::null()) }
        } else {
            first
        }
    };
    memory("right after the FSR context is made");
    if result != ffx::OK || context.is_null() {
        return refused("the runtime refused it", result);
    }
    CREATED.fetch_add(1, Relaxed);
    let running = ffx::provider(&mut context);
    tracing::info!(
        flags = format_args!("{:#x}", title.flags),
        max_render = format_args!("{}x{}", title.max_render[0], title.max_render[1]),
        max_upscale = format_args!("{}x{}", title.max_upscale[0], title.max_upscale[1]),
        headers = version.map_or("none".to_owned(), |v| format!("{}.{}.{}", v >> 22, (v >> 12) & 0x3FF, v & 0xFFF)),
        runs = running.as_deref().unwrap_or("?"),
        "FSR: the title's upscaler context made"
    );
    *RUNNING.lock().unwrap_or_else(|e| e.into_inner()) = running;
    let upscaler = Upscaler { handle: context, reset_pending: false, render_epoch: None };
    (Context { runtime: Some(Arc::new(Runtime { context: Mutex::new(upscaler) })) }, ffx::OK)
}

/// `ffxQuery` on an FSR context: the jitter phase count, jitter offset and
/// memory queries passed to the runtime on its context, with no chain (each
/// is a header, plain values and out pointers into the title's memory).
/// None: not passed (no runtime context, or another query), for
/// [`crate::dlss::query`] to answer.
pub(crate) fn query(ctx: &Context, desc: *mut u8) -> Option<u32> {
    let runtime = ctx.runtime.as_ref()?;
    let api = ffx::api()?;
    // SAFETY: the title's description, its header first.
    let kind = unsafe { desc.cast::<Header>().read_unaligned() }.kind;
    let size = match kind {
        ffx::QUERY_UPSCALE_JITTER_PHASE_COUNT => 0x20,
        ffx::QUERY_UPSCALE_JITTER_OFFSET => 0x28,
        ffx::QUERY_UPSCALE_GPU_MEMORY => 0x18,
        _ => return None,
    };
    let mut copy = [0u64; 5];
    // SAFETY: the title's description of `size` bytes, into ours of 40.
    unsafe { std::ptr::copy_nonoverlapping(desc.cast_const(), copy.as_mut_ptr().cast::<u8>(), size) };
    copy[1] = 0;
    let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the runtime's context and a description of the type it names.
    Some(unsafe { (api.query)(&mut context.handle, copy.as_mut_ptr().cast()) })
}

/// `FfxApiResourceState` bits as the legacy D3D12 states the runtime's
/// barriers give them (`ffxGetDX12StateFromResourceState`).
fn legacy_state(state: u32) -> u32 {
    const MAP: [(u32, u32); 9] = [
        (ffx::STATE_UNORDERED_ACCESS, 0x8),
        (ffx::STATE_COMPUTE_READ, 0x40),
        (1 << 3, 0x80),   // pixel read
        (1 << 4, 0x800),  // copy source
        (1 << 5, 0x400),  // copy destination
        (1 << 6, 0x200),  // indirect argument
        (1 << 8, 0x4),    // render target
        (1 << 9, 0x10),   // depth attachment
        (1 << 0, 0),      // common
    ];
    MAP.iter().filter(|(bit, _)| state & bit != 0).fold(0, |s, (_, legacy)| s | legacy)
}

#[test]
fn legacy_state_translates_ffx_read_bits_and_uav() {
    assert_eq!(legacy_state(ffx::STATE_COMPUTE_READ), 0x40);
    assert_eq!(legacy_state(ffx::STATE_PIXEL_COMPUTE_READ), 0xc0);
    assert_eq!(legacy_state(ffx::STATE_UNORDERED_ACCESS), 0x08);
}

type Transitions = smallvec::SmallVec<[(usize, u32, u32); 7]>;

/// FFX has one state per slot, D3D12 one layout per subresource. If the
/// two masks name the same UAV, move it once and advertise both as SRVs.
fn dispatch_states(resources: &[ffx::Resource; 7]) -> ([u32; 7], Transitions) {
    let mut moved = Transitions::new();
    let states = std::array::from_fn(|i| {
        let r = resources[i];
        let needed = if i == OUTPUT { ffx::STATE_UNORDERED_ACCESS } else { ffx::STATE_COMPUTE_READ };
        if r.resource.is_null() || r.state & needed != 0 {
            return r.state;
        }
        if i == OUTPUT || !moved.iter().any(|&(j, _, _)| resources[j].resource == r.resource) {
            moved.push((i, legacy_state(r.state), legacy_state(needed)));
        }
        needed
    });
    (states, moved)
}

fn once_failed(what: &str, result: u32) {
    FAILED.fetch_add(1, Relaxed);
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Relaxed) {
        tracing::error!(
            what,
            result,
            "FSR: a call failed; the title's upscaled picture is not written (said once; counted)"
        );
    }
}

/// Verbose, for short visual captures only. No extra GPU operations.
pub(crate) fn trace_frames() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_R36_FSR_TRACE").as_deref() == Ok("1"))
}

/// `ffxDispatch` on an FSR context: the title's description recorded by the
/// runtime into the title's host list where the dispatch stands, with the
/// host list and host resources in place of the title's (each described as
/// the host texture is, the runtime's views being made of it), and the
/// layer's sharpening ([`crate::sharpen`]; the title asks none).
pub(crate) fn dispatch(ctx: &Context, ctx_flags: u32, desc: *const u8, title_list: This) -> u32 {
    let _zone = larp_tracy::zone!("upscaler: FSR dispatch");
    // SAFETY: the title's description of this type.
    let title = unsafe { desc.cast::<DispatchUpscale>().read_unaligned() };
    let Some(runtime) = ctx.runtime.as_ref() else {
        SKIPPED.fetch_add(1, Relaxed);
        return ffx::ERROR;
    };
    let Some(api) = ffx::api() else {
        runtime.skipped();
        return ffx::ERROR;
    };
    let mut code = ffx::ERROR;
    let mut ran = false;
    crate::list::with_state(title_list, |list, state| {
        ran = true;
        let named = title.resources.map(|r| r.resource as This);
        let (states, mut moved) = dispatch_states(&title.resources);
        moved.retain(|entry| crate::resource::host_side(named[entry.0]).is_some());
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, from, to);
        }
        // The FFX dispatch has seven slots, including absent optional masks.
        let mut host = [None; 7];
        for i in 0..OUTPUT {
            // Some titles bind one texture to both mask slots. Resolve its
            // alias and record its input use once, with both FFX slots intact.
            host[i] = if let Some(prior) = named[..i].iter().position(|&resource| resource == named[i]) {
                host[prior]
            } else {
                crate::dlss::input_resource(list, named[i])
            };
        }
        host[OUTPUT] = crate::dlss::output_resource(list, named[OUTPUT]);
        let shot = crate::visual::tag(0);
        let mut readbacks = shot.as_ref().map(|_| crate::visual::FsrReadbacks::new());
        if let (Some(id), Some(reads)) = (&shot, &mut readbacks)
            && let Some(h) = crate::host::host()
        {
            crate::cardzones::own(list, "layer: visual pre readback");
            for (index, label) in [(0, "pre"), (1, "depth"), (2, "motion")] {
                reads.capture(&h.device, list, named[index], host[index], id, label);
            }
        }
        let missing: smallvec::SmallVec<[usize; 4]> = REQUIRED.into_iter().chain([OUTPUT]).filter(|&i| host[i].is_none()).collect();
        let mut result = None;
        if missing.is_empty() {
            let mut d = title;
            d.header.next = std::ptr::null_mut();
            d.command_list = list.list.as_raw();
            for (i, resource) in d.resources.iter_mut().enumerate() {
                *resource = match host[i] {
                    Some(h) => ffx::resource(h, states[i]),
                    None => ffx::Resource::NONE,
                };
            }
            let sharpness = crate::sharpen::strength();
            d.sharpen = u8::from(sharpness > 0.0);
            d.sharpness = sharpness;
            let facade = crate::facade::dispatch(list);
            // Capture the same Camera record FG uses, even for the separate
            // FG-off visual run. No camera read or format work when disabled.
            let facade_info = facade.map(|_| {
                let inverted = ctx_flags & DEPTH_INVERTED != 0;
                let (camera, projection) = crate::dlssfg::facade_camera(d.planes, d.fov, inverted);
                crate::facade::FsrInfo {
                    render: d.render, upscale: d.upscale, jitter: d.jitter, mv_scale: d.vectors_scale,
                    pre_exposure: d.pre_exposure, sharpening: d.sharpness, frame_ms: d.frame_ms, reset: d.reset != 0,
                    camera_planes: d.planes, fov_radians: d.fov, ctx_flags, dispatch_flags: d.flags,
                    output_vectors: ctx_flags & DISPLAY_RESOLUTION_MV != 0,
                    jittered_vectors: ctx_flags & MV_JITTERED != 0, reversed_depth: inverted,
                    bindings: d.resources.map(|r| (r.description.width, r.description.height, r.description.format, r.state)),
                    camera, clip_without_jitter: projection,
                }
            });
            if let Some(shot) = facade && let Some(h) = crate::host::host() {
                crate::facade::at_fsr(&h.device, list, named[0], host[0], shot.tag("pre-fsr-colour"), d.render, false);
                let mv_size = if ctx_flags & DISPLAY_RESOLUTION_MV != 0 { d.upscale } else { d.render };
                crate::facade::at_fsr(&h.device, list, named[2], host[2], shot.tag("pre-fsr-motion"), mv_size, false);
                for (i, label) in [(4, "pre-fsr-reactivity"), (5, "pre-fsr-transparency")] {
                    crate::facade::at_fsr(&h.device, list, named[i], host[i], shot.tag(label), d.render, false);
                }
                // Packed depth/stencil cannot be cropped with CopyTextureRegion.
                // Exposure is a separate texture/reconstruction quantity, not
                // a corresponding patch on the wall. Their descriptors/flags
                // and the scalar pre_exposure remain in the manifest.
                shot.tag("pre-fsr-depth").missing("depth-plane-not-captured");
                shot.tag("pre-fsr-exposure-texture").missing("sdk-exposure-texture-not-captured");
            }
            crate::cardzones::own(list, "layer: FSR upscaler");
            let mut context = runtime.context.lock().unwrap_or_else(|e| e.into_inner());
            let evaluated = context.record(&mut d, crate::dlss::render_epoch(), |handle, desc| {
                // SAFETY: the runtime's context, an open list and live host resources.
                unsafe { (api.dispatch)(handle, &desc.header) }
            });
            result = Some(evaluated);
            drop(context);
            if let (Some(shot), Some(info)) = (facade, facade_info) {
                if evaluated == ffx::OK && let Some(h) = crate::host::host() {
                    crate::facade::at_fsr(&h.device, list, named[OUTPUT], host[OUTPUT], shot.tag("after-fsr"), d.upscale, true);
                } else {
                    shot.tag("after-fsr").missing("fsr-dispatch-failed-or-no-host");
                }
                shot.meta(crate::facade::FsrInfo { reset: d.reset != 0, ..info }, evaluated);
            }
            if let (Some(id), Some(reads)) = (&shot, &mut readbacks)
                && let Some(h) = crate::host::host()
            {
                if result == Some(ffx::OK) {
                    crate::cardzones::own(list, "layer: visual post readback");
                    reads.capture(&h.device, list, named[OUTPUT], host[OUTPUT], id, "post");
                } else {
                    tracing::warn!(sample = %id, ?result, "visual post skipped after FSR failure");
                }
            }
            if shot.is_some() || trace_frames() {
                let bound = d.resources.map(|r| r.resource as usize);
                let ffx_states = d.resources.map(|r| r.state);
                tracing::info!(frame = crate::frame::current(), list = list.id(), ?result, ctx_flags,
                    render = ?d.render, upscale = ?d.upscale, jitter = ?d.jitter, vectors = ?d.vectors_scale,
                    reversed_z = ctx_flags & DEPTH_INVERTED != 0, jittered_mv = ctx_flags & MV_JITTERED != 0,
                    display_mv = ctx_flags & DISPLAY_RESOLUTION_MV != 0, planes = ?d.planes,
                    reset = d.reset, frame_ms = d.frame_ms, exposure = d.pre_exposure, sharpness,
                    slots = %format_args!("{bound:x?}"), ?ffx_states, ?moved, sample = ?shot,
                    "round3.6 FSR inputs (colour depth MV exposure reactive transparency output)");
            }
            if evaluated == ffx::OK && let (Some(depth), Some(vectors)) = (host[1], host[2]) {
                // The host maps shader reads to GENERIC_READ, which also
                // permits CopyResource. A restored UAV or depth target does
                // not. Take FG's copies before undoing the transitions.
                crate::dlssfg::dispatched_with_resources(list, title_list, &d.fg_inputs(&named, ctx_flags), depth, vectors);
            }
        } else {
            runtime.skipped();
            if let Some(id) = &shot {
                tracing::warn!(sample = %id, ?missing, "visual FSR dispatch skipped; output retained");
            }
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    missing = ?missing,
                    "FSR: a dispatch recorded nothing; a resource the title named (by its place: colour 0, depth 1, \
                     motion vectors 2, output 6) has no host copy, and the output keeps what it had (said once; counted)"
                );
            }
        }
        if let Some(reads) = readbacks {
            reads.hold(list);
        }
        for &(i, from, to) in &moved {
            crate::barriers::title_transition(list, named[i] as usize, u32::MAX, to, from);
        }
        let Some(result) = result else { return };
        // The runtime left the list in a state of its own.
        state.after_foreign(list);
        // The list's run needs the context: destroyed only after it.
        list.hold(Box::new(runtime.clone()));
        if result != ffx::OK {
            once_failed("dispatching", result);
            return;
        }
        EVALUATED.fetch_add(1, Relaxed);
        code = ffx::OK;
    });
    if !ran {
        runtime.skipped();
    }
    code
}

/// The FSR part of the upscaler's report line (diagnostics builds).
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) -> String {
    let per = |v: &AtomicU64| v.swap(0, Relaxed) as f64 / frames;
    format!(
        "FSR {:.2} dispatched, {:.2} failed, {:.2} with nothing recorded (no host list, resource or context); since \
         the start {} contexts made, {} destroy confirmed, {} destroy failed, {} destroy API unavailable, {} creation refused",
        per(&EVALUATED),
        per(&FAILED),
        per(&SKIPPED),
        CREATED.load(Relaxed),
        DESTROYED.load(Relaxed),
        DESTROY_FAILED.load(Relaxed),
        DESTROY_UNAVAILABLE.load(Relaxed),
        REFUSED.load(Relaxed),
    )
}
