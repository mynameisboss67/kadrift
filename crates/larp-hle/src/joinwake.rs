//! `LARP_JOIN_WAKE=report|1|all` (off by default; read at start; unset, `0`
//! or empty: nothing placed, behaviour unchanged): when the title's main
//! thread enters a task-graph join (`TaskGraph_WaitAndReset` 0x145098940)
//! whose graph is not done, sleeping job workers are woken for the work
//! queued in their pools, instead of leaving that work to the workers the
//! title happened to signal.
//!
//! **Why.** Most 20 to 40 ms jumps of the frame time are the main thread
//! waiting in a join whose last node STARTED late: queued tasks are not picked
//! up soon enough. The title's wake rule (`Job_PoolSignalPending` 0x144da4200
//! -> `Job_PoolWakeWorkers` 0x144da4240) wakes `min(ceil(weight/16), workers)
//! - (workers whose busy flag is set)`; the flag is set at the `SetEvent`, so
//! a worker Windows has not run yet covers a queued job while others sleep,
//! and nothing re-checks while the main thread waits.
//!
//! **Values.**
//! - `report`: nothing is woken; counts what the joins found (queued jobs,
//!   flag-clear workers) and how long they lasted.
//! - `1`: at the join's start, for pools 0 and 1 (every graph node is pool 0;
//!   their child jobs are pool 0 or 1): ask the title's own wake loop for
//!   `min(busy + queued, workers)` (it then signals `that - busy` workers
//!   whose flag is clear), and pool 0's demand above its workers to the pool
//!   linked at pool+0x28, exactly where the title's own signal spills it
//!   (0x144da421f). Nothing is woken when nothing is queued.
//! - `all`: ask for every worker of pools 0 and 1 (each sleeper signalled
//!   once; a worker woken for nothing pops twice and sleeps again).
//! - `LARP_JOIN_WAKE_MS=<ms>`: the under/over mark of the counters (default
//!   12, clamped 1-1000).
//!
//! Only the title's main thread acts (learned at its world join,
//! `World_JoinGraphUpdate` 0x14067b774, update list 2 #3, main thread); joins
//! made by job workers are not touched. Only joins that will wait for nodes
//! (graph+0x48 not 0 and graph+0xb0 not 0) count.
//!
//! **Places, all compared byte for byte before anything is written** (the
//! whole switch refuses for an image whose BLAKE3 is not the known build's;
//! bytes also read from game_scarlett_master.exe on disk, 7 Dec):
//! - entry of `TaskGraph_WaitAndReset` 0x145098940 (`56 48 83 ec 20`): hooked
//!   ([`install`]).
//! - the join's end, 0x145098990 `mov dword [rcx+0x48],0` (`c7 41 48 00 00
//!   00 00`, then `eb b3` checked): reached after the wait and from the `je`
//!   at 0x14509897c, never into its middle; rcx = the graph.
//! - read only, as evidence for the pool layout: `Job_CreatePoolN`
//!   0x14582cab0 (pool i at 0x1471bfd00 + i*0x40), `Job_PoolPop` 0x144d9d9f0
//!   (levels +0x18, queues +8, 0x6008 bytes a level), the queue-empty test
//!   0x144d9da50 (push cursor +0 == pop cursor +4), the pop 0x144d9da60 (pop
//!   cursor +4, 2048 slots), `Job_PoolSignalPending` 0x144da4200 (the spill
//!   to pool+0x28) and `Job_PoolWakeWorkers` 0x144da4240 whole (workers +0,
//!   count +0x14, busy +0x10 and event +0x18 of each 0x40-byte record): the
//!   function this switch calls.
//!
//! **Order.** No job runs that would not, no dependency is changed, the
//! worker count stays: only how many of the same workers are awake when the
//! main thread starts to wait.
//!
//! From Gimzzy's LARP by way of SousaTrashBin's larp (GPL-3.0), without its
//! measuring of single graph nodes.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use larp_loader::callhook::{self, Regs};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Off,
    Report,
    Queued,
    All,
}

impl Mode {
    fn text(self) -> &'static str {
        match self {
            Mode::Off => "0",
            Mode::Report => "report",
            Mode::Queued => "1",
            Mode::All => "all",
        }
    }
    fn wakes(self) -> bool {
        matches!(self, Mode::Queued | Mode::All)
    }
}

/// `LARP_JOIN_WAKE` as asked (a bad value warns and is off).
fn requested() -> Mode {
    match std::env::var("LARP_JOIN_WAKE")
        .ok()
        .as_deref()
        .map(str::trim)
    {
        None | Some("") | Some("0") => Mode::Off,
        Some("report") => Mode::Report,
        Some("1") => Mode::Queued,
        Some("all") => Mode::All,
        Some(other) => {
            tracing::warn!(
                "join wake (LARP_JOIN_WAKE={other}): not report, 1 or all; nothing placed"
            );
            Mode::Off
        }
    }
}

/// The build these places are for.
const KNOWN_BLAKE3: &str = "b99f876b74d4a77f03af5f878223b27bd647b5c35a79d5decd9f716504239e93";

/// Ticks of [`tsc`] in a millisecond, measured at [`install`].
static TPMS: AtomicU64 = AtomicU64::new(1);

fn tsc() -> u64 {
    // SAFETY: RDTSC has no preconditions on x86_64.
    unsafe { core::arch::x86_64::_rdtsc() }
}

fn below_normal() {
    use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
    // SAFETY: the pseudo handle of this thread.
    unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
}

/// Our part of a hook: after a panic in it (said by the panic hook) nothing
/// of ours is done and the title goes on.
fn guard<R: Default>(f: impl FnOnce() -> R) -> R {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).unwrap_or_default()
}

// ---- places (image offsets) ----

const WAIT_RESET: usize = 0x0509_8940;
const WAIT_RESET_PROLOGUE: [u8; 5] = [0x56, 0x48, 0x83, 0xec, 0x20];

const WAIT_END: usize = 0x0509_8990;
const WAIT_END_BYTES: [u8; 7] = [0xc7, 0x41, 0x48, 0x00, 0x00, 0x00, 0x00];
const WAIT_END_AFTER: [u8; 2] = [0xeb, 0xb3];

const CREATE_POOL: usize = 0x0582_cab0;
/// `mov eax,ecx; mov r8,rdx; mov edx,ecx; lea rcx,[0x1471bfd00]; shl rax,6; add rcx,rax`.
const CREATE_POOL_BYTES: [u8; 21] = [
    0x89, 0xc8, 0x49, 0x89, 0xd0, 0x89, 0xca, 0x48, 0x8d, 0x0d, 0x42, 0x32, 0x99, 0x01, 0x48, 0xc1,
    0xe0, 0x06, 0x48, 0x01, 0xc1,
];
const POOL_POP: usize = 0x04d9_d9f0;
const POOL_POP_BYTES: [u8; 33] = [
    0x56, 0x57, 0x53, 0x48, 0x83, 0xec, 0x20, 0x48, 0x63, 0x79, 0x18, 0x48, 0x85, 0xff, 0x78, 0x44,
    0x48, 0x69, 0xdf, 0x08, 0x60, 0x00, 0x00, 0x48, 0x89, 0xce, 0x48, 0xff, 0xc7, 0x48, 0x8b, 0x4e,
    0x08,
];
const QUEUE_EMPTY: usize = 0x04d9_da50;
const QUEUE_EMPTY_BYTES: [u8; 11] = [
    0x8b, 0x01, 0x8b, 0x49, 0x04, 0x39, 0xc8, 0x0f, 0x94, 0xc0, 0xc3,
];
const QUEUE_POP: usize = 0x04d9_da60;
const QUEUE_POP_BYTES: [u8; 15] = [
    0x8b, 0x41, 0x04, 0x41, 0x89, 0xc0, 0x89, 0xc2, 0x41, 0x81, 0xe0, 0xff, 0x07, 0x00, 0x00,
];
const SIGNAL_PENDING: usize = 0x04da_4200;
const SIGNAL_BYTES: [u8; 60] = [
    0x56, 0x57, 0x48, 0x83, 0xec, 0x28, 0x89, 0xd6, 0x48, 0x89, 0xcf, 0x83, 0xc6, 0x0f, 0xc1,
    0xee, //
    0x04, 0x89, 0xf2, 0xe8, 0x28, 0x00, 0x00, 0x00, 0x2b, 0x77, 0x14, 0x85, 0xf6, 0x7e, 0x09,
    0x48, //
    0x8b, 0x4f, 0x28, 0x48, 0x85, 0xc9, 0x75, 0x07, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xc3,
    0x89, //
    0xf2, 0x48, 0x83, 0xc4, 0x28, 0x5f, 0x5e, 0xe9, 0x04, 0x00, 0x00, 0x00,
];
const WAKE_WORKERS: usize = 0x04da_4240;
const WAKE_BYTES: [u8; 150] = [
    0x41, 0x56, 0x56, 0x57, 0x55, 0x53, 0x48, 0x83, 0xec, 0x20, 0x8b, 0x71, 0x14, 0x48, 0x85,
    0xf6, //
    0x74, 0x79, 0x48, 0x8b, 0x01, 0x39, 0xf2, 0x49, 0x89, 0xf0, 0x0f, 0x4d, 0xd6, 0x49, 0xc1,
    0xe0, //
    0x06, 0x45, 0x31, 0xc9, 0x66, 0x66, 0x66, 0x2e, 0x0f, 0x1f, 0x84, 0x00, 0x00, 0x00, 0x00,
    0x00, //
    0x46, 0x8b, 0x54, 0x08, 0x10, 0x49, 0x83, 0xc1, 0x40, 0x44, 0x29, 0xd2, 0x4d, 0x39, 0xc8,
    0x75, //
    0xef, 0x85, 0xd2, 0x7e, 0x46, 0xbf, 0x01, 0x00, 0x00, 0x00, 0xbb, 0x10, 0x00, 0x00, 0x00,
    0x48, //
    0x8b, 0x01, 0x44, 0x8b, 0x04, 0x18, 0x45, 0x85, 0xc0, 0x75, 0x20, 0xc7, 0x04, 0x18, 0x01,
    0x00, //
    0x00, 0x00, 0xff, 0xca, 0x49, 0x89, 0xce, 0x48, 0x8b, 0x44, 0x18, 0x08, 0x89, 0xd5, 0x48,
    0x89, //
    0xc1, 0xe8, 0x7a, 0x16, 0x26, 0xfb, 0x4c, 0x89, 0xf1, 0x89, 0xea, 0x48, 0x39, 0xf7, 0x73,
    0x0b, //
    0x48, 0xff, 0xc7, 0x48, 0x83, 0xc3, 0x40, 0x85, 0xd2, 0x7f, 0xc4, 0x48, 0x83, 0xc4, 0x20,
    0x5b, //
    0x5d, 0x5f, 0x5e, 0x41, 0x5e, 0xc3,
];

/// The four pool objects (0x40 each) from 0x1471bfd00.
const POOLS: usize = 0x071b_fd00;
const POOL_STRIDE: usize = 0x40;
/// The world join's return address (call at 0x14067b774): the main thread.
const MAIN_JOIN_RET: u64 = 0x0067_b779;

// ---- state ----

static MODE: AtomicU32 = AtomicU32::new(0);
static ACTIVE: AtomicBool = AtomicBool::new(false);
static POOLS_OK: AtomicBool = AtomicBool::new(false);
static BASE: AtomicUsize = AtomicUsize::new(0);
static MAIN_TID: AtomicU32 = AtomicU32::new(0);
static MARK_MS: AtomicU64 = AtomicU64::new(12);
/// Pools 0 / 1 have been seen made (after that, an unreadable one is an error).
static SEEN_MADE: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

#[derive(Default)]
struct Counters {
    joins: AtomicU64,
    queued0: AtomicU64,
    queued_any: AtomicU64,
    could_help: AtomicU64,
    wake_calls: AtomicU64,
    woken: [AtomicU64; 2],
    woken_spill: AtomicU64,
    would_wake: AtomicU64,
    under_woke: AtomicU64,
    over_woke: AtomicU64,
    under_not: AtomicU64,
    over_not: AtomicU64,
    ticks: AtomicU64,
    ended: AtomicU64,
    longest: AtomicU64,
    bad_pool: AtomicU64,
    bad_link: AtomicU64,
    nested: AtomicU64,
    before_main: AtomicU64,
}

static C: Counters = Counters {
    joins: AtomicU64::new(0),
    queued0: AtomicU64::new(0),
    queued_any: AtomicU64::new(0),
    could_help: AtomicU64::new(0),
    wake_calls: AtomicU64::new(0),
    woken: [AtomicU64::new(0), AtomicU64::new(0)],
    woken_spill: AtomicU64::new(0),
    would_wake: AtomicU64::new(0),
    under_woke: AtomicU64::new(0),
    over_woke: AtomicU64::new(0),
    under_not: AtomicU64::new(0),
    over_not: AtomicU64::new(0),
    ticks: AtomicU64::new(0),
    ended: AtomicU64::new(0),
    longest: AtomicU64::new(0),
    bad_pool: AtomicU64::new(0),
    bad_link: AtomicU64::new(0),
    nested: AtomicU64::new(0),
    before_main: AtomicU64::new(0),
};

thread_local! {
    /// The join this thread is in: graph, start (ticks), 1 if we woke someone.
    static OPEN: Cell<(u64, u64, u64)> = const { Cell::new((0, 0, 0)) };
}

fn mode() -> Mode {
    match MODE.load(Relaxed) {
        1 => Mode::Report,
        2 => Mode::Queued,
        3 => Mode::All,
        _ => Mode::Off,
    }
}

/// Whether the join hook should call [`entered`].
fn active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Whether the pool layout was verified.
fn pools_ok() -> bool {
    POOLS_OK.load(Relaxed)
}

// ---- the pools ----

/// A pool's state as read: workers, busy flags set, jobs queued (all levels).
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct PoolState {
    n: u32,
    busy: u32,
    queued: u32,
}

fn pool_addr(i: usize) -> usize {
    BASE.load(Relaxed) + POOLS + i * POOL_STRIDE
}

/// Jobs queued from each level's (push, pop) cursors (a pair read out of
/// order, or past the ring's 2048, counts nothing).
fn queued_from(cursors: &[(u32, u32)]) -> u32 {
    cursors
        .iter()
        .map(|&(push, pop)| push.wrapping_sub(pop))
        .filter(|&d| d <= 2048)
        .sum()
}

/// Pool `i`'s state, if it is made and looks as the title makes it (its
/// index at +0x10 is `i`, 1-64 workers, 0-15 levels, both arrays set).
fn state(i: usize) -> Option<PoolState> {
    if !pools_ok() || i > 3 {
        return None;
    }
    let p = pool_addr(i);
    // SAFETY: the pool objects are in the image's .data (checked layout,
    // see the module); the arrays they point to are the title's, made once
    // at process init and kept.
    unsafe {
        let workers = (p as *const usize).read_volatile();
        let queues = ((p + 8) as *const usize).read_volatile();
        let index = ((p + 0x10) as *const u32).read_volatile();
        let n = ((p + 0x14) as *const u32).read_volatile();
        let levels = ((p + 0x18) as *const i32).read_volatile();
        if workers == 0
            || queues == 0
            || index as usize != i
            || !(1..=64).contains(&n)
            || !(0..16).contains(&levels)
        {
            return None;
        }
        let busy = (0..n as usize)
            .map(|k| {
                ((workers + k * 0x40 + 0x10) as *const u32)
                    .read_volatile()
                    .min(1)
            })
            .sum();
        let mut cursors = [(0u32, 0u32); 16];
        for (l, c) in cursors.iter_mut().enumerate().take(levels as usize + 1) {
            let q = queues + l * 0x6008;
            *c = (
                (q as *const u32).read_volatile(),
                ((q + 4) as *const u32).read_volatile(),
            );
        }
        Some(PoolState {
            n,
            busy,
            queued: queued_from(&cursors[..levels as usize + 1]),
        })
    }
}

type WakeFn = unsafe extern "C" fn(u64, u32);

/// Calls the title's wake loop (`Job_PoolWakeWorkers`, rcx = pool, edx =
/// the workers asked for, busy ones included).
fn title_wake(pool: usize, ask: u32) {
    // SAFETY: the function compared whole at install; the pool is a made
    // pool object (checked by [`state`] just before).
    unsafe {
        let f: WakeFn = std::mem::transmute::<usize, WakeFn>(BASE.load(Relaxed) + WAKE_WORKERS);
        f(pool as u64, ask);
    }
}

// ---- the join ----

fn ticks_ms() -> u64 {
    TPMS.load(Relaxed).max(1)
}

/// From the `TaskGraph_WaitAndReset` entry hook: `count` = graph+0x48,
/// `nodes` = graph+0xb0, `ret_off` = the return address minus the image.
fn entered(graph: u64, ret_off: u64, count: u32, nodes: u32, t: u64) {
    // SAFETY: a plain query.
    let tid = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    let main = MAIN_TID.load(Relaxed);
    if main == 0 {
        if ret_off == MAIN_JOIN_RET {
            MAIN_TID.store(tid, Relaxed);
        } else {
            if count != 0 && nodes != 0 {
                C.before_main.fetch_add(1, Relaxed);
            }
            return;
        }
    } else if main != tid {
        return;
    }
    if count == 0 || nodes == 0 {
        return;
    }
    let m = mode();
    // Our part, guarded; the title's wake loop is called outside the guard.
    let plan: [(usize, u32); 3] =
        guard(|| {
            C.joins.fetch_add(1, Relaxed);
            if OPEN.try_with(|o| o.get().0).unwrap_or(0) != 0 {
                C.nested.fetch_add(1, Relaxed);
            }
            let mut plan = [(0usize, 0u32); 3];
            let s: [Option<PoolState>; 2] = [state(0), state(1)];
            for i in 0..2 {
                if s[i].is_some() {
                    SEEN_MADE[i].store(true, Relaxed);
                } else if SEEN_MADE[i].load(Relaxed) {
                    C.bad_pool.fetch_add(1, Relaxed);
                }
            }
            if s[0].is_some_and(|p| p.queued > 0) {
                C.queued0.fetch_add(1, Relaxed);
            }
            if s.iter().flatten().any(|p| p.queued > 0) {
                C.queued_any.fetch_add(1, Relaxed);
            }
            if s.iter().flatten().any(|p| p.queued > 0 && p.busy < p.n) {
                C.could_help.fetch_add(1, Relaxed);
            }
            // What `1` asks for: busy + queued, at most the workers.
            for i in 0..2 {
                if let Some(p) = s[i] {
                    let ask = match m {
                        Mode::All => p.n,
                        _ => (p.busy + p.queued).min(p.n),
                    };
                    let wake = ask.saturating_sub(p.busy);
                    if m == Mode::Report {
                        C.would_wake.fetch_add(
                            u64::from((p.busy + p.queued).min(p.n).saturating_sub(p.busy)),
                            Relaxed,
                        );
                    } else if wake > 0 {
                        plan[i] = (pool_addr(i), ask);
                        C.woken[i].fetch_add(u64::from(wake), Relaxed);
                    }
                }
            }
            // Pool 0's demand above its workers, to its linked pool (as the
            // title's signal spills it).
            if m == Mode::Queued
                && let Some(p) = s[0]
            {
                let excess = (p.busy + p.queued).saturating_sub(p.n);
                if excess > 0 {
                    // SAFETY: pool 0's object (made, checked by `state`).
                    let link = unsafe { ((pool_addr(0) + 0x28) as *const usize).read_volatile() };
                    if link != 0 {
                        match (0..4).find(|&k| pool_addr(k) == link) {
                            Some(k) if k != 0 => {
                                if let Some(q) = state(k) {
                                    let ask = (q.busy + excess).min(q.n);
                                    let wake = ask.saturating_sub(q.busy);
                                    if wake > 0 {
                                        // Pool 1's own entry may already ask; take the larger.
                                        if k == 1 && plan[1].0 != 0 {
                                            plan[1].1 = plan[1].1.max(ask);
                                        } else {
                                            plan[2] = (link, ask);
                                        }
                                        C.woken_spill.fetch_add(u64::from(wake), Relaxed);
                                    }
                                } else {
                                    C.bad_pool.fetch_add(1, Relaxed);
                                }
                            }
                            Some(_) => {}
                            None => {
                                C.bad_link.fetch_add(1, Relaxed);
                            }
                        }
                    }
                }
            }
            plan
        });
    let mut woke = 0u64;
    if m.wakes() {
        for &(pool, ask) in plan.iter().filter(|p| p.0 != 0) {
            C.wake_calls.fetch_add(1, Relaxed);
            title_wake(pool, ask);
            woke = 1;
        }
    }
    let _ = OPEN.try_with(|o| o.set((graph, t, woke)));
}

/// The join's end (0x145098990, rcx = the graph), any thread.
unsafe extern "C" fn ended(regs: *mut Regs) {
    // SAFETY: `callhook`'s saved registers.
    let graph = unsafe { (*regs).rcx };
    let Ok(open) = OPEN.try_with(Cell::get) else {
        return;
    };
    if open.0 == 0 || open.0 != graph {
        return;
    }
    let _ = OPEN.try_with(|o| o.set((0, 0, 0)));
    let t = tsc();
    guard(|| {
        let d = t.saturating_sub(open.1);
        let over = d >= MARK_MS.load(Relaxed) * ticks_ms();
        let c = match (open.2 != 0, over) {
            (true, false) => &C.under_woke,
            (true, true) => &C.over_woke,
            (false, false) => &C.under_not,
            (false, true) => &C.over_not,
        };
        c.fetch_add(1, Relaxed);
        C.ended.fetch_add(1, Relaxed);
        C.ticks.fetch_add(d, Relaxed);
        C.longest.fetch_max(d, Relaxed);
    });
}

// ---- install ----

/// Checks the pool layout's evidence (once; read only). Logs the first
/// difference.
///
/// # Safety
/// `base` is the mapped title image.
unsafe fn verify_pools(base: usize) -> bool {
    BASE.store(base, Relaxed);
    let checks: [(&str, usize, &[u8]); 7] = [
        ("Job_CreatePoolN", CREATE_POOL, &CREATE_POOL_BYTES),
        ("Job_PoolPop", POOL_POP, &POOL_POP_BYTES),
        ("the queue-empty test", QUEUE_EMPTY, &QUEUE_EMPTY_BYTES),
        ("Job_QueuePop", QUEUE_POP, &QUEUE_POP_BYTES),
        ("Job_PoolSignalPending", SIGNAL_PENDING, &SIGNAL_BYTES),
        ("Job_PoolWakeWorkers", WAKE_WORKERS, &WAKE_BYTES),
        ("TaskGraph_WaitAndReset's end", WAIT_END, &WAIT_END_BYTES),
    ];
    for (what, off, want) in checks {
        // SAFETY: inside the mapped image (the caller's promise).
        let found = unsafe { std::slice::from_raw_parts((base + off) as *const u8, want.len()) };
        if found != want {
            let text = format!(
                "join wake: {what} at {:#x} is {found:02x?}, expected {want:02x?}: the job pools' layout is not the one known; pool states are not read",
                0x1_4000_0000usize + off
            );
            eprintln!("{text}");
            tracing::warn!("{text}");
            return false;
        }
    }
    POOLS_OK.store(true, Relaxed);
    true
}

/// Places the join's end hook and starts the counters' thread, for `mode`
/// (from [`requested`]), after [`install`] checked the image's hash and the
/// entry hook was placed.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
unsafe fn setup(base: usize, mut mode: Mode) -> bool {
    if mode == Mode::Off {
        return false;
    }
    let asked = mode.text();
    let refused = |e: &str| {
        let text = format!(
            "join wake (LARP_JOIN_WAKE={asked}): refused: {e}; nothing placed (the title's wake rule is unchanged)"
        );
        eprintln!("{text}");
        tracing::warn!("{text}");
    };
    if !pools_ok() {
        refused("the job pools' code is not the known bytes");
        return false;
    }
    // SAFETY: inside the mapped image.
    let after = unsafe {
        std::slice::from_raw_parts((base + WAIT_END + WAIT_END_BYTES.len()) as *const u8, 2)
    };
    if after != WAIT_END_AFTER {
        refused(&format!(
            "the bytes after 0x145098990 are {after:02x?}, expected {WAIT_END_AFTER:02x?}"
        ));
        return false;
    }
    if let Some(v) = std::env::var("LARP_JOIN_WAKE_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
    {
        MARK_MS.store(v.clamp(1, 1000), Relaxed);
    }
    // SAFETY: the caller's promise; the bytes are compared again there.
    if let Err(e) = unsafe { callhook::hook_entry(base + WAIT_END, &WAIT_END_BYTES, ended) } {
        // Without the end the durations are missing; the wake itself would
        // still work, but a switch that cannot show its effect is refused.
        refused(&format!("the join's end at 0x145098990 not hooked ({e})"));
        mode = Mode::Off;
    }
    if mode == Mode::Off {
        return false;
    }
    MODE.store(
        match mode {
            Mode::Report => 1,
            Mode::Queued => 2,
            Mode::All => 3,
            Mode::Off => 0,
        },
        Relaxed,
    );
    ACTIVE.store(true, Relaxed);
    tracing::info!(
        "join wake (LARP_JOIN_WAKE={}, mark {} ms): placed: the join's end 0x145098990 (with the TaskGraph_WaitAndReset entry \
         0x145098940); {}; acts on the title's main thread only (learned at the world join 0x14067b774); a `join wake:` line every 30 s",
        mode.text(),
        MARK_MS.load(Relaxed),
        match mode {
            Mode::Report => "report only: nothing is woken",
            Mode::Queued =>
                "at a join whose graph is not done, pools 0 and 1 ask the title's wake loop 0x144da4240 for min(busy + queued, workers), pool 0's excess to its linked pool (+0x28)",
            _ =>
                "at a join whose graph is not done, every sleeping worker of pools 0 and 1 is signalled (the title's wake loop 0x144da4240)",
        }
    );
    let _ = std::thread::Builder::new()
        .name("larp-join-wake".into())
        .spawn(|| {
            below_normal();
            let mut before = take();
            loop {
                std::thread::sleep(Duration::from_secs(30));
                let now = take();
                let d: Vec<u64> = now
                    .iter()
                    .zip(before.iter())
                    .map(|(a, b)| a.wrapping_sub(*b))
                    .collect();
                before = now;
                if std::panic::catch_unwind(|| line(&d, ": 30 s", Some(C.longest.swap(0, Relaxed)))).is_err() {
                    return;
                }
            }
        });
    true
}

const N: usize = 19;

fn take() -> [u64; N] {
    [
        C.joins.load(Relaxed),
        C.queued0.load(Relaxed),
        C.queued_any.load(Relaxed),
        C.could_help.load(Relaxed),
        C.wake_calls.load(Relaxed),
        C.woken[0].load(Relaxed),
        C.woken[1].load(Relaxed),
        C.woken_spill.load(Relaxed),
        C.would_wake.load(Relaxed),
        C.under_woke.load(Relaxed),
        C.over_woke.load(Relaxed),
        C.under_not.load(Relaxed),
        C.over_not.load(Relaxed),
        C.ticks.load(Relaxed),
        C.ended.load(Relaxed),
        C.bad_pool.load(Relaxed),
        C.bad_link.load(Relaxed),
        C.nested.load(Relaxed),
        C.before_main.load(Relaxed),
    ]
}

fn line(d: &[u64], when: &str, longest: Option<u64>) {
    let tpms = ticks_ms() as f64;
    let m = mode();
    let mark = MARK_MS.load(Relaxed);
    let wakes = match m {
        Mode::Report => format!("report only: a `1` wake would signal {} workers", d[8]),
        _ => format!(
            "wake calls {}, workers woken {} (pool 0 {}, pool 1 {}, spill to the linked pool {})",
            d[4],
            d[5] + d[6] + d[7],
            d[5],
            d[6],
            d[7]
        ),
    };
    let longest = longest
        .map(|l| format!(", longest {:.1} ms", l as f64 / tpms))
        .unwrap_or_default();
    tracing::info!(
        "join wake (LARP_JOIN_WAKE={}, mark {mark} ms){when}: main-thread joins with the graph not done {} (pool 0 had queued jobs at the \
         start in {}, any of pools 0/1 in {}, queued while a worker's flag was clear in {} = a wake could help); {wakes}; joins ended under \
         {mark} ms {} / over {} (with a wake {} / {}, without {} / {}), mean {:.2} ms{longest}; MUST BE ZERO: pool not as made at a join {}, \
         linked pool unknown {}, join opened inside another {}; joins before the main thread was known {}",
        m.text(),
        d[0],
        d[1],
        d[2],
        d[3],
        d[9] + d[11],
        d[10] + d[12],
        d[9],
        d[10],
        d[11],
        d[12],
        if d[14] > 0 {
            d[13] as f64 / d[14] as f64 / tpms
        } else {
            0.0
        },
        d[15],
        d[16],
        d[17],
        d[18],
    );
}

/// The join's entry (0x145098940, rcx = the graph), any thread.
unsafe extern "C" fn wait_entered(regs: *mut Regs) {
    if !active() {
        return;
    }
    let t = tsc();
    // SAFETY: `callhook`'s saved registers.
    let (graph, ret) = unsafe { ((*regs).rcx, (*regs).ret) };
    if graph == 0 {
        return;
    }
    // SAFETY: the graph the title is about to read +0x48 of; +0xb0 is in
    // the same object (graphs are 0x5b8 bytes and more).
    let (count, nodes) =
        unsafe { (((graph + 0x48) as *const u32).read_volatile(), ((graph + 0xb0) as *const u32).read_volatile()) };
    entered(graph, ret.wrapping_sub(BASE.load(Relaxed) as u64), count, nodes, t);
}

/// Places the hooks if `LARP_JOIN_WAKE` asks for it; only for the known
/// build, each place refused on a byte difference.
///
/// # Safety
/// `base` is the mapped title image and no title code runs yet.
pub unsafe fn install(blake3_hex: &str, base: usize) {
    let mode = requested();
    if mode == Mode::Off {
        return;
    }
    if !blake3_hex.eq_ignore_ascii_case(KNOWN_BLAKE3) {
        tracing::warn!("join wake (LARP_JOIN_WAKE): the image is not the known build's; nothing placed");
        return;
    }
    let (t0, i0) = (tsc(), Instant::now());
    std::thread::sleep(Duration::from_millis(20));
    TPMS.store((tsc().wrapping_sub(t0) * 1000 / (i0.elapsed().as_micros() as u64).max(1)).max(1), Relaxed);
    // SAFETY: the caller's promise; the bytes are compared first.
    unsafe {
        if !verify_pools(base) {
            return;
        }
        match callhook::hook_entry(base + WAIT_RESET, &WAIT_RESET_PROLOGUE, wait_entered) {
            Ok(_) => {
                setup(base, mode);
            }
            Err(e) => tracing::warn!("join wake (LARP_JOIN_WAKE): refused: the join's entry is not hooked ({e}); nothing placed"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::queued_from;

    #[test]
    fn queued_jobs_are_the_cursors_apart_and_a_torn_pair_counts_nothing() {
        assert_eq!(queued_from(&[(5, 5), (9, 4)]), 5);
        assert_eq!(queued_from(&[(2, u32::MAX)]), 3);
        assert_eq!(queued_from(&[(4, 5), (7, 6)]), 1);
        assert_eq!(queued_from(&[]), 0);
    }
}
