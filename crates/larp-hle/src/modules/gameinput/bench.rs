//! The benchmark of the F10 menu (larp-amd): a camera ride. A route is recorded
//! once while it is played as usual: in every game frame, where the game's
//! camera is, how it is turned and its field of view, and where the player is,
//! against the game's own clock (its frame times added up: the camera moves by
//! that clock, not by the wall's, and the two differ from frame to frame).
//! A run shows that ride again: a scripted camera is put where the game's was
//! at the same time of the game's clock (between two recorded frames on a
//! curve through them, with the slopes of their neighbours), the player is
//! carried along unseen (so that the world around the camera is the one that
//! was there), the title gets no input, and the frames it presents are timed.
//! F11 ends a recording; F11 or Esc stops a run.
//!
//! Why a ride and not the recorded input played back: the title does not make
//! the same of the same input twice. It reads the pad once a frame, so a turn
//! of the camera that begins a frame earlier or later than in the recording
//! sends the player some degrees another way, and over a route that adds up
//! to metres, however exactly he and the camera stand at the start (tried on
//! 10.12.: the camera within 0.2 degrees and 20 cm of the recorded one at the
//! start, the player 3.1 m off after 26 s). A scripted camera stands where it
//! is put, to the last digit. The ride is the same in every run, on every
//! machine and in every build; it goes through traffic and people as the
//! camera does; and the player or his car is not in the picture.
//!
//! The routes are the files `route-<n>.txt`, as many as there are: those given
//! with the package (`benchmark\` beside `larp.exe`) and those of `benchmark\`
//! in the data folder, where a recording goes (as the next free number: none
//! is replaced) and where a route of somebody else's is put to have it here
//! (the launcher's import does that; a file of the data folder is played in
//! place of a given one of its number). A run shows them all, one after the
//! other, or the one it is asked for (the menu's row of a route,
//! `LARP_BENCH_ROUTE=<n>`). `LARP_BENCH_RECORD=0` takes the recording's row
//! from the menu. Every run has the weather and the clock of
//! `benchmark\plan.txt` (lines `weather <type>`, `clock <hour> <minute>`; a
//! sunny noon without one), set through the title's natives
//! (`crate::natives`) and handed back after. Without the natives there is no
//! ride. A run's result is written to `benchmark\last.txt` and added as a
//! line to `benchmark\results.csv`, with the route it was of (`all`, or its
//! number).
//!
//! `LARP_BENCH_RUNS=n` starts n runs by themselves, one after the other, as
//! soon as the world is there (for measuring a build with no hand on the
//! keys); the menu does not open with their results.
//!
//! Which natives do the job, and with which arguments, is Kerosene's
//! (teleport.cpp, weather.cpp, world.cpp, freecam.cpp: MIT, ACDevkit/Kerosene);
//! their ids and argument lists are the GTA VI NativeDB's (CC BY 4.0).

use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU8, AtomicU32, Ordering::Relaxed};
use std::time::{Duration, Instant};

use super::{KeyState, PadState};
use crate::natives::{self, as_float, as_int, as_vector, call, float, vector};

const IDLE: u8 = 0;
const RECORDING: u8 = 1;
const RUNNING: u8 = 2;
/// The ride's start is set up: the player carried to it, the world there loaded.
const PREPARING: u8 = 3;

/// What the benchmark does now; read at every poll without the lock.
static MODE: AtomicU8 = AtomicU8::new(IDLE);

/// F11: ends a recording, stops a run.
const VK_STOP: u8 = 0x7A;
/// Esc: stops a run (the title does not see it then).
const VK_ESCAPE: u8 = 0x1B;
/// A route shorter than this is not kept: nothing to measure.
const SHORTEST: Duration = Duration::from_secs(3);
/// A recording ends by itself after this.
const LONGEST: Duration = Duration::from_secs(900);
/// The player is held at a route's start at least this long, and until the title says the
/// collision around him is loaded, at most that long.
const HOLD_LEAST: Duration = Duration::from_secs(3);
const HOLD_MOST: Duration = Duration::from_secs(20);

/// One game frame of a route: when, the camera (where, how turned, in the title's unit
/// (radians), its field of view) and where the player was.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shot {
    at: Duration,
    camera: [f32; 3],
    turned: [f32; 3],
    fov: f32,
    player: [f32; 3],
}

/// A route as its file gives it: its frames and its length.
type Route = (Vec<Shot>, Duration);

/// The weather and the clock every run has.
#[derive(Clone, Debug, PartialEq)]
struct Plan {
    weather: Option<String>,
    clock: Option<(u32, u32)>,
}

impl Default for Plan {
    fn default() -> Self {
        Plan { weather: Some("am_sunny".to_owned()), clock: Some((12, 0)) }
    }
}

struct Bench {
    attempt: u32,
    motion_us: u128,
    started: Instant,
    /// The route shown or recorded: 0 or 1.
    route: usize,
    /// The route's frames: recorded so far, or the ones shown.
    shots: Vec<Shot>,
    length: Duration,
    /// The frame of the route the time has reached.
    next: usize,
    /// The game's clock since the ride or the recording began: its frame times added up.
    clock: Duration,
    /// The game's frame the frame's routine last ran in, when that was by the wall's clock,
    /// and what the game's timer said then (its milliseconds: for frames that were left out).
    frame: i32,
    ticked: Option<Instant>,
    timer: Option<i32>,
    /// The frames of the ride the camera was put in, and the game's frame the ride began in.
    rode: u32,
    rode_from: i32,
    /// While recording, beside each frame: the wall's clock and the game's frame time (kept
    /// in the route's file to check the one against the other).
    walls: Vec<(Duration, Duration)>,
    /// The routes still to show after this one.
    rest: Vec<(usize, Vec<Shot>, Duration)>,
    /// The seconds of the routes shown so far and this one.
    played: Duration,
    plan: Plan,
    /// The weather and the clock are set.
    weathered: bool,
    /// Since when the route's start is being set up ([`PREPARING`]; none: not begun).
    preparing: Option<Instant>,
    /// Why the ride cannot be shown, if the tick found that out.
    failed: Option<String>,
    /// The title did not show the ride's camera when the route's start was loaded: the
    /// tick asks for it again in every frame until it does ([`frame`]).
    again: bool,
    /// Where the camera was put for the frame before.
    shown: Option<[f32; 3]>,
    /// How far from there the title's picture of that frame was taken, in metres; and the
    /// most that was during the ride.
    off: f32,
    off_most: f32,
    /// The times between the title's presents during the run, in ms.
    frames: Vec<f32>,
    presented: Option<Instant>,
    /// The ride's time at which its camera first leaves where the route starts: frames count from then.
    moves_from: Duration,
    /// The longest of them: its ms, the route it was in and the second of that route.
    longest: (f32, usize, f32),
    /// The second the notice at the top was last written for.
    noticed: Option<u64>,
}

static BENCH: Mutex<Option<Bench>> = Mutex::new(None);
/// A run has written its result: the file its settings go to and the first lines of it. Written
/// once our lock is let go (the settings have their own, and the menu takes ours under it).
static SETTINGS_FOR: Mutex<Option<(PathBuf, String)>> = Mutex::new(None);
/// The last result or what last happened, for the menu.
static LAST: Mutex<Option<String>> = Mutex::new(None);
/// A run or a recording has ended: the tick puts everything back (weather, clock, the
/// title's own camera, the player).
static RESTORE: AtomicBool = AtomicBool::new(false);
/// The scripted camera the ride is shown through (-1: none).
static CAMERA: AtomicI32 = AtomicI32::new(-1);
/// The title is given a push of the left stick: it shows a camera of its own and not ours
/// ([`frame`]).
static NUDGE: AtomicBool = AtomicBool::new(false);
/// What a run carries along its ride, unseen: the car the player sits in, else the player;
/// and where it stood and how it faced when the run began (it is put back there).
struct Carried {
    what: natives::Entity,
    home: Option<([f32; 3], f32)>,
}
static CARRIED: Mutex<Option<Carried>> = Mutex::new(None);

fn held<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn dir() -> PathBuf {
    std::env::var_os("LARP_DATA_DIR").map_or_else(|| PathBuf::from("."), PathBuf::from).join("benchmark")
}

/// A file of the benchmark's and its text: the data folder's (a recording made here), else
/// the one given with the package, beside `larp.exe`.
fn file(name: &str) -> Option<(PathBuf, String)> {
    let given = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("benchmark")));
    [Some(dir()), given]
        .into_iter()
        .flatten()
        .map(|folder| folder.join(name))
        .find_map(|path| std::fs::read_to_string(&path).ok().map(|text| (path, text)))
}

/// A route's file name (`route-1.txt`, `route-2.txt`).
fn route_name(route: usize) -> String {
    format!("route-{}.txt", route + 1)
}

/// The routes there are, by their numbers less one, in order: every `route-<n>.txt` of the data
/// folder's `benchmark\` (recorded or brought in here) and of the one given with the package,
/// each number once. As many as there are files.
fn routes() -> Vec<usize> {
    let given = std::env::current_exe().ok().and_then(|exe| Some(exe.parent()?.join("benchmark")));
    let mut found = std::collections::BTreeSet::new();
    for folder in [Some(dir()), given].into_iter().flatten() {
        let Ok(entries) = std::fs::read_dir(folder) else { continue };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let number = name.strip_prefix("route-").and_then(|r| r.strip_suffix(".txt")).and_then(|n| n.parse::<usize>().ok());
            if let Some(n) = number.filter(|&n| n >= 1) {
                found.insert(n - 1);
            }
        }
    }
    found.into_iter().collect()
}

/// The routes and their lengths in seconds (or why one cannot be played), kept for two seconds:
/// the menu asks at every draw, and reading every route's file then would be a route's worth
/// of work for each.
fn route_lengths() -> Vec<(usize, Result<f32, String>)> {
    static KEPT: Mutex<Option<(Instant, Vec<(usize, Result<f32, String>)>)>> = Mutex::new(None);
    let mut kept = held(&KEPT);
    if let Some((at, list)) = kept.as_ref()
        && at.elapsed() < Duration::from_secs(2)
    {
        return list.clone();
    }
    let list: Vec<_> = routes().into_iter().map(|route| (route, load(route).map(|(_, length)| length.as_secs_f32()))).collect();
    *kept = Some((Instant::now(), list.clone()));
    list
}

/// Whether the menu offers to record a route: unless `LARP_BENCH_RECORD=0`.
pub fn can_record() -> bool {
    static ASKED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| !std::env::var("LARP_BENCH_RECORD").is_ok_and(|v| matches!(v.trim(), "0" | "off" | "false")))
}

/// `LARP_BENCH_ROUTE=<n>`: the one route the runs that start by themselves show (all without it).
fn route_asked() -> Option<usize> {
    static ASKED: std::sync::OnceLock<Option<usize>> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("LARP_BENCH_ROUTE").ok().and_then(|v| v.trim().parse::<usize>().ok()).filter(|&n| n >= 1).map(|n| n - 1))
}

/// `LARP_BENCH_RUNS`: how many runs start by themselves once the world is there.
fn runs_asked() -> u32 {
    static ASKED: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *ASKED.get_or_init(|| std::env::var("LARP_BENCH_RUNS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0))
}

/// The game frames in a row the world must be there (the player in it, the collision
/// around him loaded, the picture not faded out) before a run starts by itself.
const STEADY_FRAMES: u32 = 150;

static LEFT: std::sync::OnceLock<AtomicU32> = std::sync::OnceLock::new();
static TITLE_DONE: AtomicBool = AtomicBool::new(false);
pub(super) fn title_input_done() -> bool { TITLE_DONE.load(Relaxed) }
static RETRIES: AtomicU32 = AtomicU32::new(0);
static SEQUENCE: AtomicU32 = AtomicU32::new(0);

fn event(b: &Bench, phase: &str, count: usize) {
    if b.attempt == 0 { return; }
    let id = std::env::var("LARP_BENCH_ID").unwrap_or_default();
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_hexdigit()) { return; }
    let line = format!("{} {} {} {} {}", id, b.attempt, RUN_OF.load(Relaxed), phase, count);
    tracing::info!("KTO {line}");
    use std::io::Write;
    let folder = dir();
    if let Err(e) = std::fs::create_dir_all(&folder).and_then(|_| {
        let mut file = std::fs::OpenOptions::new().append(true).create(true).open(folder.join(format!("{id}.events")))?;
        writeln!(file, "{line}")
    }) { tracing::warn!(%e,"benchmark event not saved"); }
}
fn retry_allowed(failures: u32, cancelled: bool) -> bool { !cancelled && failures < 2 }

/// In the tick, with nothing going on: starts the next of the runs `LARP_BENCH_RUNS` asks
/// for, once the world has been there for [`STEADY_FRAMES`].
fn start_by_itself() {
    static STEADY: AtomicU32 = AtomicU32::new(0);
    let left = LEFT.get_or_init(|| AtomicU32::new(runs_asked()));
    if left.load(Relaxed) == 0 {
        return;
    }
    let there = natives::player().is_some_and(|player| {
        call(HAS_COLLISION_LOADED_AROUND_ENTITY, &[player[0], player[1]]).is_some_and(|r| r[0] & 0xFF != 0)
            && !call(IS_SCREEN_FADED_OUT, &[]).is_some_and(|r| r[0] & 0xFF != 0)
    });
    if !there {
        STEADY.store(0, Relaxed);
        return;
    }
    TITLE_DONE.store(true, Relaxed);
    if STEADY.fetch_add(1, Relaxed) + 1 < STEADY_FRAMES {
        return;
    }
    STEADY.store(0, Relaxed);
    match begin_run(route_asked(), true) {
        Ok(()) => {
            let still = left.load(Relaxed);
            tracing::info!(still, "benchmark: a run started by itself (LARP_BENCH_RUNS)");
        }
        Err(why) => {
            tracing::warn!(why, "benchmark: LARP_BENCH_RUNS, but no run can start; none will");
            left.store(0, Relaxed);
        }
    }
}

/// Whether a run shows its ride: the title then gets no input of the host's.
pub fn running() -> bool {
    matches!(MODE.load(Relaxed), RUNNING | PREPARING)
}

/// Whether a route is being recorded.
pub fn recording() -> bool {
    MODE.load(Relaxed) == RECORDING
}

/// The last result or what last happened, if anything did in this run of the game.
pub fn last() -> Option<String> {
    held(&LAST).clone()
}

/// A row of the benchmark's page of the menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Row {
    /// Every route, one after the other.
    Run,
    /// One route alone.
    RunOne(usize),
    /// Record a route, kept as the next free number.
    Record,
}

/// The rows there are: the run of every route; with more than one route, a row for each
/// alone; and the recording ([`can_record`]).
pub fn rows() -> Vec<Row> {
    let mut rows = vec![Row::Run];
    let routes = route_lengths();
    if routes.len() > 1 {
        rows.extend(routes.iter().map(|r| Row::RunOne(r.0)));
    }
    if can_record() {
        rows.push(Row::Record);
    }
    rows
}

/// A row's label, the word on it, and what it does.
pub fn row_texts(row: Row) -> (String, String, String) {
    let t = |key: &str| larp_core::i18n::text(key).to_owned();
    match row {
        Row::Run => (t("look.bench.run.label"), t("look.bench.run.value"), t("look.bench.run.about")),
        // (in English only)
        Row::RunOne(route) => (
            format!("Run route {}", route + 1),
            t("look.bench.run.value"),
            match route_lengths().into_iter().find(|r| r.0 == route).map(|r| r.1) {
                Some(Ok(seconds)) => format!("Shows route {} alone: {seconds:.0} seconds of its camera ride, timed as the run of all routes is.", route + 1),
                Some(Err(why)) => why,
                None => "The route's file is no longer there.".to_owned(),
            },
        ),
        Row::Record => {
            let next = routes().last().map_or(1, |last| last + 2);
            (
                "Record a new route".to_owned(),
                "Record".to_owned(),
                format!(
                    "Records the camera's ride while you play, from when this menu closes until F11 (on foot or in a car, as you are). It is kept as route {next}; the routes there are stay as they are."
                ),
            )
        }
    }
}

/// What the row does. `Ok(true)`: the menu closes (the game is played, or shows the ride,
/// from here on).
pub fn act(row: Row) -> Result<bool, String> {
    match row {
        Row::Run => start_run(None).map(|()| true),
        Row::RunOne(route) => start_run(Some(route)).map(|()| true),
        Row::Record => start_record().map(|()| true),
    }
}

/// For the menu: the routes there are, the weather and the clock.
pub fn summary() -> String {
    let plan = plan();
    let mut parts = Vec::new();
    let routes = route_lengths();
    let good: Vec<(usize, f32)> = routes.iter().filter_map(|(route, length)| length.as_ref().ok().map(|&seconds| (*route, seconds))).collect();
    if good.is_empty() {
        // No route that can be played: why the first cannot, or that there is none.
        return routes.into_iter().find_map(|r| r.1.err()).unwrap_or_else(|| larp_core::i18n::text("bench.note.no_route").to_owned());
    }
    if good.len() <= 3 {
        parts.extend(good.iter().map(|(route, seconds)| format!("route {}: {seconds:.0} s", route + 1)));
    } else {
        parts.push(format!("{} routes, {:.0} s", good.len(), good.iter().map(|r| r.1).sum::<f32>()));
    }
    if let Some(weather) = &plan.weather {
        parts.push(format!("weather {weather}"));
    }
    if let Some((hour, minute)) = plan.clock {
        parts.push(format!("{hour:02}:{minute:02}"));
    }
    if natives::bound() == 0 {
        parts.push("the title's natives are not bound: no ride".to_owned());
    }
    parts.join("; ")
}

/// The plan's text read: `weather <type>` (`weather none`: as it is), `clock <hour>
/// <minute>` (`clock none`); `#` starts a comment. What it does not name is a sunny noon.
fn parse_plan(text: &str) -> Plan {
    let mut plan = Plan::default();
    for line in text.lines().map(|l| l.split('#').next().unwrap_or("").trim()).filter(|l| !l.is_empty()) {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words[..] {
            ["weather", "none"] => plan.weather = None,
            ["weather", kind] => plan.weather = Some(kind.to_ascii_lowercase()),
            ["clock", "none"] => plan.clock = None,
            ["clock", hour, minute] => {
                if let (Ok(h @ 0..=23), Ok(m @ 0..=59)) = (hour.parse(), minute.parse()) {
                    plan.clock = Some((h, m));
                }
            }
            // (Lines of the plan as it was while the routes were played by the pad.)
            ["place" | "vehicle", ..] => {}
            _ => tracing::warn!(line, "benchmark: a line of the plan is not understood"),
        }
    }
    plan
}

fn plan() -> Plan {
    file("plan.txt").map(|(_, text)| parse_plan(&text)).unwrap_or_default()
}

fn new_bench(route: usize, record: bool, (shots, length): Route, rest: Vec<(usize, Vec<Shot>, Duration)>) -> Bench {
    Bench {
        attempt: 0,
        motion_us: 0,
        started: Instant::now(),
        route,
        shots,
        length,
        next: 0,
        clock: Duration::ZERO,
        moves_from: Duration::ZERO,
        frame: i32::MIN,
        ticked: None,
        timer: None,
        rode: 0,
        rode_from: 0,
        walls: Vec::new(),
        rest,
        played: length,
        plan: plan(),
        weathered: false,
        preparing: None,
        failed: None,
        again: false,
        shown: None,
        off: f32::INFINITY,
        off_most: 0.0,
        frames: Vec::with_capacity(if record { 0 } else { 16 * 1024 }),
        presented: None,
        longest: (0.0, 0, 0.0),
        noticed: None,
    }
}

/// Starts recording a route: from the next game frame on, the camera and the player are kept.
/// It is kept as the number after the last route there is, so that none is replaced.
pub fn start_record() -> Result<(), String> {
    let route = routes().last().map_or(0, |last| last + 1);
    let mut bench = held(&BENCH);
    if MODE.load(Relaxed) != IDLE {
        return Err(larp_core::i18n::text("bench.note.busy").to_owned());
    }
    if natives::bound() == 0 {
        return Err(larp_core::i18n::text("bench.note.no_natives").to_owned());
    }
    *bench = Some(new_bench(route, true, (Vec::new(), Duration::ZERO), Vec::new()));
    MODE.store(RECORDING, Relaxed);
    tracing::info!(route = route + 1, "benchmark: recording a route (F11 ends it)");
    Ok(())
}

/// The route the run going on was asked for, plus one (0: every route): for the result's line.
static RUN_OF: AtomicU32 = AtomicU32::new(0);

/// Starts a run: the routes there are, one after the other, or `only` alone.
pub fn start_run(only: Option<usize>) -> Result<(), String> {
    if LEFT.get().is_some_and(|n| n.load(Relaxed) > 0) {
        return Err(larp_core::i18n::text("bench.note.busy").to_owned());
    }
    begin_run(only, false)
}
fn begin_run(only: Option<usize>, automatic: bool) -> Result<(), String> {
    let mut bench = held(&BENCH);
    if MODE.load(Relaxed) != IDLE {
        return Err(larp_core::i18n::text("bench.note.busy").to_owned());
    }
    if natives::bound() == 0 {
        return Err(larp_core::i18n::text("bench.note.no_natives").to_owned());
    }
    // Those that can be played, in order; with none, why the first cannot (or that there is none).
    let mut loaded: Vec<(usize, Vec<Shot>, Duration)> = Vec::new();
    let mut why = None;
    for route in only.map_or_else(routes, |route| vec![route]) {
        match load(route) {
            Ok((shots, length)) => loaded.push((route, shots, length)),
            Err(e) => {
                why.get_or_insert(e);
            }
        }
    }
    if loaded.is_empty() {
        let why = why.unwrap_or_else(|| larp_core::i18n::text("bench.note.no_route").to_owned());
        tracing::warn!(why, "benchmark: no run");
        return Err(why);
    }
    let (route, shots, length) = loaded.remove(0);
    let first = (shots, length);
    // The later routes, the last to show first (popped from the end).
    let mut rest = loaded;
    rest.reverse();
    RUN_OF.store(only.map_or(0, |route| route as u32 + 1), Relaxed);
    tracing::info!(
        seconds = first.1.as_secs_f32() + rest.iter().map(|r| r.2.as_secs_f32()).sum::<f32>(),
        routes = rest.len() + 1,
        "benchmark: a run starts (F11 or Esc stops it)"
    );
    let mut run = new_bench(route, false, first, rest);
    if automatic {
        run.attempt = SEQUENCE.fetch_add(1, Relaxed) + 1;
        event(&run, "prepare", 0);
    }
    *bench = Some(run);
    MODE.store(PREPARING, Relaxed);
    Ok(())
}

/// At every poll, with what the host reads and before anything is blocked: ends a
/// recording or a run at its key or its end, and goes on to the next route. True while a
/// run shows its ride or sets it up (the caller then gives the title none of the host's
/// input).
pub(super) fn watch(keys: &[KeyState]) -> bool {
    let mode = MODE.load(Relaxed);
    if mode == IDLE {
        return false;
    }
    let key = |vk: u8| keys.iter().any(|k| k.virtual_key == vk);
    let note = {
        let mut bench = held(&BENCH);
        let Some(b) = bench.as_mut() else {
            MODE.store(IDLE, Relaxed);
            return false;
        };
        let elapsed = b.started.elapsed();
        let cancel = key(VK_STOP) || key(VK_ESCAPE);
        if b.attempt != 0 && cancel {
            LEFT.get().unwrap().store(0, Relaxed);
            event(b, "cancel", 0);
        }
        let note = if let Some(why) = b.failed.take() {
            if b.attempt != 0 && !cancel {
                if retry_allowed(RETRIES.fetch_add(1, Relaxed), false) {
                    event(b, "retry", 0);
                } else {
                    LEFT.get().unwrap().store(0, Relaxed);
                    event(b, "abort", 0);
                }
            }
            Some(why)
        } else if mode == RECORDING {
            (key(VK_STOP) || elapsed >= LONGEST).then(|| recorded(b, b.clock, elapsed))
        } else if key(VK_STOP) || key(VK_ESCAPE) {
            tracing::info!(seconds = elapsed.as_secs_f32(), "benchmark: stopped");
            Some(larp_core::i18n::text("bench.note.stopped").to_owned())
        } else if mode == RUNNING && b.clock >= b.length {
            match b.rest.pop() {
                Some((route, shots, length)) => {
                    b.route = route;
                    b.played += length;
                    b.shots = shots;
                    b.length = length;
                    b.next = 0;
                    b.clock = Duration::ZERO;
                    b.preparing = None;
                    b.shown = None;
                    b.presented = None;
                    b.noticed = None;
                    b.started = Instant::now();
                    MODE.store(PREPARING, Relaxed);
                    None
                }
                None => Some(finished(b)),
            }
        } else {
            None
        };
        if note.is_some() {
            larp_gpu::visual::route(0);
            *bench = None;
            MODE.store(IDLE, Relaxed);
            NUDGE.store(false, Relaxed);
            RESTORE.store(true, Relaxed);
            larp_gpu::overlay::hide_notice();
        } else if b.noticed != Some(elapsed.as_secs()) {
            // The notice at the top, written anew each second.
            b.noticed = Some(elapsed.as_secs());
            let (title, detail) = match MODE.load(Relaxed) {
                RECORDING => (larp_core::i18n::format("bench.box.recording", &[&elapsed.as_secs()]), "bench.box.recording.detail"),
                PREPARING => (larp_core::i18n::text("bench.box.preparing").to_owned(), "bench.box.running.detail"),
                _ => {
                    let left = b.length.saturating_sub(b.clock) + b.rest.iter().map(|r| r.2).sum::<Duration>();
                    (larp_core::i18n::format("bench.box.running", &[&(left.as_secs() + 1)]), "bench.box.running.detail")
                }
            };
            larp_gpu::overlay::show_notice(&title, larp_core::i18n::text(detail));
        }
        note
    };
    if let Some((path, head)) = held(&SETTINGS_FOR).take() {
        let written = path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(&path, tested(&head)));
        if let Err(e) = written {
            tracing::warn!(file = %path.display(), %e, "benchmark: the run's settings could not be written");
        }
    }
    if let Some(note) = note {
        *held(&LAST) = Some(note.clone());
        // Not under our lock: the menu has its own. (Not for runs that start by
        // themselves: the menu would stand in the next one's picture.)
        if runs_asked() == 0 {
            crate::settings::show_benchmark(note);
        }
    }
    running()
}

/// Marks for the read-only queue-time importer. The full profiler stays off in primary FPS comparisons.
fn profile_route() -> bool {
    std::env::var("LARP_CARD_TIMES").as_deref() == Ok("1")
}

/// The pad the title is given in a slot: the host's while a route is recorded (it is
/// played as usual), at rest while a run shows its ride.
pub(super) fn pad(first: bool, pad: PadState) -> PadState {
    if !running() {
        return pad;
    }
    // (The push that ends the title's camera of after a load, [`frame`]: on the first pad.)
    PadState { left_y: if first && NUDGE.load(Relaxed) { 1.0 } else { 0.0 }, ..PadState::default() }
}

/// After each present of the title's: the time since the one before, while a ride is shown.
pub(super) fn presented() {
    if MODE.load(Relaxed) != RUNNING {
        return;
    }
    let now = Instant::now();
    let mut bench = held(&BENCH);
    if MODE.load(Relaxed) != RUNNING { return; }
    let Some(b) = bench.as_mut() else { return };
    if let Some(before) = b.presented.replace(now) {
        // A route recorded from a standstill stands first: its frames are not the ride's.
        if b.clock < b.moves_from {
            return;
        }
        let ms = now.duration_since(before).as_secs_f32() * 1000.0;
        if ms > b.longest.0 {
            b.longest = (ms, b.route + 1, now.duration_since(b.started).as_secs_f32());
        }
        if b.frames.is_empty() && b.attempt != 0 {
            b.motion_us = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default().saturating_sub(now.duration_since(before)).as_micros();
        }
        if b.frames.is_empty() && profile_route() {
            tracing::info!("benchmark timing window: BEGIN route {}", b.route + 1);
        }
        b.frames.push(ms);
    }
}

// The title's natives the benchmark calls (the module's note).
const GET_ENTITY_HEADING: u64 = 0x91D0_AAF8_3DCF_226A;
const SET_ENTITY_HEADING: u64 = 0xBA3B_9AE4_30D4_63F9;
const SET_ENTITY_COORDS: u64 = 0xF9F5_FD94_F97B_C258;
const SET_ENTITY_VISIBLE: u64 = 0x37B2_7ED0_E86B_4B03;
const SET_ENTITY_COLLISION: u64 = 0xF6BA_C473_0990_7DF6;
const SET_ENTITY_INVINCIBLE: u64 = 0x3BD9_0347_5A3C_78C9;
const FREEZE_ENTITY_POSITION: u64 = 0x294E_68AB_8261_0485;
const REQUEST_COLLISION_AT_COORD: u64 = 0x9D5F_CC36_F5C8_DF0E;
const HAS_COLLISION_LOADED_AROUND_ENTITY: u64 = 0xAD46_30A3_414E_9FF6;
const SET_WEATHER_TYPE: u64 = 0x01F6_A4A5_A6E8_B0E5;
const FREEZE_WEATHER: u64 = 0x247E_EB50_28B5_3208;
const CLEAR_OVERRIDE_WEATHER: u64 = 0x9001_C33C_7F5C_670E;
const CLEAR_WEATHER_TYPE_PERSIST: u64 = 0xECE1_B516_27A2_01A3;
const SET_CLOCK_TIME: u64 = 0x04D2_1127_C5AD_3A60;
const PAUSE_CLOCK: u64 = 0x6D40_C881_B2E5_A6F3;
const GET_GAMEPLAY_CAM_COORD: u64 = 0xF467_A691_A6AC_DFDF;
const GET_GAMEPLAY_CAM_ROT: u64 = 0xA7D6_A859_FDAD_2D4A;
const GET_GAMEPLAY_CAM_FOV: u64 = 0x3113_91AF_0956_91A5;
const CREATE_CAMERA: u64 = 0x15B9_93B9_A832_0786;
const SET_CAM_COORD: u64 = 0x611B_6219_0611_82BE;
const SET_CAM_ROT: u64 = 0xF528_78E6_9C20_597E;
const SET_CAM_FOV: u64 = 0x7726_2BD6_D899_91A6;
const SET_CAM_ACTIVE: u64 = 0x9EC7_FF37_78D6_A435;
const RENDER_SCRIPT_CAMS: u64 = 0x1B6B_D1B0_CCD7_EE98;
const DESTROY_CAM: u64 = 0x2802_AEBA_B198_1F49;
const GET_FRAME_COUNT: u64 = 0x030E_FF3E_8820_56A7;
const GET_FRAME_TIME: u64 = 0xEB31_C3C7_A18D_FDD6;
const GET_GAME_TIMER: u64 = 0x582C_0998_B098_1713;
const IS_SCREEN_FADED_OUT: u64 = 0x20D0_07B8_0AB8_D37F;
const IS_CAM_RENDERING: u64 = 0x3AC9_2C60_BBEA_0759;
const GET_FINAL_RENDERED_CAM_COORD: u64 = 0x13D4_BE90_ACAD_1FDA;
const IS_PED_IN_ANY_VEHICLE: u64 = 0xE2DA_35F4_6685_4298;
const GET_VEHICLE_PED_IS_USING: u64 = 0xE5D1_5782_9F6B_52FE;

/// The title's hash of a name (its weather types, its camera types): Jenkins's
/// one-at-a-time, of the lower case.
fn joaat(name: &str) -> u32 {
    let mut h: u32 = 0;
    for c in name.bytes().map(|c| c.to_ascii_lowercase()) {
        h = h.wrapping_add(u32::from(c));
        h = h.wrapping_add(h << 10);
        h ^= h >> 6;
    }
    h = h.wrapping_add(h << 3);
    h ^= h >> 11;
    h.wrapping_add(h << 15)
}

/// The shorter turn from one angle to another, in radians (the title's angles).
fn turn(from: f32, to: f32) -> f32 {
    let full = std::f32::consts::TAU;
    let d = (to - from).rem_euclid(full);
    if d > full / 2.0 { d - full } else { d }
}

/// The frame of the ride at `at`: on the curve through the two recorded frames around it
/// that has, at each of them, the slope from its neighbour before to its neighbour after
/// (a line where there is no neighbour); the turns by their shorter way. A line from frame
/// to frame would change the camera's speed at every frame, which is seen as a judder.
fn shot_at(shots: &[Shot], next: &mut usize, at: Duration) -> Option<Shot> {
    while shots.get(*next + 1).is_some_and(|s| s.at <= at) {
        *next += 1;
    }
    let i = *next;
    let before = *shots.get(i)?;
    let Some(after) = shots.get(i + 1).copied().filter(|after| after.at > before.at && at > before.at) else { return Some(before) };
    let earlier = shots[..i].last().copied().filter(|s| s.at < before.at);
    let later = shots.get(i + 2).copied().filter(|s| s.at > after.at);
    // Times in seconds from the frame before; values from the value there.
    let span = (after.at - before.at).as_secs_f32();
    let back = earlier.map(|s| (before.at - s.at).as_secs_f32());
    let ahead = later.map(|s| (s.at - before.at).as_secs_f32());
    let s = ((at - before.at).as_secs_f32() / span).clamp(0.0, 1.0);
    let curve = |earlier: Option<f32>, after: f32, later: Option<f32>| {
        let slope_before = match (earlier, back) {
            (Some(p), Some(back)) => (after - p) / (span + back),
            _ => after / span,
        };
        let slope_after = match (later, ahead) {
            (Some(p), Some(ahead)) => p / ahead,
            _ => after / span,
        };
        let (s2, s3) = (s * s, s * s * s);
        (s3 - 2.0 * s2 + s) * span * slope_before + (3.0 * s2 - 2.0 * s3) * after + (s3 - s2) * span * slope_after
    };
    let place = |of: fn(&Shot) -> [f32; 3]| -> [f32; 3] {
        let from = of(&before);
        std::array::from_fn(|k| from[k] + curve(earlier.map(|s| of(&s)[k] - from[k]), of(&after)[k] - from[k], later.map(|s| of(&s)[k] - from[k])))
    };
    let turned = std::array::from_fn(|k| {
        let from = before.turned[k];
        let to = turn(from, after.turned[k]);
        from + curve(earlier.map(|s| turn(from, s.turned[k])), to, later.map(|s| to + turn(after.turned[k], s.turned[k])))
    });
    Some(Shot {
        at,
        camera: place(|s| s.camera),
        turned,
        fov: before.fov + curve(earlier.map(|s| s.fov - before.fov), after.fov - before.fov, later.map(|s| s.fov - before.fov)),
        // (The player is only carried along: a line will do.)
        player: std::array::from_fn(|k| before.player[k] + (after.player[k] - before.player[k]) * s),
    })
}

/// How far two places are apart.
fn apart(a: [f32; 3], b: [f32; 3]) -> f32 {
    (0..3).map(|i| (a[i] - b[i]).powi(2)).sum::<f32>().sqrt()
}

/// What a run carries along: the car the player sits in, else the player.
fn carried(player: natives::Entity) -> natives::Entity {
    if !call(IS_PED_IN_ANY_VEHICLE, &[player[0], player[1], 0, 0, 0]).is_some_and(|r| r[0] & 0xFF != 0) {
        return player;
    }
    call(GET_VEHICLE_PED_IS_USING, &[player[0], player[1], 0]).map(|r| [r[0], r[1]]).filter(|e| *e != [0, 0]).unwrap_or(player)
}

/// The plan's weather and clock, set to stay (as Kerosene sets them).
fn weather(plan: &Plan) {
    if let Some(weather) = &plan.weather {
        call(SET_WEATHER_TYPE, &[u64::from(joaat(weather)), 1, 1, 0, float(0.0), 2, 0]);
        call(FREEZE_WEATHER, &[1]);
    }
    if let Some((hour, minute)) = plan.clock {
        call(SET_CLOCK_TIME, &[u64::from(hour), u64::from(minute), 0, 0]);
        call(PAUSE_CLOCK, &[1, 0]);
    }
}

/// The scripted camera put where the frame says, and what is carried put where the player was.
fn show(camera: i32, shot: &Shot, player: natives::Entity) {
    let handle = camera as u32 as u64;
    let (at, turned, carried) = (vector(shot.camera), vector(shot.turned), vector(shot.player));
    call(SET_CAM_COORD, &[handle, at[0], at[1], 0]);
    call(SET_CAM_ROT, &[handle, turned[0], turned[1], 2, 0]);
    call(SET_CAM_FOV, &[handle, float(shot.fov)]);
    call(SET_ENTITY_COORDS, &[player[0], player[1], carried[0], carried[1], 0, 0, 0, 0, float(-1.0)]);
}

/// Once a game frame the title's elected script thread calls in (`crate::natives`): what
/// is made or handed back, so that it belongs to one script: the weather and the clock, the
/// ride's camera, the player hidden and held, and all of it put back when a run or a
/// recording has ended.
pub(crate) fn tick() {
    if RESTORE.swap(false, Relaxed) {
        restore();
    }
    let mode = MODE.load(Relaxed);
    if mode == IDLE {
        start_by_itself();
        return;
    }
    let mut bench = held(&BENCH);
    let Some(b) = bench.as_mut() else { return };
    let Some(player) = natives::player() else { return };
    if !b.weathered {
        weather(&b.plan);
        b.weathered = true;
    }
    let Some(first) = b.shots.first().copied() else { return };
    if mode != PREPARING {
        return;
    }
    let camera = CAMERA.load(Relaxed);
    if camera >= 0 {
        // Asked for again while the title shows a camera of its own ([`frame`]).
        if b.again {
            call(SET_CAM_ACTIVE, &[camera as u32 as u64, 1]);
            call(RENDER_SCRIPT_CAMS, &[1, 0, 0, 1, 0, 0]);
        }
        return;
    }
    // The run begins: what is carried along unseen from here on, and where it stands, to
    // put it back; the ride is shown through a camera of ours.
    let what = carried(player);
    let home = natives::position(what).zip(call(GET_ENTITY_HEADING, &[what[0], what[1]]).map(|r| as_float(r[0])));
    let made = ["DEFAULT_SCRIPTED_CAMERA", "DEFAULT_SCRIPTED_FLY_CAMERA"]
        .iter()
        .filter_map(|kind| call(CREATE_CAMERA, &[u64::from(joaat(kind)), 0]).map(|ret| as_int(ret[0])))
        .find(|&camera| camera >= 0);
    let Some(camera) = made else {
        tracing::warn!("benchmark: no scripted camera could be made; no ride");
        b.failed = Some(larp_core::i18n::text("bench.note.no_camera").to_owned());
        return;
    };
    tracing::info!(camera, in_a_car = what != player, ?home, "benchmark: the ride's camera is made, the player is carried along unseen");
    *held(&CARRIED) = Some(Carried { what, home });
    for seen in [player, what] {
        call(SET_ENTITY_VISIBLE, &[seen[0], seen[1], 0]);
        call(SET_ENTITY_INVINCIBLE, &[seen[0], seen[1], 1]);
    }
    call(SET_ENTITY_COLLISION, &[what[0], what[1], 0, 0, 0]);
    call(FREEZE_ENTITY_POSITION, &[what[0], what[1], 1]);
    show(camera, &first, what);
    call(SET_CAM_ACTIVE, &[camera as u32 as u64, 1]);
    call(RENDER_SCRIPT_CAMS, &[1, 0, 0, 1, 0, 0]);
    CAMERA.store(camera, Relaxed);
}

/// Once in every game frame, under whichever script thread of the title's calls first
/// (`crate::natives`): keeps the camera and the player while a route is recorded; shows a
/// ride's start until the world there is loaded, and then the ride. (Under the elected
/// thread alone the camera stood still in the frames that thread left out, about one in
/// eleven: a judder.)
pub(crate) fn frame() {
    let mode = MODE.load(Relaxed);
    if mode == IDLE {
        return;
    }
    let mut bench = held(&BENCH);
    let Some(b) = bench.as_mut() else { return };
    let Some(player) = natives::player() else { return };
    // The step the game's clock made since this ran last: the frame's time, if that was
    // the frame before; else what the game's timer says (the wall's clock, should the
    // title say neither).
    let frame = call(GET_FRAME_COUNT, &[]).map_or_else(|| b.frame.wrapping_add(1), |r| as_int(r[0]));
    if frame == b.frame {
        return;
    }
    let next = b.frame == i32::MIN || frame.wrapping_sub(b.frame) == 1;
    b.frame = frame;
    let now = Instant::now();
    let wall = b.ticked.replace(now).map_or(Duration::ZERO, |before| now.duration_since(before));
    let timer = call(GET_GAME_TIMER, &[]).map(|r| as_int(r[0]));
    let by_timer = b.timer.zip(timer).map(|(before, now)| now.wrapping_sub(before)).filter(|ms| (1..1000).contains(ms));
    b.timer = timer;
    let time = call(GET_FRAME_TIME, &[]).map(|r| as_float(r[0])).filter(|s| s.is_finite() && *s > 0.0 && *s < 1.0).map(Duration::from_secs_f32);
    let step = match (next, time, by_timer) {
        (true, Some(time), _) => time,
        (_, _, Some(ms)) => Duration::from_millis(ms as u64),
        _ => wall,
    };
    if mode == RECORDING {
        b.clock += step;
        // The camera read here is the one the frame before was drawn with: its time is the
        // game's clock before this frame's own time.
        let shot = (|| {
            Some(Shot {
                at: b.clock.saturating_sub(time.unwrap_or(step)),
                camera: as_vector(&call(GET_GAMEPLAY_CAM_COORD, &[])?),
                turned: as_vector(&call(GET_GAMEPLAY_CAM_ROT, &[2])?),
                fov: as_float(call(GET_GAMEPLAY_CAM_FOV, &[])?[0]),
                player: natives::position(player)?,
            })
        })();
        let shot = shot.filter(|s| s.camera.iter().chain(&s.turned).chain(&s.player).all(|v| v.is_finite()) && s.fov.is_finite());
        // (Times that do not go back: a frame left out before this one moves its time.)
        if let Some(shot) = shot.filter(|s| b.shots.last().is_none_or(|last| s.at >= last.at)) {
            b.shots.push(shot);
            b.walls.push((now.duration_since(b.started), step));
        }
        return;
    }
    let camera = CAMERA.load(Relaxed);
    let Some(first) = b.shots.first().copied().filter(|_| camera >= 0) else { return };
    // (Asked for anew in every frame: this may be another script thread than the last.)
    let what = carried(player);
    // Where the title's picture of the frame before was taken from, against where the
    // camera was put for it: whether the ride is what is seen.
    if let (Some(put), Some(seen)) = (b.shown, call(GET_FINAL_RENDERED_CAM_COORD, &[])) {
        b.off = apart(put, as_vector(&seen));
        if mode == RUNNING {
            b.off_most = b.off_most.max(b.off);
        }
    }
    if mode == PREPARING {
        // The route's first frame, until the world there is loaded.
        let since = *b.preparing.get_or_insert_with(Instant::now);
        show(camera, &first, what);
        b.shown = Some(first.camera);
        call(REQUEST_COLLISION_AT_COORD, &vector(first.player));
        let loaded = call(HAS_COLLISION_LOADED_AROUND_ENTITY, &[what[0], what[1]]).is_some_and(|r| r[0] & 0xFF != 0);
        let waited = since.elapsed();
        // (Kerosene's test of a scripted camera: the title says it renders, or the picture
        // is taken from where it was put.)
        let rendering = call(IS_CAM_RENDERING, &[camera as u32 as u64]).is_some_and(|r| r[0] & 0xFF != 0) || b.off <= 1.0;
        if waited >= HOLD_LEAST && loaded && !rendering && waited < HOLD_MOST {
            // Right after a save is loaded, until the player is moved for the first time,
            // the title shows a camera of its own and no scripted one (seen: a run as the
            // first thing after a start had no ride; one after a second of walking had).
            // The player is held where he is, so a push of the stick moves nothing, and
            // it ends that; our camera is asked for again in every frame until it shows.
            if !b.again {
                tracing::info!(route = b.route + 1, camera_off = b.off, "benchmark: the title shows a camera of its own (as after a load); it gets a push of the stick, and ours is asked for again");
            }
            b.again = true;
            NUDGE.store(true, Relaxed);
            return;
        }
        // A separate visual-only control for collision vs surface readiness.
        // Never delay an ordinary timing run or suppress a movement frame.
        static VISUAL_LEAD: std::sync::OnceLock<Duration> = std::sync::OnceLock::new();
        let lead = *VISUAL_LEAD.get_or_init(|| {
            if std::env::var_os("LARP_R36_VISUAL").is_some()
                && std::env::var("LARP_KTO312_VISUAL_HOLD").as_deref() == Ok("1")
            {
                tracing::info!("visual control: 15 s hold at route origin before moving");
                Duration::from_secs(15)
            } else {
                HOLD_LEAST
            }
        });
        if (waited >= lead && loaded) || waited >= HOLD_MOST {
            b.again = false;
            NUDGE.store(false, Relaxed);
            tracing::info!(
                route = b.route + 1,
                ms = waited.as_millis() as u64,
                loaded,
                rendering,
                camera_off = b.off,
                "benchmark: the ride starts"
            );
            if !rendering || !loaded {
                tracing::warn!("benchmark: the title does not show the scripted camera; no ride");
                b.failed = Some(larp_core::i18n::text("bench.note.no_camera").to_owned());
                return;
            }
            b.started = Instant::now();
            b.presented = None;
            b.noticed = None;
            b.next = 0;
            b.clock = Duration::ZERO;
            b.moves_from = moves_from(&b.shots);
            tracing::info!(route = b.route + 1, seconds = b.moves_from.as_secs_f32(), "benchmark: frames count from where the route's camera first moves");
            if b.attempt != 0 && b.rode == 0 && LEFT.get().unwrap().load(Relaxed) > 0 {
                LEFT.get().unwrap().fetch_sub(1, Relaxed);
                RETRIES.store(0, Relaxed);
                event(b, "ready", 0);
            }
            b.rode_from = frame;
            MODE.store(RUNNING, Relaxed);
        }
        return;
    }
    // This frame is drawn a step of the game's clock after the one before.
    b.clock += step;
    if b.attempt != 0 {larp_gpu::visual::route(b.clock.as_micros() as u64);}
    if let Some(shot) = shot_at(&b.shots, &mut b.next, b.clock) {
        show(camera, &shot, what);
        b.shown = Some(shot.camera);
        b.rode += 1;
    }
}

/// After a run or a recording: the weather and the clock handed back, the title's own
/// camera shown again, and what was carried seen and let go, where it stood before the run.
fn restore() {
    call(FREEZE_WEATHER, &[0]);
    call(CLEAR_OVERRIDE_WEATHER, &[]);
    call(CLEAR_WEATHER_TYPE_PERSIST, &[]);
    call(PAUSE_CLOCK, &[0, 0]);
    let camera = CAMERA.swap(-1, Relaxed);
    if camera >= 0 {
        let handle = camera as u32 as u64;
        call(RENDER_SCRIPT_CAMS, &[0, 0, 0, 1, 0, 0]);
        call(SET_CAM_ACTIVE, &[handle, 0]);
        call(DESTROY_CAM, &[handle, 0]);
    }
    let Some(Carried { what, home }) = held(&CARRIED).take() else { return };
    if let Some((at, heading)) = home {
        let cells = vector(at);
        call(SET_ENTITY_COORDS, &[what[0], what[1], cells[0], cells[1], 0, 0, 0, 0, float(-1.0)]);
        call(SET_ENTITY_HEADING, &[what[0], what[1], float(heading)]);
    }
    call(FREEZE_ENTITY_POSITION, &[what[0], what[1], 0]);
    call(SET_ENTITY_COLLISION, &[what[0], what[1], 1, 1, 0]);
    let player = natives::player();
    for seen in player.into_iter().chain((Some(what) != player).then_some(what)) {
        call(SET_ENTITY_INVINCIBLE, &[seen[0], seen[1], 0]);
        call(SET_ENTITY_VISIBLE, &[seen[0], seen[1], 1]);
    }
}

/// The recording has ended after `length` of the game's clock (`wall` of the wall's): the
/// route's file is written. What to say.
fn recorded(b: &Bench, length: Duration, wall: Duration) -> String {
    if length < SHORTEST || b.shots.len() < 2 {
        tracing::info!("benchmark: the recording was too short, the route before stays");
        return larp_core::i18n::text("bench.note.too_short").to_owned();
    }
    let mut text = String::from("larp-benchmark-route 2\n");
    for (s, (wall, step)) in b.shots.iter().zip(&b.walls) {
        let _ = write!(text, "shot {}", s.at.as_micros());
        for v in s.camera.iter().chain(&s.turned).chain([&s.fov]).chain(&s.player) {
            let _ = write!(text, " {v}");
        }
        // (Not read back: the wall's clock and the game's frame time, to check the times.)
        let _ = writeln!(text, " {} {}", wall.as_micros(), step.as_micros());
    }
    let _ = writeln!(text, "end {}", length.as_micros());
    let path = dir().join(route_name(b.route));
    let written = std::fs::create_dir_all(dir()).and_then(|()| std::fs::write(&path, text));
    match written {
        Ok(()) => {
            tracing::info!(
                path = %path.display(),
                seconds = length.as_secs_f32(),
                wall_seconds = wall.as_secs_f32(),
                frames = b.shots.len(),
                "benchmark: route recorded"
            );
            larp_core::i18n::format("bench.note.recorded", &[&format!("{:.0}", length.as_secs_f32()), &path.display()])
        }
        Err(e) => {
            tracing::warn!(path = %path.display(), %e, "benchmark: the route could not be written");
            larp_core::i18n::format("bench.note.not_written", &[&path.display(), &e])
        }
    }
}

/// A route's frames and its length: `larp-benchmark-route 2`, a line `shot <microseconds>
/// <camera x y z> <turned x y z> <field of view> <player x y z>` for each frame (the time
/// by the game's clock; numbers after these are notes), and `end <microseconds>`.
fn parse(text: &str) -> Result<Route, String> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#'));
    match lines.next().map(|l| l.trim_start_matches('\u{FEFF}')) {
        Some("larp-benchmark-route 2") => {}
        Some("larp-benchmark-route 1") => return Err("a route of the pad's, from before the ride: record it anew".to_owned()),
        _ => return Err("not a route of this benchmark".to_owned()),
    }
    let mut shots: Vec<Shot> = Vec::new();
    let mut length = None;
    for line in lines {
        let words: Vec<&str> = line.split_whitespace().collect();
        if let ["end", micros] = words[..] {
            length = micros.parse::<u64>().ok().map(Duration::from_micros);
            break;
        }
        let ["shot", at, rest @ ..] = &words[..] else { return Err(format!("a line that is no frame: {line}")) };
        let numbers: Vec<f32> = rest.iter().filter_map(|w| w.parse::<f32>().ok().filter(|v| v.is_finite())).collect();
        let (Ok(at), [cx, cy, cz, tx, ty, tz, fov, px, py, pz, ..]) = (at.parse::<u64>(), &numbers[..]) else {
            return Err(format!("a line that is no frame: {line}"));
        };
        let at = Duration::from_micros(at);
        if shots.last().is_some_and(|s| s.at > at) {
            return Err("times that go back".to_owned());
        }
        shots.push(Shot { at, camera: [*cx, *cy, *cz], turned: [*tx, *ty, *tz], fov: *fov, player: [*px, *py, *pz] });
    }
    let length = length.ok_or("no end line")?;
    if shots.len() < 2 || length < SHORTEST || shots.last().is_some_and(|s| s.at > length) {
        return Err("too short, or longer than its end".to_owned());
    }
    Ok((shots, length))
}

fn load(route: usize) -> Result<Route, String> {
    // A route recorded here, else the one given with the package.
    let (path, text) = file(&route_name(route)).ok_or_else(|| larp_core::i18n::text("bench.note.no_route").to_owned())?;
    // (Nothing logged here: the menu asks at every draw.)
    parse(&text).map_err(|why| larp_core::i18n::format("bench.note.bad_route", &[&path.display(), &why]))
}

/// What a run's frame times say.
#[derive(Debug, PartialEq)]
struct Result_ {
    frames: usize,
    seconds: f32,
    average: f32,
    low_1: f32,
    low_01: f32,
    least: f32,
    most: f32,
    median_ms: f32,
    p95_ms: f32,
    p99_ms: f32,
    over_50_ms: usize,
    over_100_ms: usize,
}

/// Frames a second from the mean of the longest `share` of the frame times (at least one).
fn low(longest_first: &[f32], share: f32) -> f32 {
    let n = ((longest_first.len() as f32 * share).ceil() as usize).clamp(1, longest_first.len());
    1000.0 / (longest_first[..n].iter().sum::<f32>() / n as f32)
}

fn result(frames: &[f32]) -> Option<Result_> {
    if frames.len() < 10 {
        return None;
    }
    let total: f32 = frames.iter().sum();
    let mut sorted = frames.to_vec();
    sorted.sort_by(|a, b| b.total_cmp(a));
    let at = |share: f32| sorted[((sorted.len() - 1) as f32 * share) as usize];
    Some(Result_ {
        frames: frames.len(),
        seconds: total / 1000.0,
        average: frames.len() as f32 * 1000.0 / total,
        low_1: low(&sorted, 0.01),
        low_01: low(&sorted, 0.001),
        least: 1000.0 / sorted[0],
        most: 1000.0 / sorted[sorted.len() - 1],
        median_ms: at(0.5),
        p95_ms: at(0.05),
        p99_ms: at(0.01),
        over_50_ms: sorted.partition_point(|&ms| ms > 50.0),
        over_100_ms: sorted.partition_point(|&ms| ms > 100.0),
    })
}

/// `YYYY-MM-DD HH:MM:SS` in UTC of seconds since 1970.
fn stamp(unix: u64) -> String {
    let (days, rest) = (unix / 86_400, unix % 86_400);
    // Days to a date of the civil calendar (Howard Hinnant's algorithm).
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rest / 3600, rest % 3600 / 60, rest % 60)
}

/// When a route's camera first leaves where it starts, by more than a quarter of a metre (a route
/// recorded from a standstill stands there first). A route that never moves: from its start.
fn moves_from(shots: &[Shot]) -> Duration {
    let Some(first) = shots.first() else { return Duration::ZERO };
    let far = |s: &Shot| (0..3).map(|i| (s.camera[i] - first.camera[i]).powi(2)).sum::<f32>() > 0.25 * 0.25;
    shots.iter().find(|s| far(s)).map_or(Duration::ZERO, |s| s.at)
}

/// A run's settings file: `head`, every option of the menu with the value in effect, and the
/// switches larp was started with.
fn tested(head: &str) -> String {
    format!("{head}[settings]\r\n{}[switches]\r\n{}", crate::settings::snapshot(), switches(std::env::vars()))
}

/// The `LARP_` variables of the environment, a line `NAME = value` each, in order. One whose
/// value is a path is left out: it says where things are on this PC, not how the run was set.
fn switches(vars: impl Iterator<Item = (String, String)>) -> String {
    let mut all: Vec<_> = vars.filter(|(name, value)| name.starts_with("LARP_") && !value.contains(['\\', '/'])).collect();
    all.sort();
    all.iter().map(|(name, value)| format!("{name} = {value}\r\n")).collect()
}

/// The run second by second, for a launcher to draw: a line `second,fps,longest_ms` for each whole
/// second of the frames' own time. The rest after the last whole second is left out.
fn curve(frames: &[f32]) -> String {
    let mut text = String::from("second,fps,longest_ms\r\n");
    let (mut second, mut passed, mut count, mut longest) = (1u32, 0.0f64, 0u32, 0.0f32);
    for &ms in frames {
        passed += f64::from(ms);
        count += 1;
        longest = longest.max(ms);
        while passed >= 1000.0 {
            text.push_str(&format!("{second},{count},{longest:.1}\r\n"));
            (second, passed, count, longest) = (second + 1, passed - 1000.0, 0, 0.0);
        }
    }
    text
}

/// The run has shown its routes: its result is written. What to say.
fn finished(b: &Bench) -> String {
    larp_gpu::log_shader_profile();
    let Some(r) = result(&b.frames) else {
        tracing::info!(frames = b.frames.len(), "benchmark: the run presented too few frames to say anything");
        return larp_core::i18n::text("bench.note.no_frames").to_owned();
    };
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let when = stamp(unix);
    if profile_route() {
        tracing::info!("benchmark timing window: END route {} UTC {when} frames {}", RUN_OF.load(Relaxed), r.frames);
    }
    tracing::info!(
        frames = r.frames,
        seconds = r.seconds,
        camera_off_most = b.off_most,
        camera_put_in_frames = b.rode,
        of_game_frames = b.frame.wrapping_sub(b.rode_from),
        longest_ms = b.longest.0,
        longest_in_route = b.longest.1,
        longest_at_second = b.longest.2,
        "benchmark: {:.1} fps average, 1% low {:.1}, 0.1% low {:.1}, least {:.1}, most {:.1}; frame time median {:.1} ms, 99th percentile {:.1} ms; benchmark-AB route {} UTC {when} intervals {}",
        r.average, r.low_1, r.low_01, r.least, r.most, r.median_ms, r.p99_ms, RUN_OF.load(Relaxed), r.frames
    );
    let text = format!(
        "larp benchmark, {when} UTC\r\n\
         ride:          {:.1} s of the recorded camera\r\n\
         frames:        {} in {:.1} s (the title's own; generated frames are not counted)\r\n\
         average:       {:.1} fps\r\n\
         1% low:        {:.1} fps\r\n\
         0.1% low:      {:.1} fps\r\n\
         least, most:   {:.1} fps, {:.1} fps\r\n\
         frame time:    median {:.2} ms, 99th percentile {:.2} ms\r\n",
        b.played.as_secs_f32(), r.frames, r.seconds, r.average, r.low_1, r.low_01, r.least, r.most, r.median_ms, r.p99_ms
    );
    let folder = dir();
    let csv = folder.join("results.csv");
    let motion_us = b.motion_us;
    let attempt = b.attempt;
    let of = match RUN_OF.load(Relaxed) {
        0 => "all".to_owned(),
        n => n.to_string(),
    };
    let line = format!(
        "{when},{:.1},{},{:.2},{:.2},{:.2},{:.2},{:.2},{:.3},{:.3},{of}\r\n",
        r.seconds, r.frames, r.average, r.low_1, r.low_01, r.least, r.most, r.median_ms, r.p99_ms
    );
    const HEADER: &str = "time_utc,seconds,frames,average_fps,low_1_fps,low_01_fps,least_fps,most_fps,median_ms,p99_ms,route";
    // A file from before the route's column gets the heading of now; its lines stay (no route named).
    if let Ok(old) = std::fs::read_to_string(&csv)
        && let Some((first, lines)) = old.split_once('\n')
        && !first.trim_end().ends_with(",route")
    {
        let _ = std::fs::write(&csv, format!("{HEADER}\r\n{lines}"));
    }
    let written = std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(folder.join("last.txt"), text)).and_then(|()| {
        use std::io::Write as _;
        let new = !csv.exists();
        let mut file = std::fs::OpenOptions::new().create(true).append(true).open(&csv)?;
        if new {
            file.write_all(format!("{HEADER}\r\n").as_bytes())?;
        }
        file.write_all(line.as_bytes())?;
        // the run's curve beside it, named by the line's time: `curves6-12-11_17-05-53.csv`
        let curves = folder.join("curves");
        std::fs::create_dir_all(&curves)?;
        std::fs::write(curves.join(format!("{}.csv", when.replace(' ', "_").replace(':', "-"))), curve(&b.frames))
    });
    // and what it was measured with: `settings\2026-12-11_17-05-53.ini`
    *held(&SETTINGS_FOR) = Some((
        folder.join("settings").join(format!("{}.ini", when.replace(' ', "_").replace(':', "-"))),
        format!(
            "; What the benchmark run of {when} UTC was measured with.\r\n[run]\r\nroute = {of}\r\nmotion_utc_us = {motion_us}\r\nattempt = {attempt}\r\nframes = {}\r\naverage_fps = {:.2}\r\n\
             sample_seconds = {:.6}\r\np95_ms = {:.4}\r\nover_50_ms = {}\r\nover_100_ms = {}\r\n",
            r.frames, r.average, r.seconds, r.p95_ms, r.over_50_ms, r.over_100_ms
        ),
    ));
    if written.is_ok() && b.attempt != 0 {
        let id = std::env::var("LARP_BENCH_ID").unwrap_or_default();
        if id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()) {
            let raw = b.frames.iter().map(|ms| format!("{ms:.6}\n")).collect::<String>();
            if std::fs::write(folder.join(format!("{id}-{}.ms", b.attempt)), raw).is_ok() {
                event(b, "motion", 0);
                event(b, "complete", b.frames.len());
            }
        }
    }
    if let Err(e) = written {
        tracing::warn!(folder = %folder.display(), %e, "benchmark: the result could not be written");
    }
    larp_core::i18n::format(
        "bench.note.done",
        &[
            &format!("{:.1}", r.average),
            &format!("{:.1}", r.low_1),
            &format!("{:.1}", r.low_01),
            &r.frames,
            &format!("{:.0}", r.seconds),
            &csv.display(),
        ],
    )
}

#[cfg(test)]
mod curve_tests {
    use super::{Shot, moves_from};
    use std::time::Duration;

    #[test]
    fn the_switches_of_a_run_are_larps_and_name_no_folder() {
        let vars = [("PATH", "x"), ("LARP_PERF_OVERLAY", "1"), ("LARP_CACHE_DIR", "D:\\cache"), ("LARP_DEFER_LISTS", "1")];
        let text = super::switches(vars.iter().map(|(n, v)| ((*n).to_owned(), (*v).to_owned())));
        assert_eq!(text, "LARP_DEFER_LISTS = 1\r\nLARP_PERF_OVERLAY = 1\r\n");
    }

    #[test]
    fn frames_count_from_where_the_camera_first_moves() {
        let shot = |ms: u64, x: f32| Shot { at: Duration::from_millis(ms), camera: [x, 0.0, 0.0], turned: [0.0; 3], fov: 50.0, player: [0.0; 3] };
        // stands for 1.3 s (the camera breathes a few centimetres), then drives off
        let route = [shot(0, 0.0), shot(500, 0.03), shot(1300, 0.1), shot(1340, 0.4), shot(1380, 1.2)];
        assert_eq!(moves_from(&route), Duration::from_millis(1340));
        assert_eq!(moves_from(&route[..3]), Duration::ZERO, "a route that never moves is measured whole");
        assert_eq!(moves_from(&[]), Duration::ZERO);
    }

    #[test]
    fn a_curve_counts_the_frames_of_each_whole_second() {
        // 30 frames of 33.4 ms (a second and a bit), a hitch of 500 ms, then 20 frames of 25 ms that fill the second second with it
        let mut frames = vec![33.4f32; 30];
        frames.push(500.0);
        frames.extend([25.0f32; 20]);
        let text = super::curve(&frames);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "second,fps,longest_ms");
        assert_eq!(lines[1], "1,30,33.4");
        assert_eq!(lines[2], "2,21,500.0");
        assert_eq!(lines.len(), 3, "the half second left over is not a line");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTE: &str = "larp-benchmark-route 2\n\
                         shot 0 1 2 3 0.1 0 3.0 50 4 5 6\n\
                         shot 2000000 3 2 3 0.1 0 -3.0 60 6 5 6\n\
                         end 4000000\n";

    #[test]
    fn a_route_is_read_as_it_is_written() {
        let (shots, length) = parse(ROUTE).unwrap();
        assert_eq!(length, Duration::from_secs(4));
        assert_eq!(shots.len(), 2);
        assert_eq!(shots[1], Shot { at: Duration::from_secs(2), camera: [3.0, 2.0, 3.0], turned: [0.1, 0.0, -3.0], fov: 60.0, player: [6.0, 5.0, 6.0] });
    }

    #[test]
    fn a_route_that_is_none_is_refused() {
        assert!(parse("something else\n").is_err());
        assert!(parse("larp-benchmark-route 1\n0 0 0 0 0 0 0 0\nend 4000000\n").is_err(), "a route of the pad's");
        assert!(parse("larp-benchmark-route 2\nshot 0 1 2 3 0 0 0 50 4 5 6\nshot 1 1 2 3 0 0 0 50 4 5 6\n").is_err(), "no end");
        assert!(parse("larp-benchmark-route 2\nshot 0 1 2 3 0 0 0 50 4 5 6\nshot 1 1 2 3 0 0 0 50 4 5 6\nend 1000\n").is_err(), "too short");
        assert!(parse("larp-benchmark-route 2\nshot 0 1 2 3 0 0 0 50 4 5\nend 4000000\n").is_err(), "a number short");
        assert!(parse("larp-benchmark-route 2\nshot 9 1 2 3 0 0 0 50 4 5 6\nshot 3 1 2 3 0 0 0 50 4 5 6\nend 4000000\n").is_err(), "times that go back");
    }

    #[test]
    fn the_ride_between_two_frames_is_a_line_and_turns_the_shorter_way() {
        let (shots, _) = parse(ROUTE).unwrap();
        let mut next = 0;
        let half = shot_at(&shots, &mut next, Duration::from_secs(1)).unwrap();
        assert_eq!(half.camera, [2.0, 2.0, 3.0]);
        assert_eq!(half.player, [5.0, 5.0, 6.0]);
        assert_eq!(half.fov, 55.0);
        // From 3.0 to -3.0 the shorter way is through pi, not through nothing.
        assert!((half.turned[2].abs() - std::f32::consts::PI).abs() < 1e-4, "{}", half.turned[2]);
        // Past the last frame: the last frame.
        assert_eq!(shot_at(&shots, &mut next, Duration::from_secs(3)).unwrap().camera, [3.0, 2.0, 3.0]);
        assert_eq!(next, 1);
    }

    #[test]
    fn the_ride_through_more_frames_is_a_curve_through_them() {
        // A camera that speeds up along x: 0, 1, 4, 9 m at 0, 1, 2, 3 s; and notes after a frame's numbers.
        let text = "larp-benchmark-route 2\n\
                    shot 0 0 0 0 0 0 0 50 0 0 0 0 40000\n\
                    shot 1000000 1 0 0 0 0 0 50 0 0 0 1000000 40000\n\
                    shot 2000000 4 0 0 0 0 0 50 0 0 0 2000000 40000\n\
                    shot 3000000 9 0 0 0 0 0 50 0 0 0 3000000 40000\n\
                    end 3000000\n";
        let (shots, _) = parse(text).unwrap();
        let mut next = 0;
        // Through the frames themselves.
        for (second, x) in [(1, 1.0), (2, 4.0)] {
            assert_eq!(shot_at(&shots, &mut next, Duration::from_secs(second)).unwrap().camera[0], x);
        }
        // Between 1 s and 2 s the slopes are 2 m/s and 4 m/s (from the neighbours): the
        // curve is the parabola itself, 2.25 m at 1.5 s; a line would say 2.5 m.
        let mut next = 0;
        let between = shot_at(&shots, &mut next, Duration::from_millis(1500)).unwrap().camera[0];
        assert!((between - 2.25).abs() < 1e-4, "{between}");
    }

    #[test]
    fn a_plan_names_the_weather_and_the_clock_or_a_sunny_noon() {
        assert_eq!(parse_plan(""), Plan { weather: Some("am_sunny".to_owned()), clock: Some((12, 0)) });
        let read = parse_plan("weather AM_Clear # as the title names it\nclock 25 0\nplace 2 1 2 3 0.5\n");
        assert_eq!(read.weather.as_deref(), Some("am_clear"));
        assert_eq!(read.clock, Some((12, 0)), "an hour there is not: the noon stays");
        assert_eq!(parse_plan("weather none\nclock none\n"), Plan { weather: None, clock: None });
    }

    #[test]
    fn the_hash_is_the_titles() {
        // Jenkins's one-at-a-time of the lower case, as the title hashes its names.
        assert_eq!(joaat("a"), 0xCA2E_9442);
        assert_eq!(joaat("AM_Sunny"), joaat("am_sunny"));
        assert_ne!(joaat("am_sunny"), joaat("am_clear"));
    }

    #[test]
    fn the_lows_are_of_the_longest_frames() {
        // 990 frames of 10 ms and 10 of 50 ms: 1000 frames in 10.4 s.
        let mut frames = vec![10.0f32; 990];
        frames.extend([50.0; 10]);
        let r = result(&frames).unwrap();
        assert_eq!(r.frames, 1000);
        assert!((r.average - 1000.0 / 10.4).abs() < 0.01);
        assert!((r.low_1 - 20.0).abs() < 0.01, "the longest 1 % are the ten of 50 ms");
        assert!((r.low_01 - 20.0).abs() < 0.01);
        assert!((r.least - 20.0).abs() < 0.01 && (r.most - 100.0).abs() < 0.01);
        assert!((r.median_ms - 10.0).abs() < 0.01 && (r.p99_ms - 50.0).abs() < 0.01);
        assert!(result(&frames[..5]).is_none());
    }

    #[test]
    fn ride_stalls_are_strict_thresholds_over_all_present_intervals() {
        let mut frames = vec![16.0_f32; 100];
        frames[0..6].copy_from_slice(&[50.0, 50.01, 100.0, 100.01, 99.0, 1800.0]);
        let r = result(&frames).unwrap();
        assert_eq!((r.over_50_ms, r.over_100_ms), (5, 2));
        assert_eq!(r.p95_ms, 50.01);
        assert!(r.p99_ms >= r.p95_ms);
    }

    #[test]
    fn camera_retry_budget() {
        assert!(retry_allowed(0,false) && retry_allowed(1,false));
        assert!(!retry_allowed(2,false) && !retry_allowed(0,true));
    }
    #[test]
    fn the_stamp_is_the_date() {
        assert_eq!(stamp(0), "1970-01-01 00:00:00");
        assert_eq!(stamp(1_796_915_123), "2026-12-10 15:05:23");
    }
}
