//! What a long frame stood for (every build).
//!
//! The frame line says that a frame was long, not why. The places that can
//! hold a frame up (a pipeline a draw waits for, a host copy made at its
//! first use, the wait for the card) note their time here, and a frame much
//! longer than those before it is said with what was noted in it. The noting
//! is a few relaxed additions where something slow has just been done
//! anyway.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// What a thread of the title's spent time with in the layer.
#[derive(Clone, Copy)]
#[repr(usize)]
pub(crate) enum What {
    /// A draw or dispatch waited for its pipeline.
    Pipeline,
    /// A buffer object's host copy made at its first use (its bytes go up).
    Uploaded,
    /// Another title buffer's host copy made at its first use.
    Copied,
    /// A texture's host copy made at its first use.
    Texture,
    /// A submission waited for earlier ones to land.
    Card,
    /// A submission was prepared.
    Prepared,
    /// The swap chain's `Present`.
    Present,
}

const KINDS: usize = 7;
const NAMES: [&str; KINDS] = [
    "waiting for pipelines",
    "making copies of buffer objects",
    "making copies of other buffers",
    "making textures",
    "waiting for earlier submissions",
    "preparing submissions",
    "in Present",
];

/// Times, microseconds, the longest of them; since the last present.
static SPENT: [[AtomicU64; 3]; KINDS] = [const { [const { AtomicU64::new(0) }; 3] }; KINDS];

/// `us` microseconds went into `what`.
pub(crate) fn note(what: What, us: u64) {
    let s = &SPENT[what as usize];
    s[0].fetch_add(1, Relaxed);
    s[1].fetch_add(us, Relaxed);
    s[2].fetch_max(us, Relaxed);
}

/// [`note`] of the time since `started`.
pub(crate) fn since(what: What, started: Instant) {
    note(what, started.elapsed().as_micros() as u64);
}

/// The stages of a submission (`crate::submitzones::Place`, `Host::submit`'s), by their number.
const STAGES: usize = 17;
const STAGE_NAMES: [&str; STAGES] = [
    "the submission lock",
    "planning the card's order",
    "blocked on flights",
    "the sweep",
    "making what waits",
    "asking the write watch",
    "the lists' steps (copies, refreshes, fills)",
    "the lists' preludes",
    "flushing copies",
    "snapshots",
    "sending pieces",
    "sending textures",
    "sending small buffers",
    "the card's copies before",
    "execute and signal",
    "after the send",
    "a waited-for submission",
];

/// Time in each stage, microseconds, and the longest stay; since the last present.
static STAGE_SPENT: [[AtomicU64; 2]; STAGES] = [const { [const { AtomicU64::new(0) }; 2] }; STAGES];

thread_local! {
    /// The stage this thread's submission is in, and since when.
    static STAGE: std::cell::Cell<Option<(usize, Instant)>> = const { std::cell::Cell::new(None) };
}

/// This thread's submission goes on to stage `next` (`crate::submitzones::to`); the time in
/// the stage before is noted. "Preparing submissions" says that a submission took long, the
/// stages say what of it did.
pub(crate) fn stage(next: usize) {
    let now = Instant::now();
    if let Some((was, since)) = STAGE.replace((next < STAGES).then_some((next, now))) {
        let us = now.duration_since(since).as_micros() as u64;
        STAGE_SPENT[was][0].fetch_add(us, Relaxed);
        STAGE_SPENT[was][1].fetch_max(us, Relaxed);
    }
}

/// This thread's submission has ended: its last stage is noted.
pub(crate) fn stage_end() {
    stage(usize::MAX);
}

/// Also report shorter spikes if at least this long and twice the usual frame.
const LONG_US: u64 = 60_000;
/// Bound only relative spikes. Every interval above 100 ms stays visible.
const MOST: u64 = 600;

/// Whether a frame of `us` is said where `usual` is the usual one.
fn long(us: u64, usual: u64) -> bool {
    us > 100_000 || (usual != 0 && us >= LONG_US && us >= usual * 2)
}

/// The usual frame after one of `us`: follows slowly, and a long frame
/// counts as twice the usual one, so a hitch does not hide the next.
fn follow(usual: u64, us: u64) -> u64 {
    if usual == 0 { us } else { (usual * 15 + us.min(usual * 2)) / 16 }
}

pub(crate) fn field() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("LARP_ROUND3_FIELD").as_deref() == Ok("1"))
}

// Completed spans since the previous snapshot, clipped to this Present interval.
// Gross preparation includes settle time. A crossing span is a lower bound,
// not an attempt to reassign work to a frame already reported.
type Edge = (Instant, usize, i32);
static EDGES: std::sync::Mutex<(Vec<Edge>, u64)> = std::sync::Mutex::new((Vec::new(), 0));

#[derive(Clone, Copy)]
pub(crate) enum Span { Prep, Wait, Build }

pub(crate) fn interval(kind: Span, start: Instant, end: Instant) {
    if !field() || end <= start { return; }
    let mut spans = EDGES.lock().unwrap_or_else(|e| e.into_inner());
    if spans.0.len() >= 1024 {
        spans.1 += 1;
    } else {
        spans.0.extend([(start, kind as usize, 1), (end, kind as usize, -1)]);
    }
}

// Unions of prep, PSO waits, PSO builds, prep+wait, prep+build, wait+build.
// Waiters on the same publication contribute once to elapsed wall time.
fn coverage(edges: &mut [Edge], from: Instant, to: Instant) -> [u64; 7] {
    edges.sort_unstable();
    let mut active = [0i32; 3];
    let mut ns = [0u64; 7];
    let mut last = from;
    for &(t, k, delta) in edges.iter() {
        let t = t.clamp(from, to);
        let dt = t.duration_since(last).as_nanos() as u64;
        let [a,b,c] = active.map(|v| v > 0);
        for (sum, on) in ns.iter_mut().zip([a,b,c,a && b,a && c,b && c,false]) {
            if on { *sum += dt; }
        }
        active[k] += delta;
        last = t;
    }
    ns.map(|v| v / 1000)
}

#[cfg(test)]
#[test]
fn drive_5893_four_waiters_share_one_wall_interval() {
    let t = Instant::now();
    let at = |ms| t + std::time::Duration::from_millis(ms);
    let mut edges = Vec::new();
    for ms in [2245,2248,2288,2288] {
        edges.extend([(at(2288-ms),1,1),(at(2288),1,-1)]);
    }
    edges.extend([(at(0),2,1),(at(2287),2,-1),(at(2280),0,1),(at(2400),0,-1)]);
    assert_eq!(coverage(&mut edges, t, at(2322)),
        [42_000,2_288_000,2_287_000,8_000,7_000,2_287_000,0]);
}

// Reuse existing timers. No new timestamps, GPU queries or locks per draw.
// Stage totals are CPU thread work, not independent pieces of wall time.
#[derive(Default)]
struct FrameWindow {
    count: u64,
    elapsed: u64,
    empty: u64,
    within_20: u64,
    within_25: u64,
    over_50: u64,
    work: [u64; KINDS],
    stages: [u64; STAGES],
    overlap: [u64; 7],
}
impl FrameWindow {
    fn add(&mut self, us: u64, idle: u64, spent: &[[u64; 3]; KINDS], stages: &[[u64; 2]; STAGES]) {
        self.count += 1;
        self.elapsed += us;
        self.empty += idle.min(us);
        self.within_20 += u64::from(us <= 20_000);
        self.within_25 += u64::from(us <= 25_000);
        self.over_50 += u64::from(us > 50_000);
        for (sum, s) in self.work.iter_mut().zip(spent) { *sum += s[1]; }
        for (sum, s) in self.stages.iter_mut().zip(stages) { *sum += s[0]; }
    }
}

fn capture_window(us: u64, idle: u64, spent: &[[u64; 3]; KINDS], stages: &[[u64; 2]; STAGES], overlap: [u64; 7]) {
    if !field() { return; }
    thread_local! {
        static WINDOW: std::cell::RefCell<FrameWindow> = std::cell::RefCell::default();
    }
    WINDOW.with_borrow_mut(|w| {
        w.add(us, idle, spent, stages);
        for (sum, value) in w.overlap.iter_mut().zip(overlap) { *sum += value; }
        if w.elapsed < 5_000_000 { return; }
        let avg = |n: u64| n / w.count;
        let stage_us = w.stages.map(avg);
        tracing::info!(
            frames = w.count, elapsed_us = w.elapsed, queue_empty_us = avg(w.empty),
            real_le_20ms = w.within_20, real_le_25ms = w.within_25, real_gt_50ms = w.over_50,
            pso_us = avg(w.work[What::Pipeline as usize]), prep_us = avg(w.work[What::Prepared as usize]),
            present_us = avg(w.work[What::Present as usize]),
            wall_prep_us = avg(w.overlap[0]), wall_wait_us = avg(w.overlap[1]), wall_build_us = avg(w.overlap[2]),
            prep_wait_us = avg(w.overlap[3]), prep_build_us = avg(w.overlap[4]), wait_build_us = avg(w.overlap[5]),
            spans_dropped = w.overlap[6], stage_us = ?stage_us,
            "round3.2 real frames and submission averages"
        );
        *w = FrameWindow::default();
    });
}

#[cfg(test)]
#[test]
fn frame_window_counts_boundaries_and_thread_work() {
    let mut w = FrameWindow::default();
    for dt in [19_999,20_000,20_001,25_000,25_001,50_000,50_001] {
        w.add(dt,dt+11,&[[1,32,12]; KINDS],&[[10,2]; STAGES]);
    }
    assert_eq!((w.count,w.within_20,w.within_25,w.over_50), (7,2,4,1));
    assert_eq!(w.elapsed,w.empty);
    assert_eq!(w.stages,[70; STAGES]);
    assert_eq!(w.work,[224; KINDS]);
}

/// A frame was presented `us` microseconds after the one before; of them the
/// card had `idle` with nothing of ours to run.
pub(crate) fn frame(us: u64, idle: u64, from: Instant, to: Instant) {
    static USUAL: AtomicU64 = AtomicU64::new(0);
    static SAID: AtomicU64 = AtomicU64::new(0);
    let spent = SPENT.each_ref().map(|s| s.each_ref().map(|n| n.swap(0, Relaxed)));
    let stages = STAGE_SPENT.each_ref().map(|s| s.each_ref().map(|n| n.swap(0, Relaxed)));
    let mut overlap = [0; 7];
    if field() {
        let mut spans = EDGES.lock().unwrap_or_else(|e| e.into_inner());
        overlap = coverage(&mut spans.0, from, to);
        overlap[6] = std::mem::take(&mut spans.1);
        spans.0.clear();
    }
    capture_window(us, idle, &spent, &stages, overlap);
    let usual = USUAL.load(Relaxed);
    USUAL.store(follow(usual, us), Relaxed);
    if !long(us, usual) || (us <= 100_000 && SAID.fetch_add(1, Relaxed) >= MOST) {
        return;
    }
    tracing::info!(frame = crate::frame::current(), interval_us = us, queue_idle_us = idle.min(us),
        pso_thread_us = spent[What::Pipeline as usize][1], pso_max_us = spent[What::Pipeline as usize][2],
        lock_us = stages[0][0], small_us = stages[12][0], overlap_us = ?overlap,
        "{}{}", line(us, usual, idle, &spent), stage_text(&stages));
}

fn line(us: u64, usual: u64, idle: u64, spent: &[[u64; 3]; KINDS]) -> String {
    use std::fmt::Write;
    let ms = |us: u64| us as f64 / 1000.0;
    let mut text = format!(
        "long frame: {:.0} ms (usual {:.0}); the card had nothing to run for {:.0} ms of it",
        ms(us),
        ms(usual),
        ms(idle.min(us))
    );
    let mut kinds: Vec<usize> = (0..KINDS).filter(|&i| spent[i][1] >= 1000).collect();
    kinds.sort_by_key(|&i| std::cmp::Reverse(spent[i][1]));
    if kinds.is_empty() {
        text.push_str("; nothing of the layer's took 1 ms (the game's own work, its files, or another program)");
        return text;
    }
    text.push_str("; summed over the threads:");
    for (n, &i) in kinds.iter().enumerate() {
        let [times, all, longest] = spent[i];
        let comma = if n == 0 { "" } else { "," };
        let _ = write!(text, "{comma} {} {:.0} ms ({times} times, longest {:.0})", NAMES[i], ms(all), ms(longest));
    }
    text
}

/// The three stages of the frame's submissions that took longest, those of 1 ms and more.
fn stage_text(stages: &[[u64; 2]; STAGES]) -> String {
    use std::fmt::Write;
    let mut longest: Vec<usize> = (0..STAGES).filter(|&i| stages[i][0] >= 1000).collect();
    if longest.is_empty() {
        return String::new();
    }
    longest.sort_by_key(|&i| std::cmp::Reverse(stages[i][0]));
    let mut text = String::from("; of the submissions:");
    for (n, &i) in longest.iter().take(3).enumerate() {
        let comma = if n == 0 { "" } else { "," };
        let _ = write!(
            text,
            "{comma} {} {:.0} ms (longest {:.0})",
            STAGE_NAMES[i],
            stages[i][0] as f64 / 1000.0,
            stages[i][1] as f64 / 1000.0
        );
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stages_are_said_longest_first_and_three_at_most() {
        let mut stages = [[0; 2]; STAGES];
        assert_eq!(stage_text(&stages), "");
        stages[6] = [50_000, 48_000];
        stages[5] = [9_000, 9_000];
        stages[14] = [2_000, 1_000];
        stages[9] = [1_500, 1_500];
        stages[0] = [900, 900];
        let text = stage_text(&stages);
        assert!(text.starts_with("; of the submissions: the lists' steps (copies, refreshes, fills) 50 ms (longest 48), asking"));
        assert!(text.contains("execute and signal 2 ms") && !text.contains("snapshots") && !text.contains("lock"));
    }

    #[test]
    fn a_frame_is_long_beside_the_usual_one() {
        assert!(long(500_000, 0));
        assert!(long(100_001, 62_000));
        assert!(!long(100_000, 62_000));
        assert!(!long(59_000, 16_000));
        assert!(!long(70_000, 40_000));
        assert!(long(70_000, 30_000));
    }

    #[test]
    fn a_hitch_moves_the_usual_frame_little() {
        let mut usual = follow(0, 30_000);
        assert_eq!(usual, 30_000);
        usual = follow(usual, 900_000);
        assert!(usual < 32_000);
        for _ in 0..200 {
            usual = follow(usual, 16_000);
        }
        assert!((15_900..17_000).contains(&usual));
    }

    #[test]
    fn the_line_names_the_largest_first() {
        let mut spent = [[0; 3]; KINDS];
        let none = line(100_000, 30_000, 80_000, &spent);
        assert!(none.contains("long frame: 100 ms (usual 30)") && none.contains("the game's own work"));
        spent[What::Pipeline as usize] = [2, 40_000, 30_000];
        spent[What::Texture as usize] = [5, 70_000, 20_000];
        spent[What::Present as usize] = [1, 300, 300];
        let text = line(100_000, 30_000, 80_000, &spent);
        assert!(text.find("making textures 70 ms (5 times, longest 20)") < text.find("waiting for pipelines 40 ms"));
        assert!(!text.contains("in Present"));
    }
}
