//! The title's script natives, called from the layer: for the benchmark's
//! set-up (`crate::modules::gameinput::bench`: a place, a vehicle, the
//! weather), nothing else.
//!
//! After ViceHook's core (`src/core.cpp`, MIT, Ethan Aldrich; the
//! `larp-support` branch of ACDevkit/vicehook), written anew for the layer:
//!
//! - **Binding.** Every native handler opens with `cmp dword [rcx+10h], 0`
//!   (the argument count) and a `js` to a cold block that, for a negative
//!   count, loads the handler's 64-bit id with `mov r64, imm64`. Reading that
//!   id back over the image's function table binds every native by its id,
//!   without an address from a table (6,820 of them in the title 1.0.2.1).
//!   The ids and names are those of the GTA VI NativeDB (CC BY 4.0, from
//!   ScriptHook VI).
//! - **The tick.** The title's scripts run on worker threads of its job
//!   system, and nearly all of them call `PLAYER_PED_ID` every frame. Its
//!   handler's entry is hooked ([`larp_loader::callhook`]), and once a game
//!   frame (`GET_FRAME_COUNT` changes), always under the same script thread
//!   (many flags of peds and entities are keyed by the script thread that set
//!   them; the one elected is the one that calls on the most frames), what
//!   [`on_tick`] names runs there: on the game's update path, with a script
//!   thread current.
//! - **A call.** A context of the argument cells, the return cells and their
//!   counts, handed to the handler; only from the tick ([`call`]).
//!
//! A native that faults takes the game with it: nothing here catches it (the
//! hook this is after does, with structured exception handling). Only natives
//! known to work are called.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use larp_loader::callhook::{Regs, hook_entry};

/// What a handler is given: the argument cells, the return cells, how many of each.
#[repr(C)]
struct Context {
    args: *mut u64,
    ret: *mut u64,
    argc: i32,
    retc: i32,
}

type Handler = unsafe extern "C" fn(*mut Context);

const PLAYER_PED_ID: u64 = 0x6471_F11F_F69D_8A77;
const GET_FRAME_COUNT: u64 = 0x030E_FF3E_8820_56A7;
const GET_ID_OF_THIS_THREAD: u64 = 0x9410_969F_AAAD_A3CB;
const GET_ENTITY_COORDS: u64 = 0x6C66_0BB2_5792_A0F9;

/// Natives the title's scripts call often: the frame's routine ([`on_frame`]) is put in
/// front of each, beside `PLAYER_PED_ID`, so that it runs in every game frame. The one
/// script thread that asks for the player does not do so in every frame (seen: none in
/// about one frame of eleven).
const OFTEN: [u64; 9] = [
    0x582C_0998_B098_1713, // GET_GAME_TIMER
    0xEB31_C3C7_A18D_FDD6, // GET_FRAME_TIME
    0xD1F0_E988_2BD4_2914, // DOES_ENTITY_EXIST
    0x18AF_B445_82A4_E077, // IS_ENTITY_DEAD
    0x36D4_0BF6_D8EA_1B16, // GET_HASH_KEY
    0x9355_1A73_4004_CA67, // IS_PLAYER_PLAYING
    0x20D0_07B8_0AB8_D37F, // IS_SCREEN_FADED_OUT
    0x2DFE_46C8_D8A0_DAA1, // GET_PLAYER_PED
    0xE2DA_35F4_6685_4298, // IS_PED_IN_ANY_VEHICLE
];

/// A script reference to an entity (a ped, a vehicle): two cells; both zero is none.
pub type Entity = [u64; 2];

/// The frames the election of the script thread takes, and after how many frames without a
/// call the elected one counts as ended.
const ELECT_FRAMES: i64 = 60;
const LOST_FRAMES: i64 = 90;

/// Each native's handler by its id.
static NATIVES: OnceLock<HashMap<u64, usize>> = OnceLock::new();
/// What runs once a game frame under the elected script thread.
static ON_TICK: OnceLock<fn()> = OnceLock::new();
/// What runs once in every game frame, under whichever script thread calls a hooked
/// native first in it.
static ON_FRAME: OnceLock<fn()> = OnceLock::new();
/// The frame [`ON_FRAME`] last ran in; how many frames it ran in and the first of them.
static LAST_ANY: AtomicI64 = AtomicI64::new(-1);
static RAN: AtomicI64 = AtomicI64::new(0);
static RAN_FROM: AtomicI64 = AtomicI64::new(-1);
/// A tick runs (never two at once; our own call of `PLAYER_PED_ID` comes back here).
static TICKING: AtomicBool = AtomicBool::new(false);
static LAST_FRAME: AtomicI64 = AtomicI64::new(-1);

thread_local! {
    /// This thread is in the tick: natives may be called.
    static IN_TICK: Cell<bool> = const { Cell::new(false) };
}

/// The election of the script thread the tick runs under.
struct Election {
    chosen: i64,
    chosen_seen: i64,
    start: i64,
    /// The threads seen since `start`: id, frames it called on, the last of them.
    seen: Vec<(i64, i64, i64)>,
}

static ELECTION: Mutex<Election> = Mutex::new(Election { chosen: -1, chosen_seen: 0, start: -1, seen: Vec::new() });

/// How many natives are bound (0: none, the tick is not there).
pub fn bound() -> usize {
    NATIVES.get().map_or(0, HashMap::len)
}

/// Whether native `id` is in this title.
pub fn exists(id: u64) -> bool {
    NATIVES.get().is_some_and(|n| n.contains_key(&id))
}

/// Names what runs once a game frame under the title's script thread (once; the first stays).
pub fn on_tick(run: fn()) {
    let _ = ON_TICK.set(run);
}

/// Names what runs once in every game frame, under whichever of the title's script threads
/// calls a hooked native first in it (once; the first stays). What it makes belongs to no
/// one thread it could count on: make things in the tick ([`on_tick`]), move them here.
pub fn on_frame(run: fn()) {
    let _ = ON_FRAME.set(run);
}

/// The handler's call with `args`, its first `ret.len()` return cells in `ret`.
///
/// # Safety
/// `handler` is a native's handler of the running title, called where a
/// script thread of the title's is current.
unsafe fn raw(handler: usize, args: &[u64], ret: &mut [u64; 16]) {
    let mut cells = [0u64; 32];
    let argc = args.len().min(cells.len());
    cells[..argc].copy_from_slice(&args[..argc]);
    let mut context = Context { args: cells.as_mut_ptr(), ret: ret.as_mut_ptr(), argc: argc as i32, retc: 4 };
    // SAFETY: the caller's promise; the context lives through the call.
    unsafe { std::mem::transmute::<usize, Handler>(handler)(&mut context) };
}

/// Calls native `id` with `args` and gives its return cells. Every argument and result is
/// made of 8-byte cells: an integer, a truth value or a float (its bits) is one; an entity
/// is two ([`Entity`]); a vector is two, x and y packed in the first and z in the second
/// ([`vector`], [`as_vector`]). `None` outside the tick or for a native this title has not:
/// nothing was called.
pub fn call(id: u64, args: &[u64]) -> Option<[u64; 16]> {
    if !IN_TICK.get() {
        return None;
    }
    let handler = *NATIVES.get()?.get(&id)?;
    let mut ret = [0u64; 16];
    // SAFETY: a bound handler, in the tick.
    unsafe { raw(handler, args, &mut ret) };
    Some(ret)
}

/// A float as an argument cell.
pub fn float(v: f32) -> u64 {
    u64::from(v.to_bits())
}

/// A return cell as a float.
pub fn as_float(cell: u64) -> f32 {
    f32::from_bits(cell as u32)
}

/// A return cell as an integer (a count, a truth value in its low byte).
pub fn as_int(cell: u64) -> i32 {
    cell as u32 as i32
}

/// A vector as its two argument cells.
pub fn vector(v: [f32; 3]) -> [u64; 2] {
    [u64::from(v[0].to_bits()) | (u64::from(v[1].to_bits()) << 32), u64::from(v[2].to_bits())]
}

/// A vector from the first two return cells.
pub fn as_vector(ret: &[u64; 16]) -> [f32; 3] {
    [f32::from_bits(ret[0] as u32), f32::from_bits((ret[0] >> 32) as u32), f32::from_bits(ret[1] as u32)]
}

/// The player's ped, in the tick; none while there is none.
pub fn player() -> Option<Entity> {
    let ret = call(PLAYER_PED_ID, &[])?;
    Some([ret[0], ret[1]]).filter(|e| *e != [0, 0])
}

/// Where an entity is, in the tick.
pub fn position(entity: Entity) -> Option<[f32; 3]> {
    Some(as_vector(&call(GET_ENTITY_COORDS, &[entity[0], entity[1], 0])?))
}

/// Whether the tick is for this call: of the elected thread (electing one first).
fn elected(e: &mut Election, frame: i64, thread: i64) -> bool {
    if e.chosen >= 0 {
        if thread == e.chosen {
            e.chosen_seen = frame;
            return true;
        }
        if frame - e.chosen_seen < LOST_FRAMES {
            return false;
        }
        tracing::info!(thread = e.chosen, "natives: the title's script thread ended; another is elected");
        e.chosen = -1;
        e.start = -1;
    }
    if e.start < 0 {
        e.start = frame;
        e.seen.clear();
    }
    match e.seen.iter_mut().find(|s| s.0 == thread) {
        Some(s) if s.2 != frame => {
            s.1 += 1;
            s.2 = frame;
        }
        Some(_) => {}
        None => e.seen.push((thread, 1, frame)),
    }
    if frame - e.start < ELECT_FRAMES || e.seen.is_empty() {
        return false;
    }
    // The one that called on the most frames; of equals, the lowest id.
    let best = *e.seen.iter().max_by(|x, y| x.1.cmp(&y.1).then(y.0.cmp(&x.0))).expect("not empty");
    e.chosen = best.0;
    e.chosen_seen = frame;
    tracing::info!(
        thread = best.0,
        frames = best.1,
        of = frame - e.start,
        seen = e.seen.len(),
        "natives: the tick runs under this script thread of the title's"
    );
    e.chosen == thread
}

/// Runs `run` as the tick: natives may be called in it; a panic does not cross into the
/// title's code.
fn run_in_tick(run: fn()) {
    IN_TICK.set(true);
    if std::panic::catch_unwind(run).is_err() {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::error!("natives: a routine of the tick's panicked (said once)");
        }
    }
    IN_TICK.set(false);
}

/// One call of a hooked native by the title: the frame's routine, if it is the frame's
/// first call under a script thread; and the tick, if it is the frame's first under the
/// elected thread.
fn tick(frame_count: usize, this_thread: usize) {
    let int = |handler: usize| {
        let mut ret = [0u64; 16];
        // SAFETY: bound handlers, under a script thread of the title's (it is calling a native).
        unsafe { raw(handler, &[], &mut ret) };
        i64::from(as_int(ret[0]))
    };
    let frame = int(frame_count);
    let (any, chosen) = (LAST_ANY.load(Relaxed) != frame, LAST_FRAME.load(Relaxed) != frame);
    if !any && !chosen {
        return;
    }
    let thread = int(this_thread);
    if thread <= 0 {
        return;
    }
    if any {
        LAST_ANY.store(frame, Relaxed);
        if let Some(&run) = ON_FRAME.get() {
            run_in_tick(run);
        }
        // How many frames it ran in, said every half minute or so: whether any are left out.
        let from = RAN_FROM.load(Relaxed);
        if from < 0 || frame < from {
            RAN_FROM.store(frame, Relaxed);
            RAN.store(1, Relaxed);
        } else if RAN.fetch_add(1, Relaxed) + 1 >= 1800 {
            tracing::info!(frames = RAN.load(Relaxed), of = frame - from + 1, "natives: the frame's routine ran in this many game frames");
            RAN_FROM.store(-1, Relaxed);
        }
    }
    if !chosen || !elected(&mut ELECTION.lock().unwrap_or_else(|e| e.into_inner()), frame, thread) {
        return;
    }
    LAST_FRAME.store(frame, Relaxed);
    if let Some(&run) = ON_TICK.get() {
        run_in_tick(run);
    }
}

/// The frame count's and the thread id's handlers, for [`before`].
static TICK_HANDLERS: OnceLock<(usize, usize)> = OnceLock::new();

/// In front of `PLAYER_PED_ID`'s handler: `rcx` is its context.
unsafe extern "C" fn before(regs: *mut Regs) {
    // SAFETY: the thunk's saved registers; the handler's first argument is its context.
    let context = unsafe { (*regs).rcx } as *const Context;
    // A negative count asks the handler for its id (the cold block): not a script's call.
    // SAFETY: the title's live context, if there is one.
    if context.is_null() || unsafe { (*context).argc } < 0 {
        return;
    }
    let Some(&(frame_count, this_thread)) = TICK_HANDLERS.get() else { return };
    if TICKING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return;
    }
    tick(frame_count, this_thread);
    TICKING.store(false, std::sync::atomic::Ordering::Release);
}

/// The mapped image's `.text` (start and end, as offsets) and its function table.
///
/// # Safety
/// `base` is a mapped PE image.
unsafe fn image(base: usize) -> Option<((u32, u32), &'static [[u32; 3]])> {
    // SAFETY: the caller's mapped image: its headers are readable.
    unsafe {
        let read = |at: usize| (at as *const u32).read_unaligned();
        let pe = base + read(base + 0x3C) as usize;
        if read(pe) != 0x0000_4550 {
            return None;
        }
        let sections = usize::from((pe as *const u16).add(3).read_unaligned());
        let optional_size = usize::from((pe as *const u16).add(10).read_unaligned());
        let optional = pe + 24;
        // PE32+: the data directories start at 112; the exception table is the fourth.
        let (table, size) = (read(optional + 112 + 3 * 8) as usize, read(optional + 112 + 3 * 8 + 4) as usize);
        let mut text = None;
        for i in 0..sections {
            let header = optional + optional_size + i * 40;
            let name = std::slice::from_raw_parts(header as *const u8, 8);
            if name.starts_with(b".text\0") {
                text = Some((read(header + 12), read(header + 12) + read(header + 8)));
            }
        }
        let functions = std::slice::from_raw_parts((base + table) as *const [u32; 3], size / 12);
        Some((text?, functions))
    }
}

/// Every native's handler by its id, read from the handlers' own code (the module's note).
///
/// # Safety
/// `base` is the title's mapped image.
unsafe fn scan(base: usize) -> HashMap<u64, usize> {
    let mut natives = HashMap::new();
    let mut seen: HashMap<u64, u32> = HashMap::new();
    // SAFETY: the caller's image.
    let Some(((t0, t1), functions)) = (unsafe { image(base) }) else { return natives };
    for &[begin, end, _] in functions {
        if begin < t0 || end > t1 || end - begin < 0x10 {
            continue;
        }
        let length = (end - begin).min(0x50) as usize;
        // SAFETY: a function of the mapped `.text`.
        let f = unsafe { std::slice::from_raw_parts((base + begin as usize) as *const u8, (end - begin) as usize) };
        let Some(o) = (0..length.saturating_sub(3)).find(|&o| f[o..o + 4] == [0x83, 0x79, 0x10, 0x00]) else { continue };
        // The `js` behind it, short or near, and where it goes.
        let mut target = None;
        for k in o + 4..(o + 16).min(f.len().saturating_sub(6)) {
            if f[k] == 0x78 {
                target = Some(i64::from(begin) + k as i64 + 2 + i64::from(f[k + 1] as i8));
                break;
            }
            if f[k] == 0x0F && f[k + 1] == 0x88 {
                let rel = i32::from_le_bytes([f[k + 2], f[k + 3], f[k + 4], f[k + 5]]);
                target = Some(i64::from(begin) + k as i64 + 6 + i64::from(rel));
                break;
            }
        }
        let Some(target) = target.filter(|&t| t >= i64::from(t0) && t + 24 <= i64::from(t1)) else { continue };
        // SAFETY: inside the mapped `.text`, by the check above.
        let cold = unsafe { std::slice::from_raw_parts((base as i64 + target) as usize as *const u8, 24) };
        // `mov r64, imm64`: the id.
        if let Some(k) = (0..14).find(|&k| matches!(cold[k], 0x48 | 0x49) && (0xB8..=0xBF).contains(&cold[k + 1])) {
            let id = u64::from_le_bytes(cold[k + 2..k + 10].try_into().expect("eight bytes"));
            let count = seen.entry(id).or_insert(0);
            *count += 1;
            if *count == 1 {
                natives.insert(id, base + begin as usize);
            } else {
                // Two handlers with one id: neither is bound.
                natives.remove(&id);
            }
        }
    }
    natives
}

/// The whole instructions at the handler's entry that the hook's jump may take the place
/// of: the pushes and the stack's adjustment in front of the count's `cmp`, and the `cmp`
/// itself if those are under five bytes. None of them depends on where it runs. `None` if
/// the entry is not of that form.
fn prologue(entry: &[u8]) -> Option<&[u8]> {
    let cmp = (0..entry.len().saturating_sub(3)).find(|&o| entry[o..o + 4] == [0x83, 0x79, 0x10, 0x00])?;
    let mut at = 0;
    while at < cmp {
        at += match &entry[at..cmp] {
            // push rax..rdi
            [0x50..=0x57, ..] => 1,
            // push r8..r15
            [0x41, 0x50..=0x57, ..] => 2,
            // sub rsp, imm8
            [0x48, 0x83, 0xEC, _, ..] => 4,
            // sub rsp, imm32
            [0x48, 0x81, 0xEC, _, _, _, _, ..] => 7,
            _ => return None,
        };
    }
    if at != cmp {
        return None;
    }
    Some(if cmp >= 5 { &entry[..cmp] } else { &entry[..cmp + 4] })
}

/// Binds the title's natives and puts the tick in front of `PLAYER_PED_ID`'s handler; the
/// log says how many were bound, or why there is no tick (the benchmark then starts where
/// the player stands).
///
/// # Safety
/// `base` is the title's mapped image, and no title code runs yet.
pub unsafe fn install(base: usize) {
    // SAFETY: the caller's image.
    let natives = unsafe { scan(base) };
    let (Some(&ped), Some(&frame_count), Some(&this_thread)) =
        (natives.get(&PLAYER_PED_ID), natives.get(&GET_FRAME_COUNT), natives.get(&GET_ID_OF_THIS_THREAD))
    else {
        tracing::warn!(
            bound = natives.len(),
            "natives: PLAYER_PED_ID, GET_FRAME_COUNT or GET_ID_OF_THIS_THREAD was not found in this title; no tick, the benchmark starts where the player stands"
        );
        return;
    };
    // SAFETY: the handler's first bytes, in the mapped `.text`.
    let entry = unsafe { std::slice::from_raw_parts(ped as *const u8, 0x20) };
    let Some(prologue) = prologue(entry) else {
        tracing::warn!(entry = ?&entry[..16], "natives: PLAYER_PED_ID's handler does not open as expected; no tick");
        return;
    };
    let prologue = prologue.to_vec();
    let _ = TICK_HANDLERS.set((frame_count, this_thread));
    // SAFETY: mapped title code no thread runs yet; whole instructions that depend on no address.
    match unsafe { hook_entry(ped, &prologue, before) } {
        Ok(()) => {
            tracing::info!(
                bound = natives.len(),
                at = format_args!("title+{:#x}", ped - base),
                "natives: the title's script natives are bound, the tick is on PLAYER_PED_ID"
            );
            // The frame's routine also in front of natives that are called often.
            let mut often = 0;
            for id in OFTEN {
                let Some(&handler) = natives.get(&id) else { continue };
                // SAFETY: the handler's first bytes, in the mapped `.text`.
                let entry = unsafe { std::slice::from_raw_parts(handler as *const u8, 0x20) };
                let Some(opening) = self::prologue(entry).map(<[u8]>::to_vec) else { continue };
                // SAFETY: as for `PLAYER_PED_ID` above.
                if unsafe { hook_entry(handler, &opening, before) }.is_ok() {
                    often += 1;
                }
            }
            tracing::info!(often, of = OFTEN.len(), "natives: the frame's routine is in front of these natives too");
            let _ = NATIVES.set(natives);
            on_tick(crate::modules::gameinput::bench::tick);
            on_frame(crate::modules::gameinput::bench::frame);
        }
        Err(e) => tracing::warn!(%e, "natives: the tick could not be put in; the benchmark starts where the player stands"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_prologue_is_the_pushes_and_the_stack_in_front_of_the_count() {
        // push rsi; push rdi; push rbx; sub rsp, 30h; cmp dword [rcx+10h], 0; mov rsi, rcx; js
        let ped = [0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0x37];
        assert_eq!(prologue(&ped), Some(&ped[..7]));
        // push rsi; sub rsp, 20h: five bytes, enough for the jump.
        let frames = [0x56, 0x48, 0x83, 0xEC, 0x20, 0x83, 0x79, 0x10, 0x00, 0x48, 0x89, 0xCE, 0x78, 0x14];
        assert_eq!(prologue(&frames), Some(&frames[..5]));
        // sub rsp, 28h alone is four: the cmp goes with it.
        let short = [0x48, 0x83, 0xEC, 0x28, 0x83, 0x79, 0x10, 0x00, 0x78, 0x10, 0x90, 0x90];
        assert_eq!(prologue(&short), Some(&short[..8]));
        // Anything else in front of the cmp: refused.
        let other = [0x48, 0x89, 0x5C, 0x24, 0x08, 0x83, 0x79, 0x10, 0x00, 0x78, 0x10, 0x90];
        assert_eq!(prologue(&other), None);
        assert_eq!(prologue(&[0x90; 16]), None);
    }

    #[test]
    fn the_thread_that_calls_on_the_most_frames_is_elected_and_replaced_when_it_ends() {
        let mut e = Election { chosen: -1, chosen_seen: 0, start: -1, seen: Vec::new() };
        // Thread 7 calls every frame, thread 9 every third.
        for frame in 0..ELECT_FRAMES {
            assert!(!elected(&mut e, frame, 7));
            if frame % 3 == 0 {
                assert!(!elected(&mut e, frame, 9));
            }
        }
        assert!(!elected(&mut e, ELECT_FRAMES, 9), "the election ends with 7 chosen, not the caller");
        assert_eq!(e.chosen, 7);
        assert!(elected(&mut e, ELECT_FRAMES + 1, 7));
        // 7 ends: after the frames it may be away, another is elected.
        let gone = ELECT_FRAMES + 1 + LOST_FRAMES;
        assert!(!elected(&mut e, gone - 1, 9));
        assert!(!elected(&mut e, gone, 9), "the election starts anew");
        assert_eq!(e.chosen, -1);
        for frame in gone + 1..gone + ELECT_FRAMES {
            assert!(!elected(&mut e, frame, 9));
        }
        assert!(elected(&mut e, gone + ELECT_FRAMES, 9));
        assert_eq!(e.chosen, 9);
    }

    #[test]
    fn floats_go_as_their_bits() {
        assert_eq!(as_float(float(-12.5)), -12.5);
        assert_eq!(as_int(0xFFFF_FFFF), -1);
        let cells = vector([1.5, -2.25, 300.0]);
        let mut ret = [0u64; 16];
        ret[..2].copy_from_slice(&cells);
        assert_eq!(as_vector(&ret), [1.5, -2.25, 300.0]);
    }
}
