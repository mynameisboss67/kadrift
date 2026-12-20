//! List calls that only write down their arguments (`LARP_DEFER_LISTS=1`);
//! what they mean is worked out by threads of ours, beside the title's.
//!
//! Why: the title's render workers spend most of their time inside our
//! translation of its list calls. An xperf at a heavy spot (12/07,
//! larp-r4-720p): six recording threads about 55% busy each, 72% of their
//! time inside larp and the driver below it, 28% in the title's own code;
//! the title's submitting thread hands them a phase of work and waits for
//! all of them (66% of its time), so the frame is that loop, while the rest
//! of a 36-thread processor sits idle. On the console such a call writes a
//! few words into the list's memory and the card reads them when the list
//! runs. So it is here now: a call appends its arguments (and copies of what
//! they point at) to a stream of words; threads of ours run the stream, call
//! by call and in order, through the list methods there were before, on a
//! list of ours ([`Recording::back`]) the title never sees. They begin while
//! the title still records (every [`CHUNK`] words are handed over), many
//! lists at a time. A submission waits until its lists are translated
//! (`crate::queue` takes the lists of ours in their place).
//!
//! The design is ReVictory's thin lists (`victory_gpu::list::thin`), made
//! for larp's lists without its line of submissions: the title's submitting
//! thread waits at its submission, and translates the list itself if no
//! thread of ours has begun it.
//!
//! What may be looked at later than before, and why that is all right: all
//! that the console's card looks at when the list runs (descriptor heaps,
//! tables, constants, upload memory, indirect arguments) must stay as it is
//! until the list has run. What D3D12 reads at the call is copied at the
//! call: the arrays and structures passed, and the render target, depth and
//! clear views, whose slots may be written again right after. What the
//! title's thread told us just before the call (a table it filled,
//! `crate::tablefill::noted`; a root view's size, `crate::rootsize`) is
//! taken at the call. A rewrite of a global block's table, once a frame,
//! excludes draws taking snapshots of that table until the rewrite ends
//! ([`drain`]). The rewrite puts a null entry there for a moment.
//!
//! A method not written down here still works: its function reaches the
//! list through `with_state` / `host_list`, which wait until the stream so
//! far is translated and give it the list of ours ([`for_external`]).
//!
//! `LARP_DEFER_LISTS=auto`: lists are written down, and whether threads of
//! ours or the title's own translate them is tried and chosen while the
//! title runs ([`adapt`]).
//!
//! Translating threads default to half the logical processors, capped
//! at eight. On small scheduled pools the submitter can be the fourth.

use super::*;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use crate::draw::{IndexView, VertexView};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct3D12::D3D12_VIEWPORT;

/// Words after which a stream is handed to the translating threads (384:
/// the best of 128, 384, 1024 and 4096 at a heavy spot).
const CHUNK: usize = 384;

fn chunk() -> usize {
    CHUNK
}

/// Translating threads with a lock of their own of each table ([`LOCKS`]);
/// more share the last.
const MOST_THREADS: usize = 32;

/// Whether list calls are only written down (`LARP_DEFER_LISTS=1`, with a
/// host device).
pub(crate) fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let asked = std::env::var("LARP_DEFER_LISTS").ok().map(|v| v.trim().to_ascii_lowercase());
        let auto = asked.as_deref() == Some("auto");
        // (On by default in vodka; here it is asked for, until it has been looked at
        // for a while on the cards this tree is for.)
        if !(auto || matches!(asked.as_deref(), Some("1" | "on" | "true" | "yes"))) {
            return false;
        }
        // Asked for but no host device yet: said, so a tester does not take a run without it
        // for one with it (jfm1894 on #3863; every caller today comes after the device).
        if crate::host::host().is_none() {
            tracing::warn!(asked = asked.as_deref(), "LARP_DEFER_LISTS asked for before the host device was made: off for this run");
            return false;
        }
        let _ = AUTO.set(auto);
        start();
        true
    })
}

mod adapt;
mod progress;
mod retained;
mod words;

/// `LARP_DEFER_LISTS=auto` ([`adapt`]).
static AUTO: OnceLock<bool> = OnceLock::new();
/// Whether threads of ours translate what is handed over now (always with
/// `LARP_DEFER_LISTS=1`; as [`adapt`] decides with `auto`).
static DEFERRING: AtomicBool = AtomicBool::new(true);
static ADAPT: Mutex<Option<adapt::Adapt>> = Mutex::new(None);

fn deferring() -> bool {
    DEFERRING.load(Relaxed)
}

/// A frame the title presented (`crate::host`'s meter): with
/// `LARP_DEFER_LISTS=auto`, tells [`adapt`], which may switch who translates.
pub(crate) fn frame(now: std::time::Instant) {
    if !AUTO.get().copied().unwrap_or(false) {
        return;
    }
    let mut adapt = held(&ADAPT);
    let adapt = adapt.get_or_insert_with(|| {
        tracing::info!("deferred lists (auto): trying threads of ours and the title's own in turn");
        adapt::Adapt::new(now)
    });
    let verdict = adapt.frame(now, crate::draw::drawn());
    DEFERRING.store(adapt.defer(), Relaxed);
    if let Some(v) = verdict {
        tracing::info!(
            ours = v.defer,
            pairs = v.pairs,
            ours_better_in = v.wins,
            score_ours_over_titles = format_args!("{:.3}", v.ratio),
            "deferred lists (auto): {} translate for the next {} s",
            if v.defer { "threads of ours" } else { "the title's threads" },
            adapt::HOLD.as_secs(),
        );
    }
}

fn held<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Calls COM `IUnknown::AddRef` (vtable slot 1) on a non-null object pointer.
///
/// # Safety
/// `ptr` must be null or point to a live COM `Object` whose vtable slot 1 is `AddRef`.
#[inline]
unsafe fn com_add_ref(ptr: This) {
    if ptr.is_null() {
        return;
    }
    // SAFETY: every console/host COM object starts with a vtable pointer whose
    // slot 1 is `extern "system" fn(This) -> u32` (`AddRef`).
    let vtable = unsafe { (*ptr).table() };
    let add_ref: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(1)) };
    add_ref(ptr);
}

/// Calls COM `IUnknown::Release` (vtable slot 2) on a non-null object pointer.
///
/// # Safety
/// `ptr` must match a prior [`com_add_ref`] call on a live COM `Object`.
#[inline]
unsafe fn com_release(ptr: This) {
    if ptr.is_null() {
        return;
    }
    let vtable = unsafe { (*ptr).table() };
    let release: extern "system" fn(This) -> u32 = unsafe { std::mem::transmute(*vtable.add(2)) };
    release(ptr);
}

fn release_refs(refs: Vec<usize>) {
    for ptr in refs {
        // SAFETY: every entry came from `Front::retain`, which called `com_add_ref`.
        unsafe { com_release(ptr as This) };
    }
}

/// What a title list keeps: the recording being written and its words not
/// handed over yet.
#[derive(Default)]
pub(super) struct Front {
    recording: Option<Arc<Recording>>,
    words: Vec<u64>,
    /// COM objects pinned on the title thread, with pins transferred to the
    /// recording as its chunks are handed over.
    refs: retained::Retained,
    closed: bool,
    submitted: bool,
    /// Blocks [`allocate_upload`] handed out while nothing was recorded (the
    /// list closed): kept until the next reset, as without the deferral.
    unrecorded: Vec<Vec<u8>>,
}

impl Drop for Front {
    fn drop(&mut self) {
        self.leave();
    }
}

impl Front {
    /// Pins a COM object pointer (`Pipeline`, `Resource`, `Heap`, `Signature`, ...)
    /// until this recording finishes translating or drops, preventing UAF on
    /// `larp-list-*` translator threads if the title frees the object early.
    #[inline]
    fn retain(&mut self, ptr: This) {
        if self.closed || self.recording.is_none() {
            return;
        }
        if let Some(addr) = std::num::NonZeroUsize::new(ptr as usize) {
            // SAFETY: the title is passing this live COM pointer into a list call.
            self.refs.pin(addr, || unsafe { com_add_ref(ptr) });
        }
    }

    /// Lets go of the recording there is: one never submitted is not run
    /// any further (its calls are passed over).
    fn leave(&mut self) {
        if let Some(recording) = self.recording.take()
            && !self.submitted
        {
            recording.abandoned.store(true, Release);
        }
        self.words.clear();
        self.refs.reset(|ptr| {
            // SAFETY: pending entries are pins that have not been handed over.
            unsafe { com_release(ptr as This) };
        });
    }

    /// Begins a recording, with `pipeline` bound.
    pub(super) fn begin(&mut self, kind: u32, pipeline: This) {
        self.leave();
        let recording = Arc::new(Recording::new(kind));
        self.recording = Some(recording);
        self.unrecorded.clear();
        self.closed = false;
        self.submitted = false;
        self.retain(pipeline);
        self.put([RESET, pipeline as u64]);
    }

    /// Append the fixed-size command in one capacity check. The length
    /// in the header still counts only the words following the opcode.
    #[inline]
    fn put<const N: usize>(&mut self, mut call: [u64; N]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        call[0] |= ((N - 1) as u64) << 16;
        self.words.extend_from_slice(&call);
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    /// [`Self::put`] of some words and then the bytes of some things.
    fn put_with(&mut self, op: u64, args: &[u64], blobs: &[&[u8]]) {
        if self.closed || self.recording.is_none() {
            return;
        }
        words::put_with(&mut self.words, op, args, blobs);
        if self.words.len() >= chunk() {
            self.hand_over();
        }
    }

    fn hand_over(&mut self) {
        let Some(recording) = &self.recording else { return };
        if self.words.is_empty() {
            return;
        }
        let fresh = take_word_buf();
        let words = std::mem::replace(&mut self.words, fresh);
        let schedule = {
            let mut inner = held(&recording.inner);
            inner.chunks.push_back(words);
            inner.progress.issue();
            self.refs.hand_over(&mut inner.refs);
            !std::mem::replace(&mut inner.scheduled, true)
        };
        if !schedule {
            // A thread (of ours, or the title's) is on it and takes this
            // chunk too, in order.
            return;
        }
        // Not deferring: translated here, at once, as without the deferral
        // ([`adapt`]). Not while this thread rewrites a global table: the
        // translation would wait for the rewrite it is inside.
        if !deferring() && !REWRITING.get() {
            recording.clone().run_guarded();
            return;
        }
        let diagnostics = cpu_trace();
        let mut ready = held(&READY);
        if diagnostics {
            recording.trace_queued.store(trace_now(), Relaxed);
            recording.trace_depth.store((ready.len() + 1) as u64, Relaxed);
        }
        ready.push_back(recording.clone());
        drop(ready);
        WORK.notify_one();
    }

    fn close(&mut self) {
        if self.closed {
            return;
        }
        self.put([CLOSE]);
        self.closed = true;
        self.hand_over();
    }
}

/// Streams' memory to use again.
static WORDS: Mutex<Pool> = Mutex::new(Pool::new());

/// The most bytes of streams [`WORDS`] keeps: a stream is usually made with
/// `chunk() + 256` words (5 KiB), so 1,024 of them are 5 MiB. Without a
/// ceiling in bytes, 1,024 streams grown to `16 * CHUNK` words would be kept
/// for good (48 MiB).
const POOL_BYTES: usize = 8 << 20;

/// Streams kept to use again, at most 1,024 and [`POOL_BYTES`].
struct Pool {
    streams: Vec<Vec<u64>>,
    bytes: usize,
}

impl Pool {
    const fn new() -> Self {
        Pool { streams: Vec::new(), bytes: 0 }
    }

    fn take(&mut self) -> Option<Vec<u64>> {
        let s = self.streams.pop()?;
        self.bytes -= s.capacity() * 8;
        Some(s)
    }

    /// Keeps `s` if it fits; else it is freed.
    fn keep(&mut self, mut s: Vec<u64>) {
        let bytes = s.capacity() * 8;
        if self.streams.len() < 1024 && s.capacity() <= 16 * CHUNK && self.bytes + bytes <= POOL_BYTES {
            s.clear();
            self.bytes += bytes;
            self.streams.push(s);
        }
    }
}

/// Thread-local word-buffer cache so recording & translator threads recycle
/// 384-word chunks without hitting the global `WORDS` mutex on every hand-over.
const TLS_WORDS_MAX: usize = 8;
const TLS_WORDS_BATCH: usize = 4;

thread_local! {
    static TLS_WORDS: std::cell::RefCell<Vec<Vec<u64>>> = const { std::cell::RefCell::new(Vec::new()) };
}

fn take_word_buf() -> Vec<u64> {
    if let Ok(Some(buf)) = TLS_WORDS.try_with(|c| c.borrow_mut().pop()) {
        return buf;
    }
    let mut pulled = [const { None }; TLS_WORDS_BATCH];
    let mut n = 0;
    {
        let mut pool = held(&WORDS);
        while n < TLS_WORDS_BATCH {
            if let Some(s) = pool.take() {
                pulled[n] = Some(s);
                n += 1;
            } else {
                break;
            }
        }
    }
    if n == 0 {
        return Vec::with_capacity(chunk() + 256);
    }
    let first = pulled[0].take().unwrap();
    if n > 1 {
        let _ = TLS_WORDS.try_with(|c| {
            let mut local = c.borrow_mut();
            for slot in &mut pulled[1..n] {
                if let Some(s) = slot.take() {
                    local.push(s);
                }
            }
        });
    }
    first
}

fn give_back(streams: Vec<Vec<u64>>) {
    if streams.is_empty() {
        return;
    }
    // Translator TLS normally fills after just a few lists. Reuse the
    // input allocation for overflow instead of allocating a second Vec.
    let mut spill = streams;
    let _ = TLS_WORDS.try_with(|c| {
        let mut local = c.borrow_mut();
        while local.len() < TLS_WORDS_MAX {
            let Some(mut s) = spill.pop() else { break };
            if s.capacity() <= 16 * CHUNK {
                s.clear();
                local.push(s);
            }
        }
    });
    if !spill.is_empty() {
        let mut words = held(&WORDS);
        for s in spill {
            words.keep(s);
        }
    }
}

fn cpu_trace() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_R3_CPU_TRACE").is_ok_and(|v| v.trim() == "1"))
}

fn trace_sample(counter: &AtomicU64) -> bool {
    let n = counter.fetch_add(1, Relaxed) + 1;
    n <= 64 || n.is_power_of_two()
}

fn us(d: std::time::Duration) -> u64 {
    d.as_micros().try_into().unwrap_or(u64::MAX)
}

fn trace_now() -> u64 {
    static EPOCH: OnceLock<std::time::Instant> = OnceLock::new();
    us(EPOCH.get_or_init(std::time::Instant::now).elapsed()).saturating_add(1)
}

fn trace_qpc() -> Option<i64> {
    let mut counter = 0;
    // SAFETY: valid output pointer on the calling thread.
    let ok = unsafe { windows_sys::Win32::System::Performance::QueryPerformanceCounter(&mut counter) };
    (ok != 0).then_some(counter)
}

/// Scheduled CPU service, not wall time. Ready-without-CPU is only available
/// from the Windows context-switch trace; do not infer it from subtraction.
fn cpu_us() -> Option<u64> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentThread, GetThreadTimes};
    let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: query this live thread using valid out-pointers.
    let ok = unsafe { GetThreadTimes(GetCurrentThread(), &mut created, &mut exit, &mut kernel, &mut user) };
    let ticks = |v: FILETIME| (u64::from(v.dwHighDateTime) << 32) | u64::from(v.dwLowDateTime);
    (ok != 0).then(|| (ticks(kernel) + ticks(user)) / 10)
}

/// Recordings with words to translate, waiting for a thread.
static READY: Mutex<VecDeque<Arc<Recording>>> = Mutex::new(VecDeque::new());
static WORK: Condvar = Condvar::new();


/// Lists of ours no recording uses.
static BACKS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

/// A title list's calls, handed over in chunks, and the list of ours they
/// are made on.
pub(crate) struct Recording {
    kind: u32,
    inner: Mutex<Inner>,
    /// Translated to its end.
    done: AtomicBool,
    /// Mirror of `inner.back` for lock-free reads once created.
    back_ptr: std::sync::atomic::AtomicUsize,
    /// Told when chunks are translated and when it is done.
    moved: Condvar,
    abandoned: AtomicBool,
    trace_queued: AtomicU64,
    trace_depth: AtomicU64,
}

#[derive(Default)]
struct Inner {
    chunks: VecDeque<Vec<u64>>,
    progress: progress::Progress,
    /// Streams translated (commands may name places in them until the end).
    kept: Vec<Vec<u64>>,
    /// COM objects (`This`) pinned via `AddRef` for the duration of this
    /// recording; released after `CLOSE` finishes translating or on `Drop`.
    refs: Vec<usize>,
    /// It is among [`READY`] or being translated.
    scheduled: bool,
    /// The list of ours (0: none yet).
    back: usize,
    /// That list was closed by the stream.
    closed: bool,
}

impl Recording {
    fn new(kind: u32) -> Self {
        Recording {
            kind,
            inner: Mutex::default(),
            done: AtomicBool::new(false),
            back_ptr: std::sync::atomic::AtomicUsize::new(0),
            moved: Condvar::new(),
            abandoned: AtomicBool::new(false),
            trace_queued: AtomicU64::new(0),
            trace_depth: AtomicU64::new(0),
        }
    }

    fn done(&self) -> bool {
        self.done.load(Acquire)
    }

    /// The list of ours it went to (null: none yet).
    fn back(&self) -> This {
        let p = self.back_ptr.load(Acquire);
        if p != 0 {
            return p as This;
        }
        held(&self.inner).back as This
    }

    /// Takes it out of [`READY`] if no thread has taken it yet: the caller
    /// translates it ([`Self::run`]).
    fn claim(self: &Arc<Self>) -> bool {
        let mut ready = held(&READY);
        match ready.iter().position(|r| Arc::ptr_eq(r, self)) {
            Some(i) => {
                ready.remove(i);
                true
            }
            None => false,
        }
    }

    /// Both callers finish hand_over before waiting. A failed claim after
    /// that point means the current owner will drain the published chunks.
    /// Submission has already tried to steal the whole batch under READY.
    fn wait_handed(self: &Arc<Self>, try_claim: bool) {
        let mut inner = held(&self.inner);
        let Some(target) = inner.progress.pending() else { return };
        if try_claim {
            drop(inner);
            if self.claim() {
                self.run_guarded();
                return;
            }
            inner = held(&self.inner);
        }
        while inner.progress.arm(target) {
            inner = self.moved.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn run_guarded(self: &Arc<Self>) {
        static SAMPLES: AtomicU64 = AtomicU64::new(0);
        let sample = if cpu_trace() {
            // Only the owner removed from READY (or inline owner) reads this.
            // Read the depth before running: the same open list can be queued
            // again on another thread after run() clears scheduled.
            let queued = self.trace_queued.swap(0, Relaxed);
            trace_sample(&SAMPLES).then(|| {
                let depth = if queued == 0 { 0 } else { self.trace_depth.load(Relaxed) };
                (queued, depth, trace_now(), trace_qpc(), cpu_us(), crate::frame::current())
            })
        } else {
            None
        };
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.run())).is_err() {
            crate::host::fail(format_args!("a thread that translates lists panicked"));
        }
        if let Some((queued, depth, started, qpc, cpu, frame)) = sample {
            let after = trace_now();
            tracing::info!(
                tid = crate::host::thread_id(), frame, qpc_start = ?qpc, depth_on_enqueue = depth,
                worker = TRANSLATOR.get(), queued_us = if queued == 0 { 0 } else { started.saturating_sub(queued) },
                wall_us = after.saturating_sub(started),
                cpu_us = ?cpu.zip(cpu_us()).map(|(a, b)| b.saturating_sub(a)),
                kind = self.kind, "round3: list translation sample"
            );
        }
    }

    /// Translates what there is. Combines recording the previous chunk's
    /// completion with popping the next chunk under a single `self.inner` lock.
    fn run(self: &Arc<Self>) {
        let mut prev: Option<(Vec<u64>, bool)> = None;
        let mut back: This = std::ptr::null();
        loop {
            let (chunk, wake_done) = {
                let mut inner = held(&self.inner);
                if let Some((done_chunk, closed)) = prev.take() {
                    inner.kept.push(done_chunk);
                    let wake = inner.progress.complete();
                    if closed {
                        inner.closed = true;
                        let kept = std::mem::take(&mut inner.kept);
                        let next_chunk = inner.chunks.pop_front();
                        let refs = if next_chunk.is_none() {
                            inner.scheduled = false;
                            std::mem::take(&mut inner.refs)
                        } else {
                            Vec::new()
                        };
                        self.done.store(true, Release);
                        drop(inner);
                        // Publish CLOSE before potentially slow COM releases.
                        // As on the done() fast path, the back list is complete.
                        if wake {
                            self.moved.notify_all();
                        }
                        give_back(kept);
                        if !refs.is_empty() {
                            release_refs(refs);
                        }
                        let Some(next_chunk) = next_chunk else {
                            return;
                        };
                        prev = Some((next_chunk, false));
                        // Re-enter with `next_chunk` already popped below.
                        let (c, _) = prev.take().unwrap();
                        (c, false)
                    } else {
                        let next_chunk = inner.chunks.pop_front();
                        if next_chunk.is_none() {
                            inner.scheduled = false;
                            drop(inner);
                            if wake {
                                self.moved.notify_all();
                            }
                            return;
                        }
                        (next_chunk.unwrap(), wake)
                    }
                } else {
                    let Some(chunk) = inner.chunks.pop_front() else {
                        inner.scheduled = false;
                        return;
                    };
                    if inner.back == 0 {
                        let b = back_list(self.kind) as usize;
                        inner.back = b;
                        self.back_ptr.store(b, Release);
                    }
                    back = inner.back as This;
                    (chunk, false)
                }
            };
            if wake_done {
                self.moved.notify_all();
            }
            // Only snapshots read global table records, under [`reading`].
            let (_calls, closed) = translate(back, &chunk, &self.abandoned);
            prev = Some((chunk, closed));
        }
    }
}

impl Drop for Recording {
    fn drop(&mut self) {
        let inner = self.inner.get_mut().unwrap_or_else(|e| e.into_inner());
        give_back(inner.chunks.drain(..).chain(std::mem::take(&mut inner.kept)).collect());
        if inner.back != 0 {
            if !inner.closed {
                // Left in the middle.
                super::close(inner.back as This);
            }
            const BACKS_MOST: usize = 256;
            let keep = {
                let mut backs = held(&BACKS);
                (backs.len() < BACKS_MOST).then(|| backs.push(inner.back)).is_some()
            };
            if !keep {
                // SAFETY: `back_list` made it with `Box::into_raw`; nobody uses it.
                unsafe { drop(Box::from_raw(inner.back as *mut List)) };
            }
        }
        let refs = std::mem::take(&mut inner.refs);
        if !refs.is_empty() {
            release_refs(refs);
        }
    }
}

/// A list of ours, closed (opened by its stream's first call, a reset).
fn back_list(kind: u32) -> This {
    if let Some(back) = held(&BACKS).pop() {
        // SAFETY: a list of ours nobody uses.
        unsafe { (*(back as *mut List)).kind = kind };
        return back as This;
    }
    Box::into_raw(super::back_list_boxed(kind)).cast_const().cast()
}

thread_local! {
    /// This thread is one of ours that translates.
    static TRANSLATOR: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn threads() -> usize {
    if let Ok(raw) = std::env::var("LARP_THIN_THREADS")
        && let Ok(n) = raw.trim().parse::<usize>()
        && n >= 1
    {
        return n.min(MOST_THREADS);
    }
    if crate::host::compact_schedule() {
        return (crate::host::effective_frame_threads() / 2).clamp(1, 3);
    }
    let cpus = std::thread::available_parallelism().map_or(8, |n| n.get());
    // Empirical 6C/12T A/B benchmark (Ryzen 6C/12T city pure-CPU): 6 translators
    // hit 43.00 median FPS (23.30 ms, cpu_med 6.00 ms) vs 40.80 FPS with 10
    // (+2.20 FPS / +5.4%) because 10 translators oversubscribe 6 physical cores
    // alongside the Xbox title threads. Half logical cores (6 on 12T, 8 on 16T+)
    // keeps both title and translator threads off each other's cores.
    (cpus / 2).clamp(2, 8)
}

/// The priority of the threads that translate lists: above normal unless
/// `LARP_THIN_PRIORITY` says `normal` (or `off`, `0`) or `highest`. The thread
/// that submits waits for them, and with every processor busy a thread of
/// normal priority waits its turn behind the title's job workers: in our runs
/// on a Ryzen 7 5800X3D (every processor busy) the 1 % low rose from 14 to 16
/// fps and the seconds with a frame over 60 ms fell from 15 to 6 a ride.
/// (Adapted from vodka 360e65aa, itself from recompdev/tequila b1bafc74, both
/// GPL-3.0.)
fn priority() -> Option<(i32, &'static str)> {
    match std::env::var("LARP_THIN_PRIORITY").ok().as_deref().map(str::trim) {
        Some("0" | "off" | "normal" | "OFF" | "NORMAL") => None,
        Some("2" | "highest" | "HIGHEST") => Some((2, "highest")),
        _ => Some((1, "above normal")),
    }
}

fn start() {
    let n = threads();
    let priority = priority();
    let fast_cores = matches!(
        std::env::var("LARP_THIN_CORES").ok().as_deref().map(str::trim),
        Some("1" | "fast" | "pcores" | "FAST" | "PCORES")
    );
    for i in 0..n {
        let worker = move || {
            TRANSLATOR.set(true);
            if std::env::var_os("LARP_KTO312_THREAD_MAP").is_some() {
                tracing::info!(tid = crate::host::thread_id(), worker = i, "Kto CPU worker list");
            }
            SHARD.set(i.min(MOST_THREADS - 1));
            if fast_cores {
                crate::host::frame_thread();
            }
            if let Some((level, _)) = priority {
                crate::host::disable_thread_power_throttling();
                // SAFETY: a plain call on this thread of ours.
                unsafe {
                    use windows::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY};
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY(level));
                }
            }
            loop {
                let recording = {
                    let mut ready = held(&READY);
                    loop {
                        if let Some(r) = ready.pop_front() {
                            break r;
                        }
                        ready = WORK.wait(ready).unwrap_or_else(|e| e.into_inner());
                    }
                };
                recording.run_guarded();
            }
        };
        if let Err(e) = std::thread::Builder::new().name(format!("larp-list-{i}")).spawn(worker) {
            tracing::warn!(error = %e, "deferred lists: a thread less to translate them");
        }
    }
    tracing::info!(
        threads = n,
        priority = priority.map_or("normal", |p| p.1),
        "deferred lists: list calls are written down and translated by threads of ours (LARP_DEFER_LISTS=1, or auto: as tried; their priority: LARP_THIN_PRIORITY)"
    );
}

/// The front of a title list whose calls are written down.
fn front<'a>(this: This) -> &'a mut Front {
    // SAFETY: the title passes one of our lists; a list is recorded by one
    // thread at a time.
    unsafe { &mut (*this.cast_mut().cast::<List>()).thin }
}

/// Whether `this` is a title list whose calls are written down.
pub(crate) fn is_front(this: This) -> bool {
    if this.is_null() {
        return false;
    }
    // SAFETY: an object whose first field is its function table.
    let table = unsafe { this.cast::<*const ()>().read() };
    table == super::THIN_FUNCTIONS.0.as_ptr().cast() || table == super::NEWER_THIN_FUNCTIONS.0.as_ptr().cast()
}

/// The list of ours to use for `this` now, for a call made outside the
/// stream (a method not written down, an upscaler's or a ray tracing
/// build's recording): what was handed over before is translated first, so
/// the call takes its place in order. `this` itself if it is not a title
/// list written down; null if it has no recording.
pub(crate) fn for_external(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    let front = front(this);
    front.hand_over();
    let Some(recording) = front.recording.clone() else {
        return std::ptr::null();
    };
    recording.wait_handed(true);
    recording.back()
}

/// The list a submission of `this` will name in its place ([`submitted`]):
/// the list of ours of its recording so far (no wait), else `this`.
pub(crate) fn submitted_as(this: This) -> This {
    if !is_front(this) {
        return this;
    }
    match &front(this).recording {
        Some(recording) => recording.back(),
        None => this,
    }
}

/// The lists of ours for the title lists of a submission, in order, each
/// translated to its end (lists not written down as they are).
///
/// Batch-aware submission drain (VODKA Wave 8): closes and marks every front
/// list in the batch upfront, promotes still-queued recordings of this
/// blocking submission to the front of [`READY`] ahead of next-frame lists,
/// and lets the submitting thread steal & translate any queued recording in
/// the batch before ever sleeping on a condvar.
pub(crate) fn submitted(lists: &[This]) -> Vec<This> {
    let thin_t0 = std::time::Instant::now();
    static SAMPLES: AtomicU64 = AtomicU64::new(0);
    let sample = cpu_trace() && trace_sample(&SAMPLES);
    let mut ready_lock_us = 0u64;
    let mut transition_wait_us = 0u64;
    let mut ready_depth = 0;
    let mut out = Vec::with_capacity(lists.len());
    let mut slots = smallvec::SmallVec::<[Option<Arc<Recording>>; 16]>::new();
    for &l in lists {
        if !is_front(l) {
            out.push(l);
            slots.push(None);
            continue;
        }
        let front = front(l);
        front.close();
        front.submitted = true;
        if let Some(recording) = front.recording.clone() {
            out.push(std::ptr::null());
            slots.push(Some(recording));
        }
    }
    // Slots own every Arc until all work is complete. Short batches
    // need no heap scratch or secondary reference-count increments.
    let mut pending: smallvec::SmallVec<[&Arc<Recording>; 16]> =
        slots.iter().flatten().filter(|r| !r.done()).collect();
    if !pending.is_empty() {
        // Promote every queued recording in this blocking submission to the
        // front of `READY` (preserving batch order) and immediately claim one
        // for this thread if available.
        let mut first_claimed: Option<Arc<Recording>> = None;
        let mut requeued = 0;
        {
            let before_lock = sample.then(std::time::Instant::now);
            let mut ready = held(&READY);
            if let Some(before) = before_lock {
                ready_lock_us += us(before.elapsed());
                ready_depth = ready.len();
            }
            if !ready.is_empty() {
                let mut promoted = smallvec::SmallVec::<[Arc<Recording>; 16]>::new();
                for rec in &pending {
                    if !rec.done()
                        && let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec))
                        && let Some(r) = ready.remove(pos)
                    {
                        promoted.push(r);
                    }
                }
                let mut promoted = promoted.into_iter();
                first_claimed = promoted.next();
                requeued = promoted.len();
                for r in promoted.rev() {
                    ready.push_front(r);
                }
            }
        }
        if let Some(rec) = first_claimed {
            rec.run_guarded();
        }
        // Drain all remaining incomplete recordings: prefer stealing any
        // queued item in this batch over sleeping on an in-flight item.
        // Each closed recording is queued at most once. Skip the second
        // lock entirely when the initial scan left no batch work in READY.
        for _ in 0..requeued {
            pending.retain(|r| !r.done());
            if pending.is_empty() {
                break;
            }
            let claimed = {
                let before_lock = sample.then(std::time::Instant::now);
                let mut ready = held(&READY);
                if let Some(before) = before_lock {
                    ready_lock_us += us(before.elapsed());
                }
                let mut found = None;
                for rec in &pending {
                    if let Some(pos) = ready.iter().position(|r| Arc::ptr_eq(r, rec)) {
                        found = ready.remove(pos);
                        break;
                    }
                }
                found
            };
            let Some(rec) = claimed else { break };
            rec.run_guarded();
        }
        // Every remaining recording is already being translated. Its
        // final chunk is CLOSE, so wait once for that snapshot.
        let before = sample.then(std::time::Instant::now);
        for target in &pending {
            if !target.done() {
                target.wait_handed(false);
            }
        }
        if let Some(before) = before {
            transition_wait_us += us(before.elapsed());
        }
    }
    drop(pending);
    // Compact into the original vector. Unwrapped lists (including
    // any null passed by the caller) are forwarded exactly as before.
    let mut written = 0;
    for (i, slot) in slots.into_iter().enumerate() {
        let value = match slot {
            None => out[i],
            Some(recording) => {
                let back = recording.back();
                if back.is_null() {
                    continue;
                }
                back
            }
        };
        out[written] = value;
        written += 1;
    }
    out.truncate(written);
    let total_us = us(thin_t0.elapsed());
    crate::host::note_hitch_us(crate::host::HITCH_THIN_WAIT, total_us);
    if sample && total_us >= 100 {
        tracing::info!(
            tid = crate::host::thread_id(), frame = crate::frame::current(), lists = lists.len(),
            qpc_end = ?trace_qpc(), total_us, ready_lock_us, ready_depth, transition_wait_us,
            "round3: submission list wait sample"
        );
    }
    out
}

/// Before the title rewrites a global block's table (once a frame): while the
/// returned guard lives, each persistent table this thread writes is kept from
/// the draws being translated, from its first write on ([`table_writing`]).
/// The caller lets one rewrite run at a time (the front end's lock): a rewrite
/// takes tables' locks in the order it writes them. (Waiting first for
/// everything handed over to be translated cost the title's threads ~119 ms a
/// frame at a heavy spot.)
pub(crate) fn drain() -> Option<Rewriting> {
    on().then(Rewriting::begin)
}

/// The title's persistent tables: 62 global blocks, two frame halves each. A
/// set of them is a `u128`; more tables would share locks.
const TABLES: usize = 128;

/// Per persistent table, a lock per translating thread (and one for the
/// others), each on its own cache line: a draw being translated reads a table
/// under its thread's ([`reading`]); a rewrite takes them all. With one lock
/// for all tables every draw stayed out of any rewrite: in a trace of a heavy
/// spot, seven or eight of eight translating threads stood at it a quarter of
/// the time a submission waited for them. A draw holds one table's lock at a
/// time and waits for no other, so a rewrite may take them in any order.
#[repr(align(64))]
struct Shard(std::sync::RwLock<()>);
const SHARDS: usize = MOST_THREADS + 1;
static LOCKS: [[Shard; SHARDS]; TABLES] = [const { [const { Shard(std::sync::RwLock::new(())) }; SHARDS] }; TABLES];

// Only cached list words can be used without a lane lock. A writer owns
// every lane before setting this flag, and publishes all its writes before
// releasing any lane. Tables sharing lanes also share the flag.
static WRITING: [AtomicBool; TABLES] = [const { AtomicBool::new(false) }; TABLES];

/// A candidate version for reuse, never permission to read title memory.
/// A rewrite that starts after the acquire can only increase the count.
/// On a miss, read the count again under the same lock as the records.
#[inline]
pub(super) fn cached_writes(i: u32) -> Option<u64> {
    if WRITING[i as usize % TABLES].load(Acquire) {
        return None;
    }
    Some(crate::tablefill::writes(i))
}

/// The locks a table has in use: one for each translating thread and one for
/// the others.
fn lanes() -> usize {
    static LANES: OnceLock<usize> = OnceLock::new();
    *LANES.get_or_init(|| threads().min(MOST_THREADS) + 1)
}

thread_local! {
    /// This thread's lock of each table.
    static SHARD: std::cell::Cell<usize> = const { std::cell::Cell::new(MOST_THREADS) };
    /// A rewrite is under way on this thread (what it hands over then goes to
    /// threads of ours, whatever [`adapt`] says), the tables it has locked,
    /// and their locks.
    static REWRITING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LOCKED: std::cell::Cell<u128> = const { std::cell::Cell::new(0) };
    static HELD: std::cell::RefCell<Vec<std::sync::RwLockWriteGuard<'static, ()>>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// A rewrite of a global table under way on this thread (not `Send`: the locks
/// it takes are the thread's).
pub(crate) struct Rewriting(std::marker::PhantomData<*const ()>);

impl Rewriting {
    fn begin() -> Self {
        REWRITING.set(true);
        Rewriting(std::marker::PhantomData)
    }
}

impl Drop for Rewriting {
    fn drop(&mut self) {
        REWRITING.set(false);
        let mut locked = LOCKED.replace(0);
        while locked != 0 {
            WRITING[locked.trailing_zeros() as usize].store(false, Release);
            locked &= locked - 1;
        }
        HELD.with_borrow_mut(Vec::clear);
    }
}

/// Whether this thread is rewriting a global table.
pub(crate) fn rewriting() -> bool {
    REWRITING.get()
}

/// Persistent table `i` is about to be written on this thread: in a rewrite,
/// no draw reads it until the rewrite ends.
pub(crate) fn table_writing(i: u32) {
    if i as usize >= TABLES {
        // Tables past the locks' count share them (more waiting, no lock missed): said once.
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!(table = i, locks = TABLES, "deferred lists: a table past the lock count; it shares a lock"));
    }
    let table = i as usize % TABLES;
    if !REWRITING.get() || LOCKED.get() >> table & 1 != 0 {
        return;
    }
    HELD.with_borrow_mut(|held| {
        let shards = &LOCKS[table][..lanes()];
        // Grow before taking the first lane so allocation never stalls
        // readers behind a partially acquired table.
        held.reserve(shards.len());
        held.extend(shards.iter().map(|s| s.0.write().unwrap_or_else(|e| e.into_inner())));
    });
    WRITING[table].store(true, Release);
    LOCKED.set(LOCKED.get() | 1 << table);
}

/// Protect a draw's snapshot of table `i` and its write count. Descriptor
/// construction can proceed from those words after releasing this guard.
pub(crate) fn reading(i: u32) -> Option<std::sync::RwLockReadGuard<'static, ()>> {
    if !on() {
        return None;
    }
    let lane = SHARD.get().min(lanes() - 1);
    Some(LOCKS[i as usize % TABLES][lane].0.read().unwrap_or_else(|e| e.into_inner()))
}

// ---------------------------------------------------------------------------
// The words of a call.

/// An argument as a word.
trait Word: Copy {
    fn word(self) -> u64;
    fn unword(w: u64) -> Self;
    /// Retain any COM object pointer carried by this argument.
    #[inline]
    fn retain(self, _front: &mut Front) {}
}
macro_rules! words {
    ($($t:ty),*) => { $(impl Word for $t {
        #[inline]
        fn word(self) -> u64 { self as u64 }
        #[inline]
        fn unword(w: u64) -> Self { w as $t }
    })* };
}
words!(u8, u32, i32, u64);
impl Word for This {
    #[inline]
    fn word(self) -> u64 {
        self as u64
    }
    #[inline]
    fn unword(w: u64) -> Self {
        w as This
    }
    #[inline]
    fn retain(self, front: &mut Front) {
        front.retain(self);
    }
}
impl Word for f32 {
    #[inline]
    fn word(self) -> u64 {
        u64::from(self.to_bits())
    }
    #[inline]
    fn unword(w: u64) -> Self {
        f32::from_bits(w as u32)
    }
}

/// Only one translator owns a back list while it consumes a chunk. Keep
/// the state lock across consecutive state calls. Any method taking a
/// raw list pointer must go through `list` first, since it can lock state
/// itself, cut the list, or replace its host. No borrow outlives the chunk.
struct Replay<'a> {
    back: This,
    locked: Option<std::sync::MutexGuard<'a, crate::draw::State>>,
}

impl Replay<'_> {
    #[inline]
    fn state(&mut self) -> &mut Self {
        self
    }

    #[inline]
    fn draw_state(&mut self) -> &mut crate::draw::State {
        self.locked.get_or_insert_with(|| {
            // SAFETY: Recording::run owns this back list. Only state
            // methods use it until list() or the end of the chunk.
            held(unsafe { &(*self.back.cast::<List>()).state })
        })
    }

    #[inline]
    fn list(&mut self) -> This {
        self.locked = None;
        self.back
    }
}

impl StateTarget for &mut Replay<'_> {
    #[inline]
    fn record(self, f: impl FnOnce(&crate::host::HostList, &mut crate::draw::State)) {
        // SAFETY: the back list is stable for the call. Only a list()
        // operation can replace host, which is disjoint from state.
        let Some(host) = (unsafe { (*self.back.cast::<List>()).host.as_ref() }) else { return };
        #[cfg(feature = "diagnostics")]
        let started = std::time::Instant::now();
        f(host, self.draw_state());
        #[cfg(feature = "diagnostics")]
        crate::copystat::recorded(started);
    }
}

/// The methods whose arguments are all plain values: the one the title
/// calls, and the call made of it later.
macro_rules! plain {
    ($($target:ident { $($op:ident $name:ident = $was:path, ($($a:ident: $t:ty),*);)* })*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        #[repr(u64)]
        enum Plain { $($($op,)*)* END }
        $($(extern "system" fn $name(this: This $(, $a: $t)*) {
            let f = front(this);
            $(Word::retain($a, f);)*
            f.put([Plain::$op as u64, $(Word::word($a)),*]);
        })*)*
        /// Whether `op` was one of the plain calls.
        #[inline]
        fn run_plain(op: u64, replay: &mut Replay<'_>, w: &[u64]) -> bool {
            match op {
                $($(n if n == Plain::$op as u64 => {
                    let mut words = w.iter();
                    $(let $a: $t = Word::unword(words.next().copied().unwrap_or(0));)*
                    let _ = words;
                    let _ = $was(replay.$target() $(, $a)*);
                })*)*
                _ => return false,
            }
            true
        }
    };
}

plain! {
    state {
    TOPOLOGY topology = state::topology, (v: u32);
    STENCIL_REF stencil_ref = state::stencil_ref, (v: u32);
    DEPTH_BOUNDS depth_bounds = state::depth_bounds, (min: f32, max: f32);
    QUAD_MASK quad_mask = state::quad_mask, (mask: u64);
    COMPUTE_CONSTANT compute_constant = state::compute_constant, (slot: u32, value: u32, offset: u32);
    GRAPHICS_CONSTANT graphics_constant = state::graphics_constant, (slot: u32, value: u32, offset: u32);
    COMPUTE_VIEW compute_view = state::compute_view, (slot: u32, address: u64);
    GRAPHICS_VIEW graphics_view = state::graphics_view, (slot: u32, address: u64);
    SET_PIPELINE set_pipeline = super::set_pipeline, (pipeline: This);
    DRAW draw = state::draw, (vertices: u32, instances: u32, first: u32, first_instance: u32);
    DRAW_INDEXED draw_indexed = state::draw_indexed, (indices: u32, instances: u32, first: u32, base: i32, first_instance: u32);
    DISPATCH dispatch = state::dispatch, (x: u32, y: u32, z: u32);
    DISPATCH_X dispatch_x = super::dispatch_x, (x: u32, y: u32, z: u32, flags: u32);
    DISPATCH_MESH dispatch_mesh = state::dispatch_mesh, (x: u32, y: u32, z: u32);
    DISPATCH_MESH_X dispatch_mesh_x = state::dispatch_mesh_x, (x: u32, flags: u64, indirect: u64, payload: u64);
    }
    list {
    COPY_BUFFER copy_buffer_region = super::copy_buffer_region, (dst: This, dst_offset: u64, src: This, src_offset: u64, len: u64);
    COPY_RESOURCE copy_resource = super::copy_resource, (dst: This, src: This);
    COPY_RESOURCE_X copy_resource_x = super::copy_resource_x, (dst: This, src: This, flags: u32);
    COPY_MEMORY copy_memory = super::copy_memory, (dst: u64, src: u64, len: u64, flags: u32);
    RESOLVE resolve = super::resolve, (dst: This, dst_sub: u32, src: This, src_sub: u32, format: u32);
    BEGIN_QUERY begin_query = super::begin_query, (heap: This, kind: u32, index: u32);
    END_QUERY end_query = super::end_query, (heap: This, kind: u32, index: u32);
    RESOLVE_QUERIES resolve_queries = super::resolve_queries, (heap: This, kind: u32, first: u32, count: u32, buffer: This, offset: u64);
    EXECUTE_INDIRECT execute_indirect = super::execute_indirect, (signature: This, max: u32, arguments: This, offset: u64, count: This, count_offset: u64);
    WRITE32 write32 = super::write32, (address: u64, value: u32, flush: u32, flags: u32);
    WRITE64 write64 = super::write64, (address: u64, value: u64, flush: u32, flags: u32);
    WAIT_VALUE wait_value = super::wait_value, (address: u64, comparison: u32, reference: u32, mask: u32, flags: u32);
    WAIT_VALUE64 wait_value64 = super::wait_value64, (address: u64, comparison: u32, reference: u64, flags: u32);
    SYNC_CACHE sync_cache = super::sync_cache, (flags: u32, control: u32, address: u64, size: u64);
    SYNC_WAIT sync_wait = super::sync_wait, (flags: u32, control: u32, address: u64, size: u64);
    }
}

const fn after(n: u64) -> u64 {
    Plain::END as u64 + n
}
const RESET: u64 = after(0);
const CLOSE: u64 = after(1);
const UPLOAD: u64 = after(2);
const BARRIER: u64 = after(3);
const BARRIER_GROUPS: u64 = after(4);
const VIEWPORTS: u64 = after(5);
const SCISSORS: u64 = after(6);
const BLEND_FACTOR: u64 = after(7);
const HEAPS: u64 = after(8);
const COMPUTE_CONSTANTS: u64 = after(9);
const GRAPHICS_CONSTANTS: u64 = after(10);
const INDEX_BUFFER: u64 = after(11);
const VERTEX_BUFFERS: u64 = after(12);
const TARGETS: u64 = after(13);
const CLEAR_RTV: u64 = after(14);
const CLEAR_DSV: u64 = after(15);
const COPY_TEXTURE: u64 = after(16);
const TABLE: u64 = after(17);
const ROOT_VIEW: u64 = after(18);
// after(19) .. after(21): UAV clears and discards, recorded where the list has them (not in this line:
// its list table leaves those methods unimplemented, so they are not written down).

/// The bytes of `count` things at `items` (none if null).
fn bytes_of<'a, T>(items: *const T, count: usize) -> &'a [u8] {
    if items.is_null() || count == 0 {
        return &[];
    }
    // SAFETY: the title passes `count` items.
    unsafe { std::slice::from_raw_parts(items.cast(), count * size_of::<T>()) }
}

/// Where the things are in a stream (null for none).
fn at<T>(w: &[u64], from: usize, count: usize) -> *const T {
    if count == 0 || from >= w.len() { std::ptr::null() } else { w[from..].as_ptr().cast() }
}

/// [`at`] where an empty array is not null.
fn at_or<T>(w: &[u64], from: usize) -> *const T {
    // SAFETY: at most one past the end.
    unsafe { w.as_ptr().add(from.min(w.len())).cast() }
}

/// A render target or depth view's record: as large as `RtvRecord` (the
/// title's view slots are 128 bytes apart).
const RECORD: usize = size_of::<crate::descriptor::RtvRecord>().div_ceil(8);
fn record(handle: u64) -> [u64; RECORD] {
    let mut words = [0u64; RECORD];
    if handle != 0 {
        // SAFETY: a view slot the title passes (larger than a record).
        unsafe {
            std::ptr::copy_nonoverlapping(
                handle as *const u8,
                words.as_mut_ptr().cast(),
                size_of::<crate::descriptor::RtvRecord>(),
            )
        };
    }
    words
}

// ---------------------------------------------------------------------------
// The methods that write their calls down.

extern "system" fn list_close(this: This) -> HRESULT {
    front(this).close();
    S_OK
}
extern "system" fn list_reset(this: This, allocator: This, pipeline: This) -> HRESULT {
    if allocator.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the title passes one of our lists.
    let kind = unsafe { (*this.cast::<List>()).kind };
    front(this).begin(kind, pipeline);
    S_OK
}
extern "system" fn list_reset_x(this: This, allocator: This, pipeline: This, _flags: u32) -> HRESULT {
    list_reset(this, allocator, pipeline)
}

/// A block handed out by [`allocate_upload`]: ours until the list of ours
/// takes it (its stream's `UPLOAD`).
struct Upload(Vec<u8>, u64, u64);

/// As [`super::allocate_upload`]: the block is made now (the title writes
/// it at once); the list of ours keeps it and its state is told its range
/// in order.
extern "system" fn allocate_upload(this: This, size: u32, alignment: u32) -> *mut u8 {
    let (size, align) = (u64::from(size), (alignment as usize).max(16));
    let Some(len) = usize::try_from(size).ok().and_then(|s| s.checked_add(align)) else {
        return std::ptr::null_mut();
    };
    if this.is_null() || !align.is_power_of_two() {
        return std::ptr::null_mut();
    }
    let f = front(this);
    let mut block = vec![0u8; len];
    let start = block.as_mut_ptr();
    // SAFETY: the offset is below `align`, so `size` bytes fit after it.
    let place = unsafe { start.add(start.align_offset(align)) };
    if f.closed || f.recording.is_none() {
        // Not null: without the deferral a block is handed out whatever the
        // list's state, and the title reads through what it is given.
        f.unrecorded.push(block);
        return place;
    }
    // (Moving the vector keeps its heap block where it is.)
    let upload = Box::new(Upload(block, place as u64, size));
    f.put([UPLOAD, Box::into_raw(upload) as u64]);
    place
}

extern "system" fn barrier(this: This, count: u32, barriers: *const Barrier) -> u32 {
    if !barriers.is_null() {
        let f = front(this);
        // SAFETY: the title passes `count` barriers.
        let slice = unsafe { std::slice::from_raw_parts(barriers, count as usize) };
        for b in slice {
            f.retain(b.first);
            if b.kind == 1 {
                f.retain(b.second as This);
            }
        }
        f.put_with(BARRIER, &[u64::from(count)], &[bytes_of(barriers, count as usize)]);
    }
    0
}

/// `D3D12_BARRIER_GROUP` as the title builds it (`crate::barriers`): its
/// records' size by kind (global, texture, buffer).
#[repr(C)]
#[derive(Clone, Copy)]
struct Group {
    kind: u32,
    count: u32,
    records: *const u8,
}
const _: () = assert!(size_of::<Group>() == 16);
fn group_record_size(kind: u32) -> Option<usize> {
    match kind {
        0 => Some(16),
        1 => Some(64),
        2 => Some(40),
        _ => None,
    }
}
/// The most groups and records a call has (as `crate::barriers` reads them).
const MOST_GROUPS: u32 = 256;
const MOST_RECORDS: u32 = 1024;

/// The groups and their records copied: `(count, carried)`, then per group
/// its kind and count, then the records. Not carried (a group of a kind
/// unknown, too many): null groups, which `crate::barriers` takes as a full
/// barrier.
extern "system" fn barrier_groups(this: This, count: u32, groups: *const u8) {
    let carried = !groups.is_null() && count > 0 && count <= MOST_GROUPS && {
        // SAFETY: the title passes `count` groups.
        let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
        gs.iter().all(|g| {
            group_record_size(g.kind).is_some() && (g.count == 0 || (!g.records.is_null() && g.count <= MOST_RECORDS))
        })
    };
    if !carried {
        front(this).put([BARRIER_GROUPS, u64::from(count), 0]);
        return;
    }
    // SAFETY: as above.
    let gs = unsafe { std::slice::from_raw_parts(groups.cast::<Group>(), count as usize) };
    let f = front(this);
    let mut args = smallvec::SmallVec::<[u64; 10]>::with_capacity(gs.len() + 2);
    args.extend([u64::from(count), 1]);
    let mut blobs = smallvec::SmallVec::<[&[u8]; 8]>::with_capacity(gs.len());
    for g in gs {
        args.push(u64::from(g.kind) | u64::from(g.count) << 32);
        let size = group_record_size(g.kind).unwrap_or(0);
        let bytes = bytes_of(g.records, size * g.count as usize);
        // Retain every `ID3D12Resource*` referenced by texture (offset 24, stride 64)
        // or buffer (offset 16, stride 40) barrier records.
        let res_off = match g.kind {
            1 => Some(24usize),
            2 => Some(16usize),
            _ => None,
        };
        if let Some(off) = res_off
            && size >= off + size_of::<usize>()
        {
            for rec in bytes.chunks_exact(size) {
                let raw = usize::from_ne_bytes(rec[off..off + size_of::<usize>()].try_into().unwrap());
                f.retain(raw as This);
            }
        }
        blobs.push(bytes);
    }
    f.put_with(BARRIER_GROUPS, &args, &blobs);
}

extern "system" fn viewports(this: This, count: u32, items: *const D3D12_VIEWPORT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(VIEWPORTS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn scissors(this: This, count: u32, items: *const RECT) {
    let count = if items.is_null() { 0 } else { count };
    front(this).put_with(SCISSORS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
extern "system" fn blend_factor(this: This, factor: *const [f32; 4]) {
    let given = !factor.is_null();
    front(this).put_with(BLEND_FACTOR, &[u64::from(given)], &[bytes_of(factor, usize::from(given))]);
}
extern "system" fn heaps(this: This, count: u32, items: *const This) {
    let count = if items.is_null() { 0 } else { count };
    let f = front(this);
    if count > 0 {
        // SAFETY: the title passes `count` descriptor heap pointers.
        for &heap in unsafe { std::slice::from_raw_parts(items, count as usize) } {
            f.retain(heap);
        }
    }
    f.put_with(HEAPS, &[u64::from(count)], &[bytes_of(items, count as usize)]);
}
fn constants(this: This, op: u64, slot: u32, count: u32, values: *const u32, offset: u32) {
    let count = if values.is_null() { 0 } else { count };
    front(this).put_with(
        op,
        &[u64::from(slot) | u64::from(offset) << 32, u64::from(count)],
        &[bytes_of(values, count as usize)],
    );
}
extern "system" fn compute_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, COMPUTE_CONSTANTS, slot, count, values, offset);
}
extern "system" fn graphics_constants(this: This, slot: u32, count: u32, values: *const u32, offset: u32) {
    constants(this, GRAPHICS_CONSTANTS, slot, count, values, offset);
}

/// A table bound: with the layout of the fill this thread made just before
/// (`crate::tablefill::noted`, taken now: it is this thread's).
fn bind_table(this: This, compute: bool, slot: u32, handle: u64) {
    let noted = crate::tablefill::noted(handle);
    front(this).put([
        TABLE,
        u64::from(compute) | u64::from(noted.is_some()) << 1 | u64::from(slot) << 32,
        handle,
        noted.unwrap_or(0),
    ]);
}
extern "system" fn compute_table(this: This, slot: u32, handle: u64) {
    bind_table(this, true, slot, handle);
}
extern "system" fn graphics_table(this: This, slot: u32, handle: u64) {
    bind_table(this, false, slot, handle);
}

/// A root shader resource or unordered access view: with the size the
/// engine's setter stored on this thread (`crate::rootsize`, taken now).
fn root_view(this: This, compute: bool, uav: bool, slot: u32, address: u64) {
    let size = state::root_size(compute, uav, slot, address);
    front(this).put([ROOT_VIEW, u64::from(compute) | u64::from(slot) << 32, address, size]);
}
extern "system" fn compute_srv(this: This, slot: u32, address: u64) {
    root_view(this, true, false, slot, address);
}
extern "system" fn graphics_srv(this: This, slot: u32, address: u64) {
    root_view(this, false, false, slot, address);
}
extern "system" fn compute_uav(this: This, slot: u32, address: u64) {
    root_view(this, true, true, slot, address);
}
extern "system" fn graphics_uav(this: This, slot: u32, address: u64) {
    root_view(this, false, true, slot, address);
}

extern "system" fn index_buffer(this: This, view: *const IndexView) {
    let given = !view.is_null();
    front(this).put_with(INDEX_BUFFER, &[u64::from(given)], &[bytes_of(view, usize::from(given))]);
}
extern "system" fn vertex_buffers(this: This, start: u32, count: u32, views: *const VertexView) {
    let given = !views.is_null();
    front(this).put_with(
        VERTEX_BUFFERS,
        &[u64::from(start) | u64::from(count) << 32, u64::from(given)],
        &[bytes_of(views, if given { count as usize } else { 0 })],
    );
}
extern "system" fn targets(this: This, count: u32, handles: *const u64, one_range: i32, depth: *const u64) {
    let count = if handles.is_null() { 0 } else { (count as usize).min(8) };
    // SAFETY: the title passes a handle or null.
    let depth = unsafe { depth.as_ref() }.copied().unwrap_or(0);
    let mut records = [0u64; RECORD * 9];
    let mut present = 0u64;
    for i in 0..count {
        // SAFETY: the title passes `count` handles, or the first of a range
        // of views 128 bytes apart.
        let handle = unsafe { if one_range != 0 { *handles + 128 * i as u64 } else { *handles.add(i) } };
        present |= u64::from(handle != 0) << i;
        records[i * RECORD..(i + 1) * RECORD].copy_from_slice(&record(handle));
    }
    records[count * RECORD..(count + 1) * RECORD].copy_from_slice(&record(depth));
    let records = &records[..(count + 1) * RECORD];
    front(this).put_with(
        TARGETS,
        &[count as u64, present, u64::from(depth != 0)],
        &[bytes_of(records.as_ptr(), records.len())],
    );
}
extern "system" fn clear_rtv(this: This, handle: u64, color: *const [f32; 4], count: u32, rects: *const Rect) {
    if handle == 0 || color.is_null() {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_RTV,
        &[u64::from(count)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(color, 1), bytes_of(rects, count as usize)],
    );
}
extern "system" fn clear_dsv(
    this: This,
    handle: u64,
    flags: u32,
    depth: f32,
    stencil: u8,
    count: u32,
    rects: *const Rect,
) {
    if handle == 0 {
        return;
    }
    let count = if rects.is_null() { 0 } else { count };
    let view = record(handle);
    front(this).put_with(
        CLEAR_DSV,
        &[u64::from(count), u64::from(flags) | u64::from(stencil) << 32, Word::word(depth)],
        &[bytes_of(view.as_ptr(), RECORD), bytes_of(rects, count as usize)],
    );
}
extern "system" fn copy_texture_region(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
) {
    if dst.is_null() || src.is_null() {
        return;
    }
    let f = front(this);
    // SAFETY: checked non-null; the title passes copy locations.
    unsafe {
        f.retain((*dst).resource);
        f.retain((*src).resource);
    }
    let boxed = !source_box.is_null();
    f.put_with(
        COPY_TEXTURE,
        &[u64::from(x) | u64::from(y) << 32, u64::from(z) | u64::from(boxed) << 32],
        &[bytes_of(dst, 1), bytes_of(src, 1), bytes_of(source_box, usize::from(boxed))],
    );
}
#[allow(clippy::too_many_arguments)] // the method's own arguments
extern "system" fn copy_texture_region_x(
    this: This,
    dst: *const CopyLocation,
    x: u32,
    y: u32,
    z: u32,
    src: *const CopyLocation,
    source_box: *const [u32; 6],
    _flags: u32,
) {
    copy_texture_region(this, dst, x, y, z, src, source_box);
}

// ---------------------------------------------------------------------------
// The calls made of the words.

/// Makes the calls of a stream on `back`: how many, and whether the last
/// one closed it. A recording let go of passes its calls over (all but
/// its reset and close, and the upload blocks it took).
fn translate(back: This, stream: &[u64], abandoned: &AtomicBool) -> (u64, bool) {
    let mut replay = Replay { back, locked: None };
    let (mut i, mut calls, mut closed) = (0, 0, false);
    let mut skip = abandoned.load(Acquire);
    while i < stream.len() {
        let (op, len) = (stream[i] & 0xffff, (stream[i] >> 16) as usize);
        let w = &stream[i + 1..(i + 1 + len).min(stream.len())];
        i += 1 + len;
        calls += 1;
        if calls % 64 == 0 {
            skip = abandoned.load(Acquire);
        }
        if op == UPLOAD {
            // SAFETY: made by `allocate_upload`, named once.
            let Upload(block, place, size) = *unsafe { Box::from_raw(w[0] as *mut Upload) };
            // SAFETY: the translator owns this list. Release the state
            // guard before locking uploads, as on a direct allocation.
            let back = unsafe { &*replay.list().cast::<List>() };
            held(&back.uploads).push(block);
            if !skip && back.host.is_some() {
                replay.draw_state().upload_block(place, size);
            }
            continue;
        }
        if skip && op != CLOSE && op != RESET {
            continue;
        }
        if run_plain(op, &mut replay, w) {
            continue;
        }
        let n = w.first().map_or(0, |&n| n as usize);
        match op {
            RESET => {
                // (Only whether there is an allocator is looked at.)
                let allocator: This = std::ptr::NonNull::<u64>::dangling().as_ptr().cast_const().cast();
                super::reset(replay.list(), allocator, w[0] as This);
            }
            CLOSE => {
                super::close(replay.list());
                closed = true;
            }
            BARRIER => {
                super::barrier(replay.list(), n as u32, at_or(w, 1));
            }
            BARRIER_GROUPS => {
                let carried = w.get(1) == Some(&1);
                if !carried {
                    super::barrier_groups(replay.list(), n as u32, std::ptr::null());
                    continue;
                }
                let mut groups = smallvec::SmallVec::<[Group; 8]>::with_capacity(n);
                let mut from = 2 + n;
                for k in 0..n {
                    let head = w[2 + k];
                    let (kind, count) = (head as u32, (head >> 32) as u32);
                    let bytes = group_record_size(kind).unwrap_or(0) * count as usize;
                    groups.push(Group { kind, count, records: at(w, from, bytes) });
                    from += bytes.div_ceil(8);
                }
                super::barrier_groups(replay.list(), n as u32, groups.as_ptr().cast());
            }
            VIEWPORTS => state::viewports(replay.state(), n as u32, at(w, 1, n)),
            SCISSORS => state::scissors(replay.state(), n as u32, at(w, 1, n)),
            BLEND_FACTOR => state::blend_factor(replay.state(), at(w, 1, n)),
            HEAPS => state::heaps(replay.state(), n as u32, at(w, 1, n)),
            COMPUTE_CONSTANTS => {
                state::compute_constants(replay.state(), w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            GRAPHICS_CONSTANTS => {
                state::graphics_constants(replay.state(), w[0] as u32, w[1] as u32, at(w, 2, w[1] as usize), (w[0] >> 32) as u32)
            }
            TABLE => {
                let (compute, noted, slot) = (w[0] & 1 != 0, w[0] & 2 != 0, (w[0] >> 32) as u32);
                let (handle, layout) = (w[1], noted.then_some(w[2]));
                replay.state().record(|_, s| s.set_table_noted(compute, slot, handle, layout));
            }
            ROOT_VIEW => {
                let (compute, slot) = (w[0] & 1 != 0, (w[0] >> 32) as u32);
                let (address, size) = (w[1], w[2]);
                replay.state().record(|_, s| s.set_view(compute, slot, address, size));
            }
            INDEX_BUFFER => state::index_buffer(replay.state(), at(w, 1, n)),
            VERTEX_BUFFERS => {
                let views = if w[1] != 0 { at_or(w, 2) } else { std::ptr::null() };
                state::vertex_buffers(replay.state(), w[0] as u32, (w[0] >> 32) as u32, views);
            }
            TARGETS => {
                let mut handles = [0u64; 8];
                let place = |k: usize| w[3 + k * RECORD..].as_ptr() as u64;
                for (k, h) in handles.iter_mut().enumerate().take(n) {
                    if w[1] >> k & 1 != 0 {
                        *h = place(k);
                    }
                }
                let depth = if w[2] != 0 { place(n) } else { 0 };
                state::targets(replay.state(), n as u32, handles.as_ptr(), 0, &depth);
            }
            CLEAR_RTV => {
                super::clear_rtv(replay.list(), w[1..].as_ptr() as u64, at_or(w, 1 + RECORD), n as u32, at(w, 1 + RECORD + 2, n));
            }
            CLEAR_DSV => {
                super::clear_dsv(
                    replay.list(),
                    w[3..].as_ptr() as u64,
                    w[1] as u32,
                    Word::unword(w[2]),
                    (w[1] >> 32) as u8,
                    n as u32,
                    at(w, 3 + RECORD, n),
                );
            }
            COPY_TEXTURE => {
                let step = size_of::<CopyLocation>().div_ceil(8);
                let boxed = (w[1] >> 32) as usize;
                super::copy_texture_region(
                    replay.list(),
                    at_or(w, 2),
                    w[0] as u32,
                    (w[0] >> 32) as u32,
                    w[1] as u32,
                    at_or(w, 2 + step),
                    at(w, 2 + 2 * step, boxed),
                );
            }
            _ => {}
        }
    }
    (calls, closed)
}

/// The table of a list whose calls are written down: that of the others
/// with the methods that record replaced (slots as in [`super::METHODS`]).
pub(super) const fn table(newer: bool) -> [*const (); 160] {
    let mut f = super::list_table(newer);
    let mut i = 0;
    while i < MINE.len() {
        let (slot, method) = MINE[i];
        f[if newer { newer_slot(slot) } else { slot }] = method;
        i += 1;
    }
    if newer {
        f[142] = quad_mask as *const ();
        f[146] = barrier_groups as *const ();
        f[148] = allocate_upload as *const ();
    }
    f
}

const MINE: [(usize, *const ()); 56] = [
    (9, list_close as *const ()),
    (10, list_reset as *const ()),
    (12, draw as *const ()),
    (13, draw_indexed as *const ()),
    (14, dispatch as *const ()),
    (15, copy_buffer_region as *const ()),
    (16, copy_texture_region as *const ()),
    (17, copy_resource as *const ()),
    (19, resolve as *const ()),
    (20, topology as *const ()),
    (21, viewports as *const ()),
    (22, scissors as *const ()),
    (23, blend_factor as *const ()),
    (24, stencil_ref as *const ()),
    (25, set_pipeline as *const ()),
    (26, barrier as *const ()),
    (28, begin_query as *const ()),
    (29, end_query as *const ()),
    (30, resolve_queries as *const ()),
    (32, heaps as *const ()),
    (35, compute_table as *const ()),
    (36, graphics_table as *const ()),
    (37, compute_constant as *const ()),
    (38, graphics_constant as *const ()),
    (39, compute_constants as *const ()),
    (40, graphics_constants as *const ()),
    (41, compute_view as *const ()),
    (42, graphics_view as *const ()),
    (43, compute_srv as *const ()),
    (44, graphics_srv as *const ()),
    (45, compute_uav as *const ()),
    (46, graphics_uav as *const ()),
    (47, index_buffer as *const ()),
    (48, vertex_buffers as *const ()),
    (50, targets as *const ()),
    (51, clear_dsv as *const ()),
    (52, clear_rtv as *const ()),
    (59, execute_indirect as *const ()),
    (60, copy_memory as *const ()),
    (68, depth_bounds as *const ()),
    (69, write32 as *const ()),
    (70, write64 as *const ()),
    (71, wait_value as *const ()),
    (72, wait_value64 as *const ()),
    (78, dispatch_x as *const ()),
    (83, copy_texture_region_x as *const ()),
    (84, copy_resource_x as *const ()),
    (98, dispatch_mesh_x as *const ()),
    (127, dispatch_mesh as *const ()),
    (129, sync_cache as *const ()),
    (130, sync_wait as *const ()),
    (137, list_reset_x as *const ()),
    // (Kept as they are, written here so the table says so: they do not
    // touch the list.)
    (33, super::ignored_state as *const ()),
    (34, super::ignored_state as *const ()),
    (73, super::ignored_state as *const ()),
    (124, super::ignored_state as *const ()),
];

#[cfg(test)]
mod pool_tests {
    use super::*;

    #[test]
    fn the_pool_keeps_at_most_its_bytes() {
        let mut pool = Pool::new();
        // 1,024 streams grown to the most a stream may be kept at: 48 MiB
        // without the ceiling.
        for _ in 0..1024 {
            pool.keep(Vec::with_capacity(16 * CHUNK));
        }
        assert!(pool.bytes <= POOL_BYTES, "{} bytes kept", pool.bytes);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        // Bigger than a stream is kept at: freed.
        let before = pool.streams.len();
        let mut pool2 = Pool::new();
        pool2.keep(Vec::with_capacity(16 * CHUNK + 1));
        assert!(pool2.streams.is_empty() && pool2.bytes == 0);
        // Taking gives the bytes back, and room for another.
        let s = pool.take().expect("a stream kept");
        assert!(s.is_empty());
        assert_eq!(pool.streams.len(), before - 1);
        assert_eq!(pool.bytes, pool.streams.iter().map(|s| s.capacity() * 8).sum::<usize>());
        pool.keep(s);
        assert_eq!(pool.streams.len(), before);
        assert!(pool.bytes <= POOL_BYTES);
    }

    #[test]
    fn streams_of_the_usual_size_are_kept_as_before() {
        let mut pool = Pool::new();
        for _ in 0..2000 {
            pool.keep(Vec::with_capacity(chunk() + 256));
        }
        // The count, not the bytes, is what stops them (5 MiB < 8 MiB).
        assert_eq!(pool.streams.len(), 1024);
        assert!(pool.bytes <= POOL_BYTES);
        while pool.take().is_some() {}
        assert_eq!(pool.bytes, 0);
    }
}

#[cfg(test)]
mod table_tests {
    use super::*;

    /// Methods of the list table that a list written down may keep as they
    /// are: they do not touch the list's host side, or only for PIX (a
    /// front list has no host list, so its markers are logged only).
    fn kept_as_is() -> [*const (); 6] {
        [
            super::super::list_query as *const (),
            super::super::list_release as *const (),
            object::parent_device as *const (),
            super::super::list_type as *const (),
            super::super::ignored_state as *const (),
            super::super::driver_hint as *const (),
        ]
    }

    /// Every method the list table implements is written down by a list
    /// whose calls are written down, or is one of [`kept_as_is`]: a method
    /// added to the table later and not written down would reach the front
    /// list, which has no host list, and its call would be lost.
    #[test]
    fn every_implemented_list_method_is_written_down_or_kept_on_purpose() {
        let missing = object::d3d12_object(object::missing_table::<LIST, 160>());
        let kept = kept_as_is();
        for newer in [false, true] {
            let plain = super::super::list_table(newer);
            let thin = table(newer);
            for slot in 0..160 {
                if plain[slot] == missing[slot] {
                    assert_eq!(thin[slot], missing[slot], "slot {slot} (newer {newer}) is new in the thin table only");
                    continue;
                }
                if kept.contains(&plain[slot]) {
                    continue;
                }
                assert_ne!(
                    thin[slot], plain[slot],
                    "slot {slot} (newer {newer}): implemented by the list table but not written down (thin::MINE)"
                );
            }
        }
    }
}

#[cfg(test)]
mod table_lock_tests {
    use super::*;

    /// No lock of table `i` is held for writing.
    fn free(i: usize) -> bool {
        LOCKS[i][..lanes()].iter().all(|s| s.0.try_read().is_ok())
    }

    #[test]
    fn cached_words_cannot_bypass_an_unpublished_rewrite() {
        const I: u32 = 95;
        const ALIAS: u32 = I + TABLES as u32;
        let version = cached_writes(I).unwrap();
        let rewrite = Rewriting::begin();
        table_writing(I);
        // Even before the first copy advances the counter, a worker must
        // fall back to the guarded path. Another table remains usable.
        std::thread::scope(|s| {
            s.spawn(|| {
                assert_eq!(cached_writes(I), None);
                assert_eq!(cached_writes(ALIAS), None);
                assert!(cached_writes(I + 1).is_some());
            });
        });
        drop(rewrite);
        assert_eq!(cached_writes(I), Some(version));
        assert!(cached_writes(ALIAS).is_some());
        assert!(free(I as usize));
    }

    #[test]
    fn a_rewrite_covers_the_inline_lane_and_every_worker_until_drop() {
        const TABLE: usize = 23;
        let rewrite = Rewriting::begin();
        table_writing(TABLE as u32);
        table_writing(TABLE as u32);
        assert_eq!(HELD.with_borrow(Vec::len), lanes());
        for shard in &LOCKS[TABLE][..lanes()] {
            assert!(matches!(shard.0.try_read(), Err(std::sync::TryLockError::WouldBlock)));
        }
        drop(rewrite);
        assert!(free(TABLE));
        assert!(HELD.with_borrow(Vec::is_empty));
    }

    #[test]
    fn a_rewrite_keeps_draws_from_the_tables_it_writes_and_no_others() {
        // Outside a rewrite nothing is taken.
        table_writing(6);
        assert!(free(6));
        let rewrite = Rewriting::begin();
        assert!(free(6) && free(9));
        table_writing(6);
        table_writing(6);
        assert!(!free(6) && free(9));
        // A second table of the same rewrite (a block's setter binding another).
        table_writing(9);
        assert!(!free(6) && !free(9));
        drop(rewrite);
        assert!(free(6) && free(9) && !rewriting());
    }
}

#[cfg(test)]
mod upload_tests {
    use super::super::*;

    fn closed_list() -> Box<List> {
        let mut list = Box::new(List {
            object: Object::new(&NEWER_LIST_FUNCTIONS),
            kind: 0,
            put: [0; 5],
            reserved: [0; 64],
            graphics_root_headers: [0; 128],
            compute_root_headers: [0; 128],
            pipeline_shadow: [0; 8],
            newer: [0; 256],
            uploads: Default::default(),
            host: None,
            state: Default::default(),
            earlier: Vec::new(),
            gate: Vec::new(),
            taken: std::sync::atomic::AtomicBool::new(false),
            worked: std::sync::atomic::AtomicBool::new(false),
            syncs: std::sync::atomic::AtomicU32::new(0),
            thin: thin::Front::default(),
        });
        list.thin.closed = true;
        list
    }

    /// A list closed (or never recorded) still gets a block, aligned and
    /// kept until its next reset, as without the deferral: the title reads
    /// through the pointer it is given.
    #[test]
    fn a_closed_list_still_gets_an_upload_block() {
        let list = closed_list();
        let this: This = (&*list as *const List).cast();
        let place = super::allocate_upload(this, 100, 256);
        assert!(!place.is_null());
        assert_eq!(place as usize % 256, 0);
        // SAFETY: 100 bytes were handed out.
        unsafe { std::ptr::write_bytes(place, 0xab, 100) };
        assert_eq!(list.thin.unrecorded.len(), 1);
        assert!(list.thin.words.is_empty(), "nothing is written down on a closed list");
    }

    #[test]
    fn fixed_commands_match_original_words_and_chunk_boundaries() {
        let mut list = closed_list();
        list.thin.begin(0, std::ptr::null());
        let recording = list.thin.recording.as_ref().unwrap().clone();
        // Keep the chunks on this recording for inspection, with no worker.
        super::held(&recording.inner).scheduled = true;
        let this: This = std::ptr::from_mut(&mut *list).cast_const().cast();
        let mut expected = std::collections::VecDeque::new();
        let mut words = Vec::new();
        let mut emit = |op: u64, args: &[u64]| {
            words.push(op | (args.len() as u64) << 16);
            words.extend_from_slice(args);
            if words.len() >= super::chunk() {
                expected.push_back(std::mem::take(&mut words));
            }
        };
        emit(super::RESET, &[0]);
        for i in 0..4096u32 {
            super::draw(this, i, 1, 7, 0);
            emit(super::Plain::DRAW as u64, &[u64::from(i), 1, 7, 0]);
            super::draw_indexed(this, 32, 2, i, -3, 5);
            emit(super::Plain::DRAW_INDEXED as u64, &[32, 2, u64::from(i), (-3i32) as u64, 5]);
            super::dispatch(this, 1, i, u32::MAX);
            emit(super::Plain::DISPATCH as u64, &[1, u64::from(i), u64::from(u32::MAX)]);
        }
        super::front(this).close();
        emit(super::CLOSE, &[]);
        if !words.is_empty() {
            expected.push_back(words);
        }
        super::dispatch(this, 1, 2, 3);
        assert!(list.thin.words.is_empty());
        assert_eq!(super::held(&recording.inner).chunks, expected);
    }

    #[test]
    fn deferred_recording_pins_com_objects_until_drop() {
        use std::sync::atomic::{AtomicBool, Ordering};
        #[repr(C)]
        struct Dummy {
            object: Object,
            dropped: *const AtomicBool,
        }
        impl Drop for Dummy {
            fn drop(&mut self) {
                unsafe { (*self.dropped).store(true, Ordering::SeqCst) };
            }
        }
        extern "system" fn dummy_release(this: This) -> u32 {
            object::release_boxed::<Dummy>(this)
        }
        static DUMMY_TABLE: Table<8> = {
            let mut f = object::missing_table::<{ object::PIPELINE }, 8>();
            f[2] = dummy_release as *const ();
            Table(f)
        };

        let dropped = AtomicBool::new(false);
        let dummy = Box::into_raw(Box::new(Dummy {
            object: Object::new(&DUMMY_TABLE),
            dropped: &dropped,
        }))
        .cast_const()
        .cast::<Object>();
        object::add_ref(dummy); // title's initial ref = 1

        let mut list = closed_list();
        let this: This = (&*list as *const List).cast();
        // Closed list must not retain.
        list.thin.retain(dummy);
        assert_eq!(object::add_ref(dummy), 2);
        assert_eq!(dummy_release(dummy), 1);

        // Begin a recording and bind `dummy` as pipeline.
        list.thin.begin(0, dummy);
        // Repeated consecutive bind is deduplicated (still 1 retained ref).
        super::set_pipeline(this, dummy);

        // Simulate title releasing its own reference while the deferred recording is still live!
        assert_eq!(dummy_release(dummy), 1);
        assert!(!dropped.load(Ordering::SeqCst), "recording must keep COM object alive");

        // Leaving/dropping the recording must release the pinned ref and free `Dummy`.
        list.thin.leave();
        assert!(dropped.load(Ordering::SeqCst), "pinned COM object must be released when recording ends");
    }
}
