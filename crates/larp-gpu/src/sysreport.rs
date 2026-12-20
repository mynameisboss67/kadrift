//! What a player's log should say without a second question (8 December: reports came
//! without their PC's figures, and several crashes were a page file too small for the run,
//! a game on a hard disk, or a driver cache that never filled):
//!
//! - [`system`] at the start: Windows' build, the PC's memory and what Windows may commit
//!   (RAM plus page file), the kind of drive the game and the cache are on, AMD's shader
//!   cache, with an advisor line where one of them is short;
//! - [`health`] once a minute in the world: frame rate, the process's memory, what the
//!   system has committed, the card's memory and the pipelines being made.

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

/// What the run commits at 1440p on Series X (measured 8 December: 23 GB private and 16 GB
/// of the title's memory mapped): below this, RAM plus page file runs out.
const RUN_COMMIT_GB: u64 = 40;

fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

/// The PC's memory: physical total and free, the commit limit (RAM plus page file) and what
/// is still free of it.
pub(crate) fn memory_status() -> Option<[u64; 4]> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a structure of the size its length field says.
    (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some([m.ullTotalPhys, m.ullAvailPhys, m.ullTotalPageFile, m.ullAvailPageFile])
}

/// The process's commit (private bytes) and working set.
fn process_memory() -> Option<[u64; 2]> {
    use windows_sys::Win32::System::ProcessStatus::{K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    let mut c: PROCESS_MEMORY_COUNTERS = unsafe { std::mem::zeroed() };
    c.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
    // SAFETY: our own process; a structure of the size `cb` says.
    (unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) } != 0)
        .then_some([c.PagefileUsage as u64, c.WorkingSetSize as u64])
}

/// A string value of `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`, or a DWORD as text.
fn windows_value(name: &str) -> Option<String> {
    machine_value("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion", name)
}

/// A string or DWORD value (as text) under `HKLM\<key>`; `None` where it is not set.
fn machine_value(key: &str, name: &str) -> Option<String> {
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW};
    let key: Vec<u16> = key.encode_utf16().chain([0]).collect();
    let value: Vec<u16> = name.encode_utf16().chain([0]).collect();
    let mut buffer = [0u16; 128];
    let mut size = (buffer.len() * 2) as u32;
    let mut kind = 0u32;
    // SAFETY: terminated names, a buffer of `size` bytes.
    let r = unsafe {
        RegGetValueW(HKEY_LOCAL_MACHINE, key.as_ptr(), value.as_ptr(), RRF_RT_REG_SZ | RRF_RT_REG_DWORD, &mut kind, buffer.as_mut_ptr().cast(), &mut size)
    };
    if r != 0 {
        return None;
    }
    if kind == 4 {
        // REG_DWORD
        return Some(u32::from_le_bytes([buffer[0] as u8, (buffer[0] >> 8) as u8, buffer[1] as u8, (buffer[1] >> 8) as u8]).to_string());
    }
    let n = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..n]))
}

/// The drive a path is on: its root, whether it has a seek penalty (a spinning disk), and its
/// free space. `None` for the penalty where the drive does not say.
fn drive(path: &Path) -> Option<(String, Option<bool>, u64)> {
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        CreateFileW, FILE_SHARE_READ, FILE_SHARE_WRITE, GetDiskFreeSpaceExW, GetVolumePathNameW, OPEN_EXISTING,
    };
    use windows_sys::Win32::System::IO::DeviceIoControl;
    use windows_sys::Win32::System::Ioctl::{
        DEVICE_SEEK_PENALTY_DESCRIPTOR, IOCTL_STORAGE_QUERY_PROPERTY, PropertyStandardQuery,
        STORAGE_PROPERTY_QUERY, StorageDeviceSeekPenaltyProperty,
    };
    let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
    let mut root = [0u16; 260];
    // SAFETY: a terminated path and a buffer of its length.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), root.as_mut_ptr(), root.len() as u32) } == 0 {
        return None;
    }
    let n = root.iter().position(|&c| c == 0).unwrap_or(root.len());
    let root_text = String::from_utf16_lossy(&root[..n]);
    let mut free = 0u64;
    // SAFETY: a terminated root; the other outputs left out.
    unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) };
    // `\\.\C:` for a drive letter; other mount points are not asked.
    let letter = root_text.chars().next().filter(|c| c.is_ascii_alphabetic() && root_text.get(1..2) == Some(":"));
    let penalty = letter.and_then(|l| {
        let device: Vec<u16> = format!("\\\\.\\{l}:").encode_utf16().chain([0]).collect();
        // SAFETY: a terminated device name; no access asked, only a query.
        let h = unsafe {
            CreateFileW(device.as_ptr(), 0, FILE_SHARE_READ | FILE_SHARE_WRITE, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut())
        };
        if h == INVALID_HANDLE_VALUE {
            return None;
        }
        let query = STORAGE_PROPERTY_QUERY {
            PropertyId: StorageDeviceSeekPenaltyProperty,
            QueryType: PropertyStandardQuery,
            AdditionalParameters: [0],
        };
        let mut answer: DEVICE_SEEK_PENALTY_DESCRIPTOR = unsafe { std::mem::zeroed() };
        let mut got = 0u32;
        // SAFETY: our handle; the query and answer structures of the sizes given.
        let ok = unsafe {
            DeviceIoControl(
                h,
                IOCTL_STORAGE_QUERY_PROPERTY,
                (&raw const query).cast(),
                size_of::<STORAGE_PROPERTY_QUERY>() as u32,
                (&raw mut answer).cast(),
                size_of::<DEVICE_SEEK_PENALTY_DESCRIPTOR>() as u32,
                &mut got,
                std::ptr::null_mut(),
            )
        } != 0;
        // SAFETY: our handle.
        unsafe { CloseHandle(h) };
        ok.then_some(answer.IncursSeekPenalty)
    });
    Some((root_text, penalty, free))
}

/// AMD's shader cache (`%LOCALAPPDATA%\AMD\DxcCache`): its files, size and newest write.
fn amd_shader_cache() -> Option<(u64, u64, std::time::SystemTime)> {
    let dir = Path::new(&std::env::var_os("LOCALAPPDATA")?).join("AMD").join("DxcCache");
    let mut files = 0u64;
    let mut bytes = 0u64;
    let mut newest = std::time::UNIX_EPOCH;
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let Ok(meta) = e.metadata() else { continue };
            if meta.is_dir() {
                stack.push(e.path());
            } else {
                files += 1;
                bytes += meta.len();
                if let Ok(m) = meta.modified() {
                    newest = newest.max(m);
                }
            }
        }
    }
    Some((files, bytes, newest))
}

/// The system report at the start: printed in the log's head and kept for crash reports.
/// Returns its lines.
pub fn system(title_dir: &Path, cache_dir: Option<&Path>) -> String {
    let mut lines = Vec::new();
    let mut advice = Vec::new();
    let build = windows_value("CurrentBuild").unwrap_or_default();
    let ubr = windows_value("UBR").unwrap_or_default();
    let version = windows_value("DisplayVersion").unwrap_or_default();
    let windows = if build.parse::<u32>().is_ok_and(|b| b >= 22000) { "Windows 11" } else { "Windows 10" };
    lines.push(format!("windows        {windows} {version} (build {build}.{ubr})"));
    if let Some([total, free, limit, limit_free]) = memory_status() {
        lines.push(format!(
            "memory         RAM {:.1} GB ({:.1} GB free); RAM plus page file {:.1} GB ({:.1} GB free)",
            gb(total),
            gb(free),
            gb(limit),
            gb(limit_free)
        ));
        if gb(limit) < RUN_COMMIT_GB as f64 + 8.0 {
            advice.push(format!(
                "RAM plus page file is {:.0} GB; the run commits about {RUN_COMMIT_GB} GB: set Windows' page file to \
                 \"System managed\" (or larger) against \"memory allocation failed\" and crashes after some minutes",
                gb(limit)
            ));
        }
    }
    // Windows' GPU timeout (TDR): how long a hung card may stand before the
    // run ends with a device removal, and whether it ends at all (level 0: the
    // PC freezes instead). Read only; unset values are Windows' defaults.
    let tdr = |name| machine_value("SYSTEM\\CurrentControlSet\\Control\\GraphicsDrivers", name);
    let (level, delay, ddi) = (tdr("TdrLevel"), tdr("TdrDelay"), tdr("TdrDdiDelay"));
    lines.push(format!(
        "gpu timeout    TdrLevel {}, TdrDelay {} s, TdrDdiDelay {} s",
        level.as_deref().unwrap_or("3 (default)"),
        delay.as_deref().unwrap_or("2 (default)"),
        ddi.as_deref().unwrap_or("5 (default)")
    ));
    if level.as_deref() == Some("0") {
        advice.push(
            "Windows' GPU timeout is off (TdrLevel 0): a GPU hang freezes or blue-screens the PC instead of ending \
             the run with a device removal"
                .to_owned(),
        );
    }
    if delay.as_deref().and_then(|d| d.parse::<u32>().ok()).is_some_and(|d| d < 2) {
        advice.push(
            "Windows' GPU timeout (TdrDelay) is below its default of 2 s: long first shader compiles and heavy \
             frames end in a device removal sooner"
                .to_owned(),
        );
    }
    for (what, path) in [("game", Some(title_dir)), ("cache", cache_dir)] {
        let Some(path) = path else { continue };
        if let Some((root, penalty, free)) = drive(path) {
            let kind = match penalty {
                Some(true) => "a hard disk (seek penalty)",
                Some(false) => "an SSD",
                None => "a drive that does not say",
            };
            lines.push(format!("drive          the {what} on {root}: {kind}, {:.0} GB free", gb(free)));
            if penalty == Some(true) && what == "game" {
                advice.push(format!(
                    "the game is on a hard disk ({root}): cutscenes that do not render and crashes at loading screens \
                     have come from that; move it to an SSD"
                ));
            }
            if what == "cache" && gb(free) < 10.0 {
                advice.push(format!("only {:.0} GB free where the cache is ({root}): the shaders need room", gb(free)));
            }
        }
    }
    // Game files whose absence is known to stop the game later (crash offsets
    // tracked down by players, 8.12.): told now, by their presence and size
    // only (nothing of them is read).
    let ttdb = title_dir.join("data").join("ttdb").join("graphics").join("ttdb_graphics.ttpf");
    if title_dir.join("data").join("ttdb").is_dir() {
        match std::fs::metadata(&ttdb) {
            Ok(m) if m.len() == 34_411_776 => {}
            Ok(m) => advice.push(format!(
                "the game's file data\\ttdb\\graphics\\ttdb_graphics.ttpf has {} bytes, not 34,411,776: the game stops a \
                 few seconds after the title screen with it so; copy the game's files again",
                m.len()
            )),
            Err(_) => advice.push(
                "the game's folder has no data\\ttdb\\graphics\\ttdb_graphics.ttpf (an incomplete copy): the game stops \
                 a few seconds after the title screen without it; copy the game's files again"
                    .to_owned(),
            ),
        }
    }
    if !title_dir.join("appdata0.rpf").is_file() {
        advice.push(
            "no appdata0.rpf beside game_scarlett_master.exe: the game cannot mount its packages and stops at once; \
             keep the exe in the folder of the .rpf files"
                .to_owned(),
        );
    }
    match amd_shader_cache() {
        Some((files, bytes, newest)) => {
            let age = newest.elapsed().map_or(String::from("?"), |d| format!("{} h", d.as_secs() / 3600));
            lines.push(format!(
                "shader cache   AMD's DxcCache: {files} files, {:.1} GB, newest written {age} ago",
                gb(bytes)
            ));
        }
        None => lines.push("shader cache   AMD's DxcCache: not there (not an AMD card, or the driver keeps none)".to_owned()),
    }
    for line in &lines {
        println!("{line}");
        tracing::info!("system: {}", line.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    for a in &advice {
        println!("advisor        {a}");
        tracing::warn!("[advisor] {a}");
    }
    let mut out = lines.join("\n");
    for a in &advice {
        out.push_str("\nadvisor: ");
        out.push_str(a);
    }
    out
}

/// Once a minute (from the frame line, every five seconds): the run's health in one line.
pub(crate) fn health(fps: f64, draws: f64) {
    const EVERY_MS: u64 = 60_000;
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let now = crate::host::now_ms();
    let next = NEXT.load(Ordering::Relaxed);
    if now < next || NEXT.compare_exchange(next, now + EVERY_MS, Ordering::Relaxed, Ordering::Relaxed).is_err() {
        return;
    }
    crate::list::report_draw_spares();
    // Windows charges every graphics allocation (the card's memory and the
    // PC's the driver counts for it) to the process's commit, so that it may
    // be moved out: measured 8.12., 10.9 GB of write-combined commit, 1.4 GB
    // of it resident, against 10.1 + 0.9 GB in use. Said beside the commit,
    // so that a log does not read it as the layer's RAM.
    let graphics = crate::host::host()
        .and_then(|h| h.video_memory_groups())
        .map(|[own, shared]| own[1] + shared[1]);
    let process = process_memory().map_or(String::from("?"), |[commit, ws]| match graphics {
        Some(g) => format!(
            "committed {:.1} GB ({:.1} GB of it graphics memory Windows charges, not RAM), resident {:.1} GB",
            gb(commit),
            gb(g),
            gb(ws)
        ),
        None => format!("committed {:.1} GB, resident {:.1} GB", gb(commit), gb(ws)),
    });
    let system = memory_status().map_or(String::from("?"), |[_, free, limit, limit_free]| {
        format!("RAM free {:.1} GB, commit {:.1} of {:.1} GB", gb(free), gb(limit - limit_free), gb(limit))
    });
    let card = crate::cardmem::figures().map_or(String::from("?"), |f| {
        format!("{:.1} of {:.1} GB", gb(f.used), gb(f.budget))
    });
    // The PC's memory the driver counts for the card (D3D12 heaps in system
    // memory: upload, readback, and what was moved out of the card): part of
    // the process's commit that larp's own accounts do not show.
    let shared = crate::host::host()
        .and_then(|h| h.video_memory_groups())
        .map_or(String::from("?"), |[_, shared]| format!("{:.1} GB", gb(shared[1])));
    let [made, loaded, making, waiting] = crate::pipeline::host_counts();
    // What of the pipelines stays in memory: host pipelines alive now (the
    // driver keeps code and state for each), and the shader table, which
    // lets go of nothing (the title's containers, our translations).
    let [graphics, compute] = crate::pipeline::alive_host();
    let [containers, container_bytes, translations, translated_bytes] = crate::pipeline::kept();
    tracing::info!(
        "health: {fps:.1} fps at {draws:.0} draws; process {process}; system {system}; card memory {card}; PC memory \
         the driver counts for the card {shared}; pipelines {} made or loaded since the start ({making} being made, \
         {waiting} waiting), alive now {graphics} graphics and {compute} compute; shaders kept {containers} \
         ({:.2} GB) and translations {translations} ({:.2} GB)",
        made + loaded,
        gb(container_bytes),
        gb(translated_bytes)
    );
}
