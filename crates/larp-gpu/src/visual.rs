//! Opt-in visual runs. Never set LARP_CAPTURE, which can bypass frame generation.
//! Save only small bursts at reproducible camera times. Never wait in Present.
//! Route 1 files share a dispatch tag with the commanded time since first
//! motion. Readback rows are packed. The log gives the source DXGI format
//! for interpreting a typeless depth footprint and marks any missing plane.
use crate::host::{HostList, transition};
use crate::object::This;
use std::path::PathBuf;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    mpsc::{SyncSender, sync_channel},
};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R24G8_TYPELESS,
    DXGI_FORMAT_R32G8X24_TYPELESS,
};

static CLOCK: AtomicU64 = AtomicU64::new(0);
static SEQ: AtomicUsize = AtomicUsize::new(0);
// Route 1's first camera shot more than 0.25 m from its start. The
// benchmark passes the commanded route clock, including this lead-in.
const ROUTE1_MOTION_US: u64 = 1_561_215;
const WINDOWS: [u64; 6] = [2_190_000, 9_450_000, 9_880_000, 17_000_000, 33_000_000, 50_000_000];
const BIN_US: u64 = 140_000;
const BINS: usize = 3;
const STAGES: usize = 3;
static SLOTS: [AtomicUsize; WINDOWS.len() * BINS * STAGES] =
    [const { AtomicUsize::new(0) }; WINDOWS.len() * BINS * STAGES];
static ROOT: OnceLock<Option<PathBuf>> = OnceLock::new();
fn root() -> Option<&'static PathBuf> {
    ROOT.get_or_init(|| {
        let dir = PathBuf::from(std::env::var_os("LARP_R36_VISUAL")?);
        if !dir.is_absolute() || !dir.is_dir() {
            tracing::warn!(path = %dir.display(), "visual capture needs an existing absolute directory");
            return None;
        }
        tracing::info!(path = %dir.display(), motion_at_route_us = ROUTE1_MOTION_US,
            window_starts_from_motion_us = ?WINDOWS, bin_us = BIN_US, "route 1 visual capture enabled");
        Some(dir)
    })
    .as_ref()
}
/// Timestamp of commanded camera, not an assertion of scanout time.
pub fn route(us: u64) {
    if root().is_some() {
        CLOCK.store(us, Relaxed)
    }
}
fn window(motion_us: u64) -> Option<(usize, usize)> {
    WINDOWS.iter().enumerate().find_map(|(zone, &start)| {
        let bin = motion_us.checked_sub(start)? / BIN_US;
        (bin < BINS as u64).then_some((zone, bin as usize))
    })
}
pub(crate) fn tag(stage: usize) -> Option<String> {
    let us = CLOCK.load(Relaxed).checked_sub(ROUTE1_MOTION_US)?;
    let (zone, bin) = window(us)?;
    if stage >= STAGES || SLOTS[(zone * BINS + bin) * STAGES + stage].swap(1, Relaxed) != 0 {
        return None;
    }
    let seq = SEQ.fetch_add(1, Relaxed);
    Some(format!(
        "z{zone}-{us:08}-{seq:03}-{}",
        crate::frame::current()
    ))
}
fn pixel_bytes(format: i32) -> Option<usize> {
    match format {
        10 | 11 => Some(8),
        24 | 26 | 27 | 28 | 29 | 67 | 87 | 90 | 91 => Some(4),
        _ => None,
    }
}

#[test]
fn paired_frame_payloads_exclude_row_padding() {
    assert_eq!(pixel_bytes(26).unwrap() * 1200 * 672, 3_225_600);
    assert_eq!(pixel_bytes(10).unwrap() * 1920 * 1080, 16_588_800);
    assert_eq!(pixel_bytes(67).unwrap() * 1920 * 1080, 8_294_400);
    assert_eq!(pixel_bytes(40), None);
}

pub(crate) enum Read {
    Fsr(Vec<LegacyRead>),
    Present(LegacyRead),
    Facade(crate::facade::Read),
}

pub(crate) struct LegacyRead {
    buffer: ID3D12Resource,
    name: String,
    pitch: usize,
    row: usize,
    height: usize,
}

/// One dispatch's input/output snapshots share a tag and a writer queue entry.
pub(crate) struct FsrReadbacks {
    reads: Vec<LegacyRead>,
    auxiliary_left: u64,
}

// Keep the full colour pair and limit the added depth, stencil and motion data.
const AUXILIARY_BYTES: u64 = 16 * 1024 * 1024;
const COLOUR_BYTES: u64 = 2048 * 1152 * 8;

impl FsrReadbacks {
    pub(crate) fn new() -> Self {
        Self {
            reads: Vec::with_capacity(5),
            auxiliary_left: AUXILIARY_BYTES,
        }
    }

    pub(crate) fn capture(
        &mut self,
        device: &ID3D12Device,
        list: &HostList,
        named: This,
        actual: Option<&ID3D12Resource>,
        id: &str,
        stage: &str,
    ) {
        let gap =
            |reason| tracing::warn!(sample = id, stage, reason, "visual FSR surface unavailable");
        let Some(actual) = actual else {
            gap("not-bound");
            return;
        };
        let Some((copy, _)) = crate::resource::host_side(named)
            .filter(|(copy, _)| &copy.texture == actual && copy.rest().is_none())
        else {
            gap("host-layout-not-tracked");
            return;
        };
        let [mips, slices, planes] = copy.shape();
        // SAFETY: this is the live host texture passed to FSR.
        let desc = unsafe { actual.GetDesc() };
        let packed = matches!(
            desc.Format,
            DXGI_FORMAT_R24G8_TYPELESS
                | DXGI_FORMAT_D24_UNORM_S8_UINT
                | DXGI_FORMAT_R32G8X24_TYPELESS
                | DXGI_FORMAT_D32_FLOAT_S8X24_UINT
        );
        if mips != 1
            || slices != 1
            || planes != 1 + u32::from(packed)
            || desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || desc.SampleDesc.Count != 1
            || !(64..=2048).contains(&desc.Width)
            || !(64..=1152).contains(&desc.Height)
        {
            gap("unsupported-shape");
            return;
        }
        let auxiliary = matches!(stage, "depth" | "motion");
        let mut take = |plane, label| {
            let budget = if auxiliary {
                self.auxiliary_left
            } else {
                COLOUR_BYTES
            };
            match fsr_plane(device, list, &copy, plane, budget, id, label) {
                Ok((read, bytes)) => {
                    if auxiliary {
                        self.auxiliary_left -= bytes;
                    }
                    self.reads.push(read);
                }
                Err(reason) => tracing::warn!(
                    sample = id,
                    stage = label,
                    reason,
                    "visual FSR plane unavailable"
                ),
            }
        };
        take(0, stage);
        if stage == "depth" {
            if packed {
                take(1, "stencil");
            } else {
                tracing::info!(sample = id, "visual FSR depth binding has no stencil plane");
            }
        }
    }

    pub(crate) fn hold(self, list: &HostList) {
        if !self.reads.is_empty() {
            list.hold_visual(Read::Fsr(self.reads));
        }
    }
}

fn fsr_plane(
    device: &ID3D12Device,
    list: &HostList,
    copy: &std::sync::Arc<crate::resource::HostTexture>,
    plane: u32,
    budget: u64,
    id: &str,
    stage: &str,
) -> Result<(LegacyRead, u64), &'static str> {
    use crate::barriers::{self, ACCESS_COPY_SOURCE};

    let layout = list
        .layout_of_now(copy, plane)
        .filter(|&layout| layout != barriers::LAYOUT_UNDEFINED)
        .ok_or("subresource-layout-unknown")?;
    let texture = &copy.texture;
    let mut placed = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
    let (mut rows, mut row, mut total) = (0, 0, 0);
    // SAFETY: a live texture with one mip and slice. Each plane is a subresource.
    let desc = unsafe { texture.GetDesc() };
    unsafe {
        device.GetCopyableFootprints(
            &desc,
            plane,
            1,
            0,
            Some(&mut placed),
            Some(&mut rows),
            Some(&mut row),
            Some(&mut total),
        );
    }
    let f = placed.Footprint;
    if placed.Offset != 0
        || f.Width as u64 != desc.Width
        || f.Height != desc.Height
        || f.Depth != 1
        || rows != desc.Height
        || row == 0
        || row > u64::from(f.RowPitch)
        || total < u64::from(rows - 1) * u64::from(f.RowPitch) + row
    {
        return Err("unsupported-copy-footprint");
    }
    if total > budget {
        return Err("readback-byte-budget");
    }
    let capture =
        || crate::capture::read_back_placed(device, &list.list, texture, plane, placed, total);
    let read = if barriers::holds(layout, ACCESS_COPY_SOURCE) {
        capture()
    } else {
        let sub = [plane, 0, 0, 0, 0, 0];
        let [there, back] = barriers::around(texture, sub, layout, ACCESS_COPY_SOURCE);
        barriers::record_textures(&list.list, &[there]);
        let read = capture();
        barriers::record_textures(&list.list, &[back]);
        // A temporary layout change must be ordered against other queues'
        // readers too. The list still leaves the plane in its original layout.
        list.stated(copy, sub, layout, true);
        read
    };
    let buffer = read.ok_or("readback-allocation-failed")?;
    list.keep(&buffer);
    let name = format!("{id}-{stage}-{}x{}-f{}.bin", f.Width, f.Height, f.Format.0);
    tracing::info!(sample = id, stage, plane, layout, file = %name, row_bytes = row,
        resource_format = desc.Format.0, "visual FSR readback recorded");
    Ok((
        LegacyRead {
            buffer,
            name,
            pitch: f.RowPitch as usize,
            row: row as usize,
            height: rows as usize,
        },
        total,
    ))
}
// SAFETY: An owned D3D12 readback resource. Only mapped after completion.
unsafe impl Send for LegacyRead {}
pub(crate) fn record(
    device: &ID3D12Device,
    list: &ID3D12GraphicsCommandList,
    texture: &ID3D12Resource,
    state: D3D12_RESOURCE_STATES,
    name: &str,
) -> Option<LegacyRead> {
    // SAFETY: Live single-plane SDR or float colour surface on an open direct/compute list.
    let desc = unsafe { texture.GetDesc() };
    let Some(pixel) = pixel_bytes(desc.Format.0) else {
        tracing::warn!(name, format = desc.Format.0, "visual unsupported format");
        return None;
    };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.DepthOrArraySize != 1
        || desc.MipLevels != 1
        || desc.SampleDesc.Count != 1
        || desc.Width > 2048
        || desc.Height > 1152
        || desc.Width < 64
        || desc.Height < 64
    {
        tracing::warn!(
            name,
            width = desc.Width,
            height = desc.Height,
            mips = desc.MipLevels,
            samples = desc.SampleDesc.Count,
            "visual unsupported surface"
        );
        return None;
    }
    let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    // SAFETY: Preserve the caller's exact state around a copy. No write to the source.
    let res = unsafe {
        if state != src {
            list.ResourceBarrier(&[transition(texture, state, src)])
        }
        let res = crate::capture::read_back(device, list, texture);
        if state != src {
            list.ResourceBarrier(&[transition(texture, src, state)])
        }
        res
    };
    let Some((buffer, f)) = res else {
        tracing::warn!(name, "visual readback allocation failed");
        return None;
    };
    let row = desc.Width as usize * pixel;
    Some(LegacyRead {
        buffer,
        pitch: f.Footprint.RowPitch as usize,
        row,
        height: desc.Height as usize,
        name: format!(
            "{name}-{}x{}-f{}.bin",
            desc.Width, desc.Height, desc.Format.0
        ),
    })
}
impl LegacyRead {
    fn bytes(&self) -> Option<Vec<u8>> {
        let mut ptr = std::ptr::null_mut();
        // SAFETY: Called only after landing. Ignore padding after the final row.
        unsafe {
            let end = (self.height - 1) * self.pitch + self.row;
            if self.pitch < self.row || self.buffer.GetDesc().Width < end as u64 {
                return None;
            }
            self.buffer
                .Map(0, Some(&D3D12_RANGE { Begin: 0, End: end }), Some(&mut ptr))
                .ok()?;
            let written = D3D12_RANGE { Begin: 0, End: 0 };
            if ptr.is_null() {
                self.buffer.Unmap(0, Some(&written));
                return None;
            }
            let mut data = Vec::with_capacity(self.row * self.height);
            for y in 0..self.height {
                let row =
                    std::slice::from_raw_parts(ptr.cast::<u8>().add(y * self.pitch), self.row);
                data.extend_from_slice(row);
            }
            self.buffer.Unmap(0, Some(&written));
            Some(data)
        }
    }
    #[cfg(test)]
    pub(crate) fn check(&self, expected: &[u8]) {
        assert_eq!(self.bytes().as_deref(), Some(expected))
    }
}
pub(crate) fn landed(read: Read) {
    match read {
        Read::Fsr(reads) => enqueue(Output::Fsr(reads)),
        Read::Present(read) => enqueue(Output::Present(read)),
        Read::Facade(read) => read.landed(),
    }
}

enum Output {
    Fsr(Vec<LegacyRead>),
    Present(LegacyRead),
}

impl Output {
    fn reads(&self) -> &[LegacyRead] {
        match self {
            Self::Fsr(reads) => reads,
            Self::Present(read) => std::slice::from_ref(read),
        }
    }
}

fn enqueue(output: Output) {
    static WRITER: OnceLock<Option<SyncSender<Output>>> = OnceLock::new();
    let worker = WRITER.get_or_init(|| {
        let dir = root()?;
        let (tx, rx) = sync_channel::<Output>(2);
        std::thread::Builder::new()
            .name("visual-output".into())
            .spawn(move || {
                for output in rx {
                    for read in output.reads() {
                        write_read(dir, read);
                    }
                }
            })
            .ok()?;
        Some(tx)
    });
    if let Some(tx) = worker {
        if let Err(err) = tx.try_send(output) {
            let (reason, output) = match err {
                std::sync::mpsc::TrySendError::Full(r) => ("full", r),
                std::sync::mpsc::TrySendError::Disconnected(r) => ("closed", r),
            };
            tracing::warn!(first_file = %output.reads()[0].name, files = output.reads().len(), reason, "visual sample dropped");
        }
    } else {
        tracing::warn!(first_file = %output.reads()[0].name, "visual writer unavailable");
    }
}

fn write_read(dir: &std::path::Path, read: &LegacyRead) {
    use std::io::Write;

    let Some(data) = read.bytes() else {
        tracing::warn!(file = %read.name, "visual map failed");
        return;
    };
    if let Err(e) = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(dir.join(&read.name))
        .and_then(|mut f| f.write_all(&data))
    {
        tracing::warn!(file = %read.name, error = %e, "visual write failed");
    } else {
        tracing::info!(file = %read.name, bytes = data.len(), "visual frame written");
    }
}
/// The submitter retains the resource independently until the same fence has passed.
pub(crate) fn submitted(read: LegacyRead, fence: ID3D12Fence, value: u64) {
    let _ = std::thread::Builder::new()
        .name("visual-fence".into())
        .spawn(move || {
            for _ in 0..2000 {
                // SAFETY: The submission's own fence, held until after the read.
                let done = unsafe { fence.GetCompletedValue() };
                if done == u64::MAX {
                    return;
                }
                if done >= value {
                    enqueue(Output::Present(read));
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(2))
            }
            tracing::warn!("visual sample timed out")
        });
}
pub(crate) fn keep(read: &LegacyRead) -> ID3D12Resource {
    read.buffer.clone()
}
#[cfg(test)]
#[test]
fn bursts_are_bounded_and_disjoint() {
    assert_eq!(window(0), None);
    for (zone, start) in WINDOWS.into_iter().enumerate() {
        assert_eq!(window(start - 1), None);
        for bin in 0..BINS {
            let first = start + bin as u64 * BIN_US;
            assert_eq!(window(first), Some((zone, bin)));
            assert_eq!(window(first + BIN_US - 1), Some((zone, bin)));
        }
        assert_eq!(window(start + BINS as u64 * BIN_US), None);
    }
    assert_eq!(window(2_391_711), Some((0, 1)));
    assert_eq!(window(9_663_052), Some((1, 1)));
    assert_eq!(window(10_065_409), Some((2, 1)));
}
