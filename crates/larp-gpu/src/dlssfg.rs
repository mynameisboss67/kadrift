//! Frame generation between the title's presented frames, by one of two
//! generators: NVIDIA DLSS, AMD FSR, or LARP's MVFG. AMD FSR frame
//! generation ([`crate::fsrfg`]). How many frames are generated to each of
//! the title's (off or one to five inserted frames) and by which
//! generator are asked for at any time ([`ask`], [`ask_generator`], from the
//! layer's settings: at the start and from its menu), within what the
//! generator offers ([`offered`]: DLSS up to three, FSR one); off until
//! asked. Unless one is named, DLSS generates where NGX offers frame
//! generation, else FSR where AMD's runtime does. Either generator works
//! with either of the layer's upscalers: both answer the title's upscaler
//! dispatch, which gives frame generation its inputs.
//!
//! DLSS's feature is NGX's frame generation, made and evaluated through the
//! same core the upscaler uses ([`crate::dlss`]); nothing of NVIDIA's is
//! linked. FSR's context is made and driven through AMD's runtime
//! ([`crate::ffx`]). Both write into the same pictures of ours, and need
//! the same three things of each of the title's frames:
//!
//! - its depth and motion vectors, which the title names in its upscaler
//!   dispatch and may write again before its present: [`dispatched`] copies
//!   them, in the title's list where the dispatch stands, into textures of
//!   ours;
//! - its camera, read from the title's viewport record at the same point
//!   (through what `apps/larp` set with [`set_camera_source`]);
//! - its final picture, which is what the title presents: [`present`].
//!
//! The title records a frame's dispatch, submits its lists and presents on
//! different threads, and it records the next frame while this one is still
//! to be presented; so what [`dispatched`] gathers waits by title list until
//! that list is submitted ([`submitted`], on the thread that also presents).
//!
//! At a present the frames between the last picture and this one are
//! generated on a list of ours and the first is shown at once; the others
//! and the title's own picture, kept in a texture of ours, are shown at
//! even steps of the title's frame time by a thread of ours ([`pacer`]).
//! The title's present call never waits for any of it.
//!
//! Where the title presents more planes than its picture (`crate::planes`:
//! its interface, of another size), frames are generated from the picture
//! alone, at its own size. The other planes are copied into textures of
//! ours at the present, since the title draws into its own again before
//! the last of the frame's pictures is shown, and every picture shown is
//! drawn over the window with those copies blended over it: the generated
//! ones carry the interface of the frame they lead up to, and no interface
//! goes through the generation.
//!
//! A count asked for is taken at the title's next present ([`switch`]),
//! the one point where nothing of ours is between two of its frames but
//! what still waits to be shown of the last, which every present catches
//! up with:
//!
//! - on: the presenting side ([`Presenting`]) is made there and the pacer
//!   started; inputs gathered before are let go, so the first frame
//!   generated to is one whose dispatch was copied after; the feature is
//!   made at the first frame with inputs;
//! - off: what waits of the last frame is caught up with, our lists are
//!   waited for, and the presenting side, the feature, our pictures and
//!   input copies are released; the title's presents go the plain way, as
//!   in a run that never had frame generation;
//! - from one count to another: the feature stays, since the count is
//!   given to it with each evaluation (`DLSSG.MultiFrameCount`), not at its
//!   making; our pictures are made again for the new count and its next
//!   evaluation starts anew;
//! - from one generator to the other: the other's feature is made at the
//!   next frame with inputs, and the one before goes once the lists that
//!   named it have run; the generation starts anew.
//!
//! A generator given up after failures ([`give_up`]) goes off at the next
//! present and stays off: a count asked of it later is not taken, and
//! [`offered`] says why; unless one is named, the other generates if it
//! can. A feature a generator refuses to make is not asked of it again
//! for the same picture, render size and flags; it steps aside meanwhile,
//! and the other does not take over.

mod pace;

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, Once, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_TYPE_READBACK, D3D12_QUERY_HEAP_DESC, D3D12_QUERY_HEAP_TYPE_TIMESTAMP, D3D12_QUERY_TYPE_TIMESTAMP,
    D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12QueryHeap,
    D3D12_COMMAND_LIST_TYPE_DIRECT, D3D12_FENCE_FLAG_NONE, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES,
    D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_FLAG_NONE,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET,
    D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATES, ID3D12CommandAllocator, ID3D12Fence,
    ID3D12GraphicsCommandList, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGISwapChain3;
use windows::core::Interface;

use crate::dlss::{Map, Params, succeeded};
use crate::host::{Host, HostList, transition};
use crate::object::This;

/// `NVSDK_NGX_Feature_FrameGeneration`.
const NGX_FEATURE_FRAME_GENERATION: i32 = 11;

/// The largest request the layer accepts. Backend capabilities can lower it.
const MOST_GENERATED: u32 = crate::mvfg::MOST;
const DLSS_MOST: u32 = 3;

/// The state our input copies are in between the lists that use them.
const INPUT_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

/// The state our pictures (the kept frame and the generated ones) are in
/// between the lists that use them: the two they are shown from, a copy
/// where a picture has the window's size and nothing lies over it, a draw
/// where not.
const PICTURE_REST: D3D12_RESOURCE_STATES =
    D3D12_RESOURCE_STATES(D3D12_RESOURCE_STATE_COPY_SOURCE.0 | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0);

/// The state our copies of the planes over the picture are in between the
/// lists that use them: the one they are drawn from.
const OVER_REST: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

/// The sets of our copies of the planes over the picture under AMD's swap
/// chain: the frame it shows, the one that waits and the one being copied.
const OVER_SETS: usize = 3;

/// Evaluations that fail in a row before a generator is given up for the
/// run.
const FAILURES_TO_GIVE_UP: u32 = 8;

/// The frames FSR generates to one of the title's: the one between two of
/// them (`frame-interpolation.md`).
const FSR_MOST: u32 = 1;

/// What generates the frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Generator {
    /// NVIDIA's, through NGX.
    Dlss,
    /// AMD's, through its FidelityFX runtime ([`crate::fsrfg`]).
    Fsr,
    /// Motion-vector interpolation from LARP.
    Mvfg,
}

impl Generator {
    const ALL: [Generator; 3] = [Generator::Dlss, Generator::Fsr, Generator::Mvfg];

    fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Generator::Dlss => "DLSS",
            Generator::Fsr => "FSR",
            Generator::Mvfg => "MVFG",
        }
    }
}

/// The count last given to [`ask`].
static ASKED: AtomicU32 = AtomicU32::new(0);

/// The generator last given to [`ask_generator`]: 1 DLSS, 2 FSR, 3 and 4
/// FSR of that major version, 0 the default.
static ASKED_GENERATOR: AtomicU32 = AtomicU32::new(0);

/// [`prepare`]'s findings by generator: the most frames it generates to one
/// of the title's, or why it is not there.
static OFFERED: [OnceLock<Result<u32, String>>; 3] = [const { OnceLock::new() }; 3];

/// The versions of FSR frame generation AMD's runtime offers on the card,
/// newest first; and the one it runs for the last context made.
static FSR_VERSIONS: OnceLock<Vec<String>> = OnceLock::new();
static FSR_RUNS: Mutex<Option<String>> = Mutex::new(None);

/// Why a generator was given up for the run, once it was.
static GAVE_UP: [OnceLock<String>; 3] = [const { OnceLock::new() }; 3];

/// Frame generation does without [`prepare`] only where the layer does not
/// answer the title's upscaler.
const NO_UPSCALER: &str =
    "the layer does not answer the title's upscaler, and the frame's depth and motion vectors come from its dispatch";

const NO_CAMERA_HOOK: &str = "no hook for this build (the title's viewport records): no camera";

/// `generator` can generate in this run.
fn can(generator: Generator) -> bool {
    GAVE_UP[generator.index()].get().is_none() && matches!(OFFERED[generator.index()].get(), Some(Ok(_)))
}

/// The most frames `generator` can generate to one of the title's, or why
/// it cannot in this run.
fn offered_by(generator: Generator) -> Result<u32, String> {
    if let Some(why) = GAVE_UP[generator.index()].get() {
        return Err(format!("given up for the rest of the run: {why}"));
    }
    OFFERED[generator.index()].get().cloned().unwrap_or_else(|| Err(NO_UPSCALER.to_owned()))
}

/// The generator [`ask_generator`] named; unless it named one, DLSS where it
/// can generate, else FSR where it can.
fn chosen() -> Generator {
    match ASKED_GENERATOR.load(Relaxed) {
        1 => Generator::Dlss,
        2..=4 => Generator::Fsr,
        6 => Generator::Mvfg,
        _ if !can(Generator::Dlss) && can(Generator::Fsr) => Generator::Fsr,
        _ => Generator::Dlss,
    }
}

/// The generator that generates when frames are asked for, and the most
/// frames it can generate to one of the title's (DLSS 1 to 3, FSR 1); or
/// why there is no frame generation in this run (no upscaler of the
/// layer's, no camera hook, an old driver, no AMD runtime, given up after
/// failures, ...).
pub fn offered() -> Result<(Generator, u32), String> {
    let generator = chosen();
    offered_by(generator).map(|most| (generator, most)).map_err(|why| {
        if ASKED_GENERATOR.load(Relaxed) == 0 {
            let fsr = offered_by(Generator::Fsr).err().unwrap_or_default();
            format!("DLSS: {why}; FSR: {fsr}")
        } else {
            format!("{}: {why}", generator.name())
        }
    })
}

/// Asks for `count` frames generated to each of the title's (0: off), from
/// any thread at any time; taken at the title's next present. What will be
/// generated: `count` within what [`offered`] says, 0 where it offers none.
pub fn ask(count: u32) -> u32 {
    let count = count.min(MOST_GENERATED);
    if ASKED.swap(count, Relaxed) != count {
        MENU_INPUT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Release);
        tracing::info!(selected = selection_name(), menu_multiplier = count + 1,
            xess_phase = crate::xefg::selection_reason(), "FG multiplier selection (not proof of activation)");
    }
    wanted().1
}

/// Asks for a generator (1 DLSS, 2 FSR, 3 FSR 3.1, 4 FSR 4, 5 XeSS, 6 MVFG; `None`:
/// the default, DLSS where it can generate, else FSR), from any thread at
/// any time; taken at the title's next present. A version of FSR the card
/// does not have is the one it runs without a choice ([`status`] says so).
/// XeSS's is a swap chain of its own, made at the start only
/// ([`crate::xefg`]): named later, nothing generates until the next start
/// (after sousa's b81efec6 in SousaTrashBin/larp).
pub fn ask_generator(which: Option<u32>) {
    let n = which.filter(|v| (1..=6).contains(v)).unwrap_or(0);
    if ASKED_GENERATOR.swap(n, Relaxed) != n {
        MENU_INPUT_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Release);
        tracing::info!(selected = selection_name(), multiplier = asked_count().saturating_add(1),
            xess_phase = crate::xefg::selection_reason(), "FG selection (not proof of activation)");
    }
}

/// XeSS is the generator named in the menu ([`ask_generator`] 5).
pub(crate) fn xess_named() -> bool {
    ASKED_GENERATOR.load(Relaxed) == 5
}

/// The generated frames asked for in the menu (0: frame generation off), whatever generates.
pub(crate) fn asked_count() -> u32 {
    ASKED.load(Relaxed)
}

/// For the settings menu: how frame generation stands against what was
/// asked for, and which generator generates; empty while none is asked for.
pub fn status() -> String {
    // Intel's swap chain generates in this run (`crate::xefg`, chosen in the launcher at the start): the F10 entries
    // for frame generation wait until a run without it.
    if crate::xefg::presents() {
        if crate::xefg::selection_reason() == "sdk_refused_multiplier_restart" {
            return "XeSS FG paused after an SDK multiplier error; restart the runner.".to_owned();
        }
        if !crate::xefg::generating_named() {
            return "Intel XeSS frame generation runs this session (its swap chain presents); the generator named now takes over at the next start.".to_owned();
        }
        if !crate::xefg::by_variable() {
            // Named in the menu: its frame generation entry is XeSS's multiplier, changed while it runs.
            return match crate::xefg::status() {
                Some((version, shown)) => format!("Intel XeSS {version} {shown}x generates."),
                None if asked_count() == 0 => String::new(),
                None if crate::dlss::told() == crate::dlss::OWN => {
                    "Intel XeSS frame generation needs FSR or DLSS: set the upscaler to one of them.".to_owned()
                }
                None => "Intel XeSS frame generation is waiting for the upscaler's frames.".to_owned(),
            };
        }
        return match crate::xefg::status() {
            Some((version, shown)) => {
                format!("Intel XeSS {version} {shown}x generates (chosen in the launcher); these entries count in a run without it.")
            }
            None if crate::dlss::told() == crate::dlss::OWN => {
                "Intel XeSS frame generation is on (chosen in the launcher), but needs FSR or DLSS: set the upscaler to one of them.".to_owned()
            }
            None => "Intel XeSS frame generation is on (chosen in the launcher), waiting for the upscaler's frames; these entries count in a run without it.".to_owned(),
        };
    }
    if crate::xefg::generating_named() {
        if !crate::xefg::by_variable() && asked_count()==0 { return String::new(); }
        return crate::xefg::why_not_live();
    }
    let asked = asked();
    if asked == 0 {
        return String::new();
    }
    let (generator, most) = match offered() {
        Ok(found) => found,
        Err(why) => return larp_core::i18n::format("status.not_there", &[&why]),
    };
    // The layer's upscaler, whose dispatch gives the inputs: as the title
    // was last told, without fixing what it is told first.
    if !crate::dlss::on() {
        return larp_core::i18n::text("status.fg_needs_upscaler").to_owned();
    }
    let count = asked.min(most);
    let mut said = if (running(), generated_each()) != (Some(generator), count) {
        larp_core::i18n::format("status.fg_next_present", &[&generator.name()])
    } else if observed_running() != Some(generator) {
        format!("{} configured; no generated output confirmed in this activation yet.", generator.name())
    } else {
        match generator {
            Generator::Dlss => larp_core::i18n::format("status.fg_dlss_active", &[&count, &(count + 1)]),
            Generator::Mvfg => larp_core::i18n::format("status.fg_mvfg_active", &[&count, &(count + 1)]),
            Generator::Fsr => larp_core::i18n::format("status.fg_fsr_active", &[&count, &(count + 1), &fsr_version()]),
        }
    };
    let line = fsr_line();
    if line != 0 && FSR_VERSIONS.get().is_some_and(|v| !v.iter().any(|name| crate::fsrfg::of_line(name, line))) {
        said.push(' ');
        said.push_str(&larp_core::i18n::format("status.fg_no_version", &[&line]));
    }
    if asked > most {
        said.push(' ');
        said.push_str(&larp_core::i18n::format("status.fg_most", &[&(most + 1)]));
    }
    said
}

/// The version of FSR frame generation that runs: the one AMD's runtime
/// named for the last context made, else the newest it offers, which it
/// makes unless told otherwise.
fn fsr_version() -> String {
    held(&FSR_RUNS).clone().unwrap_or_else(|| {
        FSR_VERSIONS.get().and_then(|v| v.first()).map_or_else(|| "?".to_owned(), |v| format!("{v} (offered)"))
    })
}

/// For the performance panel: the version AMD's runtime named for the last
/// FSR frame generation context made, if one was.
pub(crate) fn fsr_version_made() -> Option<String> {
    held(&FSR_RUNS).clone()
}

/// The major version of FSR frame generation asked for; 0: none named.
fn fsr_line() -> u32 {
    match ASKED_GENERATOR.load(Relaxed) {
        line @ (3 | 4) => line,
        _ => 0,
    }
}

/// The version a context of FSR's is made of now, asked of the runtime once for each choice.
fn fsr_version_wanted() -> Option<u64> {
    static OF: [OnceLock<Option<u64>>; 3] = [const { OnceLock::new() }; 3];
    let line = fsr_line();
    *OF[line.saturating_sub(2) as usize].get_or_init(|| crate::fsrfg::version_of(line))
}

/// What was asked for.
fn asked() -> u32 {
    ASKED.load(Relaxed)
}

/// The generator asked for, and the count asked for within what it offers.
fn wanted() -> (Generator, u32) {
    let generator = chosen();
    // XeSS's generates through its own swap chain, never the layer's presenting.
    if crate::xefg::generating_named() {
        return (generator, 0);
    }
    match OFFERED[generator.index()].get() {
        Some(Ok(most)) if can(generator) => (generator, asked().min(*most)),
        _ => (generator, 0),
    }
}

/// The frames generated to each of the title's as of its last present (0:
/// off), and the generator (its index and one; 0: off); changed only by
/// [`switch`], under the lock of [`PRESENTING`], which holds a presenting
/// side exactly while they are not 0.
static GENERATED_EACH: AtomicU32 = AtomicU32::new(0);
static RUNNING: AtomicU32 = AtomicU32::new(0);

// OBSERVED marks backend evidence in this activation, not a promise that every next frame generates.
static OBSERVED: AtomicU32 = AtomicU32::new(0);
static DRAIN_PENDING: AtomicBool = AtomicBool::new(false);
static MENU_INPUT_EPOCH: AtomicU64 = AtomicU64::new(0);
static BASE_REQUESTS: AtomicU64 = AtomicU64::new(0);
static REGULAR_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static AMD_EXTRA: AtomicU64 = AtomicU64::new(0);
static INTEL_OUTPUT: AtomicU64 = AtomicU64::new(0);
static MVFG_ACCEPTED: AtomicU64 = AtomicU64::new(0);
static MVFG_SUPERSEDED: AtomicU64 = AtomicU64::new(0);
static MVFG_SHORT_TAIL: AtomicU64 = AtomicU64::new(0);
static INTEL_UNKNOWN: AtomicU64 = AtomicU64::new(0);

pub(crate) fn selection_name() -> &'static str {
    if crate::xefg::by_variable() { return "XeSS (environment override)"; }
    match ASKED_GENERATOR.load(Relaxed) {
        1 => "DLSS", 2 => "FSR", 3 => "FSR 3", 4 => "FSR 4", 5 => "XeSS", 6 => "MVFG", _ => "Auto",
    }
}

pub(crate) fn menu_epoch() -> u64 { MENU_INPUT_EPOCH.load(std::sync::atomic::Ordering::Acquire) }

fn trace_enabled() -> bool {
    static TRACE: OnceLock<bool> = OnceLock::new();
    *TRACE.get_or_init(|| std::env::var("LARP_FG_TRACE").as_deref()==Ok("1"))
}

pub(crate) fn observed_running() -> Option<Generator> {
    running().filter(|g| OBSERVED.load(Relaxed) == g.index() as u32 + 1)
}

fn note_output(g: Generator) {
    if running() == Some(g) {
        OBSERVED.store(g.index() as u32 + 1, Relaxed);
    }
}

pub(crate) fn amd_generated_callback() {
    note_output(Generator::Fsr);
    if trace_enabled() { AMD_EXTRA.fetch_add(1, Relaxed); }
    // Called only at the successful tail of AMD's generated-picture callback.
    if crate::overlay::perf::counting() && running() == Some(Generator::Fsr) && crate::fsrfg::proxy() && crate::fsrfg::fits() {
        crate::overlay::perf::amd_callback();
    }
}

pub(crate) fn trace_xess_result(frames: Option<u32>) {
    if crate::overlay::perf::counting() { crate::overlay::perf::intel_report(frames); }
    if !trace_enabled() { return; }
    match frames {
        Some(n) => { INTEL_OUTPUT.fetch_add(u64::from(n), Relaxed); }
        None => { INTEL_UNKNOWN.fetch_add(1, Relaxed); }
    }
}

pub(crate) fn trace_regular_present(hr: i32) {
    // Intel's successful DXGI calls are already included in its SDK output count.
    if hr == 0 && trace_enabled() && !crate::xefg::presents() { REGULAR_ACCEPTED.fetch_add(1, Relaxed); }
}

fn trace_line() {
    if !trace_enabled() { return; }
    static LAST: Mutex<Option<(Instant,[u64;8])>> = Mutex::new(None);
    let counters = [&BASE_REQUESTS,&REGULAR_ACCEPTED,&AMD_EXTRA,&INTEL_OUTPUT,&INTEL_UNKNOWN,&MVFG_ACCEPTED,&MVFG_SUPERSEDED,&MVFG_SHORT_TAIL].map(|v| v.load(Relaxed));
    let now = Instant::now();
    let mut last = held(&LAST);
    let Some((at, before)) = *last else { *last = Some((now,counters)); return; };
    let seconds = (now-at).as_secs_f64();
    if seconds < 5.0 { return; }
    *last = Some((now,counters));
    let [base, regular, amd_extra, intel, unknown, mvfg, superseded, short_tail]: [u64;8] =
        std::array::from_fn(|i| counters[i].wrapping_sub(before[i]));
    let active = if crate::xefg::status().is_some() { "XeSS" }
        else { observed_running().map_or("off/unconfirmed", Generator::name) };
    tracing::info!(selected=selection_name(), observed_backend=active, xess_phase=crate::xefg::selection_reason(),
        base_fps=base as f64/seconds, output_backend_fps=(regular+amd_extra+intel) as f64/seconds,
        regular_dxgi_ok=regular, amd_generated_callbacks=amd_extra, intel_reported_pictures=intel,
        mvfg_generated_dxgi_ok=mvfg, mvfg_superseded=superseded, mvfg_short_tail=short_tail, unknown_intel_presents=unknown, "FG trace: backend-reported output, not display scan-out");
}

fn collect_retired() -> bool {
    let _showing = held(&SHOWING);
    let mut slot = held(&PRESENTING);
    if !DRAIN_PENDING.load(std::sync::atomic::Ordering::Acquire) { return true; }
    if let Some(p) = slot.as_ref() {
        if let Some(feature) = &p.feature && let Of::Fsr(context) = &feature.of && !context.try_pause() { return false; }
        if !p.drained() { return false; }
    }
    *slot = None;
    DRAIN_PENDING.store(false, std::sync::atomic::Ordering::Release);
    true
}

/// The frames generated to each of the title's now (0: off).
pub fn generated_each() -> u32 {
    GENERATED_EACH.load(Relaxed)
}

/// The generator that generates now.
pub fn running() -> Option<Generator> {
    Generator::ALL.into_iter().find(|g| g.index() as u32 + 1 == RUNNING.load(Relaxed))
}

fn held<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The title's camera for the frame it is drawing: its camera matrix (rows
/// right, up, back and position in the world; a point of the camera's
/// space times the matrix is the point in the world) and its projection's
/// near and far distance, vertical field of view in degrees and aspect.
#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub matrix: [[f32; 4]; 4],
    pub near: f32,
    pub far: f32,
    pub fov_degrees: f32,
    pub aspect: f32,
}

static CAMERA_SOURCE: OnceLock<fn() -> Option<Camera>> = OnceLock::new();

/// Sets what reads the title's camera on the thread that records its
/// upscaler dispatch. Without one no frame is generated.
pub fn set_camera_source(source: fn() -> Option<Camera>) {
    let _ = CAMERA_SOURCE.set(source);
}

pub(crate) fn facade_camera(
    planes: [f32; 2], fov: f32, reversed: bool,
) -> (Option<Camera>, Option<[[f32; 4]; 4]>) {
    let camera = CAMERA_SOURCE.get().and_then(|read| read());
    let clip = camera.as_ref().and_then(|c| View::projection(c, planes, fov, reversed))
        .map(|v| single(&v.to_clip));
    (camera, clip)
}

/// Asks each generator whether it is there, and keeps the answers for
/// [`offered`]: NGX, once [`crate::dlss::prepare`] made it ready, and AMD's
/// runtime, once [`crate::ffx::prepare`] loaded it. The lines to print:
/// each generator's answer, and what frame generation starts with.
pub fn prepare() -> Vec<String> {
    let mut lines = Vec::new();
    for generator in Generator::ALL {
        let found = OFFERED[generator.index()]
            .get_or_init(|| match generator {
                Generator::Dlss => available_dlss(),
                Generator::Fsr => available_fsr(),
                Generator::Mvfg if CAMERA_SOURCE.get().is_none() => Err(NO_CAMERA_HOOK.to_owned()),
                Generator::Mvfg => Ok(crate::mvfg::MOST.min(MOST_GENERATED)),
            })
            .clone();
        let name = generator.name();
        lines.push(match found {
            Ok(most) => format!(
                "frame generation by {name} available: at most {most} generated to each frame of the title ({}x){}",
                most + 1,
                match generator {
                    Generator::Dlss | Generator::Mvfg => String::new(),
                    Generator::Fsr => format!("; versions {}", FSR_VERSIONS.get().map_or(String::new(), |v| v.join(", "))),
                }
            ),
            Err(why) => format!("frame generation by {name} not there: {why}"),
        });
    }
    let ((generator, start), asked) = (wanted(), asked());
    let name = generator.name();
    lines.push(format!(
        "frame generation {}; changed in the layer's menu, made at the first present it is on for",
        match start {
            0 => "off at the start".to_owned(),
            n if n < asked => format!("by {name} at the start, {n} generated to each frame ({}x; asked {}x)", n + 1, asked + 1),
            n => format!("by {name} at the start, {n} generated to each frame ({}x)", n + 1),
        },
    ));
    lines
}

/// The most frames NGX's feature generates to one of the title's, or why
/// it is not there.
fn available_dlss() -> Result<u32, String> {
    let ngx = crate::dlss::ngx().ok_or("NGX is not ready (DLSS's line says why)")?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let _held = crate::dlss::lock();
    let mut caps = std::ptr::null_mut();
    // SAFETY: the core's export; it writes the map's pointer.
    let result = unsafe { (ngx.capability)(&mut caps) };
    if !succeeded(result) || caps.is_null() {
        return Err(format!("NGX gave no capability parameters ({result:#x})"));
    }
    let map = Map { params: caps, layout: ngx.layout };
    let available = map.get_i32(c"FrameGeneration.Available");
    let old_driver = map.get_i32(c"FrameGeneration.NeedsUpdatedDriver");
    let init_result = map.get_i32(c"FrameGeneration.FeatureInitResult");
    let driver = (map.get_u32(c"FrameGeneration.MinDriverVersionMajor"), map.get_u32(c"FrameGeneration.MinDriverVersionMinor"));
    let most = map.get_u32(c"DLSSG.MultiFrameCountMax");
    // SAFETY: a map from the capability call, which the caller destroys.
    unsafe { (ngx.destroy)(caps) };
    if old_driver.is_some_and(|v| v != 0) {
        return Err(format!("frame generation needs a newer driver (at least {:?}.{:?})", driver.0, driver.1));
    }
    if available != Some(1) {
        return Err(format!(
            "frame generation is not available (FrameGeneration.Available {available:?}, FeatureInitResult \
             {init_result:?}; the model nvngx_dlssg.dll is looked for in the model folder LARP_DLSS_PATH)"
        ));
    }
    Ok(most.unwrap_or(1).clamp(1, DLSS_MOST))
}

/// The most frames FSR generates to one of the title's, or why it is not
/// there: AMD's runtime, and a version of its frame generation for the card.
fn available_fsr() -> Result<u32, String> {
    crate::ffx::prepare().map_err(|why| format!("AMD's FidelityFX runtime is not there: {why}"))?;
    if CAMERA_SOURCE.get().is_none() {
        return Err(NO_CAMERA_HOOK.to_owned());
    }
    let versions: Vec<String> = crate::ffx::versions(crate::ffx::CREATE_FRAMEGENERATION).into_iter().map(|(_, name)| name).collect();
    if versions.is_empty() {
        return Err("AMD's FidelityFX runtime offers no frame generation on this card".to_owned());
    }
    let _ = FSR_VERSIONS.set(versions);
    Ok(FSR_MOST)
}

/// What the layer's answer to the title's upscaler dispatch (DLSS's or
/// FSR's) knows of the frame.
pub(crate) struct Dispatched {
    /// The title's depth and motion vector textures.
    pub depth: This,
    pub vectors: This,
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub vectors_scale: [f32; 2],
    /// As passed to the upscaler, in render pixels.
    pub jitter: [f32; 2],
    pub reset: bool,
    /// The two plane distances of the description (the title swaps them
    /// when its depth is inverted) and its vertical field of view, radians.
    pub planes: [f32; 2],
    pub fov: f32,
    pub depth_inverted: bool,
    pub vectors_jittered: bool,
    pub vectors_at_output: bool,
}

/// Our copies of a frame's depth and motion vectors. Whoever names them in
/// a list holds a share until the list has run.
struct InputCopies {
    depth: ID3D12Resource,
    vectors: ID3D12Resource,
    /// Width, height and format of the title's two textures.
    made_for: [(u64, u32, i32); 2],
}

/// A frame's inputs, from its dispatch to its present.
struct Inputs {
    menu_epoch: u64,
    copies: Arc<InputCopies>,
    render: [u32; 2],
    /// The part of the motion vector texture the frame uses.
    vectors_size: [u32; 2],
    vectors_scale: [f32; 2],
    jitter: [f32; 2],
    reset: bool,
    planes: [f32; 2],
    fov: f32,
    depth_inverted: bool,
    vectors_jittered: bool,
    vectors_at_output: bool,
    camera: Option<Camera>,
    consumed: crate::framewarp::ConsumedInput,
}

static COPIES: Mutex<Option<Arc<InputCopies>>> = Mutex::new(None);

/// Inputs by the title list their dispatch was recorded into, until that
/// list is submitted; and whether there are any.
static PENDING: Mutex<Vec<(usize, Inputs)>> = Mutex::new(Vec::new());
static PENDING_ANY: AtomicBool = AtomicBool::new(false);

/// The inputs of the dispatch last submitted, until a present takes them.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);

// Since the last report.
/// By generator ([`Generator::index`]).
static GENERATED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static TITLE_FRAMES: AtomicU64 = AtomicU64::new(0);
/// By generator.
static FAILED: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static NO_INPUTS: AtomicU64 = AtomicU64::new(0);
static NO_CAMERA: AtomicU64 = AtomicU64::new(0);
static STEPPED_ASIDE: AtomicU64 = AtomicU64::new(0);
static RESETS: AtomicU64 = AtomicU64::new(0);
static LATE: AtomicU64 = AtomicU64::new(0);
static DROPPED: AtomicU64 = AtomicU64::new(0);
static COPIED: AtomicU64 = AtomicU64::new(0);
static UNSUBMITTED: AtomicU64 = AtomicU64::new(0);
/// Since the last line ([`line`]), in microseconds: the swap chain's
/// `Present` calls of ours (total, longest), and the title's present
/// waiting for the presenting side's lock (total, longest).
static WAITS_US: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

/// Adds `took` to the total at `at` of [`WAITS_US`] and the longest after it.
fn note_wait(at: usize, took: Duration) {
    let us = took.as_micros().min(u128::from(u64::MAX)) as u64;
    WAITS_US[at].fetch_add(us, Relaxed);
    WAITS_US[at + 1].fetch_max(us, Relaxed);
}
/// Since the start; by generator.
static FEATURES: [AtomicU64; 3] = [const { AtomicU64::new(0) }; 3];
static COPIES_MADE: AtomicU64 = AtomicU64::new(0);

fn describe(texture: &ID3D12Resource) -> (D3D12_RESOURCE_DESC, (u64, u32, i32)) {
    // SAFETY: a live resource.
    let desc = unsafe { texture.GetDesc() };
    (desc, (desc.Width, desc.Height, desc.Format.0))
}

/// A texture of ours like `desc`, in `state`.
pub(crate) fn texture(desc: &D3D12_RESOURCE_DESC, state: D3D12_RESOURCE_STATES) -> Option<ID3D12Resource> {
    let host = crate::host::host()?;
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a texture.
    match unsafe { host.device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, desc, state, None, &mut made) } {
        Ok(()) => made.inspect(|t| crate::hostmem::committed(crate::hostmem::Pool::FrameGen, &heap, t)),
        Err(e) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Relaxed) {
                tracing::warn!(
                    error = %e,
                    width = desc.Width,
                    height = desc.Height,
                    format = desc.Format.0,
                    "frame generation: a texture of ours could not be made (said once)"
                );
            }
            None
        }
    }
}

/// Our copies for a depth and a motion vector texture of the title: the
/// ones there are if they fit, else new ones.
fn input_copies(depth: &ID3D12Resource, vectors: &ID3D12Resource) -> Option<Arc<InputCopies>> {
    let (depth_desc, depth_key) = describe(depth);
    let (vectors_desc, vectors_key) = describe(vectors);
    let mut slot = held(&COPIES);
    if let Some(copies) = slot.as_ref().filter(|c| c.made_for == [depth_key, vectors_key]) {
        return Some(copies.clone());
    }
    // As the title's, less what only its own use needs: a copy is written
    // by copies and read by the feature.
    let like = |mut desc: D3D12_RESOURCE_DESC| {
        desc.Alignment = 0;
        desc.Flags &= D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL;
        desc
    };
    let made = Arc::new(InputCopies {
        depth: texture(&like(depth_desc), INPUT_REST)?,
        vectors: texture(&like(vectors_desc), INPUT_REST)?,
        made_for: [depth_key, vectors_key],
    });
    COPIES_MADE.fetch_add(1, Relaxed);
    tracing::debug!(
        depth = format_args!("{}x{} format {}", depth_key.0, depth_key.1, depth_key.2),
        motion_vectors = format_args!("{}x{} format {}", vectors_key.0, vectors_key.1, vectors_key.2),
        "frame generation: copies of the frame's depth and motion vectors made"
    );
    *slot = Some(made.clone());
    Some(made)
}

/// The title's upscaler dispatch was answered on `list`, the host side of
/// `title_list`: the frame's depth and motion vectors are copied where the
/// dispatch stands, and its camera is read.
pub(crate) fn dispatched(list: &HostList, title_list: This, d: &Dispatched) {
    if generated_each() == 0 && !crate::xefg::wants_inputs() {
        return;
    }
    let (Some(depth), Some(vectors)) = (crate::resource::host_resource(d.depth), crate::resource::host_resource(d.vectors)) else {
        return;
    };
    record_inputs(list, title_list, d, depth, vectors);
}

/// FSR has already resolved these resources for its own dispatch on the same list.
pub(crate) fn dispatched_with_resources(
    list: &HostList, title_list: This, d: &Dispatched, depth: &ID3D12Resource, vectors: &ID3D12Resource,
) {
    if generated_each() == 0 && !crate::xefg::wants_inputs() { return }
    record_inputs(list, title_list, d, depth, vectors);
}

fn record_inputs(
    list: &HostList, title_list: This, d: &Dispatched, depth: &ID3D12Resource, vectors: &ID3D12Resource,
) {
    let menu_epoch = MENU_INPUT_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let _zone = larp_tracy::zone!("frame generation: copy the frame's inputs");
    let Some(copies) = input_copies(depth, vectors) else { return };
    const COPY_SOURCE: u32 = 0x800;
    crate::list::uses(list, d.depth, COPY_SOURCE);
    crate::list::uses(list, d.vectors, COPY_SOURCE);
    // SAFETY: an open host list; the title's two textures in the layouts
    // it hands them to its upscaler in, which shaders read and so a copy
    // may (`crate::barriers`); our two, which every list leaves in their
    // state of rest.
    unsafe {
        list.list.ResourceBarrier(&[
            transition(&copies.depth, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
            transition(&copies.vectors, INPUT_REST, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        list.list.CopyResource(&copies.depth, depth);
        list.list.CopyResource(&copies.vectors, vectors);
        list.list.ResourceBarrier(&[
            transition(&copies.depth, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
            transition(&copies.vectors, D3D12_RESOURCE_STATE_COPY_DEST, INPUT_REST),
        ]);
    }
    list.hold(Box::new(copies.clone()));
    COPIED.fetch_add(1, Relaxed);
    let inputs = Inputs {
        menu_epoch,
        copies,
        render: d.render,
        vectors_size: if d.vectors_at_output { d.upscale } else { d.render },
        vectors_scale: d.vectors_scale,
        jitter: d.jitter,
        reset: d.reset,
        planes: d.planes,
        fov: d.fov,
        depth_inverted: d.depth_inverted,
        vectors_jittered: d.vectors_jittered,
        vectors_at_output: d.vectors_at_output,
        camera: CAMERA_SOURCE.get().and_then(|read| read()),
        consumed: crate::framewarp::snapshot_consumed(),
    };
    // (The list the submission will name: with calls written down, not the
    // title's, `crate::list::thin`.)
    let key = crate::list::submitted_as(title_list) as usize;
    let mut pending = held(&PENDING);
    // A list recorded again without having been submitted, and lists the
    // title threw away.
    pending.retain(|(k, _)| *k != key);
    if pending.len() >= 8 {
        pending.remove(0);
        UNSUBMITTED.fetch_add(1, Relaxed);
    }
    pending.push((key, inputs));
    PENDING_ANY.store(true, Relaxed);
}

/// The title submits `lists`, in this order, on the thread that presents:
/// on the card's queue now, or held by their queue and run by the next
/// present at the latest (`crate::queue::release_held`).
pub(crate) fn submitted(lists: &[This]) {
    if !PENDING_ANY.load(Relaxed) {
        return;
    }
    let mut pending = held(&PENDING);
    for &list in lists {
        if let Some(i) = pending.iter().position(|(k, _)| *k == list as usize) {
            let (_, mut inputs) = pending.remove(i);
            let mut submitted = held(&SUBMITTED);
            // A dispatch no present took: its reset still counts.
            inputs.reset |= submitted.as_ref().is_some_and(|earlier| earlier.reset);
            *submitted = Some(inputs);
        }
    }
    PENDING_ANY.store(!pending.is_empty(), Relaxed);
}

/// What XeSS frame generation ([`crate::xefg`]) takes of the frame the title presents next: our copies of its depth
/// and motion vectors (kept by the layer until the next dispatch), the part of the motion vectors used, their scale, the
/// jitter, a reset, the flags, and the camera as world-to-view and view-to-clip matrices (row vectors, row-major), if
/// the title's record is its camera. From MrEikka/jaxe.
pub(crate) struct XefgInputs {
    pub(crate) depth: ID3D12Resource,
    pub(crate) vectors: ID3D12Resource,
    pub(crate) vectors_size: [u32; 2],
    pub(crate) vectors_scale: [f32; 2],
    pub(crate) jitter: [f32; 2],
    pub(crate) reset: bool,
    pub(crate) depth_inverted: bool,
    pub(crate) vectors_jittered: bool,
    pub(crate) vectors_at_output: bool,
    pub(crate) camera: Option<([[f32; 4]; 4], [[f32; 4]; 4])>,
}

/// The inputs of the last frame submitted, taken. Our copies rest in [`INPUT_REST`] between lists.
pub(crate) fn take_for_xefg() -> Option<XefgInputs> {
    let i = held(&SUBMITTED).take()?;
    if i.menu_epoch != MENU_INPUT_EPOCH.load(std::sync::atomic::Ordering::Acquire) { return None; }
    let camera = i.camera.as_ref().and_then(|c| View::of(c, &i)).map(|v| (single(&v.from_world), single(&v.to_clip)));
    Some(XefgInputs {
        depth: i.copies.depth.clone(),
        vectors: i.copies.vectors.clone(),
        vectors_size: i.vectors_size,
        vectors_scale: i.vectors_scale,
        jitter: i.jitter,
        reset: i.reset,
        depth_inverted: i.depth_inverted,
        vectors_jittered: i.vectors_jittered,
        vectors_at_output: i.vectors_at_output,
        camera,
    })
}

/// Takes the submitted upscaler depth + camera inputs for Reflex 2 Frame Warp
/// when frame generation is not consuming them.
pub(crate) fn take_for_framewarp() -> Option<crate::framewarp::WarpFrameInputs> {
    let i = held(&SUBMITTED).take()?;
    let view = i.camera.as_ref().and_then(|c| View::of(c, &i))?;
    Some(crate::framewarp::WarpFrameInputs {
        depth: i.copies.depth.clone(),
        depth_size: i.render,
        depth_inverted: i.depth_inverted,
        reset: i.reset,
        view,
        consumed: i.consumed,
    })
}

/// Warped HUDless texture produced inside `streamline_frame` when Frame Warp is
/// active alongside DLSS FG / MFG-Unlocker, consumed immediately by `host::present`
/// so Streamline's `HUDLessColor` tag and the swapchain backbuffer stay identical.
static SL_WARPED: Mutex<Option<ID3D12Resource>> = Mutex::new(None);

pub(crate) fn take_streamline_warped() -> Option<ID3D12Resource> {
    held(&SL_WARPED).take()
}

/// The state our input copies rest in between lists.
pub(crate) const XEFG_INPUT_STATE: D3D12_RESOURCE_STATES = INPUT_REST;

type M4 = [[f64; 4]; 4];

fn mul(a: &M4, b: &M4) -> M4 {
    let mut out = [[0.0; 4]; 4];
    for (i, row) in out.iter_mut().enumerate() {
        for (j, v) in row.iter_mut().enumerate() {
            *v = (0..4).map(|k| a[i][k] * b[k][j]).sum();
        }
    }
    out
}

fn single(m: &M4) -> [[f32; 4]; 4] {
    m.map(|row| row.map(|v| v as f32))
}

/// A camera as the feature wants it. Vectors are rows and a matrix stands
/// to their right, as in the title: translation in the fourth row.
#[derive(Clone, Copy)]
pub(crate) struct View {
    /// Camera space to the world, and back.
    pub(crate) to_world: M4,
    pub(crate) from_world: M4,
    /// Camera space to clip space without jitter, and back.
    pub(crate) to_clip: M4,
    pub(crate) from_clip: M4,
    pub(crate) near: f32,
    pub(crate) far: f32,
    /// Radians.
    pub(crate) fov: f32,
    pub(crate) aspect: f32,
}

impl View {
    /// From the title's camera, if it is one: finite, its axes of length
    /// one and at right angles, and its projection the one the dispatch
    /// names.
    fn of(camera: &Camera, inputs: &Inputs) -> Option<View> {
        Self::projection(camera, inputs.planes, inputs.fov, inputs.depth_inverted)
    }

    fn projection(camera: &Camera, planes: [f32; 2], fov_radians: f32, depth_inverted: bool) -> Option<View> {
        let m = camera.matrix;
        let axis = |i: usize| [f64::from(m[i][0]), f64::from(m[i][1]), f64::from(m[i][2])];
        let (right, up, back, at) = (axis(0), axis(1), axis(2), axis(3));
        let dot = |a: [f64; 3], b: [f64; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
        let all = [right, up, back, at];
        if !all.iter().flatten().all(|v| v.is_finite()) {
            return None;
        }
        let unit = |a: [f64; 3]| (dot(a, a) - 1.0).abs() < 0.02;
        let square = |a: [f64; 3], b: [f64; 3]| dot(a, b).abs() < 0.02;
        if !(unit(right) && unit(up) && unit(back) && square(right, up) && square(up, back) && square(back, right)) {
            return None;
        }
        // Whichever way round the record has them (the title swaps the
        // dispatch's two when its depth is inverted).
        let (near, far) = (f64::from(camera.near.min(camera.far)), f64::from(camera.near.max(camera.far)));
        let fov = f64::from(camera.fov_degrees).to_radians();
        let aspect = f64::from(camera.aspect);
        if !(near > 0.0 && far > near && far.is_finite() && fov > 0.01 && fov < 3.1 && aspect > 0.1 && aspect < 10.0) {
            return None;
        }
        // The dispatch's planes and field of view come from this record.
        let (least, most) = (f64::from(planes[0].min(planes[1])), f64::from(planes[0].max(planes[1])));
        let close = |a: f64, b: f64| (a - b).abs() <= 1e-3 * a.abs().max(b.abs());
        if !(close(near, least) && close(far, most) && close(fov, f64::from(fov_radians))) {
            return None;
        }
        let to_world = [
            [right[0], right[1], right[2], 0.0],
            [up[0], up[1], up[2], 0.0],
            [back[0], back[1], back[2], 0.0],
            [at[0], at[1], at[2], 1.0],
        ];
        // The inverse of a rotation and a translation.
        let from_world = [
            [right[0], up[0], back[0], 0.0],
            [right[1], up[1], back[1], 0.0],
            [right[2], up[2], back[2], 0.0],
            [-dot(at, right), -dot(at, up), -dot(at, back), 1.0],
        ];
        // The camera looks down its negative third axis; depth runs from 0
        // at the near plane to 1 at the far one, or the other way round.
        let (sx, sy) = (1.0 / ((fov / 2.0).tan() * aspect), 1.0 / (fov / 2.0).tan());
        let (a, b) = if depth_inverted {
            (near / (far - near), near * far / (far - near))
        } else {
            (far / (near - far), near * far / (near - far))
        };
        let to_clip = [[sx, 0.0, 0.0, 0.0], [0.0, sy, 0.0, 0.0], [0.0, 0.0, a, -1.0], [0.0, 0.0, b, 0.0]];
        let from_clip = [[1.0 / sx, 0.0, 0.0, 0.0], [0.0, 1.0 / sy, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / b], [0.0, 0.0, -1.0, a / b]];
        Some(View { to_world, from_world, to_clip, from_clip, near: near as f32, far: far as f32, fov: fov as f32, aspect: aspect as f32 })
    }

    /// This camera's clip space to `other`'s.
    pub(crate) fn clip_to_clip_of(&self, other: &View) -> M4 {
        mul(&mul(&mul(&self.from_clip, &self.to_world), &other.from_world), &other.to_clip)
    }

    /// The camera in the world: its right, up and forward axes and its
    /// position.
    fn axes(&self) -> [[f32; 3]; 4] {
        let row = |i: usize, sign: f64| [0, 1, 2].map(|j| (self.to_world[i][j] * sign) as f32);
        [row(0, 1.0), row(1, 1.0), row(2, -1.0), row(3, 1.0)]
    }
}

/// A list of ours and its allocator, and our fence's value behind its
/// last run.
struct OwnList {
    allocator: ID3D12CommandAllocator,
    list: ID3D12GraphicsCommandList,
    sent: u64,
    /// The kind of work its last run was ([`STAMPED`]), if it took
    /// timestamps (lists past [`STAMPED_LISTS`] take none).
    stamped: Option<usize>,
}

/// Our lists whose time on the card is measured: the first so many.
const STAMPED_LISTS: usize = 16;

/// A timestamp at the start and at the end of each of our first
/// [`STAMPED_LISTS`] lists, read back into a buffer that stays mapped and
/// read when the list is used again (its run has finished).
struct Stamps {
    heap: ID3D12QueryHeap,
    back: ID3D12Resource,
    at: *const u64,
    /// The card's clock's ticks a second.
    ticks: u64,
}

impl Stamps {
    fn new(host: &Host) -> Option<Stamps> {
        let count = STAMPED_LISTS as u32 * 2;
        let ticks = host.queue_clock(crate::queues::GRAPHICS)?.1.max(1);
        let mut heap: Option<ID3D12QueryHeap> = None;
        let mut back: Option<ID3D12Resource> = None;
        let readback = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(count) * 8,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut at = std::ptr::null_mut();
        // SAFETY: plain object creation; a read-back buffer may stay mapped.
        unsafe {
            host.device
                .CreateQueryHeap(&D3D12_QUERY_HEAP_DESC { Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP, Count: count, NodeMask: 0 }, &mut heap)
                .ok()?;
            host.device
                .CreateCommittedResource(&readback, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut back)
                .ok()?;
            back.as_ref()?.Map(0, None, Some(&mut at)).ok()?;
        }
        Some(Stamps { heap: heap?, back: back?, at: at.cast_const().cast(), ticks })
    }

    /// The time list `index`'s last run took on the card, once it has run.
    fn took_us(&self, index: usize) -> Option<u64> {
        // SAFETY: two values of the mapped buffer, written by a run that
        // has finished.
        let (start, end) = unsafe { (self.at.add(2 * index).read_volatile(), self.at.add(2 * index + 1).read_volatile()) };
        (start != 0 && end >= start).then(|| ((end - start) as u128 * 1_000_000 / u128::from(self.ticks)) as u64)
    }
}

/// Kinds of our lists whose time is measured: frame generation (and the
/// copy of the title's picture), and putting a picture into the swap
/// chain's buffer.
const STAMP_GENERATE: usize = 0;
const STAMP_SHOW: usize = 1;
/// Since the last line: by kind, lists measured and their microseconds on
/// the card (total, longest).
static STAMPED: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// The pictures of ours a frame goes through: the title's own, kept until
/// it is shown, and the generated ones; and our copies of the planes the
/// title lays over its picture, each with the format it is read in.
struct Pictures {
    compact_ui: bool,
    compact_requested: bool,
    proxy_ui: bool,
    kept: ID3D12Resource,
    generated: Vec<ID3D12Resource>,
    /// Sets of them, used in turn ([`Presenting::turn`]): AMD's swap chain
    /// reads a frame's on a queue of its own while the next frame's are
    /// copied ([`OVER_SETS`]); one set where the layer presents.
    over: Vec<Vec<(ID3D12Resource, DXGI_FORMAT)>>,
    made_for: (u32, u32, i32),
    /// Width, height and format of each of the title's planes over it.
    over_for: Vec<(u64, u32, i32)>,
}

impl Drop for Pictures {
    fn drop(&mut self) {
        // The extra render target participated in the thread-local RTV cache.
        if self.compact_ui { crate::host::invalidate_target_views(); }
    }
}

/// What a generator's feature is made for: one is made again when any of
/// it changes.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Made {
    generator: Generator,
    /// The pictures' width, height and format.
    picture: (u32, u32, i32),
    render: [u32; 2],
    /// FSR's creation flags ([`crate::fsrfg::flags`]); 0 for DLSS.
    flags: u32,
    /// FSR's version ([`crate::fsrfg::version_of`]); none for DLSS.
    version: Option<u64>,
}

/// A generator's feature: NGX's, or AMD's context.
struct Feature {
    of: Of,
    made_for: Made,
}

enum Of {
    Ngx(NgxFeature),
    Fsr(crate::fsrfg::Context),
    Mvfg(crate::mvfg::Context),
}

/// NGX's feature and the map it is evaluated with.
struct NgxFeature {
    handle: usize,
    params: usize,
}

impl Drop for NgxFeature {
    fn drop(&mut self) {
        let Some(ngx) = crate::dlss::ngx() else { return };
        let _held = crate::dlss::lock();
        // SAFETY: a handle and a map from the core; every list of ours that
        // evaluated the feature has run ([`Presenting::retire`], or waited
        // for when frame generation goes off: [`switch`]).
        unsafe {
            let result = (ngx.release)(self.handle as *mut c_void);
            if !succeeded(result) {
                tracing::warn!(result = format_args!("{result:#x}"), "DLSS frame generation: the feature could not be released");
            }
            (ngx.destroy)(self.params as *mut Params);
        }
    }
}

/// One of our pictures to show.
#[derive(Clone, Copy, PartialEq)]
enum Shown {
    Generated(usize),
    Kept,
}

/// Everything the presenting side has, under one lock: the thread that
/// presents the title's frames and [`pacer`] take turns.
struct Presenting {
    swap_chain: IDXGISwapChain3,
    /// The size and format of the swap chain's buffers.
    window: ([u32; 2], DXGI_FORMAT),
    fence: ID3D12Fence,
    /// The value last signalled behind a list of ours.
    sent: u64,
    lists: Vec<OwnList>,
    stamps: Option<Stamps>,
    pictures: Option<Arc<Pictures>>,
    /// The set of [`Pictures::over`] the last frame's planes are in.
    turn: usize,
    feature: Option<Arc<Feature>>,
    /// What a feature that could not be made was asked for: not asked again.
    refused: Option<Made>,
    /// Things lists of ours name, each until our fence passes its value.
    retiring: Vec<(u64, Box<dyn std::any::Any + Send>)>,
    /// The pictures still to show of the title's last frame, with their times.
    waiting: VecDeque<(Instant, Shown)>,
    // Native FSR owns one retained picture. Do not let a queued reference
    // survive reuse of that picture by a later frame.
    native_pair: bool,
    /// Spacing reserved before a real frame for this group of MVFG pictures.
    multi_gap: Option<pace::MultiSpacing>,
    pair_reference: bool,
    // Snapshot while the producer still owns this pair. The pacer may be
    // presenting it after the next base frame has already started.
    trace_pair: Option<(u64, u64)>,
    facade: Option<crate::facade::Base>,
    handoff: bool,
    /// The title's last present, and the time between its presents.
    last: Option<Instant>,
    interval: Duration,
    /// The last frame's camera, if the frame before this one was generated to.
    earlier: Option<View>,
    /// The next evaluation starts anew: the frame before it was not given
    /// to the feature.
    anew: bool,
    /// The time between the title's last two presents.
    step: Duration,
    failures: u32,
    /// The player's car's marks for FSR frame generation ([`crate::fgcar`]).
    car: Option<crate::fgcar::mask::Mask>,
}

// SAFETY: host objects that are free-threaded (a swap chain, a fence, lists
// used by whoever holds the lock) and plain values.
unsafe impl Send for Presenting {}
// SAFETY: as above; the mapped pointer is read under the lock.
unsafe impl Send for Stamps {}
// SAFETY: two integers that name NGX objects, used under `crate::dlss::lock`.
unsafe impl Send for NgxFeature {}
// SAFETY: as above.
unsafe impl Sync for NgxFeature {}

static PRESENTING: Mutex<Option<Presenting>> = Mutex::new(None);

/// Held by whoever puts a picture into the swap chain's current buffer and
/// presents it, from the recording to the end of its Present: the pacer,
/// which alone presents our pictures, and (for a moment) the title's present
/// before the caller presents a frame itself, so that no picture of ours is
/// between that frame's recording and its Present. Taken before
/// [`PRESENTING`], whose lock is never held across a Present: a Present can
/// block while the swap chain's queue is full, and the title's present
/// takes that lock.
static SHOWING: Mutex<()> = Mutex::new(());

/// Told when [`Presenting::waiting`] gains a picture.
static WAITING: Condvar = Condvar::new();
static SLOT_READY: Condvar = Condvar::new();
static EXPEDITED: AtomicU64 = AtomicU64::new(0);
static EXPIRED_REAL: AtomicU64 = AtomicU64::new(0);
static RESET_PAIR: AtomicU64 = AtomicU64::new(0);
static EXPIRED_SYNTH: AtomicU64 = AtomicU64::new(0);

/// Make a pending real image due before reusing the underlying resource.
/// Synthetic images cannot delay it. Only a native 2x pair uses this path.
fn expedite(q: &mut VecDeque<(Instant, Shown)>, now: Instant) -> (bool, usize) {
    let real = q.iter().any(|&(_, item)| item == Shown::Kept);
    let expired = q.iter().filter(|(_, item)| matches!(item,Shown::Generated(_))).count();
    q.clear();
    if real { q.push_back((now, Shown::Kept)); }
    (real,expired)
}

fn next_due(p: &Presenting, previous: Option<Instant>) -> Option<Instant> {
    let &(at, shown) = p.waiting.front()?;
    if let Some((gap, real_at)) = multi_deadline(p, shown) {
        return Some(pace::multi_due(at, at, previous, real_at, gap).unwrap_or(real_at));
    }
    Some(if p.native_pair { pace::due(at, previous, p.interval, p.handoff) } else { at })
}

fn multi_deadline(p: &Presenting, shown: Shown) -> Option<(pace::MultiSpacing, Instant)> {
    if !matches!(shown, Shown::Generated(_)) {
        return None;
    }
    let gap = p.multi_gap?;
    match p.waiting.back() {
        Some(&(at, Shown::Kept)) => Some((gap, at)),
        _ => None,
    }
}


impl Presenting {
    fn new(host: &Host, swap_chain: &IDXGISwapChain3, window: ([u32; 2], DXGI_FORMAT)) -> Option<Presenting> {
        // SAFETY: plain object creation.
        let fence = unsafe { host.device.CreateFence::<ID3D12Fence>(0, D3D12_FENCE_FLAG_NONE) }.ok()?;
        Some(Presenting {
            swap_chain: swap_chain.clone(),
            window,
            fence,
            sent: 0,
            lists: Vec::new(),
            stamps: Stamps::new(host),
            pictures: None,
            turn: 0,
            feature: None,
            refused: None,
            retiring: Vec::new(),
            waiting: VecDeque::with_capacity(MOST_GENERATED as usize + 1),
            native_pair: false,
            multi_gap: None,
            pair_reference: false,
            trace_pair: None,
            facade: None,
            handoff: false,
            last: None,
            interval: Duration::from_micros(33_333),
            earlier: None,
            anew: true,
            step: Duration::from_micros(33_333),
            failures: 0,
            car: None,
        })
    }

    /// Records with `record` into a list of ours whose last run has
    /// finished (a new one if none has), runs it on the graphics queue and
    /// signals our fence behind it. False if there was no list or it did
    /// not run.
    fn run(&mut self, host: &Host, kind: usize, record: impl FnOnce(&ID3D12GraphicsCommandList)) -> bool {
        // SAFETY: our fence.
        let finished = unsafe { self.fence.GetCompletedValue() };
        self.retiring.retain(|(value, _)| *value > finished);
        let index = match self.lists.iter().position(|l| l.sent <= finished) {
            Some(i) => i,
            None => {
                // SAFETY: plain object creation.
                let made = unsafe {
                    (|| -> windows::core::Result<OwnList> {
                        let allocator: ID3D12CommandAllocator = host.device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
                        let list: ID3D12GraphicsCommandList =
                            host.device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, None)?;
                        list.Close()?;
                        Ok(OwnList { allocator, list, sent: 0, stamped: None })
                    })()
                };
                match made {
                    Ok(list) => {
                        self.lists.push(list);
                        self.lists.len() - 1
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "frame generation: no host list");
                        return false;
                    }
                }
            }
        };
        let own = &mut self.lists[index];
        // The list's last run has finished: its time on the card.
        let stamps = self.stamps.as_ref().filter(|_| index < STAMPED_LISTS);
        if let (Some(stamps), Some(was)) = (stamps, own.stamped.take())
            && let Some(us) = stamps.took_us(index)
        {
            STAMPED[was][0].fetch_add(1, Relaxed);
            STAMPED[was][1].fetch_add(us, Relaxed);
            STAMPED[was][2].fetch_max(us, Relaxed);
        }
        // SAFETY: the list's last run has finished; `record` records into
        // an open list; the list is closed before it runs; our heap and
        // read-back buffer, at this list's own places.
        let ran = unsafe {
            (|| -> windows::core::Result<()> {
                own.allocator.Reset()?;
                own.list.Reset(&own.allocator, None)?;
                let at = 2 * index as u32;
                if let Some(stamps) = stamps {
                    own.list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, at);
                }
                record(&own.list);
                if let Some(stamps) = stamps {
                    own.list.EndQuery(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, at + 1);
                    own.list.ResolveQueryData(&stamps.heap, D3D12_QUERY_TYPE_TIMESTAMP, at, 2, &stamps.back, u64::from(at) * 8);
                    own.stamped = Some(kind);
                }
                own.list.Close()?;
                host.run_own(&own.list, &self.fence, self.sent + 1)
            })()
        };
        match ran {
            Ok(()) => {
                self.sent += 1;
                own.sent = self.sent;
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "frame generation: a list of ours did not run");
                false
            }
        }
    }

    /// Keeps `thing` until the list of ours run last has finished.
    fn retire(&mut self, thing: Box<dyn std::any::Any + Send>) {
        self.retiring.push((self.sent, thing));
    }

    /// Puts one of our pictures into the swap chain's buffer on a list of
    /// ours, with the planes over it; the swap chain to present it on, if the
    /// list ran. Under [`SHOWING`], held until that Present has returned.
    fn show(&mut self, host: &Host, shown: Shown, facade: Option<crate::facade::Tag>) -> Option<IDXGISwapChain3> {
        let pictures = self.pictures.clone()?;
        let source = match shown {
            Shown::Kept => &pictures.kept,
            Shown::Generated(i) => &pictures.generated[i],
        };
        // SAFETY: our swap chain.
        let back = unsafe {
            let index = self.swap_chain.GetCurrentBackBufferIndex();
            self.swap_chain.GetBuffer::<ID3D12Resource>(index)
        };
        let Ok(back) = back else { return None };
        let (size, format) = self.window;
        // Copied where it has the window's size, drawn stretched where not. Under AMD's swap
        // chain its present callback fits the picture to the window's shape and gives it the
        // exposure, after the generation has read it whole (`crate::fsrfg::fits`).
        let late = crate::fsrfg::fits();
        let whole = [pictures.made_for.0, pictures.made_for.1] == size
            && (late || (!crate::planes::exposure_active() && crate::planes::aspect_viewport(size).is_none()));
        // The frame's own copies of the planes over it, and AMD's number of it.
        let over = &pictures.over[self.turn % pictures.over.len()];
        let number = match self.feature.as_deref().map(|f| &f.of) {
            Some(Of::Fsr(context)) => context.last(),
            _ => 0,
        };
        // The layer's panel over the picture, if one shows: its buffer.
        let mut panel = None;
        // The native SDR path can use the same guarded clear-overlay
        // and neutral-colour fast paths on both frames of the pair.
        let record_plane = if self.native_pair && size == [1920, 1080] && !late {
            crate::planes::record_native
        } else {
            crate::planes::record
        };
        let can_pair = whole && !late && self.native_pair && pictures.compact_ui
            && size == [1920,1080] && format.0 == pictures.made_for.2 && !crate::fsrfg::proxy();
        let mate = if can_pair && self.pair_reference && pictures.generated.len() == 1 {
            match shown {
                Shown::Kept => pictures.generated.first(),
                Shown::Generated(0) => Some(&pictures.kept),
                Shown::Generated(_) => None,
            }
        } else { None };
        let self_visual = self.native_pair && !late;
        let mut shot = None;
        let mut facade_read = None;
        let ran = self.run(host, STAMP_SHOW, |list| {
            let mut state = D3D12_RESOURCE_STATE_PRESENT;
            let to = |state: &mut D3D12_RESOURCE_STATES, next: D3D12_RESOURCE_STATES| {
                if *state != next {
                    // SAFETY: an open list of ours and the swap chain's
                    // current buffer, in the state the list left it in.
                    unsafe { list.ResourceBarrier(&[transition(&back, *state, next)]) };
                    *state = next;
                }
            };
            // SAFETY: an open list of ours, the swap chain's current buffer
            // and textures of ours in their states of rest.
            unsafe {
                let fused = if can_pair && let [(hud, view)] = over.as_slice() {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    crate::planes::record_pair(host, list, &back, format, source, hud, *view, mate)
                } else { false };
                if whole && !fused {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    list.CopyResource(&back, source);
                }
                // Under AMD's swap chain the planes over the picture (the
                // interface) are drawn by its present callback over every
                // picture it shows (`crate::fsrfg::add_interface`), so they
                // go through no generation: here only the picture.
                let amd_ui = crate::fsrfg::proxy() && running() == Some(Generator::Fsr);
                if amd_ui {
                    crate::fsrfg::add_interface(crate::fsrfg::UiPlanes {
                        frame: number,
                        planes: over.clone(),
                        size,
                        format,
                    });
                }
                if !fused && (!whole || (!amd_ui && !over.is_empty())) {
                    to(&mut state, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    if !whole {
                        record_plane(host, list, &back, size, format, source, DXGI_FORMAT(pictures.made_for.2), false, !late);
                    }
                    if !amd_ui {
                        for (plane, viewed) in over {
                            record_plane(host, list, &back, size, format, plane, *viewed, true, !late);
                        }
                    }
                }
                // (Under AMD's swap chain over every picture it shows, as the interface.)
                if !amd_ui && crate::overlay::shown() {
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_DEST);
                    panel = crate::overlay::record(host, list, &back, format, size[0], size[1]);
                }
                if self_visual && !amd_ui && let Some(id) = crate::visual::tag(if shown == Shown::Kept {1} else {2}) {
                    let phase = if shown == Shown::Kept {"real"} else {"generated"};
                    to(&mut state, D3D12_RESOURCE_STATE_COPY_SOURCE);
                    shot = crate::visual::record(&host.device,list,&back,state,&format!("{id}-{phase}"));
                }
                if let Some(tag) = facade {
                    tag.display_viewport(size, !whole);
                    facade_read = crate::facade::legacy(&host.device, list, &back, state, tag, size);
                }
                to(&mut state, D3D12_RESOURCE_STATE_PRESENT);
            }
        });
        if let Some(read) = facade_read {
            if ran { read.submitted(&self.fence, self.sent); }
            else { read.unconfirmed(); }
        }
        if let Some(read) = shot {
            if ran {
                self.retire(Box::new(crate::visual::keep(&read)));
                crate::visual::submitted(read,self.fence.clone(),self.sent);
            } else {
                // A failed Signal may follow successful execution. Keep this diagnostic copy alive.
                std::mem::forget(read);
            }
        }
        if let Some(panel) = panel {
            // Until that list has run (or at once, if it did not).
            self.retire(Box::new(panel));
        }
        ran.then(|| self.swap_chain.clone())
    }

    /// The title's next frame is here: of what still waits, the generated
    /// pictures are let go and the title's own picture stays, to be shown
    /// first (it is due).
    fn catch_up(&mut self) {
        self.waiting.retain(|(_, shown)| match shown {
            Shown::Generated(_) => {
                DROPPED.fetch_add(1, Relaxed);
                false
            }
            Shown::Kept => {
                LATE.fetch_add(1, Relaxed);
                true
            }
        });
    }

    /// Lets go of everything that waits to be shown.
    fn drop_waiting(&mut self) {
        DROPPED.fetch_add(self.waiting.len() as u64, Relaxed);
        self.waiting.clear();
    }

    /// Waits until every list of ours has run (bounded: a removed device
    /// never signals).
    fn drained(&self) -> bool {
        crate::fg_policy::can_release(self.sent, unsafe { self.fence.GetCompletedValue() })
    }

    fn wait(&self) -> bool {
        let until = Instant::now() + Duration::from_secs(2);
        // SAFETY: our fence.
        while !self.drained() && Instant::now() < until {
            std::thread::sleep(Duration::from_micros(200));
        }
        self.drained()
    }

    /// Our pictures for a frame of this size and format, with `count`
    /// generated ones, and our copies for the planes `over` it.
    fn pictures_for(&mut self, host: &Host, size: [u32; 2], format: DXGI_FORMAT, count: usize, over: &[Over]) -> Option<Arc<Pictures>> {
        let key = (size[0], size[1], format.0);
        let proxy_ui = crate::fsrfg::proxy();
        static COMPACT: OnceLock<bool> = OnceLock::new();
        let single = if over.len() == 1 { Some(describe(&over[0].0.texture)) } else { None };
        let compact_requested = self.native_pair && !proxy_ui && self.window.0 == size
            && size == [1920,1080] && format.0 == 28 && over.len() == 1
            && *COMPACT.get_or_init(|| std::env::var("LARP_R32_COMPACT_UI").as_deref() == Ok("1"))
            && !crate::hdr::hdr_enabled() && !crate::hdr::hdr_active()
            && crate::planes::aspect_viewport(size).is_none()
            && single.is_some_and(|(desc,_)| compact_desc(desc, over[0].1).is_some());
        if let Some(p) = self.pictures.as_ref().filter(|p| {
            p.made_for == key && p.generated.len() == count
                && p.proxy_ui == proxy_ui && p.compact_requested == compact_requested
                && p.over_for.len() == over.len()
                && p.over_for.iter().zip(over).enumerate().all(|(i,(expected, plane))|
                    p.over[0][i].1 == plane.1 && *expected == single.unwrap_or_else(|| describe(&plane.0.texture)).1)
        }) {
            return Some(p.clone());
        }
        let (over_descs, over_for): (Vec<_>, Vec<_>) = over.iter().map(|plane| describe(&plane.0.texture)).unzip();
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
        let kept = texture(&desc, PICTURE_REST)?;
        let generated = (0..count).map(|_| texture(&desc, PICTURE_REST)).collect::<Option<Vec<_>>>()?;
        // As the title's, less what only its own use needs: a copy is
        // written by copies and read by the draw.
        let sets = if proxy_ui && !over.is_empty() { OVER_SETS } else { 1 };
        let compact = if compact_requested && crate::planes::supports_overlay_copy(host, over[0].1) {
            compact_desc(over_descs[0], over[0].1)
                .and_then(|d| texture(&d, OVER_REST))
        } else { None };
        let compact_ui = compact.is_some();
        let over = if let Some(target) = compact {
            crate::host::invalidate_target_views();
            static FIRST: Once = Once::new();
            FIRST.call_once(|| tracing::info!("round3.2 FSR: single 3840x2160 SDR overlay cached at 1920x1080"));
            vec![vec![(target, over[0].1)]]
        } else { (0..sets)
            .map(|_| {
                over_descs
                    .iter()
                    .zip(over)
                    .map(|(desc, plane)| {
                        let mut desc = *desc;
                        desc.Alignment = 0;
                        desc.Flags = D3D12_RESOURCE_FLAG_NONE;
                        Some((texture(&desc, OVER_REST)?, plane.1))
                    })
                    .collect::<Option<Vec<_>>>()
            })
            .collect::<Option<Vec<_>>>()? };
        let made = Arc::new(Pictures { compact_ui, compact_requested, proxy_ui, kept, generated, over, made_for: key, over_for });
        if let Some(old) = self.pictures.replace(made.clone()) {
            self.retire(Box::new(old));
        }
        Some(made)
    }
}

// Exact 2:1, SDR, shader-readable byte formats only. Never reinterpret
// sRGB or packed HDR. A non-blended draw preserves premultiplied alpha.
fn compact_desc(mut desc: D3D12_RESOURCE_DESC, view: DXGI_FORMAT) -> Option<D3D12_RESOURCE_DESC> {
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.Width != 3840 || desc.Height != 2160
        || desc.DepthOrArraySize != 1 || desc.MipLevels != 1 || desc.SampleDesc.Count != 1
        || desc.SampleDesc.Quality != 0 || desc.Flags.contains(D3D12_RESOURCE_FLAG_DENY_SHADER_RESOURCE)
        || !matches!((desc.Format, view),
            (DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM)
          | (DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM))
    { return None; }
    desc.Width = 1920;
    desc.Height = 1080;
    desc.Alignment = 0;
    desc.Format = view;
    desc.Layout = D3D12_TEXTURE_LAYOUT_UNKNOWN;
    desc.Flags = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
    Some(desc)
}

fn compact_overlay(host: &Host, list: &ID3D12GraphicsCommandList, target: &ID3D12Resource,
    source: &ID3D12Resource, view: DXGI_FORMAT) -> bool {
    // SAFETY: the title plane is bracketed for SRV access. The destination
    // stays live through the generation fence and both presentation lists.
    unsafe { list.ResourceBarrier(&[transition(target, OVER_REST, D3D12_RESOURCE_STATE_RENDER_TARGET)]); }
    let ok = crate::planes::record(host, list, target, [1920,1080], view, source, view, false, false);
    unsafe {
        list.OMSetRenderTargets(0, None, false, None);
        list.ResourceBarrier(&[transition(target, D3D12_RESOURCE_STATE_RENDER_TARGET, OVER_REST)]);
    }
    ok
}

#[cfg(test)]
pub(crate) mod overlay_checks;

/// Records the car's marks into `list` ([`crate::fgcar`]) and returns the
/// distortion field. A mask of another render size moves to `old`, to be kept
/// until the list has run.
fn car_field<'a>(
    car: &'a mut Option<crate::fgcar::mask::Mask>,
    old: &mut Option<crate::fgcar::mask::Mask>,
    list: &ID3D12GraphicsCommandList,
    inputs: &Inputs,
    reset: bool,
    shadow: bool,
) -> Option<&'a ID3D12Resource> {
    static SAID: AtomicBool = AtomicBool::new(false);
    let said = |why: &String| {
        if !SAID.swap(true, Relaxed) {
            tracing::warn!("FSR frame generation car fix: no car mask ({why})");
        }
    };
    if car.as_ref().is_some_and(|c| c.size() != inputs.render) {
        *old = car.take();
    }
    if car.is_none() {
        *car = crate::fgcar::mask::Mask::new(inputs.render).inspect_err(said).ok();
    }
    let from = crate::fgcar::mask::Inputs {
        depth: &inputs.copies.depth,
        vectors: &inputs.copies.vectors,
        render: inputs.render,
        vectors_size: inputs.vectors_size,
        vectors_scale: inputs.vectors_scale,
        depth_inverted: inputs.depth_inverted,
        reset,
        shadow,
        fov: inputs.fov,
    };
    car.as_mut()?.record(list, &from).inspect_err(said).ok()
}

/// Makes the feature `made` names (NGX's on `list`).
fn make_feature(list: &ID3D12GraphicsCommandList, made: Made) -> Option<Feature> {
    let _zone = larp_tracy::zone!("frame generation: make the feature");
    let (picture, render) = (made.picture, made.render);
    // (What the feature takes of the card is in no pool of the account:
    // the system's figures around its making say it.)
    let memory = |when| {
        if let Some(host) = crate::host::host() {
            host.log_video_memory(when);
        }
    };
    memory("right before the frame generation feature is made");
    let of = match made.generator {
        Generator::Dlss => make_ngx(list, picture, render).map(Of::Ngx),
        Generator::Mvfg => match crate::mvfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render) {
            Ok(context) => Some(Of::Mvfg(context)),
            Err(why) => {
                tracing::warn!(%why, "MVFG context unavailable");
                None
            }
        },
        Generator::Fsr => match crate::fsrfg::Context::make([picture.0, picture.1], DXGI_FORMAT(picture.2), render, made.flags, made.version) {
            Ok(context) => Some(Of::Fsr(context)),
            Err(why) => {
                tracing::error!(
                    picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                    render = format_args!("{}x{}", render[0], render[1]),
                    flags = format_args!("{:#x}", made.flags),
                    "FSR frame generation: {why}; the title's frames are presented as they are"
                );
                None
            }
        },
    };
    memory("right after the frame generation feature is made");
    let of = of?;
    FEATURES[made.generator.index()].fetch_add(1, Relaxed);
    match &of {
        Of::Ngx(_) => tracing::info!(
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            generated_each = generated_each(),
            "DLSS frame generation: feature made"
        ),
        Of::Mvfg(context) => {
            tracing::info!(?picture, ?render, memory_bytes = context.memory(), "MVFG context made");
        }
        Of::Fsr(context) => {
            *held(&FSR_RUNS) = Some(context.provider.clone());
            tracing::info!(
                picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
                render = format_args!("{}x{}", render[0], render[1]),
                flags = format_args!("{:#x}", made.flags),
                version = %context.provider,
                card_memory_mb = context.memory / (1 << 20),
                "FSR frame generation: context made"
            );
        }
    }
    Some(Feature { of, made_for: made })
}

/// Makes NGX's feature on `list` for pictures of `picture` and inputs of
/// `render`.
fn make_ngx(list: &ID3D12GraphicsCommandList, picture: (u32, u32, i32), render: [u32; 2]) -> Option<NgxFeature> {
    let ngx = crate::dlss::ngx()?;
    let _held = crate::dlss::lock();
    let mut params = std::ptr::null_mut();
    // SAFETY: the export; it writes the map's pointer.
    let result = unsafe { (ngx.allocate)(&mut params) };
    if !succeeded(result) || params.is_null() {
        tracing::error!(result = format_args!("{result:#x}"), "DLSS frame generation: no parameter map");
        return None;
    }
    let map = Map { params, layout: ngx.layout };
    map.set_u32(c"CreationNodeMask", 1);
    map.set_u32(c"VisibilityNodeMask", 1);
    map.set_u32(c"Width", picture.0);
    map.set_u32(c"Height", picture.1);
    map.set_u32(c"DLSSG.BackbufferFormat", picture.2 as u32);
    map.set_u32(c"DLSSG.InternalWidth", render[0]);
    map.set_u32(c"DLSSG.InternalHeight", render[1]);
    map.set_u32(c"DLSSG.DynamicResolution", 0);
    let mut handle = std::ptr::null_mut();
    // SAFETY: an open list of ours, a map of the core's and its out pointer.
    let result = unsafe { (ngx.create)(list.as_raw(), NGX_FEATURE_FRAME_GENERATION, params, &mut handle) };
    if !succeeded(result) || handle.is_null() {
        // SAFETY: a map from `allocate`.
        unsafe { (ngx.destroy)(params) };
        tracing::error!(
            result = format_args!("{result:#x}"),
            picture = format_args!("{}x{} format {}", picture.0, picture.1, picture.2),
            render = format_args!("{}x{}", render[0], render[1]),
            "DLSS frame generation: the feature could not be made; the title's frames are presented as they are"
        );
        return None;
    }
    Some(NgxFeature { handle: handle as usize, params: params as usize })
}

/// What one of NGX's evaluations is told, besides its index.
struct Evaluation<'a> {
    feature: &'a NgxFeature,
    pictures: &'a Pictures,
    inputs: &'a Inputs,
    view: &'a View,
    clip_to_earlier: [[f32; 4]; 4],
    earlier_to_clip: [[f32; 4]; 4],
    reset: bool,
    count: u32,
    /// The colour without the interface (`crate::hudless`), read as
    /// `DLSSG.HUDLess`; none: the input stays empty.
    hudless: Option<&'a ID3D12Resource>,
}

/// Evaluates NGX's generated frame `index` (from 1) on `list`; the result
/// code.
fn evaluate(list: &ID3D12GraphicsCommandList, e: &Evaluation, index: u32) -> u32 {
    let Some(ngx) = crate::dlss::ngx() else { return 0xBAD0_0000 };
    let map = Map { params: e.feature.params as *mut Params, layout: ngx.layout };
    let (inputs, view) = (e.inputs, e.view);
    let to_clip = single(&view.to_clip);
    let from_clip = single(&view.from_clip);
    let identity = single(&[[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [0.0, 0.0, 0.0, 1.0]]);
    let [right, up, forward, at] = view.axes();
    let (width, height) = (inputs.render[0].max(1) as f32, inputs.render[1].max(1) as f32);
    let scale = |v: f32| if v == 0.0 { 1.0 } else { v };
    let _held = crate::dlss::lock();
    map.set_resource(c"DLSSG.Backbuffer", e.pictures.kept.as_raw());
    map.set_resource(c"DLSSG.MVecs", inputs.copies.vectors.as_raw());
    map.set_resource(c"DLSSG.Depth", inputs.copies.depth.as_raw());
    map.set_resource(
        c"DLSSG.HUDLess",
        e.hudless.map_or(std::ptr::null_mut(), |t| t.as_raw() as *mut c_void),
    );
    map.set_resource(c"DLSSG.UI", std::ptr::null_mut());
    map.set_resource(c"DLSSG.UIAlpha", std::ptr::null_mut());
    map.set_resource(c"DLSSG.BidirectionalDistortionField", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputInterpolated", e.pictures.generated[index as usize - 1].as_raw());
    map.set_resource(c"DLSSG.OutputReal", std::ptr::null_mut());
    map.set_resource(c"DLSSG.OutputDisableInterpolation", std::ptr::null_mut());
    map.set_u32(c"DLSSG.MultiFrameCount", e.count);
    map.set_u32(c"DLSSG.MultiFrameIndex", index);
    map.set_pointer(c"DLSSG.CameraViewToClip", to_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToCameraView", from_clip.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToLensClip", identity.as_ptr().cast());
    map.set_pointer(c"DLSSG.ClipToPrevClip", e.clip_to_earlier.as_ptr().cast());
    map.set_pointer(c"DLSSG.PrevClipToClip", e.earlier_to_clip.as_ptr().cast());
    // The upscaler's jitter is in render pixels; in clip space as the title
    // gives it to its shaders: twice it, with y down, over the size.
    map.set_f32(c"DLSSG.JitterOffsetX", 2.0 * inputs.jitter[0] / width);
    map.set_f32(c"DLSSG.JitterOffsetY", -2.0 * inputs.jitter[1] / height);
    map.set_f32(c"DLSSG.MvecScaleX", scale(inputs.vectors_scale[0]));
    map.set_f32(c"DLSSG.MvecScaleY", scale(inputs.vectors_scale[1]));
    map.set_f32(c"DLSSG.CameraPinholeOffsetX", 0.0);
    map.set_f32(c"DLSSG.CameraPinholeOffsetY", 0.0);
    for (names, v) in [
        ([c"DLSSG.CameraPosX", c"DLSSG.CameraPosY", c"DLSSG.CameraPosZ"], at),
        ([c"DLSSG.CameraUpX", c"DLSSG.CameraUpY", c"DLSSG.CameraUpZ"], up),
        ([c"DLSSG.CameraRightX", c"DLSSG.CameraRightY", c"DLSSG.CameraRightZ"], right),
        ([c"DLSSG.CameraFwdX", c"DLSSG.CameraFwdY", c"DLSSG.CameraFwdZ"], forward),
    ] {
        for (name, value) in names.into_iter().zip(v) {
            map.set_f32(name, value);
        }
    }
    map.set_f32(c"DLSSG.CameraNear", view.near);
    map.set_f32(c"DLSSG.CameraFar", view.far);
    map.set_f32(c"DLSSG.CameraFOV", view.fov);
    map.set_f32(c"DLSSG.CameraAspectRatio", view.aspect);
    map.set_u32(c"DLSSG.ColorBuffersHDR", u32::from(e.pictures.made_for.2 == DXGI_FORMAT_R16G16B16A16_FLOAT.0));
    map.set_u32(c"DLSSG.DepthInverted", u32::from(inputs.depth_inverted));
    map.set_u32(c"DLSSG.CameraMotionIncluded", 1);
    map.set_u32(c"DLSSG.Reset", u32::from(e.reset && index == 1));
    map.set_u32(c"DLSSG.NotRenderingGameFrames", 0);
    map.set_u32(c"DLSSG.OrthoProjection", 0);
    map.set_u32(c"DLSSG.MvecDilated", 0);
    map.set_u32(c"DLSSG.MvecJittered", u32::from(inputs.vectors_jittered));
    map.set_u32(c"DLSSG.MenuDetectionEnabled", 0);
    // The title's textures may be larger than the part a frame uses.
    for (base, size, used) in [
        ([c"DLSSG.MVecsSubrectBaseX", c"DLSSG.MVecsSubrectBaseY"], [c"DLSSG.MVecsSubrectWidth", c"DLSSG.MVecsSubrectHeight"], inputs.vectors_size),
        ([c"DLSSG.DepthSubrectBaseX", c"DLSSG.DepthSubrectBaseY"], [c"DLSSG.DepthSubrectWidth", c"DLSSG.DepthSubrectHeight"], inputs.render),
    ] {
        map.set_u32(base[0], 0);
        map.set_u32(base[1], 0);
        map.set_u32(size[0], used[0]);
        map.set_u32(size[1], used[1]);
    }
    // SAFETY: an open list of ours, a live feature and its map; the
    // matrices the map points to live until the call returns.
    unsafe { (ngx.evaluate)(list.as_raw(), e.feature.handle as *const c_void, map.params, std::ptr::null()) }
}

/// A plane the title lays over its picture (a title texture's host copy)
/// and the format it is read in.
pub(crate) type Over<'a> = (&'a crate::resource::HostTexture, DXGI_FORMAT);

/// `generator` goes off at the title's next present ([`switch`]) and stays
/// off: what failed would fail again.
fn give_up(generator: Generator, why: std::fmt::Arguments) {
    if GAVE_UP[generator.index()].set(why.to_string()).is_ok() {
        let after = if ASKED_GENERATOR.load(Relaxed) == 0 {
            "the other generator takes over where it can"
        } else {
            "the title's frames are presented as they are"
        };
        tracing::error!("{} frame generation is off for the rest of the run: {why}; {after}", generator.name());
    }
}

/// Inputs gathered so far are let go: no present takes them.
pub(crate) fn forget_inputs() {
    held(&PENDING).clear();
    PENDING_ANY.store(false, Relaxed);
    *held(&SUBMITTED) = None;
    *held(&COPIES) = None;
}

/// Takes up `wanted`, the generator and count asked for, at this present
/// of the title's where they are not the ones in use (the module's comment
/// says what each change does); the count in use after.
fn switch(
    presenting: &mut Option<Presenting>,
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    window: ([u32; 2], DXGI_FORMAT),
    (generator, wanted): (Generator, u32),
) -> u32 {
    let current = generated_each();
    if wanted == current && (wanted == 0 || running() == Some(generator)) {
        return current;
    }
    if wanted == 0 {
        if let Some(p) = presenting.as_mut() {
            // The caller presents this frame; nothing of ours runs when all
            // of it is released (and [`present`] waits for a Present of ours
            // still under way).
            p.drop_waiting();
            // The pacer may be inside Present with SHOWING held. Do not acquire SHOWING
            // under PRESENTING. The caller collects after this lock is released; until then
            // both the SDK context and every referenced list stay alive, in one bounded slot.
            DRAIN_PENDING.store(true, std::sync::atomic::Ordering::Release);

        }
        OBSERVED.store(0, Relaxed);
        forget_inputs();
        GENERATED_EACH.store(0, Relaxed);
        RUNNING.store(0, Relaxed);
        tracing::info!("frame generation: off; the title's frames are presented as they are");
        return 0;
    }
    match presenting {
        Some(p) => {
            p.anew = true;
            p.earlier = None;
            p.failures = 0;
        }
        None => {
            // Of frames before it was on, and maybe of one long before.
            forget_inputs();
            let Some(made) = Presenting::new(host, swap_chain, window) else {
                give_up(generator, format_args!("no fence"));
                return 0;
            };
            *presenting = Some(made);
            static PACER: Once = Once::new();
            PACER.call_once(|| {
                PACING.store(true, Relaxed);
                let _ = std::thread::Builder::new().name("larp-frame-pacer".into()).spawn(pacer);
            });
        }
    }
    OBSERVED.store(0, Relaxed);
    GENERATED_EACH.store(wanted, Relaxed);
    RUNNING.store(generator.index() as u32 + 1, Relaxed);
    tracing::info!(
        generated_each = wanted,
        "{} frame generation: configured, up to {wanted} generated to each frame ({}x); output not yet confirmed",
        generator.name(),
        wanted + 1
    );
    wanted
}

/// The title presents `shown` (a title texture's host copy of `size`)
/// with the planes `over` it, in a window of `window`; `format` is the
/// swap chain's, which fits `shown`. True: its picture is shown by us,
/// after the frames generated before it. False: the caller presents it as
/// it always did (`plain`: it has to, the frame is read back at once), and
/// nothing of ours waits to be shown.
///
/// Pictures of ours are only queued here, for the pacer to show: the
/// title's present never waits for a Present of ours, except where it
/// returns false and a Present of ours is still under way.
pub(crate) fn present(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    facade: Option<crate::facade::Base>,
) -> bool {
    if queue_shown(host, swap_chain, shown, over, size, window, format, plain, facade) {
        return true;
    }
    if DRAIN_PENDING.load(std::sync::atomic::Ordering::Acquire) {
        // Disable the old SDK callback before the caller's native present. If the graphics
        // fence is delayed, ordinary presents continue while we keep and retry the old owner.
        collect_retired();
        return false;
    }
    // The caller presents this frame: nothing of ours waits to be shown,
    // so once a Present of ours under way has returned, none comes before
    // the caller's.
    if generated_each() != 0 || PACING.load(Relaxed) {
        let waited = Instant::now();
        drop(held(&SHOWING));
        note_wait(2, waited.elapsed());
        // The frame has no inputs to generate from (a menu, a loading screen): AMD's swap chain
        // would otherwise generate from the last ones, and lay their interface over it.
        if crate::fsrfg::proxy()
            && let Some(feature) = held(&PRESENTING).as_ref().and_then(|p| p.feature.clone())
            && let Of::Fsr(context) = &feature.of
        {
            context.pause();
        }
    }
    false
}

/// Whether the swap chain's buffers have the size of the title's picture
/// rather than of the largest plane: FSR frame generation is on and goes
/// through AMD's swap chain, whose buffers the generated frames must fill.
pub(crate) fn at_picture_size() -> bool {
    if !crate::fsrfg::proxy_asked() || crate::xefg::on() {
        return false;
    }
    let (generator, each) = wanted();
    generator == Generator::Fsr && each != 0
}

/// Under AMD's swap chain: waits (a tenth of a second at most) until the
/// title's last picture has been presented. What is given to AMD's runtime
/// for a frame counts for the next Present, which must be that frame's.
fn last_is_presented() {
    let until = Instant::now() + Duration::from_millis(100);
    while held(&PRESENTING).as_ref().is_some_and(|p| !p.waiting.is_empty()) && Instant::now() < until {
        std::thread::sleep(Duration::from_micros(100));
    }
    // Taken off the waiting ones under this lock, which is held until its Present has returned.
    drop(held(&SHOWING));
}

/// Whether the pacer was started (and may still be showing a picture).
static PACING: AtomicBool = AtomicBool::new(false);

#[allow(clippy::too_many_arguments)]
fn queue_shown(
    host: &Host,
    swap_chain: &IDXGISwapChain3,
    shown: &crate::resource::HostTexture,
    over: &[Over],
    size: [u32; 2],
    window: [u32; 2],
    format: DXGI_FORMAT,
    plain: bool,
    facade: Option<crate::facade::Base>,
) -> bool {
    // The frame's colour without the interface: this present's texture joins the
    // ring of textures the title presents, and the first copy submitted for it
    // since its last present, if any, is it (`crate::hudless`). Consumed
    // here whether or not this frame is generated: a copy of an earlier
    // frame's composite is never taken for a later one's.
    if trace_enabled() { BASE_REQUESTS.fetch_add(1, Relaxed); }
    let hudless = crate::hudless::presented(&shown.texture);
    if DRAIN_PENDING.load(std::sync::atomic::Ordering::Acquire) && !collect_retired() { return false; }
    // Held with what frame generation's list keeps, until it has run: the
    // ring does not write a later copy into the texture before (larpcity #4335).
    let hudless_lease = hudless.as_ref().and_then(crate::hudless::lease);
    if crate::xefg::presents() {
        // Intel's swap chain generates (`crate::xefg`): one generator at a time.
        return false;
    }
    let target = wanted();
    if target.1 == 0 && generated_each() == 0 {
        // Off, and nothing of ours is left.
        return false;
    }
    let waited = Instant::now();
    if target.0 == Generator::Fsr && crate::fsrfg::proxy() {
        last_is_presented();
    }
    let mut presenting = held(&PRESENTING);
    // An earlier frame's Kept is a reference to pictures.kept, not a
    // snapshot. Queue its read before the next write on the same GPU
    // queue. The pacer still owns Present. Never take SHOWING here.
    if let Some(p) = presenting.as_mut()
        && (p.native_pair || p.multi_gap.is_some()) && !p.waiting.is_empty()
    {
        let (real, expired) = expedite(&mut p.waiting, Instant::now());
        DROPPED.fetch_add(expired as u64, Relaxed);
        if real {
            EXPEDITED.fetch_add(1,Relaxed);
            p.handoff = true;
            WAITING.notify_one();
            // The condvar releases PRESENTING. Wait for recording only,
            // never the Present call. No unbounded queue on a missed wake.
            let (mut slot, _) = SLOT_READY.wait_timeout_while(
                presenting, Duration::from_millis(2),
                |s| s.as_ref().is_some_and(|p| p.handoff && !p.waiting.is_empty())
            ).unwrap_or_else(|e| e.into_inner());
            if let Some(p) = slot.as_mut() {
                p.handoff = false;
                if !p.waiting.is_empty() {
                    EXPIRED_REAL.fetch_add(p.waiting.len() as u64,Relaxed);
                    p.waiting.clear();
                }
            }
            presenting = slot;
        }
    }
    note_wait(2, waited.elapsed());
    let _zone = larp_tracy::zone!("frame generation: present");
    let each = switch(&mut presenting, host, swap_chain, (window, format), target);
    if each == 0 {
        return false;
    }
    let generator = target.0;
    let Some(p) = presenting.as_mut() else { return false };
    if p.swap_chain != *swap_chain {
        p.swap_chain = swap_chain.clone();
    }
    // What still waits is shown in the window as it was when it was made.
    p.catch_up();
    p.pair_reference = false;
    p.facade = facade;
    p.native_pair = generator == Generator::Fsr && each == 1 && !crate::fsrfg::proxy();
    p.multi_gap = None;
    static PAIR_ID: AtomicU64 = AtomicU64::new(0);
    p.trace_pair = (p.native_pair && crate::fsr::trace_frames()).then(|| {
        (PAIR_ID.fetch_add(1, Relaxed) + 1, crate::frame::current())
    });
    p.window = (window, format);
    TITLE_FRAMES.fetch_add(1, Relaxed);
    let now = Instant::now();
    let previous_step = p.step;
    if let Some(last) = p.last.replace(now) {
        p.step = now.duration_since(last);
        p.interval = if p.native_pair || generator == Generator::Mvfg {
            pace::estimate(p.interval, p.step)
        } else {
            let step = p.step.clamp(Duration::from_millis(4), Duration::from_millis(100));
            (p.interval + step) / 2
        };
    }
    let inputs = held(&SUBMITTED).take();
    // Why this frame is presented as it is, if it is.
    let aside = |p: &mut Presenting, counter: &AtomicU64| {
        counter.fetch_add(1, Relaxed);
        OBSERVED.store(0, Relaxed);
        p.anew = true;
        p.earlier = None;
        // The caller presents this frame, after nothing of ours.
        p.drop_waiting();
        false
    };
    if plain {
        return aside(p, &STEPPED_ASIDE);
    }
    let Some(inputs) = inputs else { return aside(p, &NO_INPUTS) };
    if generator == Generator::Mvfg {
        let dimensions_fit = [inputs.render, inputs.vectors_size].into_iter().zip(inputs.copies.made_for)
            .all(|(size, (width, height, _))| {
                !size.contains(&0) && u64::from(size[0]) <= width && size[1] <= height
            });
        if !dimensions_fit || !inputs.vectors_scale.iter().all(|scale| scale.is_finite()) {
            return aside(p, &NO_INPUTS);
        }
    }
    let Some(view) = inputs.camera.as_ref().and_then(|camera| View::of(camera, &inputs)) else {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(
                camera = ?inputs.camera,
                planes = ?inputs.planes,
                fov = inputs.fov,
                "frame generation: the title's viewport record is not the camera of its upscaler dispatch (no \
                 record, axes not of length one and at right angles, or other planes or field of view); such frames \
                 are presented as they are (said once; counted)"
            );
        }
        return aside(p, &NO_CAMERA);
    };
    {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::debug!(
                camera = ?inputs.camera,
                render = format_args!("{}x{}", inputs.render[0], inputs.render[1]),
                motion_vectors = format_args!("{}x{} scale {} {}", inputs.vectors_size[0], inputs.vectors_size[1], inputs.vectors_scale[0], inputs.vectors_scale[1]),
                jitter = format_args!("{} {}", inputs.jitter[0], inputs.jitter[1]),
                depth_inverted = inputs.depth_inverted,
                picture = format_args!("{}x{} format {}", size[0], size[1], format.0),
                window = format_args!("{}x{}", window[0], window[1]),
                planes_over = over.len(),
                "frame generation: the first frame with inputs"
            );
        }
    }
    let failed = &FAILED[generator.index()];
    let picture = (size[0], size[1], format.0);
    let wanted = Made {
        generator,
        picture,
        render: if generator == Generator::Mvfg { inputs.vectors_size } else { inputs.render },
        flags: match generator {
            Generator::Dlss | Generator::Mvfg => 0,
            Generator::Fsr => {
                crate::fsrfg::flags(inputs.depth_inverted, inputs.vectors_jittered, inputs.vectors_at_output, format)
            }
        },
        version: match generator {
            Generator::Dlss | Generator::Mvfg => None,
            Generator::Fsr => fsr_version_wanted(),
        },
    };
    if p.refused == Some(wanted) {
        return aside(p, failed);
    }
    let Some(pictures) = p.pictures_for(host, size, format, each as usize, over) else {
        give_up(generator, format_args!("no textures for the generated frames"));
        return aside(p, failed);
    };
    let prime = (p.native_pair || generator == Generator::Mvfg)
        && (inputs.reset || p.anew || p.earlier.is_none() || pace::interrupted(p.step));
    let reset = prime || p.anew || inputs.reset || p.earlier.is_none();
    let earlier = if prime { view } else { p.earlier.unwrap_or(view) };
    let mut feature = p.feature.clone().filter(|f| f.made_for == wanted);
    // AMD's swap chain is off the context that goes before the next one is configured onto it:
    // when the old one is let go it must not switch the new one off.
    if feature.is_none()
        && let Some(old) = &p.feature
        && let Of::Fsr(context) = &old.of
    {
        context.pause();
    }
    let mut made = None;
    // Why the generation failed, if it did.
    let mut failure: Option<String> = None;
    let swap_chain = p.swap_chain.as_raw();
    let frame_ms = p.step.as_secs_f32() * 1000.0;
    // The colour without the interface is only wanted where the interface is no
    // plane of the present ([`crate::hudless`]).
    let hudless = if over.is_empty() { hudless } else { None };
    p.turn = (p.turn + 1) % pictures.over.len();
    let ours_over = &pictures.over[p.turn];
    let mut overlay_ok = true;
    let mut car = p.car.take();
    let mut car_old = None;
    let mut replaced_mvfg_history = None;
    let mut skip_mvfg = false;
    let mut facade_reads = smallvec::SmallVec::<[crate::facade::Read; 3]>::new();
    let ran = p.run(host, STAMP_GENERATE, |list| {
        if feature.is_none() {
            made = Some(make_feature(list, wanted).map(Arc::new));
            feature = made.clone().flatten();
        }
        // SAFETY: an open list of ours; the title's textures, read where
        // the layouts they have hold a copy's read or bracketed to where
        // one does (`crate::barriers::bracket`); our pictures and copies in
        // their states of rest, which they are left in.
        unsafe {
            let (mut read, mut unread) = crate::barriers::bracket(shown, crate::barriers::ACCESS_COPY_SOURCE);
            for plane in over {
                let access = if pictures.compact_ui { crate::barriers::ACCESS_SHADER_RESOURCE }
                    else { crate::barriers::ACCESS_COPY_SOURCE };
                let (there, from) = crate::barriers::bracket(plane.0, access);
                read.extend(there);
                unread.extend(from);
            }
            crate::barriers::record_textures(list, &read);
            list.ResourceBarrier(&[transition(&pictures.kept, PICTURE_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
            list.CopyResource(&pictures.kept, &shown.texture);
            if let Some(base) = facade {
                // The exact title color given to the generator, at the end
                // of the title's postprocessing and before runner/SDK FG.
                // This copy has the same pixels as the first FG input; label
                // it as such rather than making two identical copies.
                let tag = base.tag("post-title-before-fg");
                if let Some(read) = crate::facade::legacy(&host.device, list, &pictures.kept,
                    D3D12_RESOURCE_STATE_COPY_DEST, tag, size)
                { facade_reads.push(read); }
            }
            for ((ours, viewed), plane) in ours_over.iter().zip(over) {
                if pictures.compact_ui {
                    overlay_ok = compact_overlay(host, list, ours, &plane.0.texture, *viewed);
                } else {
                    list.ResourceBarrier(&[transition(ours, OVER_REST, D3D12_RESOURCE_STATE_COPY_DEST)]);
                    list.CopyResource(ours, &plane.0.texture);
                    list.ResourceBarrier(&[transition(ours, D3D12_RESOURCE_STATE_COPY_DEST, OVER_REST)]);
                }
            }
            crate::barriers::record_textures(list, &unread);
            list.ResourceBarrier(&[transition(
                &pictures.kept,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
            )]);
            if let Some(feature) = &feature {
                let to_write: smallvec::SmallVec<[_; 5]> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, PICTURE_REST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS))
                    .collect();
                list.ResourceBarrier(&to_write);
                // The colour without the interface, read by the evaluation
                // (ours, a copy's destination at rest).
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                    )]);
                }
                match &feature.of {
                    Of::Mvfg(context) => {
                        if !over.is_empty() || hudless.is_some() {
                            let frame = crate::mvfg::Frame {
                                depth: &inputs.copies.depth,
                                vectors: &inputs.copies.vectors,
                                picture: hudless.as_ref().unwrap_or(&pictures.kept),
                                outputs: &pictures.generated,
                                size,
                                format,
                                render: inputs.vectors_size,
                                depth_size: inputs.render,
                                vectors_scale: inputs.vectors_scale,
                                planes: inputs.planes,
                                depth_inverted: inputs.depth_inverted,
                                reset,
                            };
                            match context.generate(list, &frame) {
                                Ok(old) => replaced_mvfg_history = old,
                                Err(why) => failure = Some(why),
                            }
                            if failure.is_none() && !prime {
                                if let Some(bare) = &hudless {
                                    failure = crate::mvfg::interface(
                                        list, &pictures.kept, bare, &pictures.generated, size, format,
                                    ).err();
                                }
                            }
                        } else {
                            // Without a separate UI plane or current HUD-less input,
                            // showing the title's own picture preserves its interface.
                            skip_mvfg = true;
                        }
                    }
                    Of::Ngx(ngx) => {
                        if let Some(base) = facade {
                            base.tag("after-fg-raw").missing("not-native-fsr");
                            base.tag("present-output").missing("not-native-fsr");
                        }
                        let evaluation = Evaluation {
                            feature: ngx,
                            pictures: &pictures,
                            inputs: &inputs,
                            view: &view,
                            clip_to_earlier: single(&view.clip_to_clip_of(&earlier)),
                            earlier_to_clip: single(&earlier.clip_to_clip_of(&view)),
                            reset,
                            count: each,
                            hudless: hudless.as_ref(),
                        };
                        for index in 1..=each {
                            let result = evaluate(list, &evaluation, index);
                            if !succeeded(result) {
                                failure = Some(format!("an evaluation returned {result:#x}"));
                                break;
                            }
                        }
                    }
                    Of::Fsr(context) => {
                        let distortion = if context.patched.disocclusion {
                            // AMD's interpolation pass would misread the shadow's mark.
                            let shadow = context.patched.interpolation && crate::fgcar::shadow_on();
                            car_field(&mut car, &mut car_old, list, &inputs, reset, shadow)
                        } else {
                            None
                        };
                        let [right, up, forward, position] = view.axes();
                        let frame = crate::fsrfg::Frame {
                            swap_chain,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            picture: &pictures.kept,
                            output: &pictures.generated[0],
                            size,
                            format,
                            render: inputs.render,
                            jitter: inputs.jitter,
                            vectors_scale: inputs.vectors_scale,
                            planes: inputs.planes,
                            fov: inputs.fov,
                            frame_ms,
                            reset,
                            position,
                            up,
                            right,
                            forward,
                            hudless: hudless.as_ref(),
                            distortion,
                        };
                        if let Some(base) = facade && let Some(hudless) = hudless.as_ref() {
                            if let Some(read) = crate::facade::legacy(&host.device, list, hudless,
                                D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, base.tag("before-fg-hudless"), size)
                            { facade_reads.push(read); }
                        }
                        failure = context.generate(list, &frame).err();
                        if let Some(base) = facade {
                            let proxy = crate::fsrfg::proxy();
                            base.generation(context.last(), if proxy { "amd-proxy" } else { "native-fsr" },
                                reset, prime, failure.is_none(), hudless.is_some());
                            let tag = base.tag("after-fg-raw").synthetic();
                            if proxy {
                                tag.missing("proxy-owns-output-and-fence");
                                base.tag("present-output").missing("proxy-owns-output-and-fence");
                            } else if prime || failure.is_some() {
                                tag.missing(if prime { "history-reset-real-only" } else { "generation-failed" });
                            } else if let Some(read) = crate::facade::legacy(&host.device, list, &pictures.generated[0],
                                D3D12_RESOURCE_STATE_UNORDERED_ACCESS, tag, size)
                            { facade_reads.push(read); }
                        }
                        let mut values = [0.0; 21];
                        let reset = f32::from(u8::from(reset));
                        let parts: [&[f32]; 8] = [
                            &inputs.jitter,
                            &inputs.vectors_scale,
                            &inputs.planes,
                            &[inputs.fov, frame_ms, reset],
                            &position,
                            &up,
                            &right,
                            &forward,
                        ];
                        for (to, from) in values.iter_mut().zip(parts.into_iter().flatten()) {
                            *to = *from;
                        }
                        let given = crate::fgrecord::Given {
                            picture: &pictures.kept,
                            depth: &inputs.copies.depth,
                            vectors: &inputs.copies.vectors,
                            size,
                            render: inputs.render,
                            vectors_size: inputs.vectors_size,
                            values,
                        };
                        crate::fgrecord::take(host, list, &given);
                    }
                }
                let to_show: smallvec::SmallVec<[_; 5]> = pictures
                    .generated
                    .iter()
                    .map(|g| transition(g, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, PICTURE_REST))
                    .collect();
                list.ResourceBarrier(&to_show);
                if let Some(hudless) = &hudless {
                    list.ResourceBarrier(&[transition(
                        hudless,
                        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                    )]);
                }
            }
            list.ResourceBarrier(&[transition(&pictures.kept, D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, PICTURE_REST)]);
        }
    });
    for read in facade_reads {
        if ran { read.submitted(&p.fence, p.sent); }
        else { read.unconfirmed(); }
    }
    if ran {
        crate::fgrecord::ran(&p.fence, p.sent);
    }
    // What the list names, until it has run.
    p.retire(Box::new((pictures.clone(), inputs.copies.clone(), feature.clone(), hudless.clone(), hudless_lease.clone())));
    if let Some(old) = replaced_mvfg_history {
        p.retire(Box::new(old));
    }
    // Under AMD's swap chain the colour without the interface is read after this list, when the
    // swap chain generates at its own present (`crate::fsrfg`'s configuration says so): its lease
    // is held a frame longer, and let go with the next frame's list.
    if generator == Generator::Fsr && crate::fsrfg::proxy() {
        static HELD_OVER: Mutex<Option<Arc<()>>> = Mutex::new(None);
        let earlier = std::mem::replace(&mut *HELD_OVER.lock().unwrap_or_else(|e| e.into_inner()), hudless_lease.clone());
        p.retire(Box::new(earlier));
    }
    // The car's marks stay for the next frame; a mask of another size goes with this list.
    p.car = car;
    p.retire(Box::new(car_old));
    match made {
        Some(Some(new)) => {
            if let Some(old) = p.feature.replace(new) {
                p.retire(Box::new(old));
            }
        }
        Some(None) => p.refused = Some(wanted),
        None => {}
    }
    if !overlay_ok {
        // No stale UI on a failed recording: let the ordinary presenter
        // use the original planes. All submitted resources remain retired.
        give_up(generator, format_args!("could not prepare SDR overlay"));
        return aside(p, failed);
    }
    if !ran {
        // Nothing of ours ran: the caller's copy shows the frame.
        give_up(generator, format_args!("a list of ours did not run"));
        return aside(p, failed);
    }
    if feature.is_none() || failure.is_some() || skip_mvfg {
        OBSERVED.store(0, Relaxed);
        failed.fetch_add(1, Relaxed);
        if let Some(why) = failure {
            static SAID: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
            if !SAID[generator.index()].swap(true, Relaxed) {
                tracing::error!(
                    "{} frame generation: {why}; the frame is presented as it is (said once; counted)",
                    generator.name()
                );
            }
            p.failures += 1;
            if p.failures >= FAILURES_TO_GIVE_UP {
                give_up(generator, format_args!("{FAILURES_TO_GIVE_UP} generations failed in a row, the last: {why}"));
            }
        }
        // The title's picture is in ours: shown from there, once.
        p.anew = true;
        p.earlier = None;
        p.waiting.push_back((Instant::now(), Shown::Kept));
        drop(presenting);
        WAITING.notify_one();
        return true;
    }
    p.pair_reference = p.native_pair && !reset;
    p.failures = 0;
    p.anew = false;
    p.earlier = Some(view);
    RESETS.fetch_add(u64::from(reset), Relaxed);
    if generator != Generator::Mvfg || !prime {
        GENERATED[generator.index()].fetch_add(u64::from(each), Relaxed);
    }
    // Under AMD's swap chain (`crate::fsrfg::proxy`) FSR's frame is
    // generated and shown by it, paced by its own thread: the title's own
    // picture is presented at once (by the pacer, which alone presents) and
    // nothing else waits for it.
    // After a gap FSR still gets a real frame to seed its history, but
    // interpolation across the discontinuity is not valid for display.
    if prime && p.native_pair { RESET_PAIR.fetch_add(1, Relaxed); }
    if prime || (generator == Generator::Fsr && crate::fsrfg::proxy()) {
        p.waiting.push_back((Instant::now(), Shown::Kept));
        drop(presenting);
        WAITING.notify_one();
        return true;
    }
    // The first generated frame now; the others and the title's own at
    // even steps of its frame time.
    let interval = if generator == Generator::Mvfg {
        pace::multi_interval(p.interval, p.step, previous_step)
    } else {
        p.interval
    };
    let step = if p.native_pair { pace::split(interval, p.step) } else { interval / (each + 1) };
    let real_at = if generator == Generator::Mvfg {
        static SHORT_TAIL: OnceLock<bool> = OnceLock::new();
        let tail = *SHORT_TAIL.get_or_init(|| std::env::var("LARP_MVFG_SHORT_TAIL").as_deref() == Ok("1"));
        let spacing = pace::multi_spacing(interval, each, tail);
        p.multi_gap = Some(spacing);
        now + pace::multi_real_offset(step, each, spacing)
    } else {
        now + step * each
    };
    // Use the time at which the real frame arrived. CPU preparation can
    // consume an early slot; it must not shift the whole group later.
    for k in 0..each {
        p.waiting.push_back((now + step * k, Shown::Generated(k as usize)));
    }
    p.waiting.push_back((real_at, Shown::Kept));
    drop(presenting);
    WAITING.notify_one();
    true
}

/// The swap chain's buffers are about to be made again: nothing of ours
/// waits to be shown, and no list of ours that names a buffer still runs.
pub(crate) fn before_resize() -> bool {
    if DRAIN_PENDING.load(std::sync::atomic::Ordering::Acquire) && !collect_retired() { return false; }
    let _showing = held(&SHOWING);
    let mut presenting = held(&PRESENTING);
    let Some(p) = presenting.as_mut() else { return true };
    p.drop_waiting();
    p.anew = true;
    p.earlier = None;
    p.wait()
}

/// The times between the pictures frame generation puts on the screen
/// (generated and the title's own, each where its Present returned), logged
/// every 5 s while it runs: how evenly they reach the screen, which the
/// title's own present times do not say. With them, of the title's frames
/// its own picture shown late (the next one was there) and the generated
/// pictures let go.
fn shown_pacing() {
    struct Shown {
        last: Option<Instant>,
        logged: Instant,
        intervals: Vec<u32>,
    }
    static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);
    static LATE_LOGGED: AtomicU64 = AtomicU64::new(0);
    static DROPPED_LOGGED: AtomicU64 = AtomicU64::new(0);
    let now = Instant::now();
    let mut held = held(&SHOWN);
    let s = held.get_or_insert_with(|| Shown { last: None, logged: now, intervals: Vec::new() });
    if let Some(last) = s.last.replace(now) {
        let us = now.duration_since(last).as_micros().min(u128::from(u32::MAX)) as u32;
        // A pause (a menu, a loading screen): not a step between pictures.
        if us < 250_000 {
            s.intervals.push(us);
        }
    }
    if now.duration_since(s.logged) < Duration::from_secs(5) {
        return;
    }
    let seconds = now.duration_since(s.logged).as_secs_f64();
    s.logged = now;
    let mut times = std::mem::take(&mut s.intervals);
    drop(held);
    if times.len() < 2 {
        return;
    }
    times.sort_unstable();
    let at = |share: f64| f64::from(times[((times.len() - 1) as f64 * share).round() as usize]) / 1e3;
    let under = |ms: u32| times.iter().filter(|&&t| t < ms * 1000).count();
    let over = |ms: u32| times.iter().filter(|&&t| t > ms * 1000).count();
    let late = LATE.load(Relaxed);
    let dropped = DROPPED.load(Relaxed);
    // The counts since the last line. [`line`] takes the same counters back to 0 every five
    // seconds, so a count below the one logged last was taken in between: all of it is new
    // (before, the difference wrapped to 18446744073709551608 and the like, issue 628).
    let since = |now: u64, logged: &AtomicU64| {
        let before = logged.swap(now, Relaxed);
        if now >= before { now - before } else { now }
    };
    tracing::info!(
        "frame generation: pictures shown {:.1} a second; between them shortest {:.1} ms, median {:.1}, 95th \
         percentile {:.1}, longest {:.1}; {} of {} under 8 ms, {} over 25 ms; {} of the title's own shown late, {} \
         generated let go",
        times.len() as f64 / seconds,
        at(0.0),
        at(0.5),
        at(0.95),
        at(1.0),
        under(8),
        times.len(),
        over(25),
        since(late, &LATE_LOGGED),
        since(dropped, &DROPPED_LOGGED),
    );
}

/// Presents a picture of ours on `swap_chain`, under [`SHOWING`] and not
/// under [`PRESENTING`].
fn present_on(swap_chain: &IDXGISwapChain3, generated_by: Option<Generator>, trace: bool)
    -> Option<(i32, Instant, Option<i64>)> {
    let _zone = larp_tracy::zone!("frame generation: swap chain Present");
    let started = Instant::now();
    #[cfg(windows)]
    crate::antilag::before_present(swap_chain);
    // SAFETY: our swap chain, whose current buffer a list on the queue writes.
    let hr = unsafe { swap_chain.Present(0, crate::host::present_flags()) };
    let returned = trace.then(|| {
        let at = Instant::now();
        let mut tick = 0i64;
        // SAFETY: QueryPerformanceCounter writes one i64 to our local.
        let ok = unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut tick) } != 0;
        (hr.0, at, ok.then_some(tick))
    });
    crate::host::presented(hr);
    if hr.0 == 0 && let Some(generator) = generated_by {
        note_output(generator);
        // Accepted generated presents are already part of ordinary output. This
        // counter supplies activity evidence only; it is never added to FPS.
        if crate::overlay::perf::counting() { crate::overlay::perf::native_generated(); }
        if generator == Generator::Mvfg && trace_enabled() {
            MVFG_ACCEPTED.fetch_add(1, Relaxed);
        }
    }
    note_wait(0, started.elapsed());
    PRESENTED.fetch_add(1, Relaxed);
    if tracing::enabled!(tracing::Level::INFO) {
        shown_pacing();
    }
    returned
}

/// The thread that shows the pictures that wait, each at its time.
fn pacer() {
    crate::host::frame_thread();
    let Some(host) = crate::host::host() else { return };
    let mut presenting = held(&PRESENTING);
    let mut previous = None;
    let mut history = pace::PairHistory::default();
    loop {
        let due = presenting.as_ref().and_then(|p| next_due(p, previous));
        presenting = match due {
            None => WAITING.wait(presenting).unwrap_or_else(|e| e.into_inner()),
            Some(at) => {
                let now = Instant::now();
                if at > now {
                    WAITING.wait_timeout(presenting, at - now).unwrap_or_else(|e| e.into_inner()).0
                } else {
                    // [`SHOWING`] first; what waits may have been let go
                    // meanwhile.
                    drop(presenting);
                    let showing = held(&SHOWING);
                    let mut presenting = held(&PRESENTING);
                    let chain = presenting.as_mut().and_then(|p| {
                        let now = Instant::now();
                        if next_due(p, previous)? > now { return None; }
                        // A stalled graphics queue can make both overdue.
                        // Send the real picture alone instead of a burst.
                        if p.native_pair && matches!(p.waiting.front(), Some((_, Shown::Generated(_))))
                            && matches!(p.waiting.get(1), Some((at, Shown::Kept)) if pace::too_late(now, *at, p.interval))
                        {
                            p.waiting.pop_front();
                            EXPIRED_SYNTH.fetch_add(1, Relaxed);
                            DROPPED.fetch_add(1, Relaxed);
                        }
                        if let Some(&(planned, shown)) = p.waiting.front()
                            && let Some((gap, real_at)) = multi_deadline(p, shown)
                            && pace::multi_due(planned, now, previous, real_at, gap).is_none()
                        {
                            // Late wakes cannot leave time for any later synthetic picture.
                            while matches!(p.waiting.front(), Some((_, Shown::Generated(_)))) {
                                p.waiting.pop_front();
                                DROPPED.fetch_add(1, Relaxed);
                            }
                            if real_at > now {
                                return None;
                            }
                        }
                        while let Some(&(planned, shown @ Shown::Generated(_))) = p.waiting.front()
                            && let Some(&(next, Shown::Generated(_))) = p.waiting.get(1)
                            && let Some((gap, real_at)) = multi_deadline(p, shown)
                            && pace::multi_rephase(planned, next, now, previous, real_at, gap)
                        {
                            p.waiting.pop_front();
                            DROPPED.fetch_add(1, Relaxed);
                            if trace_enabled() {
                                MVFG_SUPERSEDED.fetch_add(1, Relaxed);
                            }
                        }
                        if trace_enabled()
                            && let Some(&(_, shown)) = p.waiting.front()
                            && let Some((spacing, real_at)) = multi_deadline(p, shown)
                            && real_at.saturating_duration_since(now) < spacing.before_synthetic
                        {
                            MVFG_SHORT_TAIL.fetch_add(1, Relaxed);
                        }
                        let (planned, shown) = p.waiting.pop_front()?;
                        let trace = p.trace_pair.map(|(id, frame)| {
                            (id, frame, planned, shown != Shown::Kept, p.waiting.len(), p.handoff, p.pair_reference)
                        });
                        let _zone = larp_tracy::zone!("frame generation: show a waiting picture");
                        let g = if matches!(shown, Shown::Generated(_)) { running() } else { None };
                        let tag = p.facade.filter(|_| p.native_pair)
                            .map(|b| b.output(shown != Shown::Kept));
                        let chain = p.show(host, shown, tag);
                        if chain.is_none() && let Some(tag) = tag { tag.missing("present-recording-failed"); }
                        if chain.is_none() && let Some((id, frame, _, synthetic, ..)) = trace {
                            history = pace::PairHistory::default();
                            tracing::warn!(id, frame, synthetic, "round3.6 native pair recording failed");
                        }
                        chain.map(|chain| (chain, g, trace, tag))
                    });
                    if presenting.as_ref().is_some_and(|p| p.handoff && p.waiting.is_empty()) {
                        SLOT_READY.notify_one();
                    }
                    drop(presenting);
                    let result = chain.map(|(chain, g, trace, tag)| {
                        let outcome = present_on(&chain, g, trace.is_some() || tag.is_some());
                        if let (Some(tag), Some((hr, _, _))) = (tag, outcome) { tag.presented(hr); }
                        previous = Some(Instant::now());
                        (trace, outcome)
                    });
                    drop(showing);
                    if let Some((Some((id, frame, planned, synthetic, remaining, urgent, paired)), Some((hr, at, qpc)))) = result {
                        let gaps = history.observe(id, synthetic, at, hr == 0)
                            .map(|(a, b)| (a.as_micros() as u64, b.as_micros() as u64, a.abs_diff(b).as_micros() as u64));
                        tracing::info!(id, frame, synthetic, hr, ?qpc, remaining, urgent, paired,
                            after_plan_us = at.saturating_duration_since(planned).as_micros() as u64,
                            gaps_us = ?gaps, "round3.6 native pair DXGI return (R-G, G-R, absolute skew)");
                    } else if result.is_some() {
                        history = pace::PairHistory::default();
                    }
                    held(&PRESENTING)
                }
            }
        };
    }
}

/// The release builds' line, every five seconds while frame generation is on
/// or was in the stretch: the title's frames and the pictures of ours
/// presented, generated, let go and shown late, per second, and how long the
/// presents of ours and the title's wait for the presenting side took.
/// (Diagnostics builds have [`report`], which takes the same counters.)
pub(crate) fn line() {
    trace_line();
    #[cfg(not(feature = "diagnostics"))]
    {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = held(&LAST);
        let now = Instant::now();
        let Some(since) = *last else {
            *last = Some(now);
            return;
        };
        let seconds = now.duration_since(since).as_secs_f64();
        if seconds < 5.0 {
            return;
        }
        *last = Some(now);
        drop(last);
        let take = |v: &AtomicU64| v.swap(0, Relaxed);
        let title = take(&TITLE_FRAMES);
        if title != 0 && running() == Some(Generator::Fsr) {
            tracing::info!(expedited = take(&EXPEDITED), expired_real = take(&EXPIRED_REAL),
                missed_synthetic = take(&EXPIRED_SYNTH), reset_real_only = take(&RESET_PAIR), "round3.3 native FSR pacing");
        }
        let presented = take(&PRESENTED);
        let generated: u64 = GENERATED.iter().map(take).sum();
        let (dropped, late) = (take(&DROPPED), take(&LATE));
        let aside = take(&NO_INPUTS) + take(&NO_CAMERA) + take(&STEPPED_ASIDE) + FAILED.iter().map(take).sum::<u64>();
        let waits: [u64; 4] = std::array::from_fn(|i| take(&WAITS_US[i]));
        let stamped: [[u64; 3]; 2] = std::array::from_fn(|k| std::array::from_fn(|i| take(&STAMPED[k][i])));
        if generated_each() == 0 && title == 0 {
            return;
        }
        let per_second = |v: u64| v as f64 / seconds;
        let mean_ms = |total: u64, n: u64| if n == 0 { 0.0 } else { total as f64 / n as f64 / 1000.0 };
        tracing::info!(
            "frame generation {}: per second {:.1} of the title's frames, {:.1} presented by it ({:.1} generated), {:.1} generated let go, {:.1} title frames shown late, {:.1} presented as they are; our Present {:.2} ms mean, {:.1} ms longest; the title's present waited for ours {:.2} ms mean, {:.1} ms longest",
            match (running(), generated_each()) {
                (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
                _ => "off".to_owned(),
            },
            per_second(title),
            per_second(presented),
            per_second(generated),
            per_second(dropped),
            per_second(late),
            per_second(aside),
            mean_ms(waits[0], presented),
            waits[1] as f64 / 1000.0,
            mean_ms(waits[2], title),
            waits[3] as f64 / 1000.0,
        );
        tracing::info!(
            "frame generation on the card: our generating lists {:.2} ms mean, {:.1} ms longest ({} measured); our lists putting a picture into the swap chain's buffer {:.2} ms mean, {:.1} ms longest ({} measured)",
            mean_ms(stamped[0][1], stamped[0][0]),
            stamped[0][2] as f64 / 1000.0,
            stamped[0][0],
            mean_ms(stamped[1][1], stamped[1][0]),
            stamped[1][2] as f64 / 1000.0,
            stamped[1][0],
        );
    }
}

/// The report's line (diagnostics builds): what was counted since the last;
/// none for a stretch it was off all through.
#[cfg(feature = "diagnostics")]
pub(crate) fn report(frames: f64) {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let seconds = held(&LAST).replace(Instant::now()).map_or(0.0, |last| last.elapsed().as_secs_f64());
    if generated_each() == 0 && TITLE_FRAMES.load(Relaxed) == 0 {
        return;
    }
    let take = |v: &AtomicU64| v.swap(0, Relaxed) as f64;
    let per_second = |v: f64| if seconds > 0.0 { v / seconds } else { 0.0 };
    let [dlss, fsr, mvfg] = Generator::ALL.map(|g| g.index());
    let (presented, title) = (take(&PRESENTED), take(&TITLE_FRAMES));
    tracing::debug!(
        "  frame generation {}: per second {:.1} frames generated by DLSS, {:.1} by FSR and {:.1} by MVFG, {:.1} presented by \
         it, {:.1} of the title's frames; per frame of the title {:.2} input copies, {:.2} presented as they are \
         for no submitted dispatch, {:.2} for no camera, {:.2} read back at once, {:.2} failed with DLSS and \
         {:.2} with FSR (generation, feature or list), {:.2} resets, {:.2} of its own pictures shown late (the \
         next frame was there), {:.2} generated pictures let go; {} inputs of lists never submitted; since the \
         start {} DLSS features and {} FSR contexts made, {} input copy pairs",
        match (running(), generated_each()) {
            (Some(generator), n) if n != 0 => format!("{} {}x", generator.name(), n + 1),
            _ => "off".to_owned(),
        },
        per_second(take(&GENERATED[dlss])),
        per_second(take(&GENERATED[fsr])),
        per_second(take(&GENERATED[mvfg])),
        per_second(presented),
        per_second(title),
        take(&COPIED) / frames,
        take(&NO_INPUTS) / frames,
        take(&NO_CAMERA) / frames,
        take(&STEPPED_ASIDE) / frames,
        take(&FAILED[dlss]) / frames,
        take(&FAILED[fsr]) / frames,
        take(&RESETS) / frames,
        take(&LATE) / frames,
        take(&DROPPED) / frames,
        UNSUBMITTED.swap(0, Relaxed),
        FEATURES[dlss].load(Relaxed),
        FEATURES[fsr].load(Relaxed),
        COPIES_MADE.load(Relaxed),
    );
}

#[cfg(test)]
mod handoff_tests {
    use super::*;
    #[test]
    fn handoff_never_retains_an_obsolete_pair() {
        let now=Instant::now();
        let mut q=VecDeque::from([(now,Shown::Generated(0)), (now+Duration::from_millis(20),Shown::Kept)]);
        assert_eq!(expedite(&mut q,now),(true,1));
        assert_eq!(q.len(),1);
        assert!(q.pop_front()==Some((now,Shown::Kept)));
        assert_eq!(expedite(&mut q,now),(false,0));
        q.push_back((now,Shown::Generated(0)));
        assert_eq!(expedite(&mut q,now),(false,1));
        assert!(q.is_empty());
    }
}
