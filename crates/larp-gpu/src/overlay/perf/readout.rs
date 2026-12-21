//! A display-only sample: the two DXGI segments belong to one query cycle.
//! Success with a zero counter is a reading; a failed sample is not zero.
use std::sync::Mutex;

const MIB: u64 = 1 << 20;
const GIB: u128 = 1 << 30;
const UNKNOWN: &str = "—";

#[derive(Debug, Default, PartialEq, Eq, Clone, Copy)]
pub struct VideoMemory {
    pub local_used: Option<u64>,
    pub dxgi_budget: Option<u64>,
    pub target: Option<u64>,
    pub dedicated: Option<u64>,
    pub shared_used: Option<u64>,
    pub shared_budget: Option<u64>,
}

impl VideoMemory {
    pub(crate) fn sample(
        groups: Option<[[u64; 4]; 2]>,
        dedicated: Option<u64>,
        target: impl FnOnce(u64, u64) -> u64,
    ) -> Self {
        let mut sample = Self { dedicated, ..Self::default() };
        if let Some([local, shared]) = groups {
            sample.local_used = Some(local[1]);
            sample.dxgi_budget = Some(local[0]);
            sample.target = Some(target(local[0], local[1]));
            sample.shared_used = Some(shared[1]);
            sample.shared_budget = Some(shared[0]);
        }
        sample
    }

    /// Caption already says “used / budget”; keep the values short in both themes.
    pub(crate) fn used_budget(self) -> String {
        match (self.local_used,self.dxgi_budget) {
            (Some(used),Some(budget))=>{
                let dot=if larp_core::i18n::language()=="ru" {','}else{'.'};
                format!("{} / {} {}",gib(used,dot),gib(budget,dot),larp_core::i18n::text("perf.gib"))
            }
            _=>UNKNOWN.into(),
        }
    }
    pub(crate) fn compact(self) -> String {
        self.compact_in(larp_core::i18n::language())
    }

    fn compact_in(self, language: &str) -> String {
        match (self.local_used, self.dxgi_budget) {
            (Some(used), Some(budget)) => {
                let (decimal, unit) = match language {
                    "ru" => (',', "ГиБ (бюджет)"),
                    _ => ('.', "GiB (budget)"),
                };
                format!("{} / {} {unit}", gib(used, decimal), gib(budget, decimal))
            }
            _ => UNKNOWN.to_owned(),
        }
    }

    pub fn detail(self) -> [(&'static str, String); 6] {
        self.detail_in(larp_core::i18n::language())
    }

    fn detail_in(self, language: &str) -> [(&'static str, String); 6] {
        let text = |en: &'static str, ru: &'static str| if language == "ru" { ru } else { en };
        let unit = text("MiB", "МиБ");
        let mib = |n: Option<u64>| n.map_or_else(|| UNKNOWN.to_owned(), |v| format!("{} {unit}", v / MIB));
        let remaining = text("Budget remaining", "До бюджета");
        let headroom = match (self.local_used, self.dxgi_budget) {
            (Some(used), Some(budget)) if used > budget => (text("Over budget", "Сверх бюджета"), mib(Some(used - budget))),
            (Some(used), Some(budget)) => (remaining, mib(Some(budget - used))),
            _ => (remaining, UNKNOWN.to_owned()),
        };
        let shared = match (self.shared_used, self.shared_budget) {
            (Some(used), Some(budget)) => format!("{} / {} {unit}", used / MIB, budget / MIB),
            _ => UNKNOWN.to_owned(),
        };
        [
            (text("VRAM used", "Занято VRAM"), mib(self.local_used)),
            (text("DXGI budget", "Бюджет DXGI"), mib(self.dxgi_budget)),
            (text("Runner target", "Цель раннера"), mib(self.target)),
            (text("Dedicated VRAM", "Память адаптера"), mib(self.dedicated)),
            (text("Shared used / budget", "Общая: занято / бюджет"), shared),
            headroom,
        ]
    }
}

/// Fixed point rounding; even u64::MAX bytes can be converted without overflow.
fn gib(bytes: u64, decimal: char) -> String {
    let tenths = (u128::from(bytes) * 10 + GIB / 2) / GIB;
    format!("{}{decimal}{}", tenths / 10, tenths % 10)
}

pub fn queue_percent(value: Option<f32>) -> String {
    value.filter(|v| (0.0..=100.0).contains(v)).map_or_else(|| UNKNOWN.to_owned(), |v| format!("{v:.0}%"))
}

/// Replace the sample as a whole; readers cannot combine figures from different
/// budgets. A failed next query replaces the previous reading, including its target.
#[derive(Default)]
pub(crate) struct Latest(Mutex<Option<(std::time::Instant,VideoMemory)>>);

impl Latest {
    pub(crate) fn set(&self, sample: VideoMemory) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = Some((std::time::Instant::now(),sample));
    }
    pub(crate) fn get(&self) -> VideoMemory {
        // An old sample from before a pause or hidden session is not the current budget.
        self.0.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .filter(|(at,_)|at.elapsed()<std::time::Duration::from_secs(3))
            .map_or_else(VideoMemory::default,|(_,v)|*v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn groups(used: u64, budget: u64) -> [[u64; 4]; 2] {
        [[budget, used, 41, 42], [2048*MIB, 91*MIB, 899, 900]]
    }
    #[test]
    fn actual_case_38_loses_the_fraction_39_labels_it() {
        let (used,budget) = (6720*MIB, 7339*MIB);
        let old = format!("{:.1}/{:.0} GB", used as f64 / (1u64<<30) as f64, budget as f64 / (1u64<<30) as f64);
        assert_eq!(old, "6.6/7 GB");
        let s = VideoMemory::sample(Some(groups(used, budget)), Some(8147*MIB), |b,u| {
            assert_eq!((b,u), (budget,used)); 7110*MIB
        });
        assert_eq!(s.compact_in("en"), "6.6 / 7.2 GiB (budget)");
        assert_eq!(s.detail_in("en"), [
            ("VRAM used", "6720 MiB".to_owned()), ("DXGI budget", "7339 MiB".to_owned()),
            ("Runner target", "7110 MiB".to_owned()), ("Dedicated VRAM", "8147 MiB".to_owned()),
            ("Shared used / budget", "91 / 2048 MiB".to_owned()), ("Budget remaining", "619 MiB".to_owned()),
        ]);
        assert_eq!(s.compact_in("fr"), s.compact_in("en"));
        assert_eq!(s.detail_in("fr"), s.detail_in("en"));
        assert_eq!(s.compact_in("ru"), "6,6 / 7,2 ГиБ (бюджет)");
        assert_eq!(s.detail_in("ru"), [
            ("Занято VRAM", "6720 МиБ".to_owned()), ("Бюджет DXGI", "7339 МиБ".to_owned()),
            ("Цель раннера", "7110 МиБ".to_owned()), ("Память адаптера", "8147 МиБ".to_owned()),
            ("Общая: занято / бюджет", "91 / 2048 МиБ".to_owned()), ("До бюджета", "619 МиБ".to_owned()),
        ]);
    }

    #[test]
    fn changing_missing_and_recovered_budget_replaces_whole_sample() {
        let cache=Latest::default();
        assert_eq!(cache.get().compact(), UNKNOWN);
        for b in [800, 700, 0, 950] {
            cache.set(VideoMemory::sample(Some(groups(750*MIB, b*MIB)), None, |limit,_| limit.saturating_sub(100*MIB)));
            let s=cache.get();
            let (en, ru, diff) = if b < 750 {
                ("Over budget", "Сверх бюджета", 750 - b)
            } else {
                ("Budget remaining", "До бюджета", b - 750)
            };
            assert_eq!(s.detail_in("en")[5], (en, format!("{diff} MiB")));
            assert_eq!(s.detail_in("ru")[5], (ru, format!("{diff} МиБ")));
            assert_eq!(s.detail()[3].1, UNKNOWN); // capacity never borrowed from budget
            assert_eq!(s.target, Some(b.saturating_sub(100)*MIB));
        }
        cache.set(VideoMemory::sample(None, Some(8192*MIB), |_,_| panic!("missing DXGI data")));
        assert_eq!(cache.get().detail_in("en")[3].1, "8192 MiB");
        assert_eq!(cache.get().detail_in("ru")[3].1, "8192 МиБ");
        for (i,(_,v)) in cache.get().detail().into_iter().enumerate() {
            if i!=3 { assert_eq!(v, UNKNOWN); }
        }
        assert_eq!(cache.get().compact(), UNKNOWN);
        cache.set(VideoMemory::sample(Some(groups(0,0)), None, |_,_| 0));
        assert_eq!(cache.get().compact_in("en"), "0.0 / 0.0 GiB (budget)");
        assert_eq!(cache.get().compact_in("ru"), "0,0 / 0,0 ГиБ (бюджет)");
        assert_eq!(cache.get().detail_in("en")[5], ("Budget remaining", "0 MiB".into()));
        assert_eq!(cache.get().detail_in("ru")[5], ("До бюджета", "0 МиБ".into()));
    }

    #[test]
    fn extremes_no_negative_or_wrapping_values() {
        for (used,budget) in [(0,u64::MAX),(u64::MAX,0),(u64::MAX,u64::MAX)] {
            let s=VideoMemory::sample(Some(groups(used,budget)), None, |b,_| b);
            assert_eq!(s.detail_in("en")[5].1, format!("{} MiB", used.abs_diff(budget) / MIB));
            assert_eq!(s.detail_in("ru")[5].1, format!("{} МиБ", used.abs_diff(budget) / MIB));
        }
        assert_eq!(gib(u64::MAX, '.'), "17179869184.0");
        assert_eq!(gib(u64::MAX, ','), "17179869184,0");
        for v in [None,Some(f32::NAN),Some(f32::INFINITY),Some(-0.2),Some(100.1)] {
            assert_eq!(queue_percent(v), UNKNOWN);
        }
        assert_eq!(queue_percent(Some(83.1)), "83%");
        assert_eq!(queue_percent(Some(0.0)), "0%");
        assert_eq!(queue_percent(Some(100.0)), "100%");
    }
    #[test]
    fn concurrent_publication_is_one_whole_sample() {
        let a = VideoMemory::sample(Some(groups(100, 700)), Some(997), |b, _| b / 2);
        let b = VideoMemory::sample(Some(groups(800, 900)), Some(1001), |b, _| b / 2);
        let cache = Latest::default();
        cache.set(a);
        std::thread::scope(|s| {
            s.spawn(|| {
                for i in 0..10000 { cache.set(if i % 2 == 0 { b } else { a }); }
            });
            for _ in 0..10000 {
                let v = cache.get();
                assert!(v == a || v == b);
            }
        });
    }
}
