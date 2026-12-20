//! Opt-in one-shot HLE file-read probe. It does not modify read scheduling or
//! dereference title-provided pointers. The normal case is one false atomic.
mod sample;
pub(super) use sample::Kind;

use sample::{LIMIT, Phases, Quota, Record, ResultKind, Win32};
use std::cell::RefCell;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime};
use windows_sys::Win32::{
    Foundation::{ERROR_IO_PENDING, GetLastError, SetLastError},
    System::{
        Performance::{QueryPerformanceCounter, QueryPerformanceFrequency},
        Threading::GetCurrentThreadId,
    },
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static DATA: OnceLock<Data> = OnceLock::new();
const WINDOW: Duration = Duration::from_secs(12);
const GRACE: Duration = Duration::from_millis(450);

struct Data {
    tx: mpsc::SyncSender<Record>,
    quota: Quota,
}

pub(super) fn configure() {
    static INITIALIZED: OnceLock<()> = OnceLock::new();
    INITIALIZED.get_or_init(|| {
        if std::env::var("LARP_KTO39_HLE_IO_TRACE").as_deref() != Ok("1") {
            return;
        }
        let failure = |why: &'static str| tracing::warn!(why, "Kto 3.9 HLE I/O probe not armed");
        let Some(frames) = std::env::var_os("RUST_FRAME_TIMES").map(PathBuf::from) else {
            return failure("RUST_FRAME_TIMES must name the separate diagnostic run's frames.csv");
        };
        let Some(name) = frames.file_name() else {
            return failure("RUST_FRAME_TIMES has no file name");
        };
        if name.eq_ignore_ascii_case("hle-io.csv") {
            return failure("diagnostic output would collide with RUST_FRAME_TIMES");
        }
        let delay = match std::env::var("LARP_KTO39_HLE_IO_AFTER_S") {
            Err(std::env::VarError::NotPresent) => 0u64,
            Ok(s) => match s.trim().parse::<u64>() {
                Ok(n @ 0..=3600) => n,
                _ => return failure("LARP_KTO39_HLE_IO_AFTER_S must be 0..=3600"),
            },
            _ => return failure("LARP_KTO39_HLE_IO_AFTER_S must be text"),
        };
        let csv = frames.with_file_name("hle-io.csv");
        let mut hz = 0i64;
        // SAFETY: local output value, supported on this runtime's Windows targets.
        if unsafe { QueryPerformanceFrequency(&mut hz) } == 0 || hz <= 0 {
            return failure("QPC frequency unavailable");
        }
        let (tx, rx) = mpsc::sync_channel(LIMIT);
        if DATA.set(Data { tx, quota: Quota::default() }).is_err() {
            return failure("already initialized");
        }
        if std::thread::Builder::new().name("kto39-hle-io".into()).spawn(move || {
            // Reserve a new file without overwriting an earlier run. Record all
            // rows and flush on this thread, only after the capture window.
            let result = std::fs::OpenOptions::new().create_new(true).write(true).open(csv)
                .and_then(|file| collect(rx, file, hz, delay));
            if let Err(e) = result {
                tracing::warn!(kind = ?e.kind(), code = ?e.raw_os_error(), "Kto 3.9 HLE I/O probe could not save; see TESTS/hle-io");
            }
        }).is_err() {
            failure("separate capture thread could not start");
        }
    });
}

fn qpc() -> Option<u64> {
    let mut counter = 0i64;
    // SAFETY: reads and restores the caller's Windows thread-local error.
    // QueryPerformanceCounter writes one i64 to our local.
    let ok = unsafe {
        let saved = GetLastError();
        let ok = QueryPerformanceCounter(&mut counter);
        SetLastError(saved);
        ok
    };
    (ok != 0).then(|| u64::try_from(counter).ok()).flatten()
}

/// QPC bracket around the UTC observation, to align with relative ETL time.
fn anchor() -> (Option<u64>, u128, Option<u64>) {
    let lo = qpc();
    let utc_ns = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default().as_nanos();
    (lo, utc_ns, qpc())
}

fn collect(rx: mpsc::Receiver<Record>, file: std::fs::File, hz: i64, delay: u64) -> std::io::Result<()> {
    tracing::info!(delay_s = delay, window_s = WINDOW.as_secs(), quota_per_api = sample::PER_KIND,
        "Kto 3.9 HLE I/O probe armed (diagnostic capture, not clean A/B)");
    std::thread::sleep(Duration::from_secs(delay));
    let open = anchor();
    ACTIVE.store(true, Ordering::Release);
    std::thread::sleep(WINDOW);
    ACTIVE.store(false, Ordering::Release);
    let close = anchor();

    let end = Instant::now() + GRACE;
    let mut rows = Vec::new();
    while rows.len() < LIMIT {
        match rx.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok(row) => rows.push(row),
            Err(_) => break,
        }
    }
    let (admitted, skipped) = DATA.get().map_or_else(Default::default, |d| d.quota.counts());
    let saved = rows.len();
    let mut out = BufWriter::with_capacity(65_536, file);
    writeln!(out, "# qpc_hz={hz}; pid={}; quota_per_api={}", std::process::id(), sample::PER_KIND)?;
    for (tag, (lo, utc, hi)) in [("open", open), ("close", close)] {
        writeln!(out, "# {tag}_qpc_before={}; {tag}_utc_ns={utc}; {tag}_qpc_after={}", lo.unwrap_or(0), hi.unwrap_or(0))?;
    }
    writeln!(out, "# admitted_readfile={}; admitted_fread={}; omitted_readfile={}; omitted_fread={}; rows={saved}; not_completed_in_grace={}",
        admitted[0], admitted[1], skipped[0], skipped[1], (admitted[0] + admitted[1]).saturating_sub(saved))?;
    writeln!(out, "{}", sample::HEADER)?;
    for row in rows {
        row.write(&mut out)?;
    }
    out.flush()?;
    tracing::info!(saved, omitted = skipped[0] + skipped[1], "Kto 3.9 HLE I/O probe saved");
    Ok(())
}

pub(super) struct Probe {
    data: &'static Data,
    kind: Kind,
    tid: u32,
    frame: u64,
    qpc: Option<u64>,
    requested: u64,
    phases: RefCell<Phases>,
}

#[inline]
pub(super) fn begin(kind: Kind, requested: u64) -> Option<Probe> {
    if !ACTIVE.load(Ordering::Acquire) {
        return None;
    }
    let data = DATA.get()?;
    if !data.quota.take(kind) {
        return None;
    }
    // SAFETY: reads the current thread's ID, preserving its last error.
    let tid = unsafe {
        let saved = GetLastError();
        let tid = GetCurrentThreadId();
        SetLastError(saved);
        tid
    };
    Some(Probe {
        data, kind, tid, frame: larp_gpu::frame::current(), qpc: qpc(), requested,
        phases: RefCell::new(Phases::default()),
    })
}

impl Probe {
    pub(super) fn stamp(&self) -> Option<u64> { qpc() }

    pub(super) fn lock(&self, from: Option<u64>, to: Option<u64>) {
        self.phases.borrow_mut().lock(from, to);
    }

    pub(super) fn read(&self, from: Option<u64>, to: Option<u64>, bytes: u64) {
        self.phases.borrow_mut().read(from, to, bytes);
    }

    pub(super) fn win32(self, value: i32, error: u32, overlapped: bool) {
        let outcome = if value != 0 {
            Win32::Success
        } else if error == ERROR_IO_PENDING {
            Win32::Pending(error)
        } else {
            Win32::Error(error)
        };
        self.finish(ResultKind::Win32 { outcome, overlapped });
    }

    pub(super) fn crt(self, items: u64) {
        self.finish(ResultKind::Crt { items });
    }

    fn finish(self, result: ResultKind) {
        let record = Record {
            kind: self.kind, tid: self.tid, frame_begin: self.frame, frame_end: larp_gpu::frame::current(),
            begin: self.qpc, end: qpc(), phases: self.phases.into_inner(), requested: self.requested, result,
        };
        // Bounded, no wait and no string formatting at the producer. The
        // normal capacity is enough for all admitted calls; the receiver may
        // have stopped after the grace period. No change to Win32's result.
        // SAFETY: preserve the calling thread's status around diagnostics.
        unsafe {
            let saved = GetLastError();
            let _ = self.data.tx.try_send(record);
            SetLastError(saved);
        }
    }
}
