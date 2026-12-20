//! Diagnostics builds: what the storage requests are and where their time
//! goes, printed with the GPU side's report every five seconds
//! (`larp_gpu::on_report`). Requests by kind (zlib, BCPack by BC format,
//! both, plain) with their destination bytes, destination sizes, the
//! sources (file or memory), each request's time by phase (exclusive:
//! the phase a stretch is in when it ends is charged it alone), the waits
//! (in the queue before a worker takes the request; from the title's
//! Submit to the status entry it polls), the queue's depth, the staging
//! refusals and the decoded-result store's counts. Release builds only time phases
//! when the optional streaming timeline is enabled.

use std::cell::Cell;
use std::time::Instant;
use larp_gpu::mips::stream_trace;

const PHASES: usize = 6;
thread_local! {
    /// The phase this worker is in and since when, and the nanoseconds
    /// charged to each phase of its request so far.
    static NOW: Cell<(Option<Phase>, Option<Instant>)> = const { Cell::new((None, None)) };
    static SPENT: Cell<[u64; PHASES]> = const { Cell::new([0; PHASES]) };
}

/// Charges the stretch since the last boundary to the phase it was in;
/// `next` is the phase from now.
fn boundary(next: Option<Phase>) -> Option<Phase> {
    let now = Instant::now();
    let (phase, since) = NOW.get();
    if let (Some(phase), Some(since)) = (phase, since) {
        let mut spent = SPENT.get();
        spent[phase as usize] += now.duration_since(since).as_nanos() as u64;
        SPENT.set(spent);
    }
    NOW.set((next, Some(now)));
    phase
}

/// Runs `f` in `phase`; a phase inside it takes its own stretch.
pub(crate) fn timed<T>(phase: Phase, f: impl FnOnce() -> T) -> T {
    #[cfg(not(feature = "diagnostics"))]
    if !stream_trace::enabled() { return f(); }
    let reading = matches!(phase, Phase::Read) && stream_trace::enabled() && stream_trace::io_id() != 0;
    if reading {
        stream_trace::event("read_start", [stream_trace::io_id(), 0, 0, 0, 0, 0, 0, 0]);
    }
    let outer = boundary(Some(phase));
    let result = f();
    boundary(outer);
    if reading {
        stream_trace::event("read_end", [stream_trace::io_id(), 0, 0, 0, 0, 0, 0, 0]);
    }
    result
}


thread_local! {
    static ARCHIVE: Cell<u64> = const { Cell::new(0) };
    static QUEUE: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
}

fn trace_start(queued: Instant) {
    stream_trace::begin_io();
    ARCHIVE.set(0);
    QUEUE.set((larp_gpu::frame::current(), queued.elapsed().as_micros() as u64));
    SPENT.set([0; PHASES]);
    NOW.set((None, None));
}

fn trace_finish(r: &super::Request, served: Served, ns: [u64; PHASES]) {
    let (frame, wait_us) = QUEUE.get();
    let ticket = stream_trace::end_io();
    let [read, inflate, unpack, write, store, publish] = ns;
    stream_trace::event("io", [ticket, frame, wait_us, read, inflate, unpack, store, publish]);
    stream_trace::event("source", [ticket, frame, r.source_size as u64, r.destination_size as u64,
        r.options, served as u64, write, r.offset]);
    if ARCHIVE.get() != 0 {
        stream_trace::event("archive", [ticket, frame, ARCHIVE.get(), r.offset, 0, 0, 0, 0]);
    }
}


/// Where a worker's time goes while it runs a request.
#[derive(Clone, Copy)]
pub(super) enum Phase {
    /// Reading the source file (or a memory source into a buffer).
    Read,
    Inflate,
    /// BCPack.
    Unpack,
    /// Writing the destination: everything in `into_destination` outside
    /// the decode it runs (page arrays, views, a buffer's copy).
    Write,
    /// Looking up and reading the decoded-result store, and copying a
    /// decoded result for it.
    Store,
    /// CPU time inside mip landing, including any waits, not GPU completion.
    Publish,
}

/// How a request was served.
#[derive(Clone, Copy)]
pub(super) enum Served {
    /// No decoding: read (or copied) into the destination.
    Plain,
    /// Inflated and/or unpacked.
    Decoded,
    /// Its decoded bytes came from the store.
    Stored,
    Failed,
}

#[cfg(feature = "diagnostics")]
pub(super) use on::*;

#[cfg(not(feature = "diagnostics"))]
pub(super) use off::*;

#[cfg(not(feature = "diagnostics"))]
mod off {
    use super::{Instant, Served, SPENT, boundary, stream_trace, trace_finish, trace_start};

    /// Take a timestamp only in trace runs.
    #[derive(Clone, Copy)]
    pub(crate) struct Stamp(Option<Instant>);

    impl Stamp {
        pub(crate) fn now() -> Stamp {
            Stamp(stream_trace::enabled().then(Instant::now))
        }
    }

    pub(crate) fn started(queued: Stamp) {
        if let Some(at) = queued.0 { trace_start(at); }
    }

    pub(crate) fn finished(request: &super::super::Request, served: Served) {
        if stream_trace::enabled() {
            boundary(None);
            trace_finish(request, served, SPENT.replace([0; super::PHASES]));
        }
    }
    pub(crate) fn status_written(_: Stamp) {}
    pub(crate) fn depth(_: usize) {}
    pub(crate) fn refused() {}
    pub(crate) fn file_wait_span() {}
    pub(crate) fn archive_bytes(n: usize) {
        if stream_trace::enabled() { super::ARCHIVE.set(super::ARCHIVE.get() + n as u64); }
    }
    pub(crate) fn payload_bytes(_: usize) {}
}

#[cfg(feature = "diagnostics")]
mod on {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    use std::time::Instant;

    use super::super::{BCPACK, MEMORY_SOURCE, Request, ZLIB, store};
    use super::{PHASES, SPENT, Served, boundary, stream_trace, trace_finish, trace_start};

    /// When a request or status entry was submitted.
    #[derive(Clone, Copy)]
    pub(crate) struct Stamp(Instant);

    impl Stamp {
        pub(crate) fn now() -> Stamp {
            Stamp(Instant::now())
        }
    }

    /// Plain, decoded, stored (failed requests are counted, not timed).
    const SERVED: usize = 3;
    /// Kinds: plain, zlib, BCPack by BC format (2 + format), zlib then
    /// BCPack (18 + format).
    const KINDS: usize = 34;
    /// Destination sizes: up to 4 KiB, 16, 64, 256 KiB, 1, 4, 16 MiB, more.
    const SIZES: usize = 8;

    static REQUESTS: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    static BYTES: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
    static BY_SIZE: [AtomicU64; SIZES] = [const { AtomicU64::new(0) }; SIZES];
    /// File and memory sources.
    static SOURCES: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];
    static ARCHIVE_BYTES: AtomicU64 = AtomicU64::new(0);
    static PAYLOAD_BYTES: AtomicU64 = AtomicU64::new(0);
    static FILE_JOIN_COUNT: AtomicU64 = AtomicU64::new(0);
    static FILE_JOIN_NS: AtomicU64 = AtomicU64::new(0);
    static FILE_JOIN_PEAK: AtomicU64 = AtomicU64::new(0);

    pub(crate) struct FileWaitSpan(Instant);

    pub(crate) fn file_wait_span() -> FileWaitSpan {
        FileWaitSpan(Instant::now())
    }

    impl Drop for FileWaitSpan {
        fn drop(&mut self) {
            let ns = self.0.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
            FILE_JOIN_NS.fetch_add(ns, Relaxed);
            FILE_JOIN_PEAK.fetch_max(ns, Relaxed);
            FILE_JOIN_COUNT.fetch_add(1, Relaxed);
        }
    }

    pub(crate) fn archive_bytes(n: usize) {
        ARCHIVE_BYTES.fetch_add(n as u64, Relaxed);
        if stream_trace::enabled() { super::ARCHIVE.set(super::ARCHIVE.get() + n as u64); }
    }
    pub(crate) fn payload_bytes(n: usize) { PAYLOAD_BYTES.fetch_add(n as u64, Relaxed); }

    static FAILED: AtomicU64 = AtomicU64::new(0);
    static SERVED_N: [AtomicU64; SERVED] = [const { AtomicU64::new(0) }; SERVED];
    static SERVED_BYTES: [AtomicU64; SERVED] = [const { AtomicU64::new(0) }; SERVED];
    static PHASE_NS: [[AtomicU64; PHASES]; SERVED] =
        [const { [const { AtomicU64::new(0) }; PHASES] }; SERVED];
    static REFUSED: AtomicU64 = AtomicU64::new(0);
    static DEPTH: AtomicU64 = AtomicU64::new(0);
    /// Microseconds: each request's wait in the queue, each status entry's
    /// from its Submit.
    static QUEUE_US: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static STATUS_US: Mutex<Vec<u32>> = Mutex::new(Vec::new());
    static SINCE: Mutex<Option<Instant>> = Mutex::new(None);

    /// A worker takes a request submitted at `queued`.
    pub(crate) fn started(queued: Stamp) {
        if stream_trace::enabled() { trace_start(queued.0); }
        push(&QUEUE_US, queued.0.elapsed().as_micros());
        SINCE.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Instant::now);
    }

    fn push(list: &Mutex<Vec<u32>>, us: u128) {
        list.lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(us.min(u128::from(u32::MAX)) as u32);
    }

    /// A worker has run `request`.
    pub(crate) fn finished(request: &Request, served: Served) {
        boundary(None);
        let spent = SPENT.replace([0; PHASES]);
        if stream_trace::enabled() { trace_finish(request, served, spent); }
        let options = request.options;
        let bc = ((options & BCPACK) >> 1) as usize;
        let kind = match (options & ZLIB != 0, bc) {
            (false, 0) => 0,
            (true, 0) => 1,
            (false, bc) => 2 + bc,
            (true, bc) => 18 + bc,
        };
        let bytes = u64::from(request.destination_size);
        REQUESTS[kind].fetch_add(1, Relaxed);
        BYTES[kind].fetch_add(bytes, Relaxed);
        let size = (bytes.saturating_sub(1).max(1).ilog2().saturating_sub(10) as usize / 2).min(SIZES - 1);
        BY_SIZE[size].fetch_add(1, Relaxed);
        SOURCES[usize::from(options & MEMORY_SOURCE != 0)].fetch_add(1, Relaxed);
        let served = match served {
            Served::Plain => 0,
            Served::Decoded => 1,
            Served::Stored => 2,
            Served::Failed => {
                FAILED.fetch_add(1, Relaxed);
                return;
            }
        };
        SERVED_N[served].fetch_add(1, Relaxed);
        SERVED_BYTES[served].fetch_add(bytes, Relaxed);
        for (sum, ns) in PHASE_NS[served].iter().zip(spent) {
            sum.fetch_add(ns, Relaxed);
        }
    }

    pub(crate) fn status_written(submitted: Stamp) {
        push(&STATUS_US, submitted.0.elapsed().as_micros());
    }

    /// Requests waiting for a worker after a submission.
    pub(crate) fn depth(waiting: usize) {
        DEPTH.fetch_max(waiting as u64, Relaxed);
    }

    /// A start waited for staging space.
    pub(crate) fn refused() {
        REFUSED.fetch_add(1, Relaxed);
    }

    fn take(a: &AtomicU64) -> u64 {
        a.swap(0, Relaxed)
    }

    fn mb(bytes: u64) -> f64 {
        bytes as f64 / 1e6
    }

    /// Median, 99th percentile and worst, in ms, and how many.
    fn spread(list: &Mutex<Vec<u32>>) -> String {
        let mut us = std::mem::take(&mut *list.lock().unwrap_or_else(|e| e.into_inner()));
        if us.is_empty() {
            return "none".into();
        }
        us.sort_unstable();
        let at = |q: f64| f64::from(us[((us.len() - 1) as f64 * q) as usize]) / 1e3;
        format!(
            "median {:.2} ms, 99% {:.1}, worst {:.1} ({})",
            at(0.5),
            at(0.99),
            at(1.0),
            us.len()
        )
    }

    /// The lines, every five seconds while requests run. An interval
    /// starts at the first request after an idle one, else at the last
    /// report.
    pub(crate) fn report() {
        let mut interval = SINCE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(since) = interval.take() else {
            return;
        };
        let requests: [u64; KINDS] = std::array::from_fn(|k| take(&REQUESTS[k]));
        if requests.iter().sum::<u64>() > 0 {
            *interval = Some(Instant::now());
        }
        drop(interval);
        let seconds = since.elapsed().as_secs_f64();
        let bytes: [u64; KINDS] = std::array::from_fn(|k| take(&BYTES[k]));
        let name = |k: usize| match k {
            0 => "plain".to_string(),
            1 => "zlib".to_string(),
            2..18 => format!("BC{}", k - 2),
            _ => format!("zlib+BC{}", k - 18),
        };
        let kinds: Vec<String> = (0..KINDS)
            .filter(|&k| requests[k] > 0)
            .map(|k| format!("{} {} ({:.1} MB)", name(k), requests[k], mb(bytes[k])))
            .collect();
        let sources = SOURCES.each_ref().map(take);
        tracing::debug!(
            "dstorage requests, last {seconds:.1} s: {} ({:.1} MB of destination; file sources {}, memory {}), \
             failed {}; by kind: {}",
            requests.iter().sum::<u64>(),
            mb(bytes.iter().sum()),
            sources[0],
            sources[1],
            take(&FAILED),
            kinds.join(", ")
        );
        tracing::debug!(read_bytes = take(&ARCHIVE_BYTES), delivered_payload_bytes = take(&PAYLOAD_BYTES),
            "dstorage: bytes returned by archive reads; payload delivered (excluding zero padding)");
        let waits = take(&FILE_JOIN_COUNT);
        let join_ns = take(&FILE_JOIN_NS);
        let peak_ns = take(&FILE_JOIN_PEAK);
        if waits != 0 || join_ns != 0 {
            tracing::debug!(waits, total_us = join_ns / 1_000, peak_us = peak_ns / 1_000,
                "dstorage: time waiting for a simultaneous file decode (includes mutex reacquisition)");
        }
        let sizes = BY_SIZE.each_ref().map(take);
        tracing::debug!(
            "dstorage destination sizes: to 4 KiB {}, 4-16 KiB {}, 16-64 KiB {}, 64-256 KiB {}, 256 KiB-1 MiB {}, \
             1-4 MiB {}, 4-16 MiB {}, over 16 MiB {}",
            sizes[0], sizes[1], sizes[2], sizes[3], sizes[4], sizes[5], sizes[6], sizes[7]
        );
        let mut busy = 0;
        let served: Vec<String> = ["plain", "decoded", "from the store"]
            .iter()
            .enumerate()
            .map(|(s, what)| {
                let n = take(&SERVED_N[s]);
                let b = take(&SERVED_BYTES[s]);
                let ns = PHASE_NS[s].each_ref().map(take);
                busy += ns.iter().sum::<u64>();
                let per = |p: usize| ns[p] as f64 / 1e6 / n.max(1) as f64;
                format!(
                    "{what} {n} ({:.1} MB): read {:.2}, inflate {:.2}, unpack {:.2}, write {:.2}, store {:.2}, publish {:.2} \
                     ({:.1} s in all)",
                    mb(b),
                    per(0),
                    per(1),
                    per(2),
                    per(3),
                    per(4),
                    per(5),
                    ns.iter().sum::<u64>() as f64 / 1e9
                )
            })
            .collect();
        tracing::debug!(
            "dstorage time per request, ms by phase (workers busy on average {:.2}): {}",
            busy as f64 / 1e9 / seconds,
            served.join("; ")
        );
        let (waiting, running) = super::super::depth_now();
        tracing::debug!(
            "dstorage waits: in the queue {}; Submit to status entry {}; queue now {waiting} waiting, {running} \
             running, most waiting after a Submit {}; staging refusals {}",
            spread(&QUEUE_US),
            spread(&STATUS_US),
            take(&DEPTH),
            take(&REFUSED)
        );
        store::report();
    }
}
