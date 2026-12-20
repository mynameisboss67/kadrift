//! Runtime glue for the optional PSO history. Read on the listed thread,
//! written on the existing asynchronous cache writer (and normal end),
//! never by the draw that measured the wait.

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, UNIX_EPOCH};

use super::r39_replay::{self, History, Key, ShaderId, Signature};
use crate::pipeline::{blobs, created::STAGES, manifest};

const FILE: &str = "kto39-pso-waits-v1.bin";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Off,
    Record,
    Replay,
}

fn mode() -> Mode {
    static MODE: OnceLock<Mode> = OnceLock::new();
    *MODE.get_or_init(|| {
        let value = std::env::var("LARP_R39_PSO_HISTORY").unwrap_or_default();
        let mode = match value.trim() {
            "1" => Mode::Replay,
            "record" => Mode::Record,
            "" | "0" => Mode::Off,
            _ => {
                tracing::warn!("Kto39 PSO: unrecognized LARP_R39_PSO_HISTORY; disabled");
                Mode::Off
            }
        };
        tracing::info!(
            ?mode, learn_over_us = r39_replay::WAIT_FLOOR_US, history_max = r39_replay::HISTORY_MAX,
            replay_max = r39_replay::EXTRA_MAX, replay_us = r39_replay::EXTRA_BUDGET_US,
            "Kto39 PSO: exact wait history policy"
        );
        mode
    })
}

struct State {
    path: PathBuf,
    identity: [u8; 32],
    // Immutable plan from the preceding run. A new measurement cannot
    // trigger a rebuild or speculative promotion of current frame work.
    plan: History,
    observed: Mutex<History>,
    dirty: AtomicBool,
}

static STATE: OnceLock<State> = OnceLock::new();

pub(super) fn load() {
    let policy = mode();
    if policy == Mode::Off { return; }
    let timer = std::time::Instant::now();
    let Some(dir) = blobs::dir() else {
        tracing::info!("Kto39 PSO: no pipeline cache; history inactive");
        return;
    };
    let Some(identity) = manifest::replay_identity(dir) else {
        tracing::info!("Kto39 PSO: no stable adapter/driver identity; history inactive");
        return;
    };
    let path = dir.join(FILE);
    let observed = match r39_replay::read(&path) {
        Ok(bytes) => History::decode(&bytes, &identity, now_s()).unwrap_or_else(|| {
            tracing::info!("Kto39 PSO: incomplete or incompatible wait history ignored");
            History::default()
        }),
        Err(e) if e.kind() == io::ErrorKind::NotFound => History::default(),
        Err(e) => {
            tracing::warn!(error = %e, "Kto39 PSO: wait history unreadable; ignored");
            History::default()
        }
    };
    let count = observed.entries().len();
    let plan = if policy == Mode::Replay { observed.clone() } else { History::default() };
    let _ = STATE.set(State { path, identity, plan, observed: Mutex::new(observed), dirty: AtomicBool::new(false) });
    tracing::info!(count, ?policy, ms = timer.elapsed().as_millis() as u64, "Kto39 PSO: loaded wait history");
}

pub(super) fn plan() -> Option<&'static History> {
    STATE.get().map(|state| &state.plan).filter(|plan| !plan.entries().is_empty())
}

pub(super) fn recording() -> bool {
    STATE.get().is_some()
}

pub(super) fn stages(id: ShaderId) -> Option<(&'static str, String)> {
    Some((*STAGES.get(usize::from(id.stage))?, format!("{:016x}", id.hash)))
}

pub(super) fn signature<'a>(shaders: impl IntoIterator<Item = (&'a str, &'a str)>) -> Option<Signature> {
    let mut ids = [ShaderId { stage: 0, hash: 0 }; STAGES.len()];
    let mut len = 0;
    for (stage, hash) in shaders {
        let stage = STAGES.iter().position(|&s| s == stage)? as u8;
        let hash = u64::from_str_radix(hash, 16).ok()?;
        *ids.get_mut(len)? = ShaderId { stage, hash };
        len += 1;
    }
    Signature::new(ids.into_iter().take(len))
}

pub(super) fn note(key: &str, wait: Duration, signature: impl FnOnce() -> Option<Signature>) {
    if wait < Duration::from_micros(r39_replay::WAIT_FLOOR_US) {
        return;
    }
    let (Some(state), Some(key), Some(signature)) = (STATE.get(), Key::parse(key), signature()) else { return };
    let mut data = state.observed.lock().unwrap_or_else(|e| e.into_inner());
    if data.note(key, signature, super::micros(wait), now_s()) {
        state.dirty.store(true, Ordering::Release);
    }
}

pub(in crate::pipeline) fn dirty() -> bool {
    STATE.get().is_some_and(|s| s.dirty.load(Ordering::Acquire))
}

pub(in crate::pipeline) fn flush() -> Option<io::Result<usize>> {
    let state = STATE.get()?;
    // Serialized by blobs::save_created. A new note while the writer
    // commits the snapshot retains its dirty flag for the next save.
    let (count, bytes) = {
        let data = state.observed.lock().unwrap_or_else(|e| e.into_inner());
        if !state.dirty.swap(false, Ordering::AcqRel) {
            return None;
        }
        (data.entries().len(), data.encode(&state.identity))
    };
    let result = r39_replay::replace(&state.path, &bytes).map(|()| count);
    if result.is_err() {
        state.dirty.store(true, Ordering::Release);
    }
    Some(result)
}

fn now_s() -> u64 {
    UNIX_EPOCH.elapsed().unwrap_or_default().as_secs()
}
