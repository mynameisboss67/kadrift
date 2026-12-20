//! Upload memory for bytes the CPU sends to buffers in the card's memory.
//! A user cuts a piece of `n` bytes, writes the bytes into it, and queues a
//! copy out of it; the submission that takes the copy marks the piece taken
//! by its number. Pieces are cut from arenas of [`ARENA`] bytes, and an arena
//! is cut from again once nothing waits in it and the highest submission
//! that took a piece of it has finished. A piece of more than
//! [`ARENA_PIECE_MOST`] bytes is an upload buffer of its own, which the
//! caller retires once its copy is on a queue.
//!
//! Each user keeps its own [`Staging`] behind its own lock (the buffer
//! objects' uploads, `crate::shadow`; the fed heap, `crate::heapfeed`): the
//! arenas are written only under it.
//!
//! The lock protects the arenas; the host's call that makes upload memory is
//! made with no lock held, since the submitting thread waits for the users'
//! locks. So [`Staging::cut`] never makes memory: where no arena has room
//! and none is free, or the piece is a buffer of its own, it says what is
//! wanted ([`Want`]). The user lets its lock go, has it made
//! ([`Want::make`]), takes the lock again and cuts the piece from what was
//! made ([`Staging::cut_with`]). A policy-managed race that finds a reusable
//! arena leaves its redundant allocation in the caller, to drop unlocked.
//!
//! What the users keep for it: a piece's bytes are read and its copy queued
//! in one section of the user's lock, the cut included, so that a later
//! copy holds later bytes whichever threads make them.

mod r2_limit;

pub(crate) fn r2_active_arenas() -> usize { r2_limit::reserved() }

pub(crate) const HEAPFEED_SHARDS: usize = 8;

#[derive(Clone, Copy)]
pub(crate) enum Lane {
    LegacyFeed,
    Coalescer,
    Shadow,
    FeedShard(usize),
}
impl Lane {
    fn slot(self) -> usize {
        match self {
            Self::LegacyFeed => 0,
            Self::Coalescer => 1,
            Self::Shadow => 2,
            Self::FeedShard(n) => n.saturating_add(3),
        }
    }
}

const R2_HOME_BYTES: u64 = 8 << 20;
const R2_PRESSURE_BYTES: u64 = ARENA_PIECE_MOST;

// Only queried and updated on the diagnostic run, not the normal FPS profile.
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
static R2_CAP_ALLOC: AtomicU64 = AtomicU64::new(0);
static R2_ARENA_FAILURE: AtomicU64 = AtomicU64::new(0);
static R2_RACE_HIT: AtomicU64 = AtomicU64::new(0);
pub(crate) fn r2_stage_counts() -> (u64, u64, u64) {
    (R2_CAP_ALLOC.load(Relaxed), R2_ARENA_FAILURE.load(Relaxed), R2_RACE_HIT.load(Relaxed))
}

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

use crate::host::host;

/// Bytes of an upload arena.
const ARENA: u64 = 16 << 20;
/// An upload of more than this gets a buffer of its own.
const ARENA_PIECE_MOST: u64 = 4 << 20;
/// Maximum number of idle spare arenas retained per [`Staging`] after each sweep (#1403).
const MAX_IDLE_ARENAS: usize = 4;
const IDLE_MS: u64 = 5_000;
const CURRENT_IDLE_MS: u64 = 10_000;

pub(crate) fn low_physical_ram(bytes: Option<u64>, active: bool) -> bool {
    // Separate thresholds avoid toggling the policy on the same border.
    let below = if active { 3u64 << 30 } else { 2u64 << 30 };
    bytes.is_some_and(|bytes| bytes < below)
}

/// Use one sample for the maintenance pass, never every upload or draw. An
/// unknown memory measurement cannot start this optional release policy.
pub(crate) fn pressure_trim() -> bool {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static PRESSURE: AtomicBool = AtomicBool::new(false);
    if !*ENABLED.get_or_init(|| std::env::var("LARP_UPLOAD_IDLE_PRESSURE").as_deref() == Ok("1")) {
        return false;
    }
    let pressure = low_physical_ram(crate::host::available_physical_ram(), PRESSURE.load(Relaxed));
    PRESSURE.store(pressure, Relaxed);
    pressure
}

/// Upload memory cut for one upload: the CPU writes the piece, and the
/// copy of the submission that takes it reads it.
pub(crate) struct Piece {
    pub(crate) buffer: ID3D12Resource,
    /// Where the piece begins in `buffer`.
    pub(crate) offset: u64,
    /// Where the CPU writes it (`buffer`'s mapping at `offset`).
    pub(crate) data: *mut u8,
    /// The arena it was cut from; none for a buffer of its own.
    pub(crate) arena: Option<usize>,
}

/// One arena of upload memory.
struct Arena<B = ID3D12Resource> {
    buffer: B,
    data: *mut u8,
    /// Bytes cut since it was last (re)started.
    used: u64,
    capacity: u64,
    _r2_lease: Option<r2_limit::Lease>,
    usage: Usage,
}

#[derive(Default)]
struct Usage {
    /// Pieces cut and not yet taken by a submission.
    waiting: u32,
    /// The highest submission that took a piece of it: it is used again
    /// once that one has finished and nothing waits in it.
    sent_in: u64,
    idle_since: Option<u64>,
}

impl Usage {
    fn reusable(&self, finished: u64) -> bool {
        self.waiting == 0 && self.sent_in <= finished
    }

    fn expired(&mut self, finished: u64, now: u64, age: u64) -> bool {
        self.reusable(finished) && now.saturating_sub(*self.idle_since.get_or_insert(now)) >= age
    }
}

/// A user's arenas.
pub(crate) struct Staging<B = ID3D12Resource> {
    // Keep indices stable while queued pieces still refer to them.
    arenas: Vec<Option<Arena<B>>>,
    /// The arena pieces are cut from now.
    current: Option<usize>,
    /// The name its arenas are given on the host.
    name: &'static str,
    lane: Option<Lane>,
    /// Told of every upload buffer made: whether an arena, and its bytes.
    made: fn(bool, u64),
}

// SAFETY: the arenas' mappings are written only by the holder of the
// `Staging` (each user keeps it behind its own lock); D3D12 objects are
// free-threaded.
unsafe impl<B: Send> Send for Staging<B> {}

impl<B> Staging<B> {
    /// Recover a slice only for a still-pending piece, never a submitted one.
    ///
    /// # Safety
    /// The caller holds the owner's lock and has the unique outstanding piece
    /// cut from this arena at 'offset' with at least 'len' bytes, still untaken.
    pub(crate) unsafe fn pending_piece(&mut self, i: usize, buffer: &B, offset: u64, len: u64)
        -> Option<&mut [u8]> where B: PartialEq
    {
        let a = self.arenas.get_mut(i)?.as_mut()?;
        if a.usage.waiting == 0 || &a.buffer != buffer || len == 0
            || offset.checked_add(len)? > a.used.min(a.capacity) || a.data.is_null() {
            return None;
        }
        // SAFETY: the unique pending allocation above is pinned by its waiting count.
        Some(unsafe { std::slice::from_raw_parts_mut(a.data.add(offset as usize), len as usize) })
    }

    /// Takes spare arenas beyond [`MAX_IDLE_ARENAS`] or unused for [`IDLE_MS`].
    /// Normally keeps the current arena ready for the next cut. Under known
    /// physical-RAM pressure it may also release that arena after a longer
    /// idle period. Never remove an arena named by a pending cut or a
    /// submission whose fence is not known complete.
    pub(crate) fn trim(&mut self, finished: u64, now: u64, pressure: bool) -> Vec<B> {
        let mut idle = 0usize;
        let keep = if pressure { 1 } else { MAX_IDLE_ARENAS };
        let mut released = Vec::new();
        if pressure
            && let Some(i) = self.current
            && let Some(slot) = self.arenas.get_mut(i)
            && slot.as_mut().is_some_and(|arena| arena.usage.expired(finished, now, CURRENT_IDLE_MS))
        {
            self.current = None;
            released.push(slot.take().unwrap().buffer);
        }
        for (i, slot) in self.arenas.iter_mut().enumerate() {
            if Some(i) == self.current {
                continue;
            }
            let Some(arena) = slot.as_mut() else {
                continue;
            };
            if arena.usage.reusable(finished) {
                if arena.usage.expired(finished, now, IDLE_MS) || idle >= keep {
                    released.push(slot.take().unwrap().buffer);
                } else {
                    idle += 1;
                }
            }
        }
        while self.arenas.last().is_some_and(Option::is_none) {
            self.arenas.pop();
        }
        if self.arenas.is_empty() && self.arenas.capacity() > MAX_IDLE_ARENAS {
            self.arenas.shrink_to_fit();
        }
        released
    }
}

impl Staging {
    /// No arenas yet. `name`: what its arenas are called on the host;
    /// `made`: told of each upload buffer made (whether an arena, bytes).
    pub(crate) const fn new(name: &'static str, made: fn(bool, u64)) -> Staging {
        Staging { arenas: Vec::new(), current: None, name, lane: None, made }
    }

    pub(crate) const fn with_r2_lane(mut self, lane: Lane) -> Self {
        self.lane = Some(lane);
        self
    }

    /// Upload memory for `len` bytes: from an arena, or a buffer of its own
    /// over [`ARENA_PIECE_MOST`]. Makes nothing: where that takes upload
    /// memory not yet made, what is wanted, which the caller makes with its
    /// lock let go and cuts from with [`Staging::cut_with`].
    pub(crate) fn cut(&mut self, len: u64) -> Result<Piece, Want> {
        let (name, made) = (self.name, self.made);
        let lane = self.lane;
        let want = |own| Want { len, own, name, made, lane };
        if len > ARENA_PIECE_MOST {
            return Err(want(true));
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            let finished = crate::host::finished();
            let free = self
                .arenas
                .iter()
                .position(|a| a.as_ref().is_some_and(|a| a.usage.reusable(finished)));
            let Some(i) = free else {
                return Err(want(false));
            };
            self.arenas[i].as_mut().unwrap().used = 0;
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// Upload memory for `len` bytes from `made` (a [`Want`]'s, made with
    /// no lock held): a buffer of its own is the piece; an arena is added
    /// to the arenas, becomes the current one if that has no room for the
    /// piece, and the piece is cut from the current one. `Err(made)`, with
    /// nothing changed, where `made` cannot hold the piece (an arena for a
    /// piece over [`ARENA_PIECE_MOST`], a buffer of its own shorter than
    /// `len`): never for the `len` of the [`Want`] it was made for. The
    /// caller drops it with its lock let go.
    pub(crate) fn cut_with(&mut self, len: u64, made: Made) -> Result<Piece, Made> {
        if made.own {
            if made.len < len {
                return Err(made);
            }
            return Ok(Piece { buffer: made.buffer, offset: 0, data: made.data, arena: None });
        }
        if len > ARENA_PIECE_MOST {
            return Err(made);
        }
        let arena = Some(Arena {
            buffer: made.buffer, data: made.data, used: 0, capacity: made.len,
            _r2_lease: made.r2_lease, usage: Usage::default(),
        });
        let i = self.arenas.iter().position(Option::is_none).unwrap_or(self.arenas.len());
        if i == self.arenas.len() {
            self.arenas.push(arena);
        } else {
            self.arenas[i] = arena;
        }
        let piece = len.max(1).next_multiple_of(16);
        if !self.has_room(piece) {
            self.current = Some(i);
        }
        Ok(self.cut_current(piece))
    }

    /// [`Staging::cut_with`] of `made` where there is some and it holds the
    /// piece, else [`Staging::cut`]. What of `made` is not used stays in it,
    /// for the caller to drop with its lock let go.
    pub(crate) fn cut_from(&mut self, len: u64, made: &mut Option<Made>) -> Result<Piece, Want> {
        // Another shard user may have supplied the current arena since this
        // allocating thread released the lock. The caller drops any unused
        // Made after unlocking. Never double-consume the waiting piece.
        if len <= ARENA_PIECE_MOST
            && made.as_ref().is_some_and(|m| m.r2_managed)
            && let Ok(piece) = self.cut(len)
        {
            if crate::heaps::round2::trace() { R2_RACE_HIT.fetch_add(1, Relaxed); }
            return Ok(piece);
        }
        match made.take().map(|m| self.cut_with(len, m)) {
            Some(Ok(piece)) => Ok(piece),
            Some(Err(m)) => {
                *made = Some(m);
                self.cut(len)
            }
            None => self.cut(len),
        }
    }

    fn has_room(&self, piece: u64) -> bool {
        self.current.is_some_and(|i| {
            let a = self.arenas[i].as_ref().unwrap();
            a.used + piece <= a.capacity
        })
    }

    /// A piece of `piece` bytes (on 16) from the current arena, which has
    /// room for it.
    fn cut_current(&mut self, piece: u64) -> Piece {
        let i = self.current.expect("an arena with room is current");
        let a = self.arenas[i].as_mut().unwrap();
        let at = a.used;
        a.used += piece;
        a.usage.waiting += 1;
        a.usage.idle_since = None;
        // SAFETY: inside this arena's mapped capacity.
        Piece { buffer: a.buffer.clone(), offset: at, data: unsafe { a.data.add(at as usize) }, arena: Some(i) }
    }

    /// A piece cut from arena `arena` (a [`Piece`]'s) is taken by
    /// submission `number`: the arena is used again once that one has
    /// finished. Nothing for a buffer of its own.
    pub(crate) fn taken(&mut self, arena: Option<usize>, number: u64) {
        self.taken_many(arena,number,1);
    }

    pub(crate) fn taken_many(&mut self, arena: Option<usize>, number: u64, count: u32) {
        if let Some(i) = arena {
            let usage = &mut self.arenas[i].as_mut().unwrap().usage;
            usage.waiting = usage.waiting.saturating_sub(count);
            usage.sent_in = usage.sent_in.max(number);
        }
    }
}

/// Upload memory a [`Staging::cut`] wants made: an arena, or a buffer of
/// its own of `len` bytes.
pub(crate) struct Want {
    len: u64,
    own: bool,
    name: &'static str,
    made: fn(bool, u64),
    lane: Option<Lane>,
}

impl Want {
    /// Makes it on the host, with no lock of the user's held (the host's
    /// call may wait). `None` if the host made no upload buffer.
    pub(crate) fn make(self) -> Option<Made> {
        let host = host()?;
        let budget = if self.own { None } else { crate::heaps::round2::staging_budget() };
        let (mut lease, mut own, mut bytes) = if let Some(budget) = &budget {
            match r2_limit::Lease::acquire(self.lane, budget.overflow) {
                Some((lease, home)) => (
                    Some(lease), false,
                    if budget.low_ram { R2_PRESSURE_BYTES } else if home { R2_HOME_BYTES } else { ARENA },
                ),
                None => {
                    if crate::heaps::round2::trace() { R2_CAP_ALLOC.fetch_add(1, Relaxed); }
                    (None, true, self.len.max(1))
                }
            }
        } else {
            (None, self.own, if self.own { self.len.max(1) } else { ARENA })
        };
        let first = host.upload_buffer(crate::hostmem::Pool::Upload, bytes);
        // Backing creation failed. Release the permit before the independent
        // smaller allocation; never force another lane to wait for this retry.
        let (buffer, data) = if let Some(ok) = first { ok } else if lease.is_some() {
            if crate::heaps::round2::trace() { R2_ARENA_FAILURE.fetch_add(1, Relaxed); }
            drop(lease.take());
            own = true;
            bytes = self.len.max(1);
            host.upload_buffer(crate::hostmem::Pool::Upload, bytes)?
        } else { return None };
        if !own {
            let name = self.name;
            crate::host::name(&buffer, || name.into());
        }
        (self.made)(!own, bytes);
        Some(Made { buffer, data, own, len: bytes, r2_lease: lease, r2_managed: budget.is_some() })
    }
}

/// Upload memory made for a [`Want`], for [`Staging::cut_with`].
pub(crate) struct Made {
    r2_lease: Option<r2_limit::Lease>,
    r2_managed: bool,
    buffer: ID3D12Resource,
    data: *mut u8,
    own: bool,
    len: u64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spare_waits_for_every_piece_and_its_last_submission() {
        let mut usage = Usage { waiting: 1, sent_in: 12, idle_since: None };
        assert!(!usage.expired(12, 0, IDLE_MS));
        usage.waiting = 0;
        assert!(!usage.expired(11, 0, IDLE_MS));
        assert!(!usage.expired(12, 100, IDLE_MS));
        assert!(!usage.expired(12, 100 + IDLE_MS - 1, IDLE_MS));
        assert!(usage.expired(12, 100 + IDLE_MS, IDLE_MS));
    }

    #[test]
    fn trim_evicts_excess_idle_arenas_and_pops_trailing_none() {
        let make_arena = |id: usize, waiting: u32, sent_in: u64, idle_since: Option<u64>| {
            Some(Arena {
                buffer: id,
                data: std::ptr::null_mut(),
                used: ARENA,
                capacity: ARENA,
                _r2_lease: None,
                usage: Usage { waiting, sent_in, idle_since },
            })
        };
        let mut staging = Staging {
            arenas: vec![
                None,
                make_arena(1, 1, 5, Some(0)),
                make_arena(2, 0, 11, Some(0)),
                make_arena(3, 0, 5, Some(0)),
                make_arena(4, 0, 5, Some(0)),
                make_arena(5, 0, 5, Some(IDLE_MS)),
                make_arena(6, 0, 5, Some(IDLE_MS)),
                make_arena(7, 0, 5, Some(IDLE_MS)),
                make_arena(8, 0, 5, Some(IDLE_MS)),
                make_arena(9, 0, 5, Some(IDLE_MS)),
                make_arena(10, 0, 5, Some(IDLE_MS)),
                None,
            ],
            current: Some(3),
            name: "test upload",
            lane: None,
            made: |_, _| {},
        };
        let released = staging.trim(10, IDLE_MS + 1, false);
        assert_eq!(released, vec![4, 9, 10]);
        assert_eq!(staging.arenas.len(), 9);
        assert!(staging.arenas[0].is_none());
        assert!(staging.arenas[4].is_none());
        assert_eq!(staging.trim(10, IDLE_MS + 2, true), vec![6, 7, 8]);
        for i in [1, 2, 3, 5] { assert!(staging.arenas[i].is_some()); }
    }
}


#[cfg(test)]
mod pending_piece_tests {
    use super::*;
    #[test]
    fn pending_rewrites_never_cross_a_piece_or_use_retired_arenas() {
        let mut bytes=[0x55_u8;64];
        let mut s=Staging { arenas: vec![Some(Arena { buffer: 42, data: bytes.as_mut_ptr(),
            used:48, capacity:64, _r2_lease:None, usage:Usage { waiting:1, ..Default::default() } })],
            current:Some(0),name:"pending-test",lane:None,made:|_,_|{} };
        unsafe {
            s.pending_piece(0,&42,16,32).unwrap().fill(7);
            assert!(s.pending_piece(0,&43,16,32).is_none());
            assert!(s.pending_piece(0,&42,16,33).is_none());
            assert!(s.pending_piece(1,&42,16,16).is_none());
            assert!(s.pending_piece(0,&42,u64::MAX,8).is_none());
            s.arenas[0].as_mut().unwrap().usage.waiting=0;
            assert!(s.pending_piece(0,&42,16,32).is_none());
        }
        assert_eq!(&bytes[..16], &[0x55;16]);
        assert_eq!(&bytes[16..48], &[7;32]);
        assert_eq!(&bytes[48..], &[0x55;16]);
    }
}
