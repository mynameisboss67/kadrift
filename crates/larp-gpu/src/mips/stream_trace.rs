//! Optional streaming timeline. Never wait for file I/O under the MIPS lock.
//! Use 1 for a file alongside RUST_FRAME_TIMES or supply a fresh path.
//! See reports/agent2.md for fields.

use std::ffi::OsStr;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::time::{Duration, Instant, SystemTime};

struct Event {
    utc_us: u128,
    mono_us: u128,
    frame: u64,
    kind: &'static str,
    data: [u64; 8],
}

static LOST: AtomicU64 = AtomicU64::new(0);

fn trace_path(setting: &OsStr, frames: Option<PathBuf>) -> Option<PathBuf> {
    if setting.is_empty() || setting == "0" {
        return None;
    }
    if setting == "1" {
        return frames
            .filter(|p| p.file_name().is_some())
            .map(|p| p.with_file_name("stream.csv"));
    }
    Some(PathBuf::from(setting))
}

#[test]
fn profile_switch_uses_capture_directory_and_never_a_literal_one() {
    let frames = PathBuf::from("capture").join("frames.csv");
    assert_eq!(trace_path(OsStr::new("0"), Some(frames.clone())), None);
    assert_eq!(trace_path(OsStr::new("1"), None), None);
    assert_eq!(
        trace_path(OsStr::new("1"), Some(frames)),
        Some(PathBuf::from("capture").join("stream.csv"))
    );
    assert_eq!(
        trace_path(OsStr::new("custom.csv"), None),
        Some(PathBuf::from("custom.csv"))
    );
}

fn sink() -> Option<&'static SyncSender<Event>> {
    static TX: OnceLock<Option<SyncSender<Event>>> = OnceLock::new();
    TX.get_or_init(|| {
        let setting = std::env::var_os("LARP_R36_STREAM_CSV")?;
        let path = trace_path(
            &setting,
            std::env::var_os("RUST_FRAME_TIMES").map(PathBuf::from),
        )?;
        let (tx, rx) = mpsc::sync_channel(8192);
        std::thread::Builder::new()
            .name("larp-stream-csv".into())
            .spawn(move || {
                if let Err(e) = std::fs::File::create_new(&path).and_then(|f| write_events(rx, f)) {
                    eprintln!("stream trace {path:?}: {e}");
                }
            })
            .ok()?;
        Some(tx)
    })
    .as_ref()
}

// One DirectStorage job at a time per worker. The destination address can
// be recycled before stats::finished, so correlate on a worker ticket.
thread_local! {
    static TICKET: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

pub fn begin_io() {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    TICKET.set(NEXT.fetch_add(1, Relaxed));
}

pub fn io_id() -> u64 {
    TICKET.get()
}

pub fn end_io() -> u64 {
    TICKET.replace(0)
}

#[test]
fn worker_tickets_do_not_cross_threads_or_survive_completion() {
    begin_io();
    let first = io_id();
    assert_ne!(first, 0);
    let other = std::thread::spawn(|| {
        assert_eq!(io_id(), 0);
        begin_io();
        end_io()
    })
    .join()
    .unwrap();
    assert_ne!(first, other);
    assert_eq!(end_io(), first);
    assert_eq!(io_id(), 0);
}

pub fn enabled() -> bool {
    sink().is_some()
}

#[inline]
pub fn event(kind: &'static str, data: [u64; 8]) {
    if let Some(tx) = sink() {
        send(tx, kind, data);
    }
}

/// Latest finished submission observed in the title frame; this marks a
/// bound on completion, not a per-texture GPU clock or display time.
pub(super) fn fence_progress(frame: u64) {
    static LAST: AtomicU64 = AtomicU64::new(u64::MAX);
    if let Some(tx) = sink()
        && LAST.load(Relaxed) != frame && LAST.swap(frame, Relaxed) != frame
    {
        send(tx, "mip_fence_sample", [crate::host::finished(), crate::host::started(), 0, 0, 0, 0, 0, 0]);
    }
}

#[cold]
fn send(tx: &SyncSender<Event>, kind: &'static str, data: [u64; 8]) {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let frame = crate::frame::current();
    let mono_us = ORIGIN.get_or_init(Instant::now).elapsed().as_micros();
    let utc_us = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default()
        .as_micros();
    if tx
        .try_send(Event {
            utc_us,
            mono_us,
            frame,
            kind,
            data,
        })
        .is_err()
    {
        LOST.fetch_add(1, Relaxed);
    }
}

fn write_events(rx: Receiver<Event>, file: impl Write) -> std::io::Result<()> {
    let mut out = BufWriter::with_capacity(65536, file);
    writeln!(out, "utc_us,frame,event,id,seq,a,b,c,d,e,f,lost_total,mono_us")?;
    let mut last = Instant::now();
    loop {
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok(ev) => {
                let [id, seq, a, b, c, d, e, f] = ev.data;
                writeln!(
                    out,
                    "{},{},{},{id},{seq},{a},{b},{c},{d},{e},{f},{},{}",
                    ev.utc_us,
                    ev.frame,
                    ev.kind,
                    LOST.load(Relaxed),
                    ev.mono_us,
                )?;
                if last.elapsed() < Duration::from_millis(250) {
                    continue;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return out.flush(),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        out.flush()?;
        last = Instant::now();
    }
}

#[test]
fn csv_preserves_handle_bits_and_flushes_on_close() {
    let (tx, rx) = mpsc::sync_channel(1);
    tx.send(Event {
        utc_us: 8,
        mono_us: 6,
        frame: 9,
        kind: "read",
        data: [u64::MAX, 1, 2, 3, 4, 5, 6, 7],
    })
    .unwrap();
    drop(tx);
    let mut out = Vec::new();
    write_events(rx, &mut out).unwrap();
    let text = String::from_utf8(out).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with("8,9,read,18446744073709551615,1,2,3,4,5,6,7,")
    );
}
