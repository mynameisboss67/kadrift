//! Opt-in log of every time between the title's presents, for 1% lows and
//! stutter counts that the frame line's per-second average hides.
//!
//! `RUST_FRAME_TIMES=<path>`: a CSV with one row per presented title frame,
//! `seconds,ms`: seconds since the first present and the time since the
//! present before, in milliseconds. Rows are kept in memory and written once
//! a second by a bounded writer behind the frame line; a
//! minute of 60 frames a second is about 50 KB.

use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

struct Log {
    writer: Writer,
    started: Option<Instant>,
    last_round3_clock_mark: Option<Instant>,
    round3_clock: bool,
    rows: Vec<(f64, f64)>,
}

fn log() -> Option<&'static Mutex<Log>> {
    static LOG: OnceLock<Option<Mutex<Log>>> = OnceLock::new();
    LOG.get_or_init(|| {
        let path = std::env::var_os("RUST_FRAME_TIMES")?;
        match std::fs::File::create(&path) {
            Ok(file) => {
                let mut out = std::io::BufWriter::new(file);
                let _ = writeln!(out, "seconds,ms");
                let _ = out.flush();
                tracing::info!(path = %std::path::Path::new(&path).display(), "frame times: one row per presented frame");
                Some(Mutex::new(Log {
                    writer: Writer::new(out),
                    started: None,
                    last_round3_clock_mark: None,
                    round3_clock: std::env::var("LARP_ROUND3_FIELD").as_deref() == Ok("1"),
                    rows: Vec::with_capacity(256),
                }))
            }
            Err(error) => {
                tracing::warn!(%error, "frame times: the file could not be made");
                None
            }
        }
    })
    .as_ref()
}

/// Correlate this recording's monotonic clock with UTC only for the opt-in
/// field capture. The parser bounds bracket width and rejects clock steps.
fn round3_clock_mark(origin: Instant) {
    let before = Instant::now();
    let utc = SystemTime::now();
    let after = Instant::now();
    let bracket = after.duration_since(before);
    let midpoint = before + bracket / 2;
    if let (Ok(epoch), Some(elapsed)) = (
        utc.duration_since(UNIX_EPOCH),
        midpoint.checked_duration_since(origin),
    ) {
        tracing::info!(
            mono_us = elapsed.as_micros() as u64,
            utc_us = epoch.as_micros() as u64,
            bracket_us = bracket.as_micros() as u64,
            "round3 field frame clock"
        );
        let [first, first_bytes, close, close_bytes, at_submit, at_submit_bytes, no_upload] = crate::bufobj::round3_upload_totals();
        let (mips, saved) = crate::detile_gpu::wave_totals();
        if let Some(mem) = crate::cardmem::figures() {
            tracing::info!(used_mib = mem.used >> 20, budget_mib = mem.budget >> 20,
                available_ram_mib = ?crate::host::available_physical_ram().map(|n| n >> 20),
                "round3.2 memory sample");
        }
        let [rewrites, avoided] = crate::shadow::rewrite_counts();
        tracing::info!(
            reuse_pending_total = rewrites,
            staging_bytes_avoided_total = avoided,
            mip_dispatches_total = mips,
            mip_transitions_saved_total = saved,
            object_first_upload_requests_total = first,
            object_first_requested_bytes_total = first_bytes,
            object_close_upload_requests_total = close,
            object_close_requested_bytes_total = close_bytes,
            object_at_submit_upload_requests_total = at_submit,
            object_at_submit_requested_bytes_total = at_submit_bytes,
            object_no_upload_requests_total = no_upload,
            "round3 field counters"
        );
    }
}

/// A title frame was presented at `now`, `interval` after the one before.
pub(crate) fn note(now: std::time::Instant, interval: std::time::Duration) {
    // Same title present and timestamp for F9 and an explicitly requested CSV.
    // F9 never opens the file or enables recording.
    crate::overlay::perf::frame(now, interval);
    let Some(log) = log() else { return };
    let mut log = log.lock().unwrap_or_else(|e| e.into_inner());
    let started = *log.started.get_or_insert(now - interval);
    log.rows.push(((now - started).as_secs_f64(), interval.as_secs_f64() * 1e3));
    if log.round3_clock && log.last_round3_clock_mark.is_none_or(|last| {
        now.saturating_duration_since(last) >= Duration::from_secs(5)
    }) {
        log.last_round3_clock_mark = Some(now);
        round3_clock_mark(started);
    }
}

type Batch = Vec<(f64, f64)>;
type FileOut = std::io::BufWriter<std::fs::File>;
enum Job { Rows(Batch), Drain(std::sync::mpsc::Sender<()>) }
enum Writer {
    Inline(FileOut),
    Background(std::sync::mpsc::SyncSender<Job>),
}

fn write_rows(out: &mut impl Write, rows: &[(f64, f64)]) -> std::io::Result<()> {
    for &(seconds, ms) in rows { writeln!(out, "{seconds:.4},{ms:.3}")?; }
    out.flush()
}
impl Writer {
    fn new(out: FileOut) -> Self {
        let (tx,rx)=std::sync::mpsc::sync_channel(4);
        let mut file=match out.get_ref().try_clone(){
            Ok(file)=>std::io::BufWriter::new(file),
            Err(_)=>return Self::Inline(out),
        };
        let worker=std::thread::Builder::new().name("frame-csv".into()).spawn(move||{
            let mut max_us=0u128;
            let mut total_us=0u128;
            let mut writes=0u64;
            while let Ok(job)=rx.recv() {
                match job {
                    Job::Rows(rows)=>{
                        let before=Instant::now();
                        if let Err(e)=write_rows(&mut file,&rows) {tracing::error!(%e,"CSV writer failed");break;}
                        let us=before.elapsed().as_micros();
                        max_us=max_us.max(us); total_us+=us; writes+=1;
                        if writes.is_multiple_of(30){tracing::info!(writes,mean_us=(total_us/writes as u128) as u64,max_us=max_us as u64,"Kto frame log I/O");}
                    }
                    Job::Drain(done)=>{let _=done.send(());}
                }
            }
        });
        if worker.is_ok(){Self::Background(tx)}else{Self::Inline(out)}
    }
}

pub(crate) fn flush() {
    let Some(log)=log() else{return};
    let mut log=log.lock().unwrap_or_else(|e| e.into_inner());
    let Log{writer,rows,..}=&mut *log;
    if rows.is_empty(){return}
    match writer {
        Writer::Inline(out)=>{
            if let Err(e)=write_rows(out,rows){tracing::error!(%e,"CSV write failed");}
            rows.clear();
        }
        Writer::Background(tx)=>{
            let pending=std::mem::replace(rows,Vec::with_capacity(128));
            match tx.try_send(Job::Rows(pending)) {
                Ok(())=>{},
                Err(std::sync::mpsc::TrySendError::Full(Job::Rows(batch)))=>{
                    // Do not wait on a stalled disk in Present. Maintain order until the next flush.
                    if batch.len()<32768 {*rows=batch;}else{tracing::error!("CSV incomplete: I/O queue stalled");}
                }
                Err(_)=>tracing::error!("CSV incomplete: worker unavailable"),
            }
        }
    }
}

pub fn finish() {
    flush();
    let Some(log)=log() else{return};
    let (tx,rx)=std::sync::mpsc::channel();
    if let Writer::Background(worker)=&log.lock().unwrap_or_else(|e|e.into_inner()).writer {
        if worker.try_send(Job::Drain(tx)).is_ok(){let _=rx.recv_timeout(Duration::from_secs(2));}
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn benchmark_batch_matches_frame_csv(){
        let mut raw=Vec::new();
        super::write_rows(&mut raw,&[(0.031,31.0),(2.352536,2321.536)]).unwrap();
        assert_eq!(raw,b"0.0310,31.000\n2.3525,2321.536\n");
    }
}
