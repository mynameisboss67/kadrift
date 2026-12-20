//! Bounded history and scheduling hints for exact PSOs, with no platform or
//! driver dependency. A hint never selects a shader, substitutes state, or
//! stores a driver blob. The normal pipeline owns request, build and result.

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) const HISTORY_MAX: usize = 16;
pub(super) const EXTRA_MAX: u8 = 8;
pub(super) const EXTRA_BUDGET_US: u64 = 750_000;
pub(super) const WAIT_FLOOR_US: u64 = 100_000;
const MAX_AGE_S: u64 = 14 * 24 * 60 * 60;
const MAGIC: &[u8; 8] = b"KTO39PS1";
const HEADER: usize = 8 + 32 + 1;
const RECORD: usize = 16 + 8 + 8 + 1 + 8 * 9;
pub(super) const MAX_BYTES: usize = HEADER + HISTORY_MAX * RECORD;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct Key([u8; 16]);

impl Key {
    pub(super) fn parse(text: &str) -> Option<Self> {
        if text.len() != 32 {
            return None;
        }
        let digit = |b| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        let mut bytes = [0; 16];
        for (pair, byte) in text.as_bytes().chunks_exact(2).zip(&mut bytes) {
            *byte = (digit(pair[0])? << 4) | digit(pair[1])?;
        }
        Some(Self(bytes))
    }
}

impl std::fmt::Display for Key {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for byte in &self.0 { write!(out, "{byte:02x}")?; }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct ShaderId {
    pub(super) stage: u8,
    pub(super) hash: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Signature {
    shaders: [ShaderId; 8],
    len: usize,
}

impl Signature {
    pub(super) fn new(shaders: impl IntoIterator<Item = ShaderId>) -> Option<Self> {
        let mut out = Self { shaders: [ShaderId { stage: 0, hash: 0 }; 8], len: 0 };
        let mut stages = 0u8;
        for shader in shaders {
            if shader.stage >= 8 || stages & (1 << shader.stage) != 0 {
                return None;
            }
            stages |= 1 << shader.stage;
            out.shaders[out.len] = shader;
            out.len += 1;
        }
        (out.len != 0).then_some(out)
    }

    pub(super) fn shaders(&self) -> &[ShaderId] {
        &self.shaders[..self.len]
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Entry {
    pub(super) key: Key,
    pub(super) signature: Signature,
    peak_us: u64,
    seen_s: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct History(Vec<Entry>);

impl History {
    pub(super) fn entries(&self) -> &[Entry] {
        &self.0
    }

    pub(super) fn rank(&self, key: Key) -> Option<usize> {
        self.0.iter().position(|entry| entry.key == key)
    }

    pub(super) fn matching(&self, key: Key, signature: Signature) -> Option<usize> {
        let rank = self.rank(key)?;
        (self.0[rank].signature == signature).then_some(rank)
    }

    fn sorted(&mut self) {
        self.0.sort_unstable_by(|a, b| {
            (b.peak_us, b.seen_s, b.key).cmp(&(a.peak_us, a.seen_s, a.key))
        });
    }

    pub(super) fn note(&mut self, key: Key, signature: Signature, wait_us: u64, now_s: u64) -> bool {
        if wait_us < WAIT_FLOOR_US || now_s == 0 {
            return false;
        }
        let old_len = self.0.len();
        self.0.retain(|entry| live(entry.seen_s, now_s));
        let pruned = self.0.len() != old_len;
        if let Some(at) = self.rank(key) {
            let entry = &mut self.0[at];
            let after = Entry {
                key,
                signature,
                peak_us: if entry.signature == signature { entry.peak_us.max(wait_us) } else { wait_us },
                seen_s: now_s,
            };
            if *entry == after {
                return pruned;
            }
            *entry = after;
        } else {
            let after = Entry { key, signature, peak_us: wait_us, seen_s: now_s };
            if self.0.len() == HISTORY_MAX {
                let weakest = self.0.last_mut().expect("nonempty bounded history");
                if (weakest.peak_us, weakest.seen_s, weakest.key) >= (wait_us, now_s, key) {
                    return pruned;
                }
                *weakest = after;
            } else {
                self.0.push(after);
            }
        }
        self.sorted();
        true
    }

    pub(super) fn encode(&self, identity: &[u8; 32]) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(HEADER + self.0.len() * RECORD);
        bytes.extend_from_slice(MAGIC);
        bytes.extend_from_slice(identity);
        bytes.push(self.0.len() as u8);
        for entry in &self.0 {
            bytes.extend_from_slice(&entry.key.0);
            bytes.extend_from_slice(&entry.peak_us.to_le_bytes());
            bytes.extend_from_slice(&entry.seen_s.to_le_bytes());
            bytes.push(entry.signature.len as u8);
            for shader in entry.signature.shaders {
                bytes.push(shader.stage);
                bytes.extend_from_slice(&shader.hash.to_le_bytes());
            }
        }
        bytes
    }

    pub(super) fn decode(bytes: &[u8], identity: &[u8; 32], now_s: u64) -> Option<Self> {
        // Check a complete count and reject the whole file on any short
        // record, trailing bytes, incompatible identity or unknown format.
        if bytes.get(..8)? != MAGIC || bytes.get(8..40)? != identity {
            return None;
        }
        let count = usize::from(*bytes.get(40)?);
        if count > HISTORY_MAX || bytes.len() != HEADER + count * RECORD {
            return None;
        }
        let mut seen = Vec::with_capacity(count);
        let mut result = Self::default();
        for row in bytes[HEADER..].chunks_exact(RECORD) {
            let key = Key(row[..16].try_into().ok()?);
            if seen.contains(&key) { return None; }
            seen.push(key);
            let peak_us = u64::from_le_bytes(row[16..24].try_into().ok()?);
            let seen_s = u64::from_le_bytes(row[24..32].try_into().ok()?);
            let len = usize::from(row[32]);
            if !(1..=8).contains(&len) || peak_us < WAIT_FLOOR_US || seen_s == 0 {
                return None;
            }
            let slots = &row[33..];
            if slots[len * 9..].iter().any(|&b| b != 0) {
                return None;
            }
            let signature = Signature::new(slots[..len * 9].chunks_exact(9).map(|s| ShaderId {
                stage: s[0], hash: u64::from_le_bytes(s[1..9].try_into().expect("nine bytes")),
            }))?;
            if live(seen_s, now_s) {
                result.0.push(Entry { key, signature, peak_us, seen_s });
            }
        }
        result.sorted();
        Some(result)
    }
}

fn live(seen_s: u64, now_s: u64) -> bool {
    now_s.checked_sub(seen_s).is_some_and(|age| age <= MAX_AGE_S)
}

pub(super) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "oversize exact PSO history"));
    }
    Ok(bytes)
}

pub(super) fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    if bytes.len() > MAX_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "oversize exact PSO history"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nonce = std::time::UNIX_EPOCH.elapsed().unwrap_or_default().as_nanos();
    let tmp = path.with_file_name(format!("kto39-pso-{}-{nonce}-{seq}.tmp", std::process::id()));
    let mut file = OpenOptions::new().create_new(true).write(true).open(&tmp)?;
    let result = file.write_all(bytes).and_then(|()| file.sync_data());
    drop(file);
    // Same directory, never truncate or unlink the previously committed
    // path. After a kill, .tmp files are not input and can be ignored.
    let result = result.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

/// A secondary index over already-existing jobs. The ordinary queue stays
/// authoritative: if a hint is skipped, drained or expires, the job is
/// still queued as it would have been without replay.
pub(super) struct Lane<T> {
    known: [Option<Key>; HISTORY_MAX],
    pending: VecDeque<T>,
    starts: u8,
    spent_us: u64,
    running: bool,
}

impl<T> Lane<T> {
    pub(super) const fn new() -> Self {
        Self { known: [None; HISTORY_MAX], pending: VecDeque::new(), starts: 0, spent_us: 0, running: false }
    }

    pub(super) fn offer(&mut self, key: Key, pack: impl FnOnce() -> T) -> bool {
        if self.exhausted() || self.known.contains(&Some(key)) {
            return false;
        }
        let Some(slot) = self.known.iter_mut().find(|k| k.is_none()) else { return false };
        *slot = Some(key);
        self.pending.push_back(pack());
        true
    }

    pub(super) fn len(&self) -> usize {
        self.pending.len()
    }

    fn exhausted(&self) -> bool {
        self.starts >= EXTRA_MAX || self.spent_us >= EXTRA_BUDGET_US
    }

    pub(super) fn can_start(&self) -> bool {
        !self.running && !self.pending.is_empty() && !self.exhausted()
    }

    pub(super) fn take(&mut self, eligible: impl FnMut(&T) -> bool) -> Option<T> {
        if !self.can_start() {
            return None;
        }
        let job = std::iter::from_fn(|| self.pending.pop_front()).find(eligible)?;
        self.starts += 1;
        self.running = true;
        Some(job)
    }

    /// The driver cannot be preempted. A final build may overshoot the
    /// budget, but a build starting at or past the limit is not admitted.
    pub(super) fn finish(&mut self, elapsed_us: u64) {
        debug_assert!(self.running);
        self.spent_us = self.spent_us.saturating_add(elapsed_us);
        self.running = false;
        if self.exhausted() {
            self.pending.clear();
        }
    }

    pub(super) fn stats(&self) -> (u8, u64) {
        (self.starts, self.spent_us)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::hint::black_box;

    const KEYS: [&str; 3] = [
        "800aaf2a7701b125f5902858842862b3", "836f7de3ad914efe8176d3e7e115122a",
        "5815f1833b1469131940d455bb0e0ab8",
    ];

    fn signature() -> Signature {
        Signature::new([ShaderId { stage: 7, hash: 0x3e6992c064c72c10 },
            ShaderId { stage: 1, hash: 0xee41ebc3eb3fbbdc }]).unwrap()
    }

    #[test]
    fn exact_key_check_never_uses_a_matching_shader_pair_instead() {
        let [first, second, exact] = KEYS.map(|k| Key::parse(k).unwrap());
        let sig = signature();
        let mut history = History::default();
        assert!(!history.note(exact, sig, WAIT_FLOOR_US - 1, 1000));
        assert!(history.note(exact, sig, 479_793, 1000));
        assert!(!history.note(exact, sig, 479_793, 1000)); // concurrent duplicate, same observation
        assert_eq!(history.matching(exact, sig), Some(0));
        assert!([first, second].iter().all(|&key| history.matching(key, sig).is_none()));
        let mut wrong = sig;
        wrong.shaders.swap(0, 1);
        assert!(history.matching(exact, wrong).is_none());
        assert!(Key::parse("5815F1833b1469131940d455bb0e0ab8").is_none());
        assert!(Signature::new([ShaderId { stage: 9, hash: 1 }]).is_none());
        assert!(Signature::new([ShaderId { stage: 7, hash: 1 }, ShaderId { stage: 7, hash: 2 }]).is_none());
    }

    #[test]
    fn history_is_bounded_decays_and_rejects_torn_or_stale_scope() {
        let mut history = History::default();
        for n in 0..=50 {
            assert!(history.note(Key([n; 16]), signature(), WAIT_FLOOR_US + u64::from(n), 100));
        }
        assert_eq!(history.entries().len(), HISTORY_MAX);
        assert_eq!(history.entries()[0].key, Key([50; 16]));
        assert_eq!(history.entries()[HISTORY_MAX - 1].key, Key([35; 16]));
        assert!(!history.note(Key([7; 16]), signature(), WAIT_FLOOR_US, 100));
        let scope = [2; 32];
        let good = history.encode(&scope);
        assert_eq!(good.len(), MAX_BYTES);
        assert_eq!(History::decode(&good, &scope, 100), Some(history));
        assert!(History::decode(&good, &[3; 32], 100).is_none());
        assert!(History::decode(&good, &scope, 101 + MAX_AGE_S).unwrap().entries().is_empty());
        assert!(History::decode(&good, &scope, 98).unwrap().entries().is_empty());
        for truncated in 0..good.len() {
            assert!(History::decode(&good[..truncated], &scope, 100).is_none());
        }
        let mut bad = good.clone();
        bad[0] ^= 0x10;
        assert!(History::decode(&bad, &scope, 100).is_none());
        let mut bad = good.clone();
        bad[HEADER + 33] = 9;
        assert!(History::decode(&bad, &scope, 100).is_none());
        let mut bad = good.clone();
        bad.copy_within(HEADER..HEADER + 16, HEADER + RECORD);
        assert!(History::decode(&bad, &scope, 100).is_none());
    }

    #[test]
    fn restart_ignores_interrupted_write_and_reader_limits_bytes() {
        let ts = std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos();
        let path = std::env::temp_dir().join(format!("kto39-pso-test-{}-{ts}", std::process::id()));
        std::fs::create_dir(&path).unwrap();
        let history_path = path.join("history.bin");
        let mut history = History::default();
        let identity = [9; 32];
        let bytes = history.encode(&identity);
        replace(&history_path, &bytes).unwrap();
        std::fs::write(path.join("interrupted.tmp"), b"short").unwrap();
        assert_eq!(read(&history_path).unwrap(), bytes);
        history.note(Key::parse(KEYS[2]).unwrap(), signature(), 479_793, 100);
        let bytes = history.encode(&identity);
        replace(&history_path, &bytes).unwrap();
        assert_eq!(History::decode(&read(&history_path).unwrap(), &identity, 100), Some(history));
        assert!(replace(&history_path, &[0; MAX_BYTES + 1]).is_err());
        assert_eq!(read(&history_path).unwrap(), bytes);
        std::fs::write(&history_path, [0; MAX_BYTES + 1]).unwrap();
        assert_eq!(read(&history_path).unwrap_err().kind(), io::ErrorKind::InvalidData);
        std::fs::remove_dir_all(path).unwrap();
    }

    #[test]
    fn replay_budget_does_not_duplicate_a_claim_or_cancel_ordinary_work() {
        let mut lane = Lane::new();
        let mut ordinary = VecDeque::from([1, 2, 3]);
        assert!(lane.offer(Key([1; 16]), || 1));
        assert!(lane.offer(Key([2; 16]), || 2));
        assert!(!lane.offer(Key([1; 16]), || panic!("duplicate factory")));
        // Request wins in the caller, making ordinary and hint nodes stale
        // for its key. A failed eligibility check does not spend the budget.
        let urgent = ordinary.pop_front().unwrap();
        assert_eq!(lane.take(|&job| job != urgent), Some(2));
        assert_eq!(lane.take(|_| true), None);
        lane.finish(u64::MAX);
        assert_eq!(lane.stats(), (1, u64::MAX));
        assert!(!lane.can_start());
        assert_eq!(ordinary.into_iter().filter(|&job| job != 2).collect::<Vec<_>>(), [3]);
        let mut lane = Lane::new();
        for n in 1..=HISTORY_MAX as u8 {
            assert!(lane.offer(Key([n; 16]), || n));
        }
        for n in 1..=EXTRA_MAX {
            assert_eq!(lane.take(|_| true), Some(n));
            lane.finish(1);
        }
        assert_eq!(lane.stats(), (EXTRA_MAX, u64::from(EXTRA_MAX)));
        assert_eq!(lane.len(), 0);
    }

    #[derive(Clone, Copy)]
    enum AtBoot {
        MissingState,
        OrdinaryPassOver,
        Retained,
    }

    // One deterministic, event-driven executor for both paths. Neither
    // this captured wait length nor the durations here are new GPU data.
    fn synthetic(
        history_on: bool, at_boot: AtBoot, decode_us: u64, request_at: u64, driver_us: u64, success: bool,
    ) -> (u64, u64, usize) {
        let key = Key::parse(KEYS[2]).unwrap();
        let mut lane = Lane::new();
        if matches!(at_boot, AtBoot::Retained) {
            // The baseline already built and retained it before need.
            return (0, 0, 1);
        }
        if history_on && matches!(at_boot, AtBoot::OrdinaryPassOver) {
            lane.offer(key, || key);
        }
        let eager = lane.take(|_| true).is_some();
        let started = if eager { decode_us } else { request_at };
        let built = started + driver_us;
        if eager { lane.finish(driver_us); }
        let builds = if eager && !success && request_at > built { 2 } else { 1 };
        let ready = if builds == 2 { request_at + driver_us } else { built };
        (ready.saturating_sub(request_at), if eager { driver_us } else { 0 }, builds)
    }

    #[test]
    fn same_work_is_moved_before_need_when_real_lead_time_exists() {
        println!("case,series,mode,request_us,build_us,demand_wait_us,early_work_us,build_count");
        for series in 0..20 {
            let offset = series * 1_733;
            for (name, boot, request, build, ok, expected_b) in [
                ("sufficient_lead", AtBoot::OrdinaryPassOver, 800_000 + offset, 479_793, true, (0, 479_793, 1)),
                ("little_lead", AtBoot::OrdinaryPassOver, 100_000 + offset, 479_793, true, (409_793 - offset, 479_793, 1)),
                ("already_demanded", AtBoot::OrdinaryPassOver, 30_000, 479_793, true, (479_793, 479_793, 1)),
                ("refused_and_retried", AtBoot::OrdinaryPassOver, 800_000 + offset, 479_793, false, (479_793, 479_793, 2)),
                ("stale_blob_fallback", AtBoot::OrdinaryPassOver, 800_000 + offset, 485_000, true, (0, 485_000, 1)),
                ("missing_exact_state", AtBoot::MissingState, 800_000 + offset, 479_793, true, (479_793, 0, 1)),
                ("baseline_already_kept", AtBoot::Retained, 800_000 + offset, 479_793, true, (0, 0, 1)),
            ] {
                for b in if series % 2 == 0 { [false, true] } else { [true, false] } {
                    let (wait, early, builds) = synthetic(b, boot, 30_000, request, build, ok);
                    let expected_a = (if matches!(boot, AtBoot::Retained) { 0 } else { build }, 0, 1);
                    assert_eq!((wait, early, builds), if b { expected_b } else { expected_a });
                    println!("{name},{series},{},{request},{build},{wait},{early},{builds}", if black_box(b) { "B" } else { "A" });
                }
            }
        }
    }
}
