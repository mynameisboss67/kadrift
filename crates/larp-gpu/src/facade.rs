//! One opt-in burst around the facade, separate from gameplay measurements.
//! Files are written on one worker. Never wait for a diagnostic GPU fence on
//! the recording, submit, or Present threads.
mod plan;

use crate::host::{HostList, transition};
use crate::resource::HostTexture;
use plan::{BASES, COPIES, DEFAULT_RECT, DISPATCHES, Link, Limits, MAX_BYTES, OneShot, Region, SLOTS};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc, Mutex, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    mpsc::{Receiver, SyncSender, channel, sync_channel},
};
use std::time::{Duration, Instant};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;

static GATE: OneShot = OneShot::new();
static LIMITS: Limits = Limits::new();
static PIPE: OnceLock<SyncSender<Job>> = OnceLock::new();
static RECT: OnceLock<[u32; 4]> = OnceLock::new();
static BEGIN: OnceLock<Instant> = OnceLock::new();
static PRESENT: AtomicU64 = AtomicU64::new(0);
static OMITTED: AtomicU64 = AtomicU64::new(0);
static GAPS: AtomicU64 = AtomicU64::new(0);
static LINK_UNCERTAIN: AtomicBool = AtomicBool::new(false);
static LEDGER: Mutex<Ledger> = Mutex::new(Ledger {
    pending: [None; DISPATCHES],
    dispatches: 0,
    bases: 0,
    link: Link::Missing,
});

struct Ledger {
    pending: [Option<Dispatch>; DISPATCHES],
    dispatches: usize,
    bases: usize,
    link: Link,
}

pub(crate) fn init() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        let Some(root) = std::env::var_os("LARP_KTO39_FACADE_DIR").map(PathBuf::from) else { return };
        let rect = std::env::var("LARP_KTO39_FACADE_ROI").map_or(Some(DEFAULT_RECT), |text| {
            let values = text.split(',').map(|x| x.trim().parse::<u32>()).collect::<Result<Vec<_>, _>>().ok()?;
            let rect = values.try_into().ok()?;
            plan::valid_rect(rect).then_some(rect)
        });
        let Some(rect) = rect else {
            tracing::warn!("kto39 facade: invalid ROI, expected x,y,w,h in 1920x1080");
            return;
        };
        if !root.is_absolute() || !root.is_dir() {
            tracing::warn!("kto39 facade: needs an existing absolute output directory");
            return;
        }
        if ["LARP_CAPTURE", "LARP_FG_RECORD", "LARP_R36_VISUAL"].iter().any(|key| std::env::var_os(key).is_some_and(|v| !v.is_empty())) {
            tracing::warn!("kto39 facade: do not combine this burst with another capture mode");
            return;
        }
        let marker = root.join("capture.trigger");
        if !matches!(marker.try_exists(), Ok(false)) {
            tracing::warn!("kto39 facade: trigger must not exist at startup");
            return;
        }
        let dest = root.join("kto39-facade");
        let (tx, rx) = sync_channel(128);
        let (ready, installed) = channel();
        let writer = std::thread::Builder::new().name("kto39-facade".into()).spawn(move || {
            // Do not observe a trigger before the sender and ROI are published.
            if installed.recv().is_ok() { worker(&dest, &marker, rect, rx); }
        });
        if let Err(error) = writer {
            tracing::warn!(%error, "kto39 facade: cannot start writer");
            return;
        }
        let _ = RECT.set(rect);
        let _ = PIPE.set(tx);
        let _ = ready.send(());
        tracing::info!(path = %root.display(), ?rect, bases = BASES, slots = SLOTS,
            max_image_bytes = COPIES * MAX_BYTES, "kto39 facade: armed by creating capture.trigger");
    });
}

fn elapsed_us() -> u64 { BEGIN.get().map_or(0, |t| t.elapsed().as_micros() as u64) }

fn emit(job: Job) {
    if !PIPE.get().is_some_and(|tx| tx.try_send(job).is_ok()) {
        // An unlanded GPU job's Drop quarantines the credit and buffer.
        OMITTED.fetch_add(1, Relaxed);
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Dispatch { id: u64, list: u64 }

#[derive(Clone, Copy, Debug)]
pub(crate) struct FsrInfo {
    pub render: [u32; 2],
    pub upscale: [u32; 2],
    pub jitter: [f32; 2],
    pub mv_scale: [f32; 2],
    pub pre_exposure: f32,
    pub sharpening: f32,
    pub frame_ms: f32,
    pub reset: bool,
    pub camera_planes: [f32; 2],
    pub fov_radians: f32,
    pub ctx_flags: u32,
    pub dispatch_flags: u32,
    pub output_vectors: bool,
    pub jittered_vectors: bool,
    pub reversed_depth: bool,
    pub bindings: [(u32, u32, u32, u32); 7], // FFX width, height, format, state; zero for absent
    pub camera: Option<crate::dlssfg::Camera>,
    pub clip_without_jitter: Option<[[f32; 4]; 4]>,
}

pub(crate) fn dispatch(list: &HostList) -> Option<Dispatch> {
    if !GATE.active() { return None; }
    let Ok(mut ledger) = LEDGER.try_lock() else {
        LINK_UNCERTAIN.store(true, Relaxed);
        OMITTED.fetch_add(1, Relaxed);
        return None;
    };
    if !GATE.active() { return None; }
    if ledger.dispatches == DISPATCHES {
        LINK_UNCERTAIN.store(true, Relaxed);
        OMITTED.fetch_add(1, Relaxed);
        return None;
    }
    ledger.dispatches += 1;
    Some(Dispatch { id: ledger.dispatches as u64, list: list.id() })
}

impl Dispatch {
    pub(crate) fn meta(self, info: FsrInfo, code: u32) {
        if code == crate::ffx::OK && GATE.active() {
            if let Ok(mut ledger) = LEDGER.try_lock() {
                ledger.pending[self.id as usize - 1] = Some(self);
            } else {
                LINK_UNCERTAIN.store(true, Relaxed);
                OMITTED.fetch_add(1, Relaxed);
            }
        }
        emit(Job::Fsr { dispatch: self.id, list: self.list, code, info: Box::new(info), origin: crate::frame::current() });
    }

    pub(crate) fn tag(self, stage: &'static str) -> Tag {
        Tag { stage, dispatch: self.id, base: 0, present: 0, kind: "real-input" }
    }
}

/// Called after the real host submission was sent, not when a title merely
/// names a command list. The id changes when the recording is reset.
pub(crate) fn submitted(lists: &[&HostList], submission: u64, queue: usize) {
    if !GATE.active() { return; }
    let Ok(mut ledger) = LEDGER.try_lock() else {
        LINK_UNCERTAIN.store(true, Relaxed);
        OMITTED.fetch_add(1, Relaxed);
        return;
    };
    if !ledger.pending.iter().any(Option::is_some) { return; }
    for list in lists {
        let id = list.id();
        for index in 0..ledger.dispatches {
            if let Some(d) = ledger.pending[index].take_if(|d| d.list == id) {
                ledger.link.add(d.id);
                if lists.iter().filter(|l| l.id() == id).nth(1).is_some() { ledger.link.add(d.id); }
                emit(Job::Submit { dispatch: d.id, list: id, submission, queue, us: elapsed_us() });
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Base { id: u64, link: Link }

pub(crate) fn base(id: u64, picture: [u32; 2], window: [u32; 2]) -> Option<Base> {
    if !GATE.active() { return None; }
    let Ok(mut ledger) = LEDGER.try_lock() else {
        LINK_UNCERTAIN.store(true, Relaxed);
        OMITTED.fetch_add(1, Relaxed);
        return None;
    };
    if !GATE.active() || ledger.bases == BASES { return None; }
    ledger.bases += 1;
    if ledger.bases == BASES { GATE.seal(); }
    let seen = std::mem::take(&mut ledger.link);
    let link = if LINK_UNCERTAIN.swap(false, Relaxed) { Link::Ambiguous } else { seen };
    emit(Job::Base { base: id, link, picture, window, us: elapsed_us() });
    Some(Base { id, link })
}

impl Base {
    pub(crate) fn tag(self, stage: &'static str) -> Tag {
        let dispatch = match self.link { Link::Unique(d) => d, _ => 0 };
        Tag { stage, dispatch, base: self.id, present: 0, kind: "real-input" }
    }

    pub(crate) fn output(self, generated: bool) -> Tag {
        let mut tag = self.tag("present-output");
        tag.kind = if generated { "generated" } else { "real" };
        tag.present = PRESENT.fetch_add(1, Relaxed) + 1;
        tag
    }

    pub(crate) fn generation(self, sdk: u64, source: &'static str, reset: bool, prime: bool, ok: bool, hudless: bool) {
        emit(Job::Fg { base: self.id, sdk, source, reset, prime, ok, hudless });
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Tag {
    stage: &'static str,
    dispatch: u64,
    base: u64,
    present: u64,
    kind: &'static str,
}

impl Tag {
    pub(crate) fn synthetic(mut self) -> Self {
        self.kind = "generated";
        self
    }

    pub(crate) fn missing(self, reason: &'static str) {
        GAPS.fetch_add(1, Relaxed);
        emit(Job::Gap(self, reason));
    }

    pub(crate) fn display_viewport(self, size: [u32; 2], transformed: bool) {
        let viewport = crate::planes::aspect_viewport(size).map(|p| [p.TopLeftX, p.TopLeftY, p.Width, p.Height]);
        emit(Job::Viewport { tag: self, approximate: transformed, exposure_ev: crate::planes::exposure_ev(), viewport });
    }

    pub(crate) fn presented(self, hr: i32) {
        emit(Job::Outcome { tag: self, hr, us: elapsed_us() });
    }
}

fn bytes_per_pixel(format: DXGI_FORMAT) -> Option<usize> {
    match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_UNORM
        | DXGI_FORMAT_R32G32_FLOAT | DXGI_FORMAT_R32G32_TYPELESS => Some(8),
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R11G11B10_FLOAT
        | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS
        | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS
        | DXGI_FORMAT_R16G16_FLOAT | DXGI_FORMAT_R16G16_TYPELESS | DXGI_FORMAT_R16G16_SNORM
        | DXGI_FORMAT_R16G16_UNORM | DXGI_FORMAT_R32_FLOAT => Some(4),
        DXGI_FORMAT_R16_FLOAT | DXGI_FORMAT_R16_UNORM | DXGI_FORMAT_R16_TYPELESS | DXGI_FORMAT_R8G8_UNORM
        | DXGI_FORMAT_R8G8_SNORM | DXGI_FORMAT_R8G8_TYPELESS => Some(2),
        DXGI_FORMAT_R8_UNORM | DXGI_FORMAT_R8_TYPELESS | DXGI_FORMAT_R8_SNORM => Some(1),
        _ => None,
    }
}

struct Buffer {
    gpu: ID3D12Resource,
    _credit: plan::Credit<'static>,
}
// SAFETY: free-threaded D3D12 readback resource. Only mapped after completion.
unsafe impl Send for Buffer {}
unsafe impl Sync for Buffer {}

#[derive(Clone, Copy)]
struct Sample {
    tag: Tag,
    id: usize,
    surface: [u32; 2],
    active: [u32; 2],
    format: i32,
    region: Region,
}

pub(crate) struct Read {
    buffer: Arc<Buffer>,
    sample: Sample,
}

impl Read {
    /// A closed title list may run again before it is reset. It retains the
    /// allocation, and mapping at the existing landing point finishes before
    /// another synchronous submission may write it.
    pub(crate) fn hold(self, list: &HostList) {
        list.hold(Box::new(self.buffer.clone()));
        list.hold_visual(crate::visual::Read::Facade(self));
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        let Region { rect: [_, _, _, h], row, pitch, bytes } = self.sample.region;
        let mut ptr = std::ptr::null_mut();
        let mut data = Vec::with_capacity(row * h as usize);
        // SAFETY: a live buffer, mapped only after the fence. The placed
        // footprint fits the allocation, and each row below fits it.
        unsafe {
            self.buffer.gpu.Map(0, Some(&D3D12_RANGE { Begin: 0, End: bytes }), Some(&mut ptr)).ok()?;
            if !ptr.is_null() {
                for y in 0..h as usize {
                    data.extend_from_slice(std::slice::from_raw_parts(ptr.cast::<u8>().add(y * pitch), row));
                }
            }
            self.buffer.gpu.Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        (!ptr.is_null()).then_some(data)
    }

    pub(crate) fn landed(self) {
        if let Some(data) = self.bytes() {
            emit(Job::Bytes(self.sample, data));
        } else {
            self.sample.tag.missing("map-failed");
        }
    }

    pub(crate) fn submitted(self, fence: &ID3D12Fence, value: u64) {
        emit(Job::Gpu(InFlight { read: Some(self), fence: fence.clone(), value }));
    }

    pub(crate) fn unconfirmed(self) {
        self.sample.tag.missing("submit-or-signal-unconfirmed");
        // Execute may have succeeded before Signal failed. Do not free its
        // target. Even repeated failures consume at most SLOTS credits.
        std::mem::forget(self);
    }
}

enum State {
    Legacy(D3D12_RESOURCE_STATES),
    Enhanced(u32),
}

pub(crate) fn legacy(
    device: &ID3D12Device, list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES, tag: Tag, active: [u32; 2],
) -> Option<Read> {
    record(device, list, texture, State::Legacy(state), tag, active)
}

/// At the title's postprocess output, before the layer composes the swap
/// chain. Use the actual tracked layout, never a guessed legacy state.
pub(crate) fn after_title(
    device: &ID3D12Device, list: &HostList, texture: &HostTexture, tag: Tag, active: [u32; 2],
) -> Option<Read> {
    let Some(layout) = texture.layout_of(0).filter(|_| texture.rest().is_none()) else {
        tag.missing("postprocess-layout-unknown");
        return None;
    };
    record(device, &list.list, &texture.texture, State::Enhanced(layout), tag, active)
}

pub(crate) fn at_fsr(
    device: &ID3D12Device, list: &HostList, named: crate::object::This, actual: Option<&ID3D12Resource>,
    tag: Tag, active: [u32; 2], output: bool,
) {
    let Some(actual) = actual else { tag.missing("not-bound"); return };
    let Some((copy, _)) = crate::resource::host_side(named)
        .filter(|(copy, _)| &copy.texture == actual && copy.rest().is_none())
    else { tag.missing("resource-or-alias-not-tracked"); return };
    let Some(layout) = list.layout_now(&copy) else { tag.missing("subresource-layout-unknown"); return };
    // Read inputs without any layout change; too little is known about
    // other queues using a read-only input through bindless descriptors.
    // The FSR output is already tracked as a writer by output_resource.
    if !output && !crate::barriers::holds(layout, crate::barriers::ACCESS_COPY_SOURCE) {
        tag.missing("input-layout-not-copy-readable");
        return;
    }
    if let Some(read) = record(device, &list.list, actual, State::Enhanced(layout), tag, active) {
        read.hold(list);
    }
}

fn record(
    device: &ID3D12Device, list: &ID3D12GraphicsCommandList, texture: &ID3D12Resource,
    state: State, tag: Tag, active: [u32; 2],
) -> Option<Read> {
    let skip = |reason| { tag.missing(reason); None };
    if matches!(state, State::Enhanced(crate::barriers::LAYOUT_UNDEFINED)) { return skip("undefined-layout"); }
    // SAFETY: live resource. Never use a partial copy for depth/stencil,
    // a plane of a packed/video surface, or a multisampled resource.
    let desc = unsafe { texture.GetDesc() };
    let Some(pixel) = bytes_per_pixel(desc.Format) else { return skip("unsupported-format"); };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1 || desc.SampleDesc.Count != 1
        || (desc.Flags & D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL).0 != 0
    { return skip("unsupported-shape-or-depth"); }
    let Ok(width) = u32::try_from(desc.Width) else { return skip("texture-width-out-of-range"); };
    let surface = [width, desc.Height];
    let Some(region) = plan::region(*RECT.get()?, active, surface, pixel) else { return skip("roi-does-not-fit"); };
    let [x, y, w, h] = region.rect;
    let Some((id, credit)) = LIMITS.take(tag.stage) else { return skip("readback-ring-full-or-limit"); };
    // The device checks the exact footprint of this uncompressed texel
    // rectangle. Only its valid placed footprint is used on the buffer.
    let tiny = D3D12_RESOURCE_DESC { Alignment: 0, Width: u64::from(w), Height: h, ..desc };
    let (mut footprint, mut row, mut size) = (D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default(), 0, 0);
    // SAFETY: valid shape and output pointers.
    unsafe { device.GetCopyableFootprints(&tiny, 0, 1, 0, Some(&mut footprint), None, Some(&mut row), Some(&mut size)) };
    if footprint.Offset != 0 || footprint.Footprint.Width != w || footprint.Footprint.Height != h
        || footprint.Footprint.Depth != 1 || row != region.row as u64
        || footprint.Footprint.RowPitch as usize != region.pitch
        || size == 0 || size > region.bytes as u64
    { return skip("unsupported-copy-footprint"); }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let buffer = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER, Width: region.bytes as u64, Height: 1,
        DepthOrArraySize: 1, MipLevels: 1, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ..Default::default()
    };
    let mut gpu = None;
    // SAFETY: valid heap/description. Copy-local structs borrow the resources.
    unsafe {
        if device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer,
            D3D12_RESOURCE_STATE_COPY_DEST, None, &mut gpu).is_err()
        { return skip("readback-allocation-failed"); }
    }
    let Some(gpu): Option<ID3D12Resource> = gpu else { return skip("readback-allocation-failed"); };
    crate::hostmem::committed(crate::hostmem::Pool::Diagnostics, &heap, &gpu);
    let from = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(texture) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    let to = D3D12_TEXTURE_COPY_LOCATION {
        pResource: unsafe { std::mem::transmute_copy(&gpu) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
    };
    let part = D3D12_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
    let copy = || unsafe { list.CopyTextureRegion(&to, 0, 0, 0, &from, Some(&part)) };
    let access = crate::barriers::ACCESS_COPY_SOURCE;
    let source = D3D12_RESOURCE_STATE_COPY_SOURCE;
    match state {
        State::Legacy(before) if before != source => unsafe {
            list.ResourceBarrier(&[transition(texture, before, source)]);
            copy();
            list.ResourceBarrier(&[transition(texture, source, before)]);
        },
        State::Enhanced(layout) if !crate::barriers::holds(layout, access) => {
            let [there, back] = crate::barriers::around(texture, [0; 6], layout, access);
            crate::barriers::record_textures(list, &[there]);
            copy();
            crate::barriers::record_textures(list, &[back]);
        }
        _ => copy(),
    }
    Some(Read { buffer: Arc::new(Buffer { gpu, _credit: credit }),
        sample: Sample { tag, id, surface, active, format: desc.Format.0, region } })
}

struct InFlight { read: Option<Read>, fence: ID3D12Fence, value: u64 }

impl Drop for InFlight {
    fn drop(&mut self) {
        if let Some(read) = self.read.take() {
            // If the channel closes or times out, GPU completion is not
            // inferred. The bounded credit stays with the leaked allocation.
            std::mem::forget(read);
        }
    }
}

enum Job {
    Fsr { dispatch: u64, list: u64, code: u32, origin: u64, info: Box<FsrInfo> },
    Submit { dispatch: u64, list: u64, submission: u64, queue: usize, us: u64 },
    Base { base: u64, link: Link, picture: [u32; 2], window: [u32; 2], us: u64 },
    Fg { base: u64, sdk: u64, source: &'static str, reset: bool, prime: bool, ok: bool, hudless: bool },
    Viewport { tag: Tag, approximate: bool, exposure_ev: f32, viewport: Option<[f32; 4]> },
    Outcome { tag: Tag, hr: i32, us: u64 },
    Gap(Tag, &'static str),
    Bytes(Sample, Vec<u8>),
    Gpu(InFlight),
}

fn new_file(path: &Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new().create_new(true).write(true).open(path)
}

fn worker(dir: &Path, marker: &Path, rect: [u32; 4], jobs: Receiver<Job>) {
    let waiting_until = Instant::now() + Duration::from_secs(900);
    while !marker.is_file() {
        if Instant::now() >= waiting_until { return; }
        std::thread::sleep(Duration::from_millis(100));
    }
    let opened = std::fs::create_dir(dir).and_then(|_| new_file(&dir.join("events.tsv")));
    let Ok(file) = opened else {
        tracing::warn!("kto39 facade: cannot create new output directory; nothing was recorded");
        return;
    };
    let mut log = BufWriter::new(file);
    if writeln!(log, "kto39-facade-v1\trect_1920x1080={rect:?}\tmax_bases={BASES}\tmax_images={COPIES}\treadbacks={SLOTS}").is_err() { return; }
    let began = Instant::now();
    let _ = BEGIN.set(began);
    if !GATE.arm() { return; }
    tracing::info!("kto39 facade: one-shot capture started");
    let mut pending = Vec::with_capacity(SLOTS);
    let mut sealed = None;
    loop {
        if began.elapsed() >= Duration::from_secs(4) { GATE.seal(); }
        if !GATE.active() && sealed.get_or_insert_with(Instant::now).elapsed() >= Duration::from_secs(3) { break; }
        if let Ok(job) = jobs.recv_timeout(Duration::from_millis(8)) {
            match job {
                Job::Gpu(gpu) => pending.push(gpu),
                other => consume(dir, &mut log, other),
            }
        }
        pending.retain_mut(|p| {
            // SAFETY: a live fence, signalled after the exact list.
            let done = unsafe { p.fence.GetCompletedValue() };
            match plan::fence_state(done, p.value) {
                plan::Fence::Pending => {}
                plan::Fence::Removed => if let Some(r) = p.read.take() {
                    consume(dir, &mut log, Job::Gap(r.sample.tag, "device-removed"));
                }
                plan::Fence::Ready => if let Some(r) = p.read.take() {
                    if let Some(data) = r.bytes() {
                        consume(dir, &mut log, Job::Bytes(r.sample, data));
                    } else {
                        consume(dir, &mut log, Job::Gap(r.sample.tag, "map-failed"));
                    }
                }
            }
            p.read.is_some()
        });
    }
    for p in &pending {
        if let Some(r) = &p.read { consume(dir, &mut log, Job::Gap(r.sample.tag, "fence-timeout-readback-quarantined")); }
    }
    for job in jobs.try_iter().take(128) {
        if let Job::Gpu(ref p) = job {
            if let Some(r) = &p.read { consume(dir, &mut log, Job::Gap(r.sample.tag, "fence-not-observed")); }
        } else { consume(dir, &mut log, job); }
    }
    let dropped = OMITTED.load(Relaxed);
    let gaps = GAPS.load(Relaxed);
    let _ = writeln!(log, "end\tskipped_gpu_or_required_stage={gaps}\tdropped_or_unlinked_events={dropped}");
    match log.flush() {
        Ok(()) => tracing::info!(%dropped, %gaps, path = %dir.display(), "kto39 facade: capture closed"),
        Err(error) => tracing::warn!(%error, "kto39 facade: capture manifest flush failed"),
    }
}

fn consume(dir: &Path, log: &mut impl Write, job: Job) {
    let tag_fields = |t: Tag| (t.stage, t.dispatch, t.base, t.present, t.kind);
    let result = match job {
        Job::Fsr { dispatch, list, code, origin, info } => {
            let FsrInfo { render, upscale, jitter, mv_scale, pre_exposure, sharpening, frame_ms, reset,
                camera_planes, fov_radians, ctx_flags, dispatch_flags, output_vectors, jittered_vectors,
                reversed_depth, bindings, camera, clip_without_jitter } = *info;
            writeln!(log, "fsr\t{dispatch}\t{list}\t{origin}\t{code}\t{render:?}\t{upscale:?}\t{jitter:?}\t{mv_scale:?}\t{pre_exposure}\t{sharpening}\t{frame_ms}\t{reset}\t{camera_planes:?}\t{fov_radians}\t{ctx_flags}\t{dispatch_flags}\t{output_vectors}\t{jittered_vectors}\t{reversed_depth}\t{bindings:?}\t{camera:?}\t{clip_without_jitter:?}")
        }
        Job::Submit { dispatch, list, submission, queue, us } => writeln!(log, "submit\t{dispatch}\t{list}\t{submission}\t{queue}\t{us}"),
        Job::Base { base, link, picture, window, us } => writeln!(log, "base\t{base}\t{link:?}\t{picture:?}\t{window:?}\t{us}"),
        Job::Fg { base, sdk, source, reset, prime, ok, hudless } =>
            writeln!(log, "fg\t{base}\t{sdk}\t{source}\t{reset}\t{prime}\t{ok}\t{hudless}"),
        Job::Viewport { tag, approximate, exposure_ev, viewport } => {
            let (stage, d, b, p, k) = tag_fields(tag);
            writeln!(log, "viewport\t{stage}\t{d}\t{b}\t{p}\t{k}\t{approximate}\t{exposure_ev}\t{viewport:?}")
        }
        Job::Outcome { tag, hr, us } => {
            let (stage, d, b, p, k) = tag_fields(tag);
            writeln!(log, "dxgi\t{stage}\t{d}\t{b}\t{p}\t{k}\t{hr}\t{us}")
        }
        Job::Gap(tag, reason) => {
            let (stage, d, b, p, k) = tag_fields(tag);
            writeln!(log, "gap\t{stage}\t{d}\t{b}\t{p}\t{k}\t{reason}")
        }
        Job::Bytes(sample, bytes) => {
            let Sample { tag, id, surface, active, format, region } = sample;
            let name = format!("{id:03}-{}.bin", tag.stage);
            match new_file(&dir.join(&name)).and_then(|mut file| file.write_all(&bytes)) {
                Ok(()) => {
                    let (stage, d, b, p, k) = tag_fields(tag);
                    writeln!(log, "image\t{stage}\t{d}\t{b}\t{p}\t{k}\t{name}\t{format}\t{surface:?}\t{active:?}\t{:?}\t{}", region.rect, bytes.len())
                }
                Err(error) => {
                    let (stage, d, b, p, k) = tag_fields(tag);
                    tracing::warn!(%error, "kto39 facade: sample write failed");
                    writeln!(log, "gap\t{stage}\t{d}\t{b}\t{p}\t{k}\tfile-error")
                }
            }
        }
        Job::Gpu(_) => return,
    };
    if result.is_err() { OMITTED.fetch_add(1, Relaxed); }
}
