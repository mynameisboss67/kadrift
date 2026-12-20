//! Frames of the game written to files as frame generation is given them, to look at its faults
//! (ghosting) without the game: `LARP_FG_RECORD=<folder>` (options.ini `fg_record`), then Ctrl+F9
//! while frame generation is on records the next [`FRAMES`] frames to a new folder in it. A beep
//! says they are written. `crate::fsrfg`'s test `frames_from_files` reads them; `formats.txt` says
//! the textures' DXGI formats and sizes, the one thing its files do not.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_D24_UNORM_S8_UINT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R24G8_TYPELESS, DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_SAMPLE_DESC,
};

use crate::host::{Host, transition};

/// About 400 MB of them at 2560x1440.
const FRAMES: usize = 12;

/// The state the textures are given in and left in.
const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;

static ASKED: AtomicBool = AtomicBool::new(false);

fn folder() -> Option<&'static PathBuf> {
    static FOLDER: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOLDER.get_or_init(|| std::env::var_os("LARP_FG_RECORD").filter(|v| !v.is_empty()).map(PathBuf::from)).as_ref()
}

/// Whether there is a folder to record to: Ctrl+F9 is taken from the title then.
pub fn on() -> bool {
    folder().is_some()
}

/// The key was pressed: the next frames are recorded.
pub fn key() {
    if on() {
        ASKED.store(true, Relaxed);
        tracing::info!("frame generation: the next {FRAMES} frames are recorded");
    }
}

/// A texture's copy on its way to a file.
struct Copied {
    name: &'static str,
    buffer: ID3D12Resource,
    /// Bytes from one row to the next, bytes of a pixel, and the part written.
    pitch: usize,
    pixel: usize,
    part: [u32; 2],
}

// SAFETY: a buffer of ours, free-threaded.
unsafe impl Send for Copied {}

#[derive(Default)]
struct Recording {
    text: String,
    formats: String,
    frames: Vec<Vec<Copied>>,
}

static RECORDING: Mutex<Option<Recording>> = Mutex::new(None);

/// What a frame is given besides its textures.
pub(crate) struct Given<'a> {
    pub picture: &'a ID3D12Resource,
    pub depth: &'a ID3D12Resource,
    pub vectors: &'a ID3D12Resource,
    pub size: [u32; 2],
    pub render: [u32; 2],
    pub vectors_size: [u32; 2],
    /// `frames.txt`'s columns.
    pub values: [f32; 21],
}

/// Records the copies of a frame's textures on `list`, if frames are asked for.
pub(crate) fn take(host: &Host, list: &ID3D12GraphicsCommandList, g: &Given) {
    if !on() {
        return;
    }
    let mut held = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    if held.is_none() && ASKED.swap(false, Relaxed) {
        let mut text = String::new();
        let _ = writeln!(text, "{} {} {} {}", g.size[0], g.size[1], g.render[0], g.render[1]);
        *held = Some(Recording { text, ..Default::default() });
    }
    let Some(r) = held.as_mut().filter(|r| r.frames.len() < FRAMES) else { return };
    let first = r.frames.is_empty();
    let mut copies = Vec::new();
    // The depth's second plane is the title's stencil, where it has one: the car's marks are made of it
    // (`crate::fgcar`), and `frames_from_files` gives it back with the depth.
    // SAFETY: a live texture.
    let stenciled = matches!(
        unsafe { g.depth.GetDesc() }.Format,
        DXGI_FORMAT_R32G8X24_TYPELESS | DXGI_FORMAT_D32_FLOAT_S8X24_UINT | DXGI_FORMAT_R24G8_TYPELESS | DXGI_FORMAT_D24_UNORM_S8_UINT
    );
    let mut wanted = vec![("picture", g.picture, g.size, 0), ("depth", g.depth, g.render, 0), ("vectors", g.vectors, g.vectors_size, 0)];
    if stenciled {
        wanted.push(("stencil", g.depth, g.render, 1));
    }
    for (name, texture, part, plane) in wanted {
        match copy(host, list, name, texture, part, plane) {
            Some((copied, format)) => {
                if first {
                    let _ = writeln!(r.formats, "{name} format {format} {}x{} {} bytes", part[0], part[1], copied.pixel);
                }
                copies.push(copied);
            }
            None => {
                tracing::warn!(name, "frame generation: a frame could not be recorded");
                *held = None;
                return;
            }
        }
    }
    let line: Vec<String> = g.values.iter().map(f32::to_string).collect();
    let _ = writeln!(r.text, "{}", line.join(" "));
    r.frames.push(copies);
}

fn copy(
    host: &Host,
    list: &ID3D12GraphicsCommandList,
    name: &'static str,
    texture: &ID3D12Resource,
    part: [u32; 2],
    plane: u32,
) -> Option<(Copied, i32)> {
    // SAFETY: a live texture; the outputs are ours.
    let (desc, footprint, row, bytes) = unsafe {
        let desc = texture.GetDesc();
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let (mut row, mut bytes) = (0u64, 0u64);
        host.device.GetCopyableFootprints(&desc, plane, 1, 0, Some(&mut footprint), None, Some(&mut row), Some(&mut bytes));
        (desc, footprint, row, bytes)
    };
    if bytes == 0 || bytes == u64::MAX || u64::from(part[0]) > desc.Width || part[1] > desc.Height {
        return None;
    }
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_READBACK, ..Default::default() };
    let buffer = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: plain creation; an open list of the caller's, the texture in [`READ`] as the caller
    // says, left so. The locations borrow both for the call only. The buffer lives in
    // [`RECORDING`] until the list has run ([`ran`]).
    unsafe {
        host.device
            .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &buffer, D3D12_RESOURCE_STATE_COPY_DEST, None, &mut made)
            .ok()?;
        let made = made?;
        let to = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(&made),
            Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint },
        };
        let from = D3D12_TEXTURE_COPY_LOCATION {
            pResource: std::mem::transmute_copy(texture),
            Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
            Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: plane },
        };
        list.ResourceBarrier(&[transition(texture, READ, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
        list.CopyTextureRegion(&to, 0, 0, 0, &from, None);
        list.ResourceBarrier(&[transition(texture, D3D12_RESOURCE_STATE_COPY_SOURCE, READ)]);
        let pixel = (row / desc.Width) as usize;
        let pitch = footprint.Footprint.RowPitch as usize;
        Some((Copied { name, buffer: made, pitch, pixel, part }, desc.Format.0))
    }
}

/// The list of the last [`take`] was run, with `fence` at `value` behind it: where it was the
/// last frame's, the files are written by a thread of their own.
pub(crate) fn ran(fence: &ID3D12Fence, value: u64) {
    if !on() {
        return;
    }
    let mut held = RECORDING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(recording) = held.take_if(|r| r.frames.len() == FRAMES) else { return };
    drop(held);
    let fence = fence.clone();
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(10);
        // SAFETY: a live fence.
        while unsafe { fence.GetCompletedValue() } < value {
            if Instant::now() > until {
                // The buffers may still be written: never let go.
                std::mem::forget(recording);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        match write(&recording) {
            Ok(to) => {
                tracing::info!(folder = %to.display(), "frame generation: {FRAMES} frames recorded");
                #[link(name = "user32")]
                unsafe extern "system" {
                    fn MessageBeep(kind: u32) -> i32;
                }
                // SAFETY: the system's sound.
                unsafe { MessageBeep(0x40) };
            }
            Err(error) => tracing::warn!(%error, "frame generation: the recorded frames could not be written"),
        }
    });
}

fn write(recording: &Recording) -> std::io::Result<PathBuf> {
    let seconds = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let to = folder().map(|f| f.join(format!("frames-{seconds}"))).unwrap_or_default();
    std::fs::create_dir_all(&to)?;
    std::fs::write(to.join("frames.txt"), &recording.text)?;
    std::fs::write(to.join("formats.txt"), &recording.formats)?;
    for (n, copies) in recording.frames.iter().enumerate() {
        for c in copies {
            let mut data = std::ptr::null_mut();
            // SAFETY: a readback buffer no list writes any more.
            unsafe { c.buffer.Map(0, None, Some(&mut data)) }.map_err(std::io::Error::other)?;
            let row = c.part[0] as usize * c.pixel;
            let mut out = Vec::with_capacity(row * c.part[1] as usize);
            for y in 0..c.part[1] as usize {
                // SAFETY: within the texture's rows, which the buffer holds.
                out.extend_from_slice(unsafe { std::slice::from_raw_parts(data.cast::<u8>().add(y * c.pitch), row) });
            }
            // SAFETY: mapped above.
            unsafe { c.buffer.Unmap(0, None) };
            std::fs::write(to.join(format!("{}-{n}.bin", c.name)), out)?;
        }
    }
    Ok(to)
}
