//! Numeric records and bounded accounting for the optional HLE I/O probe.
use std::{
    io::{self, Write},
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

pub(super) const PER_KIND: usize = 512;
pub(super) const LIMIT: usize = 2 * PER_KIND;

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    ReadFile = 0,
    Fread = 1,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Self::ReadFile => "ReadFile",
            Self::Fread => "fread",
        }
    }
}

#[derive(Default)]
pub(super) struct Quota {
    admitted: [AtomicUsize; 2],
    omitted: [AtomicUsize; 2],
}

impl Quota {
    pub(super) fn take(&self, kind: Kind) -> bool {
        let i = kind as usize;
        let admitted = self.admitted[i]
            .fetch_update(Relaxed, Relaxed, |n| (n < PER_KIND).then(|| n + 1))
            .is_ok();
        if !admitted {
            self.omitted[i].fetch_add(1, Relaxed);
        }
        admitted
    }

    pub(super) fn counts(&self) -> ([usize; 2], [usize; 2]) {
        (
            self.admitted.each_ref().map(|n| n.load(Relaxed)),
            self.omitted.each_ref().map(|n| n.load(Relaxed)),
        )
    }
}

/// Inclusive spans on this thread. Counts are recorded even if a clock failed.
pub(super) struct Phases {
    pub(super) lock_ticks: u64,
    pub(super) os_ticks: u64,
    pub(super) os_calls: u64,
    pub(super) bytes: u64,
    pub(super) valid: bool,
}

impl Default for Phases {
    fn default() -> Self {
        Self { lock_ticks: 0, os_ticks: 0, os_calls: 0, bytes: 0, valid: true }
    }
}

impl Phases {
    pub(super) fn lock(&mut self, from: Option<u64>, to: Option<u64>) {
        self.valid &= add_ticks(&mut self.lock_ticks, from, to);
    }

    pub(super) fn read(&mut self, from: Option<u64>, to: Option<u64>, bytes: u64) {
        self.valid &= add_ticks(&mut self.os_ticks, from, to);
        self.os_calls = self.os_calls.saturating_add(1);
        self.bytes = self.bytes.saturating_add(bytes);
    }
}

fn add_ticks(total: &mut u64, from: Option<u64>, to: Option<u64>) -> bool {
    let Some(next) = from
        .zip(to)
        .and_then(|(begin, end)| end.checked_sub(begin))
        .and_then(|span| total.checked_add(span))
    else {
        return false;
    };
    *total = next;
    true
}

pub(super) struct Record {
    pub(super) kind: Kind,
    pub(super) tid: u32,
    pub(super) frame_begin: u64,
    pub(super) frame_end: u64,
    pub(super) begin: Option<u64>,
    pub(super) end: Option<u64>,
    pub(super) phases: Phases,
    pub(super) requested: u64,
    pub(super) result: ResultKind,
}

pub(super) enum ResultKind {
    Win32 { outcome: Win32, overlapped: bool },
    Crt { items: u64 },
}

pub(super) enum Win32 {
    Success,
    Pending(u32),
    Error(u32),
}

pub(super) const HEADER: &str = "kind,tid,frame_begin,frame_end,begin_qpc,end_qpc,lock_ticks,os_ticks,clock_ok,os_calls,requested_bytes,crt_bytes,crt_items,status,win32_error,overlapped";

impl Record {
    pub(super) fn write(self, mut out: impl Write) -> io::Result<()> {
        let Self { kind, tid, frame_begin, frame_end, begin, end, phases, requested, result } = self;
        let valid = phases.valid && begin.zip(end).is_some_and(|(b, e)| e >= b);
        write!(
            out,
            "{},{tid},{frame_begin},{frame_end},{},{},{},{},{},{},{requested},",
            kind.label(), begin.unwrap_or(0), end.unwrap_or(0), phases.lock_ticks,
            phases.os_ticks, u8::from(valid), phases.os_calls,
        )?;
        match result {
            ResultKind::Win32 { outcome, overlapped } => {
                let (status, error) = match outcome {
                    Win32::Success => ("ok", 0),
                    Win32::Pending(error) => ("pending", error),
                    Win32::Error(error) => ("error", error),
                };
                // Result count is deliberately not read through the caller's pointer.
                writeln!(out, ",,{status},{error},{}", u8::from(overlapped))
            }
            ResultKind::Crt { items } => {
                let status = if phases.bytes == requested { "full" } else { "short_or_eof" };
                writeln!(out, "{},{items},{status},,", phases.bytes)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn qpc_tracks_guard_os_and_copy_remainder_without_double_counting() {
        let mut p = Phases::default();
        p.lock(Some(20), Some(43));
        p.read(Some(43), Some(63), 123);
        p.read(Some(80), Some(100), 0);
        assert!(p.valid);
        assert_eq!((p.lock_ticks, p.os_ticks, p.os_calls, p.bytes), (23, 40, 2, 123));
        let end_to_end = 145 - 10;
        assert_eq!(end_to_end - p.lock_ticks - p.os_ticks, 72);
        p.lock(Some(4), Some(3));
        p.read(Some(0), None, 1);
        assert!(!p.valid);
        assert_eq!((p.lock_ticks, p.os_ticks, p.os_calls, p.bytes), (23, 40, 3, 124));
        let mut top = u64::MAX - 2;
        assert!(!add_ticks(&mut top, Some(0), Some(5)));
        assert_eq!(top, u64::MAX - 2);
    }

    #[test]
    fn quotas_are_independent_and_strict_under_concurrency() {
        let quota = Quota::default();
        thread::scope(|s| {
            let workers: Vec<_> = (0..8)
                .map(|_| s.spawn(|| (0..800).filter(|_| quota.take(Kind::ReadFile)).count()))
                .collect();
            assert_eq!(workers.into_iter().map(|w| w.join().unwrap()).sum::<usize>(), PER_KIND);
        });
        assert!(quota.take(Kind::Fread)); // no starvation by another API
        assert_eq!(quota.counts(), ([PER_KIND, 1], [6400 - PER_KIND, 0]));
        for _ in 1..PER_KIND {
            assert!(quota.take(Kind::Fread));
        }
        assert!(!quota.take(Kind::Fread));
        assert_eq!(quota.counts().0.into_iter().sum::<usize>(), LIMIT);
    }

    fn row(kind: Kind, result: ResultKind) -> Vec<String> {
        let mut phases = Phases::default();
        phases.read(Some(11), Some(19), 123);
        let mut out = Vec::new();
        Record {
            kind, tid:45, frame_begin:26639, frame_end:26640, begin:Some(10), end:Some(20),
            phases, requested:321, result,
        }.write(&mut out).unwrap();
        String::from_utf8(out).unwrap().trim_end().split(',').map(str::to_owned).collect()
    }

    #[test]
    fn csv_preserves_pending_order_and_does_not_invent_transferred_bytes() {
        let r = row(Kind::ReadFile, ResultKind::Win32 { outcome: Win32::Pending(997), overlapped: true });
        assert_eq!(r.len(), HEADER.split(',').count());
        assert_eq!(r, ["ReadFile","45","26639","26640","10","20","0","8","1","1","321","","","pending","997","1"]);
        let r = row(Kind::ReadFile, ResultKind::Win32 { outcome: Win32::Error(5), overlapped: false });
        assert_eq!(&r[13..], ["error","5","0"]);
        let r = row(Kind::ReadFile, ResultKind::Win32 { outcome: Win32::Success, overlapped: false });
        assert_eq!(&r[11..], ["","","ok","0","0"]);
        let f = row(Kind::Fread, ResultKind::Crt{ items:12 });
        assert_eq!(f.len(), HEADER.split(',').count());
        assert_eq!(&f[11..], ["123","12","short_or_eof","",""]);
    }
}
