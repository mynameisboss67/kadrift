//! The performance panel, in a corner of the output: the title's frame rate and frame time over
//! the last second (with the rate frame generation presents at, while it runs, in brackets after
//! the title's) and a graph of the last frames' times, the same pair for the slowest hundredth and
//! thousandth of the last minute's frames and for its longest frame, how busy the card is and what
//! a frame copies, the process's and the card's memory (the card's as use / the limit of the kept
//! textures / budget), what of the card's memory each of the layer's pools holds
//! (`crate::hostmem`), and the host pipelines made and being made. F9 (`larp_hle`'s gameinput)
//! goes through its sizes: medium (this panel), small (one line painted by [`super::painted`] at
//! the middle of the top: the rate, frame generation's, the frame time and the 1 % low, how busy
//! the card is, its memory and the game's) and off.
//! Shown from the start with `LARP_PERF_OVERLAY` (`mini` or `small`, or `1` or `medium`). The settings menu, in the middle, shows
//! beside it.
//!
//! Hidden, a present reads one atomic here (and, at most every 50 ms, F9: [`poll_key`]). Shown, each of the title's frames at the host's present
//! notes its time ([`frame`]), and four times a second the panel is made anew from counts kept
//! elsewhere: atomics, the frame line's per-second figures ([`second`]) and the system's memory
//! queries; no lock of the submission path is taken.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

mod readout;
pub use readout::{VideoMemory, queue_percent};

static VIDEO: std::sync::LazyLock<readout::Latest> = std::sync::LazyLock::new(Default::default);

/// hostmem::second already queried DXGI; no UI path requests its own sample.
/// The Host is a singleton. Read dedicated memory once for this host; a 0
/// result from Host::adapter_memory cannot be distinguished from query failure.
pub(crate) fn publish_video(groups: Option<[[u64; 4]; 2]>) {
    static CAPACITY: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let dedicated = crate::host::host().and_then(|h| *CAPACITY.get_or_init(|| {
        std::num::NonZeroU64::new(h.adapter_memory()).map(std::num::NonZeroU64::get)
    }));
    VIDEO.set(VideoMemory::sample(groups, dedicated, |budget, used| {
        crate::cardmem::Figures::from_dxgi(budget, used).target()
    }));
}

pub(super) fn video() -> VideoMemory { VIDEO.get() }

/// The panel's size: off, small or medium.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Size {
    Off = 0,
    Small = 1,
    Medium = 2,
}

impl Size {
    pub fn of(n: u32) -> Size {
        match n % 3 {
            1 => Size::Small,
            2 => Size::Medium,
            _ => Size::Off,
        }
    }

    /// The size after `n` presses of F9 from off: the panel, its short form, off.
    fn at_press(n: u32) -> Size {
        match n % 3 {
            1 => Size::Medium,
            2 => Size::Small,
            _ => Size::Off,
        }
    }

    /// The presses of F9 from off that show this size ([`Size::at_press`]).
    fn presses(self) -> u32 {
        match self {
            Size::Off => 0,
            Size::Medium => 1,
            Size::Small => 2,
        }
    }
}

/// Presses of F9 so far (the size is this modulo 3, [`Size::of`]), with the environment's start
/// size; [`UNREAD`] until the environment was read.
static TOGGLES: AtomicU32 = AtomicU32::new(UNREAD);
const UNREAD: u32 = u32::MAX;

/// [`TOGGLES`], read from the environment the first time.
fn toggles() -> u32 {
    let t = TOGGLES.load(Ordering::Acquire);
    if t != UNREAD {
        return t;
    }
    let start = match std::env::var("LARP_PERF_OVERLAY").unwrap_or_default().trim().to_ascii_lowercase().as_str() {
        "" | "0" | "off" => Size::Off,
        "mini" | "small" => Size::Small,
        _ => Size::Medium,
    };
    let _ = TOGGLES.compare_exchange(UNREAD, start.presses(), Ordering::AcqRel, Ordering::Acquire);
    TOGGLES.load(Ordering::Acquire)
}

/// The panel's size now.
pub fn size() -> Size {
    Size::at_press(toggles())
}

/// Whether F9 is held, as last seen.
static HELD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// F9 seen held or not (by the title's input or by [`poll_key`]): a press shows the next size.
pub fn key(held: bool) {
    if HELD.swap(held, Ordering::AcqRel) != held && held {
        toggle();
    }
}

/// F9 read while the game's window has the focus, at most every [`POLL_EVERY_MS`]: the title does not
/// poll its input at every moment (at the start, while it loads), and a press then was lost. (A
/// press is held for longer than that, and the queries are system calls: not made at each present.)
fn poll_key() {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && now - last < POLL_EVERY_MS {
        return;
    }
    LAST.store(now, Ordering::Relaxed);
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut pid = 0u32;
    // SAFETY: plain queries of the foreground window and the key's state.
    let ours = unsafe {
        let window = GetForegroundWindow();
        !window.is_invalid() && GetWindowThreadProcessId(window, Some(&mut pid)) != 0 && pid == std::process::id()
    };
    if ours {
        // With Ctrl the key is another's (`crate::fgrecord` records frames at Ctrl+F9): not a press
        // for the panel.
        // SAFETY: as above.
        let (f9, ctrl) = unsafe { (GetAsyncKeyState(0x78) as u16 & 0x8000 != 0, GetAsyncKeyState(0x11) as u16 & 0x8000 != 0) };
        key(f9 && !ctrl);
    }
}

/// A row a test switch shows in the panel while it is on, under the session: its label and what it
/// stands at (the threads' priority that Ctrl+F8 changes, `larp_hle`'s placement).
static TEST: std::sync::Mutex<Option<(String, String)>> = std::sync::Mutex::new(None);

/// Sets [`TEST`]'s row.
pub fn test_row(label: &str, value: &str) {
    *TEST.lock().unwrap_or_else(|e| e.into_inner()) = Some((label.to_owned(), value.to_owned()));
}

/// The time between two readings of F9 by [`poll_key`].
const POLL_EVERY_MS: u64 = 50;

/// The next size: the panel, its short form, off, and the panel again.
pub fn toggle() {
    toggles();
    // Under the sampler's lock, so that a panel being made as it is hidden
    // is not shown after.
    let _sampler = sampler::lock();
    let now = Size::at_press(TOGGLES.fetch_add(1, Ordering::AcqRel).wrapping_add(1));
    // What showed is taken away at every change: the sizes have places of their own (the corner, the
    // middle of the top), and the picture of the size left would show at the new one's place until
    // the new one is made.
    super::hide_corner();
    super::painted::sized(now);
}

/// Shows the panel at `size` from now on (the settings menu): as F9 would after enough presses.
pub fn set_size(size: Size) {
    let t = toggles();
    let _sampler = sampler::lock();
    let ahead = (size.presses() + 3 - t % 3) % 3;
    if ahead == 0 {
        return;
    }
    TOGGLES.store(t + ahead, Ordering::Release);
    super::hide_corner();
    super::painted::sized(size);
}

/// Sessions of the panel so far: one more each time it shows after being off, so that its history
/// starts anew then but not from size to size.
fn session(t: u32) -> u32 {
    // Each round of three presses is one session; the start size counts as the first round's.
    t / 3
}

/// Frame generation now: frames shown for each of the title's (0: off), its name, whether it is
/// AMD's (one added to each), and whether Streamline presents the generated frames (our presents
/// then count only the title's).
pub(super) fn generation() -> (u32, &'static str, bool, bool) {
    // larp-amd: Intel's swap chain (`crate::xefg`) shows its own count of pictures for each the
    // layer presents; Streamline's path is LarpCity's only.
    if let Some((_, shown_each)) = crate::xefg::status() {
        return (shown_each, "XeSS", false, false);
    }
    match crate::dlssfg::observed_running() {
        Some(g) => (
            crate::dlssfg::generated_each() + 1,
            g.name(),
            matches!(g, crate::dlssfg::Generator::Fsr),
            false,
        ),
        None => (0, "", false, false),
    }
}

/// Swap chain presents so far, on either path (the title's frames, and
/// frame generation's own with them).
static PRESENTS: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy)]
pub(super) struct PresentCounts {
    pub(super) presents: u64,
    pub(super) xess_generated: u64,
}

fn present_counts() -> PresentCounts {
    PresentCounts {
        presents: PRESENTS.load(Ordering::Relaxed),
        xess_generated: crate::xefg::generated_frames(),
    }
}

/// A swap chain present was made.
pub(crate) fn presented() {
    PRESENTS.fetch_add(1, Ordering::Relaxed);
}

/// The frame line's figures of its last second, as f32 bits (NaN before
/// the first): the card's busy share in percent (NaN too while it is not
/// known), and the megabytes of title memory a frame copied.
static BUSY: AtomicU32 = AtomicU32::new(u32::MAX);
static COPIED: AtomicU32 = AtomicU32::new(u32::MAX);

/// The frame line's figures of the second just counted (`host`'s meter).
pub(crate) fn second(busy_percent: Option<f64>, copied_mb: f64) {
    BUSY.store(
        (busy_percent.unwrap_or(f64::NAN) as f32).to_bits(),
        Ordering::Relaxed,
    );
    COPIED.store((copied_mb as f32).to_bits(), Ordering::Relaxed);
}

/// How busy the card was in the frame line's last second, in percent, once it is known.
pub(super) fn busy() -> Option<f32> {
    let busy = f32::from_bits(BUSY.load(Ordering::Relaxed));
    (!busy.is_nan()).then_some(busy)
}

pub(crate) use sampler::frame;

/// Frame times (ms) for the 1% low, 0.1% low, and longest frame. Both F9
/// panels use the mean duration of the slowest fraction of title frames.
pub(super) fn frame_lows(times: impl ExactSizeIterator<Item = f32>) -> Option<[f32; 3]> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    let mut samples: Vec<_> = times.collect();
    let one = count.div_ceil(100);
    let tenth = count.div_ceil(1000);
    let descending = |a: &f32, b: &f32| b.total_cmp(a);
    samples.select_nth_unstable_by(one - 1, descending);
    let tail = &mut samples[..one];
    tail.sort_unstable_by(descending);
    Some([tail.iter().sum::<f32>() / one as f32, tail[..tenth].iter().sum::<f32>() / tenth as f32, tail[0]])
}

#[cfg(test)]
#[test]
fn frame_lows_match_the_sorted_tail_across_cutoffs_and_ties() {
    for n in [0usize, 99, 100, 101, 200, 999, 1000, 1001, 3600] {
        let mut times: Vec<_> = (0..n).map(|i| (i * 37 % 53 + 5) as f32).collect();
        let got = frame_lows(times.iter().copied());
        if n < 100 {
            assert_eq!(got, None);
            continue;
        }
        times.sort_by(|a, b| b.total_cmp(a));
        let mean = |k: usize| times[..k].iter().sum::<f32>() / k as f32;
        assert_eq!(got, Some([mean(n.div_ceil(100)), mean(n.div_ceil(1000)), times[0]]));
    }
}

mod sampler {
    use std::collections::VecDeque;
    use std::sync::{Mutex, MutexGuard, OnceLock};
    use std::time::{Duration, Instant};

    use super::super::{Band, Panel, Row, Span, Tone};
    use crate::hostmem::{Place, Pool};
    use super::{BUSY, COPIED, Ordering, PresentCounts, Size, TOGGLES, present_counts, toggles};

    /// The panel's width in characters, enough for "resolution" and a
    /// render and output size of 4K. The graph has a bar for each three
    /// pixels of it before scaling ([`GRAPH`] frames).
    const COLUMNS: u16 = 36;
    const GRAPH: usize = COLUMNS as usize * 4;
    /// How often the panel is made anew.
    const REFRESH: Duration = Duration::from_millis(250);
    /// The frames the rate and the time are of: the last second's.
    const RATE_OVER_MS: f32 = 1000.0;
    /// The frames the lows and the longest frame are of: the last minute's.
    const LOWS_OVER_MS: f32 = 60_000.0;
    /// The lows have a figure from this many frames on.
    const LOWS_LEAST: usize = 100;
    /// The samples of the presents' count the presented rate is over (the
    /// last second's, at [`REFRESH`]).
    const PRESENT_SAMPLES: usize = 5;
    /// How long after its count last moved ray tracing or the layer's
    /// upscaler counts as running.
    const LIVE: Duration = Duration::from_secs(1);

    /// A count kept elsewhere that grows while something runs, and when
    /// the panel last saw it move.
    struct Seen {
        count: u64,
        moved: Option<Instant>,
    }

    impl Seen {
        /// From the count as it stands: what moved before the panel showed
        /// does not count.
        fn new(count: u64) -> Self {
            Seen { count, moved: None }
        }

        /// Whether the count moved in the last [`LIVE`].
        fn live(&mut self, count: u64, now: Instant) -> bool {
            if count != self.count {
                (self.count, self.moved) = (count, Some(now));
            }
            self.moved.is_some_and(|at| now.duration_since(at) < LIVE)
        }
    }

    /// What the panel is made from, kept while it shows.
    pub(super) struct Sampler {
        /// The [`TOGGLES`] it was started at: shown again, it starts anew.
        toggles: u32,
        last: Instant,
        /// The last frames' times, milliseconds, oldest first.
        times: VecDeque<f32>,
        /// The times of the last [`LOWS_OVER_MS`] of frames, oldest first,
        /// and their sum.
        minute: VecDeque<f32>,
        minute_ms: f32,
        refreshed: Option<Instant>,
        /// The presents' count at the last refreshes, oldest first.
        presents: VecDeque<(Instant, PresentCounts)>,
        /// The host's builds of the title's ray-tracing structures, and
        /// the dispatches of the layer's upscaler.
        rt: Seen,
        upscales: Seen,
    }

    static SAMPLER: Mutex<Option<Sampler>> = Mutex::new(None);

    pub(super) fn lock() -> MutexGuard<'static, Option<Sampler>> {
        SAMPLER.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// One of the title's frames reached the host's present (on either
    /// path).
    pub(crate) fn frame() {
        super::kto_sample();
        super::poll_key();
        let size = Size::at_press(toggles());
        if size == Size::Off {
            return;
        }
        if size == Size::Small {
            // (The small panel is painted: its record is `painted`'s.)
            super::super::painted::frame(present_counts());
            return;
        }
        let mut held = lock();
        let t = TOGGLES.load(Ordering::Acquire);
        if Size::at_press(t) != Size::Medium {
            return;
        }
        let now = Instant::now();
        if held.as_ref().is_none_or(|s| s.toggles != t) {
            *held = Some(Sampler {
                toggles: t,
                last: now,
                times: VecDeque::with_capacity(GRAPH + 1),
                minute: VecDeque::new(),
                minute_ms: 0.0,
                refreshed: None,
                presents: VecDeque::with_capacity(PRESENT_SAMPLES + 1),
                rt: Seen::new(crate::rt::activity().0),
                upscales: Seen::new(crate::dlss::last_upscale().0),
            });
        }
        let s = held.as_mut().expect("made above");
        if s.refreshed.is_some() {
            let ms = now.duration_since(s.last).as_secs_f32() * 1000.0;
            s.times.push_back(ms);
            if s.times.len() > GRAPH {
                s.times.pop_front();
            }
            s.minute.push_back(ms);
            s.minute_ms += ms;
            while s.minute.len() > 1 && s.minute_ms - s.minute[0] >= LOWS_OVER_MS {
                s.minute_ms -= s.minute.pop_front().unwrap_or(0.0);
            }
        }
        s.last = now;
        if s.refreshed.is_some_and(|at| now.duration_since(at) < REFRESH) {
            return;
        }
        s.refreshed = Some(now);
        s.presents.push_back((now, present_counts()));
        if s.presents.len() > PRESENT_SAMPLES {
            s.presents.pop_front();
        }
        let panel = s.panel(now);
        super::super::show_in_corner(panel);
    }

    fn span(column: u16, text: impl Into<String>, tone: Tone) -> Span {
        Span {
            column,
            text: text.into(),
            tone,
        }
    }

    /// A span that ends at the panel's right edge.
    fn right(text: impl Into<String>, tone: Tone) -> Span {
        let text = text.into();
        span(COLUMNS.saturating_sub(larp_core::i18n::display_width(&text) as u16), text, tone)
    }

    /// `text` cut to `width` columns.
    fn fit(text: &str, width: usize) -> String {
        let mut used = 0;
        text.chars()
            .take_while(|&c| {
                used += larp_core::i18n::char_width(c);
                used <= width
            })
            .collect()
    }

    /// A row of a name at the left and a value at the right, the name cut
    /// where it would run into the value.
    fn pair(name: &str, name_tone: Tone, value: impl Into<String>, tone: Tone) -> Row {
        let value = value.into();
        let room = usize::from(COLUMNS).saturating_sub(larp_core::i18n::display_width(&value) + 1);
        Row {
            band: Band::Plain,
            spans: vec![span(0, fit(name, room), name_tone), right(value, tone)],
        }
    }

    /// A row of a label at the left and its value at the right.
    fn line(label: &str, value: impl Into<String>, tone: Tone) -> Row {
        pair(label, Tone::Dim, value, tone)
    }

    /// A row of a processor's or a card's name and its figures: without
    /// its maker's name where the whole does not fit.
    fn device(name: &str, value: String) -> Row {
        let room = usize::from(COLUMNS).saturating_sub(larp_core::i18n::display_width(&value) + 1);
        let name = match name.split_once(' ') {
            Some((maker, rest)) if larp_core::i18n::display_width(name) > room && matches!(maker, "AMD" | "Intel" | "NVIDIA") => rest,
            _ => name,
        };
        pair(name, Tone::Text, value, Tone::Value)
    }

    /// A name as a processor's brand string or a card's driver gives it,
    /// without the trademark marks, the clock, the core count, the
    /// generation, the integrated graphics and words that say nothing.
    fn bare(name: &str) -> String {
        let name = name.replace("(R)", "").replace("(TM)", "").replace("(tm)", "");
        let name = [" @", " w/", " with "].iter().fold(name.as_str(), |n, &cut| n.split(cut).next().unwrap_or(n));
        // "13th" of "13th Gen Intel Core i7-13700K".
        let ordinal = |w: &str| {
            ["st", "nd", "rd", "th"]
                .iter()
                .any(|s| w.strip_suffix(s).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
        };
        name.split_whitespace()
            .filter(|w| !w.ends_with("-Core") && !matches!(*w, "Processor" | "CPU" | "Gen") && !ordinal(w))
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// The processor's name, from its brand string (CPUID).
    fn cpu_name() -> &'static str {
        static NAME: OnceLock<String> = OnceLock::new();
        NAME.get_or_init(|| {
            use std::arch::x86_64::__cpuid;
            // SAFETY: (where the intrinsic is unsafe) CPUID is there on
            // every x86-64 processor, and its leaves past the highest it
            // names give no fault, only figures of no meaning.
            #[allow(unused_unsafe)]
            let cpuid = |leaf: u32| unsafe { __cpuid(leaf) };
            if cpuid(0x8000_0000).eax < 0x8000_0004 {
                return "CPU".to_owned();
            }
            let raw: Vec<u8> = (0x8000_0002u32..=0x8000_0004)
                .flat_map(|leaf| {
                    let r = cpuid(leaf);
                    [r.eax, r.ebx, r.ecx, r.edx].into_iter().flat_map(u32::to_le_bytes)
                })
                .take_while(|&b| b != 0)
                .collect();
            let name = bare(&String::from_utf8_lossy(&raw));
            if name.is_empty() { "CPU".to_owned() } else { name }
        })
    }

    /// The card's name as its driver gives it, without its maker's name;
    /// `None` until the host's device is made.
    fn gpu_name() -> Option<&'static str> {
        static NAME: OnceLock<String> = OnceLock::new();
        if let Some(name) = NAME.get() {
            return Some(name);
        }
        let name = bare(&crate::host::host()?.adapter_name());
        let name = name.strip_prefix("AMD ").or_else(|| name.strip_prefix("NVIDIA ")).unwrap_or(&name);
        Some(NAME.get_or_init(|| if name.is_empty() { "GPU".to_owned() } else { name.to_owned() }))
    }

    /// The PC's memory: the share in use (percent, as the system gives it),
    /// the bytes in use, and the memory installed (the system can use a
    /// little less of it).
    fn ram() -> Option<(u32, u64, u64)> {
        use windows_sys::Win32::System::SystemInformation::{
            GetPhysicallyInstalledSystemMemory, GlobalMemoryStatusEx, MEMORYSTATUSEX,
        };
        // SAFETY: plain data the call fills in.
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
        // SAFETY: a sized structure.
        if unsafe { GlobalMemoryStatusEx(&mut m) } == 0 {
            return None;
        }
        static INSTALLED: OnceLock<u64> = OnceLock::new();
        let installed = *INSTALLED.get_or_init(|| {
            let mut kb = 0u64;
            // SAFETY: a valid out pointer.
            if unsafe { GetPhysicallyInstalledSystemMemory(&mut kb) } != 0 { kb << 10 } else { 0 }
        });
        let installed = if installed > 0 { installed } else { m.ullTotalPhys };
        Some((m.dwMemoryLoad, m.ullTotalPhys.saturating_sub(m.ullAvailPhys), installed))
    }

    /// The time since the process started, as h:mm:ss.
    fn session() -> Option<String> {
        use windows_sys::Win32::Foundation::FILETIME;
        use windows_sys::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        static STARTED: OnceLock<Option<u64>> = OnceLock::new();
        let started = (*STARTED.get_or_init(|| {
            let zero = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
            // SAFETY: our own process and four valid out pointers.
            let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) } != 0;
            ok.then(|| ticks(created))
        }))?;
        let mut now = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
        // SAFETY: a valid out pointer.
        unsafe { GetSystemTimePreciseAsFileTime(&mut now) };
        let s = ticks(now).saturating_sub(started) / 10_000_000;
        Some(format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60))
    }

    /// FSR with the version AMD's runtime names, after its major version:
    /// "FSR 4 (4.0.2)".
    fn fsr(version: Option<String>) -> String {
        let Some(v) = version else { return "FSR".to_owned() };
        match v.split('.').next().filter(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit())) {
            Some(major) => format!("FSR {major} ({v})"),
            None => format!("FSR ({v})"),
        }
    }

    /// The settings' upscaler modes (`larp_game`'s `upscaler_mode`): the
    /// part of the output's side the title renders, and the key of each's
    /// name.
    const MODES: [(f64, &str); 5] = [
        (1.0, "menu.choice.native"),
        (2.0 / 3.0, "menu.choice.quality"),
        (0.58, "menu.choice.balanced"),
        (0.5, "menu.choice.performance"),
        (1.0 / 3.0, "menu.choice.ultra_performance"),
    ];
    /// How many pixels of the output's width the render width may lie from
    /// its mode's: half the 16 of the grid it is put on (`crate::dlss`),
    /// and a little.
    const MODE_NEAR_PIXELS: f64 = 8.5;

    /// The key of the name of the settings' mode a render width is of for
    /// an output width; `None` for another part (one asked for in the
    /// environment, or the full size).
    fn mode_key(render: u32, output: u32) -> Option<&'static str> {
        let part = f64::from(render) / f64::from(output.max(1));
        let near = MODE_NEAR_PIXELS / f64::from(output.max(1));
        MODES.iter().find(|m| (m.0 - part).abs() <= near).map(|m| m.1)
    }

    /// A frame time as the rate it makes and itself, in the columns every
    /// such row shares: "<rate> fps  <time> ms", the time with a decimal
    /// under 100 ms.
    fn rate_and_time(ms: f32) -> String {
        let time = if ms < 99.95 { format!("{ms:.1}") } else { format!("{ms:.0}") };
        format!("{:>3.0} fps {time:>6} ms", 1000.0 / ms.max(0.001))
    }

    fn gb(bytes: u64) -> f64 {
        bytes as f64 / f64::from(1u32 << 30)
    }

    fn vram_rows(used: u64, target: Option<u64>, budget: u64) -> [Row; 2] {
        let tone = if used > budget { Tone::Fixed } else { Tone::Value };
        let used = gb(used);
        let usage = match target.map(gb) {
            Some(target) => {
                // Keep both figures within four columns, even on cards over 99 GB.
                let precision = usize::from(used.max(target) < 99.95);
                format!("used {used:.precision$}  target {target:.precision$} GB")
            }
            None => format!("used {used:.1} GB"),
        };
        [line("VRAM", usage, tone), line("DXGI budget", format!("{:.1} GB", gb(budget)), Tone::Value)]
    }

    /// A size as the pools' rows give it: GB with a decimal from 1 GB on,
    /// else MB.
    fn size(bytes: u64) -> String {
        if bytes >= 1 << 30 { format!("{:.1} GB", gb(bytes)) } else { format!("{} MB", bytes >> 20) }
    }

    /// A pool's colour, distinct from the others' on the panel's dark
    /// ground.
    fn colour(pool: Pool) -> [u8; 3] {
        match pool {
            Pool::Streamed => [86, 156, 255],
            Pool::Textures => [255, 146, 72],
            Pool::Copies => [96, 206, 124],
            Pool::FedHeap => [236, 206, 76],
            Pool::Geometry => [184, 124, 255],
            Pool::RayTracing => [255, 98, 124],
            Pool::Bind => [80, 214, 214],
            Pool::FrameGen => [244, 124, 206],
            Pool::Sharpen => [140, 232, 176],
            Pool::RayReconstruction => [129, 140, 248],
            Pool::Upload => [168, 196, 92],
            Pool::ReadBack => [204, 164, 126],
            Pool::Diagnostics => [164, 164, 196],
            Pool::AliasPool => [226, 232, 120],
        }
    }

    /// The rate frame generation presents at, in the head; and ray tracing,
    /// the layer's upscaler and frame generation while they run.
    const GENERATED: [u8; 3] = [132, 204, 148];

    /// The free space of the layer's heaps, what is under [`ROW_LEAST`]
    /// together, and the card's memory no pool names.
    const FREE: [u8; 3] = [112, 132, 162];
    const OTHER: [u8; 3] = [136, 140, 150];
    const UNNAMED: [u8; 3] = [84, 92, 110];

    /// A pool with less than this on the card has no row of its own.
    const ROW_LEAST: u64 = 64 << 20;

    /// The card's memory by the layer's pools, under the `VRAM` row: a bar
    /// of the pools and the free space of the layer's heaps stacked,
    /// largest first, and the memory no pool names after them, on a scale
    /// whose whole width is the larger of `budget` and `used` (or of what
    /// the pools hold), with a mark at the budget; then, largest first, a
    /// row for each of these of [`ROW_LEAST`] or more, its name in its
    /// colour and its size, with a bar of its share of the same scale
    /// under it; the smaller ones, whatever they are, in one row.
    fn memory(rows: &mut Vec<Row>, budget: u64, used: u64) {
        let a = crate::hostmem::now();
        let mut parts: Vec<(&str, u64, [u8; 3])> =
            a.largest(Place::Card).into_iter().map(|(p, bytes)| (p.name(), bytes, colour(p))).collect();
        if a.free[Place::Card as usize] > 0 {
            parts.push((larp_core::i18n::text("perf.heaps_free"), a.free[Place::Card as usize], FREE));
        }
        parts.sort_by_key(|&(_, bytes, _)| std::cmp::Reverse(bytes));
        let named = a.total(Place::Card);
        let unnamed = used.saturating_sub(named);
        let scale = budget.max(used).max(named).max(1);
        let share = |bytes: u64| (u128::from(bytes) * u128::from(u16::MAX) / u128::from(scale)) as u16;
        let meter = |parts: Vec<(u16, [u8; 3])>, mark: Option<u16>, thick: u8| Row {
            band: Band::Meter { parts, mark, thick },
            spans: Vec::new(),
        };
        let stacked = parts.iter().map(|&(_, bytes, c)| (share(bytes), c)).chain([(share(unnamed), UNNAMED)]).collect();
        rows.push(meter(stacked, Some(share(budget)), 4));
        if unnamed > 0 {
            let at = parts.iter().position(|p| p.1 < unnamed).unwrap_or(parts.len());
            parts.insert(at, (larp_core::i18n::text("perf.unnamed_vram"), unnamed, UNNAMED));
        }
        let small: u64 = parts.iter().filter(|p| p.1 < ROW_LEAST).map(|p| p.1).sum();
        parts.retain(|p| p.1 >= ROW_LEAST);
        if small > 0 {
            parts.push((larp_core::i18n::text("perf.smaller_pools"), small, OTHER));
        }
        for (name, bytes, c) in parts {
            // The remainder's name in the panel's dim tone: its colour is
            // dimmer, as its bar's place is.
            let tone = if c == UNNAMED { Tone::Dim } else { Tone::Rgb(c) };
            let spans = vec![span(0, name, tone), right(size(bytes), Tone::Text)];
            rows.push(Row { band: Band::Plain, spans });
            rows.push(meter(vec![(share(bytes), c)], None, 2));
        }
    }

    impl Sampler {
        fn panel(&mut self, now: Instant) -> Panel {
            // The title's frames: the last second's rate, large, and its
            // frame time; after the rate, in brackets, what the swap chain
            // was given while frame generation runs.
            let each = if crate::dlssfg::observed_running().is_some() { crate::dlssfg::generated_each() } else { 0 };
            let xess = crate::xefg::presents();
            let shown = match (self.presents.front(), self.presents.back()) {
                (Some(&(t0, c0)), Some(&(t1, c1))) if t1 > t0 => {
                    let presents = c1.presents - c0.presents;
                    let extra = c1.xess_generated - c0.xess_generated;
                    let secs = t1.duration_since(t0).as_secs_f64();
                    // Under AMD's swap chain only the title's own pictures
                    // are presented by the layer; the swap chain shows the
                    // generated ones besides (`crate::fsrfg::proxy`).
                    let amd = crate::fsrfg::proxy() && crate::dlssfg::running() == Some(crate::dlssfg::Generator::Fsr);
                    if xess {
                        (extra > 0).then(|| (presents + extra) as f64 / secs)
                    } else {
                        (each > 0).then(|| presents as f64 / secs * if amd { f64::from(each + 1) } else { 1.0 })
                    }
                }
                _ => None,
            };
            let (mut n, mut sum) = (0u32, 0.0f32);
            for &ms in self.times.iter().rev() {
                if sum >= RATE_OVER_MS {
                    break;
                }
                (n, sum) = (n + 1, sum + ms);
            }
            let longest = self.times.iter().copied().fold(0.0f32, f32::max);
            let mut head = Vec::new();
            if n > 0 {
                let rate = format!("{:.0}", n as f32 * 1000.0 / sum);
                let mut after = rate.chars().count() as u16 * 2 + 1;
                head.push(span(0, rate, Tone::Heading));
                if let Some(shown) = shown {
                    let shown = format!("({shown:.0})");
                    let width = shown.chars().count() as u16;
                    head.push(span(after, shown, Tone::Rgb(GENERATED)));
                    after += width + 1;
                }
                head.push(span(after, "fps", Tone::Dim));
                head.push(right(format!("{:.1} ms", sum / n as f32), Tone::Value));
            } else {
                head.push(span(0, "-", Tone::Dim));
                head.push(span(3, "fps", Tone::Dim));
            }
            // The PC and the card: the processor with the process's private
            // memory in the PC's physical memory and the frame time; the
            // memory installed with the share of it in use and its use; the
            // card with how busy it was in the frame line's last second and
            // its own memory in use; and the time since the start.
            let mut rows = Vec::new();
            let video = super::video();
            let text = larp_core::i18n::text;
            let gib = text("perf.gib");
            let [busy, copied] = [&BUSY, &COPIED].map(|v| f32::from_bits(v.load(Ordering::Relaxed)));
            let frame_time = if n > 0 { format!("{:.1} ms", sum / n as f32) } else { "-".to_owned() };
            rows.push(device(cpu_name(), format!("{:.1} {gib}  {frame_time}", gb(crate::host::private_resident()))));
            if let Some((load, used, installed)) = ram() {
                let total = format!("{:.0} {gib} RAM", gb(installed));
                rows.push(pair(&total, Tone::Text, format!("{load}%  {:.1} {gib}", gb(used)), Tone::Value));
            }
            if let Some(name) = gpu_name() {
                let used = video.local_used.map_or_else(|| "—".into(), |v| format!("{:.1} {gib}", gb(v)));
                rows.push(device(name, used));
            }
            // The build the panel is drawn by, embedded by `build.rs`: a bug
            // report can name the version the player saw (issue #427).
            rows.push(line(
                larp_core::i18n::text("perf.version"),
                option_env!("LARP_VERSION").unwrap_or("source"),
                Tone::Dim,
            ));
            if let Some(session) = session() {
                rows.push(line(larp_core::i18n::text("perf.session"), session, Tone::Value));
            }
            if let Some((label, value)) = super::TEST.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                rows.push(line(&label, value, Tone::Fixed));
            }
            rows.push(Row { band: Band::Head, spans: head });
            // The frames' times, a bar each, the top of the graph the
            // longest (at least 33.3 ms, a frame at 30 fps); one more than
            // half again as long as the median is a hitch.
            let mut sorted: Vec<f32> = self.times.iter().copied().collect();
            sorted.sort_by(f32::total_cmp);
            let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
            let top = longest.max(1000.0 / 30.0);
            let bars = self
                .times
                .iter()
                .map(|&ms| {
                    let tone = if ms > 1.5 * median { Tone::Fixed } else { Tone::Value };
                    ((ms / top * 255.0).clamp(0.0, 255.0) as u8, tone)
                })
                .collect();
            rows.push(Row {
                band: Band::Bars(bars),
                spans: Vec::new(),
            });
            // The last minute's frames: the slowest hundredth and the
            // slowest thousandth of them, each as the mean of those
            // frames' times (at least one frame), and the longest.
            let mut slowest: Vec<f32> = self.minute.iter().copied().collect();
            slowest.sort_by(|a, b| b.total_cmp(a));
            let low = |share: f32| {
                let k = ((slowest.len() as f32 * share).ceil() as usize).max(1);
                slowest[..k].iter().sum::<f32>() / k as f32
            };
            if slowest.len() >= LOWS_LEAST {
                rows.push(line(larp_core::i18n::text("perf.1pct_low"), rate_and_time(low(0.01)), Tone::Value));
                rows.push(line(larp_core::i18n::text("perf.01pct_low"), rate_and_time(low(0.001)), Tone::Value));
                rows.push(line(larp_core::i18n::text("perf.longest"), rate_and_time(slowest[0]), Tone::Dim));
            } else {
                for key in ["perf.1pct_low", "perf.01pct_low", "perf.longest"] {
                    rows.push(line(larp_core::i18n::text(key), "-", Tone::Dim));
                }
            }
            // The card's last second, from the frame line.
            rows.push(line(text("perf.gpu_queue"), super::queue_percent(Some(busy)), Tone::Value));
            if copied.is_finite() {
                rows.push(line(text("perf.frame_copy"), format!("{copied:.0} {}", text("perf.mib")), Tone::Value));
            }
            // Memory: the process's private memory in the PC's physical
            // memory (`crate::host::private_resident`); the card's own memory in
            // use, the target the layer aims to stay under
            // (`crate::cardmem`) and the budget, then that memory by the
            // layer's pools ([`memory`]); and the PC's memory shared with
            // the card once it is used.
            rows.push(line("RAM", format!("{:.1} {gib}", gb(crate::host::private_resident())), Tone::Value));
            let over = |used: Option<u64>, budget: Option<u64>| {
                if used.zip(budget).is_some_and(|(u, b)| u > b) { Tone::Fixed } else { Tone::Value }
            };
            rows.push(line("VRAM", video.compact(), over(video.local_used, video.dxgi_budget)));
            let target = video.target.map_or_else(|| "—".into(), |v| format!("{} {}", v >> 20, text("perf.mib")));
            rows.push(line(text("perf.runner_target"), target, Tone::Value));
            if let (Some(budget), Some(used)) = (video.dxgi_budget, video.local_used) {
                memory(&mut rows, budget, used);
            }
            if video.shared_used.is_none_or(|v| v >= 1 << 29) {
                let shared = video.shared_used.zip(video.shared_budget).map_or_else(
                    || "—".into(), |(u, b)| format!("{:.1} / {:.1} {gib}", gb(u), gb(b)),
                );
                rows.push(line(text("perf.shared_budget"), shared, over(video.shared_used, video.shared_budget)));
            }
            // Ray tracing: on while the host builds the title's structures
            // (the title builds its top level every frame while it traces),
            // idle while host ray tracing is set up but built nothing in the
            // last second, off without it.
            let (builds, host_rt) = crate::rt::activity();
            let (rt, rt_tone) = match (self.rt.live(builds, now), host_rt) {
                (true, _) => ("menu.choice.on", Tone::Rgb(GENERATED)),
                (false, true) => ("perf.rt_idle", Tone::Dim),
                (false, false) => ("menu.choice.off", Tone::Dim),
            };
            rows.push(line("RT", larp_core::i18n::text(rt), rt_tone));
            // The upscaler: while the title's upscaler dispatches reached
            // the layer in the last second, the one of the last (FSR with
            // the version AMD's runtime runs), its mode and its render and
            // output size; else the title's own, or, dim, the one the title
            // was last told (it upscales nothing now).
            let (dispatches, kind, [rw, rh, ow, oh]) = crate::dlss::last_upscale();
            let upscaling = self.upscales.live(dispatches, now);
            let named = |kind: u32| match kind {
                crate::dlss::DLSS => "DLSS".to_owned(),
                crate::dlss::FSR => fsr(crate::fsr::version()),
                crate::dlss::XESS => "XeSS".into(),
                _ => larp_core::i18n::text("perf.title_own").to_owned(),
            };
            let told = crate::dlss::told();
            let (upscaler, upscaler_tone) = match told {
                _ if upscaling => (named(kind), Tone::Rgb(GENERATED)),
                crate::dlss::OWN => (named(told), Tone::Value),
                _ => (named(told), Tone::Dim),
            };
            rows.push(line(larp_core::i18n::text("perf.upscaler"), upscaler, upscaler_tone));
            if upscaling && rw > 0 && ow > 0 {
                let ratio = f64::from(ow) / f64::from(rw);
                let mode = match mode_key(rw, ow) {
                    Some(key) => format!("{} {ratio:.2}x", larp_core::i18n::text(key)),
                    None => format!("{ratio:.2}x"),
                };
                rows.push(line(larp_core::i18n::text("perf.mode"), mode, Tone::Value));
                rows.push(line(larp_core::i18n::text("perf.resolution"), format!("{rw}x{rh} > {ow}x{oh}"), Tone::Value));
            }
            // Frame generation: the generator that generates now, its
            // version (FSR's as AMD's runtime named it for the context it
            // made) and the frames shown for each of the title's.
            let (fg, fg_tone) = match crate::dlssfg::running() {
                // Intel's XeSS frame generation (`crate::xefg`): its version and the frames shown to each of the title's.
                _ if crate::xefg::status().is_some() => {
                    let (v, shown) = crate::xefg::status().unwrap_or_default();
                    (format!("XeSS {v} {shown}x"), Tone::Rgb(GENERATED))
                }
                // Intel's swap chain presents, but another generator is named in the menu: nothing
                // generates in this run (the one named takes over at the next start).
                _ if crate::xefg::presents() && !crate::xefg::generating_named() => {
                    ("off (restart to switch from XeSS)".to_owned(), Tone::Dim)
                }
                // Named in the menu with its frame generation off.
                _ if crate::xefg::presents() && !crate::xefg::by_variable() && crate::dlssfg::asked_count() == 0 => {
                    (larp_core::i18n::text("menu.choice.off").to_owned(), Tone::Dim)
                }
                _ if crate::xefg::presents() && crate::xefg::selection_reason()=="sdk_refused_multiplier_restart" =>
                    ("XeSS unavailable: SDK error; restart".to_owned(), Tone::Dim),
                _ if crate::xefg::presents() => ("XeSS (waiting)".to_owned(), Tone::Dim),
                _ if crate::xefg::generating_named() && (crate::xefg::by_variable() || crate::dlssfg::asked_count()>0) =>
                    (crate::xefg::why_not_live(), Tone::Dim),
                Some(g) if each == 0 => (format!("{} configured; output unconfirmed", g.name()), Tone::Dim),
                Some(crate::dlssfg::Generator::Mvfg) if each > 0 => (format!("MVFG {}x", each + 1), Tone::Rgb(GENERATED)),
                Some(crate::dlssfg::Generator::Dlss) if each > 0 => (format!("DLSS {}x", each + 1), Tone::Rgb(GENERATED)),
                Some(crate::dlssfg::Generator::Fsr) if each > 0 => {
                    (format!("{} {}x", fsr(crate::dlssfg::fsr_version_made()), each + 1), Tone::Rgb(GENERATED))
                }
                _ => (larp_core::i18n::text("menu.choice.off").to_owned(), Tone::Dim),
            };
            rows.push(line(larp_core::i18n::text("perf.frame_gen"), fg, fg_tone));
            // AMD Anti-Lag 2: on with the frames it paced, paused while frame generation runs.
            {
                use crate::antilag::State;
                match crate::antilag::status() {
                    Some((State::On, paced)) => {
                        rows.push(line("ANTI-LAG 2", format!("{} ({paced})", larp_core::i18n::text("menu.choice.on")), Tone::Value))
                    }
                    Some((State::Paused, _)) => rows.push(line("ANTI-LAG 2", "paused (frame gen)", Tone::Dim)),
                    Some((State::Unavailable, _)) => rows.push(line("ANTI-LAG 2", "not available (driver)", Tone::Dim)),
                    Some((State::Waiting, _)) => rows.push(line("ANTI-LAG 2", "waiting", Tone::Dim)),
                    None => rows.push(line("ANTI-LAG 2", larp_core::i18n::text("menu.choice.off"), Tone::Dim)),
                }
            }
            // Host pipelines made and loaded so far; and, while any is being
            // made, those being made now and those queued behind them (the
            // queue's count holds both).
            let [made, loaded, making, waiting] = crate::pipeline::host_counts();
            rows.push(line(larp_core::i18n::text("perf.pipelines"), format!("{}", made + loaded), Tone::Value));
            if waiting > 0 {
                let queued = waiting.saturating_sub(making);
                rows.push(line(
                    larp_core::i18n::text("perf.compiling"),
                    larp_core::i18n::format("perf.compiling_detail", &[&making, &queued]),
                    Tone::Fixed,
                ));
            }
            Panel { columns: COLUMNS, rows }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{bare, fit, fsr, mode_key};

        #[test]
        fn names_lose_marks_clock_cores_and_graphics() {
            assert_eq!(bare("AMD Ryzen 5 7600 6-Core Processor          "), "AMD Ryzen 5 7600");
            assert_eq!(bare("13th Gen Intel(R) Core(TM) i7-13700K"), "Intel Core i7-13700K");
            assert_eq!(bare("Intel(R) Core(TM) i7-9700K CPU @ 3.60GHz"), "Intel Core i7-9700K");
            assert_eq!(bare("AMD Ryzen 7 5700G with Radeon Graphics"), "AMD Ryzen 7 5700G");
            assert_eq!(bare("AMD Radeon RX 7800 XT"), "AMD Radeon RX 7800 XT");
        }

        #[test]
        fn fsr_names_its_major_version() {
            assert_eq!(fsr(Some("4.0.2".to_owned())), "FSR 4 (4.0.2)");
            assert_eq!(fsr(Some("3.1.6".to_owned())), "FSR 3 (3.1.6)");
            assert_eq!(fsr(Some("unknown".to_owned())), "FSR (unknown)");
            assert_eq!(fsr(None), "FSR");
        }

        #[test]
        fn modes_by_the_render_width_on_the_grid() {
            // Render widths as `crate::dlss::render_size` makes them.
            assert_eq!(mode_key(1280, 1920), Some("menu.choice.quality"));
            assert_eq!(mode_key(1120, 1920), Some("menu.choice.balanced"));
            assert_eq!(mode_key(960, 1920), Some("menu.choice.performance"));
            assert_eq!(mode_key(640, 1920), Some("menu.choice.ultra_performance"));
            assert_eq!(mode_key(1488, 2560), Some("menu.choice.balanced"));
            assert_eq!(mode_key(848, 2560), Some("menu.choice.ultra_performance"));
            assert_eq!(mode_key(2224, 3840), Some("menu.choice.balanced"));
            assert_eq!(mode_key(736, 1280), Some("menu.choice.balanced"));
            assert_eq!(mode_key(432, 1280), Some("menu.choice.ultra_performance"));
            // 0.6 is none of the settings' modes; the full size is native.
            assert_eq!(mode_key(1152, 1920), None);
            assert_eq!(mode_key(1920, 1920), Some("menu.choice.native"));
        }

        #[test]
        fn fit_counts_wide_characters_twice() {
            assert_eq!(fit("resolution", 3), "res");
            assert_eq!(fit("分辨率", 3), "分");
            assert_eq!(fit("RT", 10), "RT");
        }
    }
}

// One producer. No rendering, allocation or file I/O in the sampling path.
static TRACE: [AtomicU64; 240] = [const { AtomicU64::new(0) }; 240];
// Each XeSS sample packs the two cumulative counts into the corresponding trace slot.
static XESS_TRACE: [AtomicU64; TRACE.len()] = [const { AtomicU64::new(0) }; TRACE.len()];
static HEAD: AtomicU64 = AtomicU64::new(0);
fn kto_sample() {
    static ZERO: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let us = ZERO.get_or_init(std::time::Instant::now).elapsed().as_micros() as u64;
    let tail = HEAD.load(Ordering::Relaxed) as usize % TRACE.len();
    if crate::xefg::presents() {
        let c = present_counts();
        let packed = (c.presents << 32) | u64::from(c.xess_generated as u32);
        XESS_TRACE[tail].store(packed, Ordering::Relaxed);
    }
    TRACE[tail].store(us, Ordering::Relaxed);
    HEAD.fetch_add(1, Ordering::Release);
}
#[derive(Clone,Default)]
pub struct Dashboard { pub graph: Vec<f32>, pub fps: Option<f32>, pub low: Option<f32>,
    pub output_fps: Option<f32>, pub video: VideoMemory, pub queue_busy: Option<f32>, pub ram: Option<u64> }
pub fn dashboard() -> Dashboard {
    let count = HEAD.load(Ordering::Acquire) as usize;
    let times: Vec<_> = (count.saturating_sub(TRACE.len())..count)
        .map(|n| TRACE[n%TRACE.len()].load(Ordering::Relaxed)).collect();
    let graph: Vec<_> = times.windows(2).filter_map(|t| t[1].checked_sub(t[0]))
        .filter(|&t|t>0).map(|t| t as f32 * 0.001).collect();
    let recent=&graph[graph.len().saturating_sub(60)..];
    let fps=(!recent.is_empty()).then(||1000.0*recent.len() as f32/recent.iter().sum::<f32>());
    let output_fps = if crate::xefg::presents() {
        let from = count.saturating_sub(61);
        let to = count.saturating_sub(1);
        let sample = |i: usize| XESS_TRACE[i % TRACE.len()].load(Ordering::Relaxed);
        let first = sample(from);
        let last = sample(to);
        let extra = (last as u32).wrapping_sub(first as u32);
        let presents = ((last >> 32) as u32).wrapping_sub((first >> 32) as u32);
        let micros = times.last().zip(times.get(times.len().saturating_sub(61)))
            .map_or(0, |(&end, &start)| end.saturating_sub(start));
        (extra != 0 && presents <= 60 && extra <= presents * 5 && micros != 0)
            .then(|| (presents + extra) as f32 * 1_000_000.0 / micros as f32)
    } else {
        let multiple = generation().0;
        fps.filter(|_| multiple > 1).map(|fps| fps * multiple as f32)
    };
    Dashboard { fps, low: frame_lows(graph.iter().copied()).map(|x|1000.0/x[0]), graph,
        output_fps, video:video(), queue_busy:busy(),
        ram:crate::host::available_physical_ram().map(|n|n>>20) }
}
