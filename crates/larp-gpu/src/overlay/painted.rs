//! Reuse the bounded GDI panel worker and the existing overlay upload/placement.
//! GDI, string masks and new pictures are not created on the Present path.
mod canvas;
pub(super) mod layout;
mod paint;
mod small;
use layout::{Theme, View};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::sync::{Condvar, Mutex};

static OUTPUT: AtomicU64 = AtomicU64::new(0);
pub(super) fn output() -> Option<(u32, u32)> {
    let packed = OUTPUT.load(Ordering::Relaxed);
    (packed != 0).then_some(((packed >> 32) as u32, packed as u32))
}
pub(super) fn theme() -> Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    *THEME.get_or_init(|| Theme::parse(&std::env::var("KADRIFT_UI_THEME").unwrap_or_default()))
}
pub(super) fn sections() -> layout::Parts {
    use super::panels::{Part, enabled};
    layout::Parts {
        graph: enabled(Part::Graph),
        memory: enabled(Part::Memory),
        resolutions: enabled(Part::Resolutions),
        queue: enabled(Part::Queue),
    }
}
pub(super) fn picture_size(out: (u32, u32), expanded: bool) -> (u32, u32) {
    let (w, h) = layout::dimensions_for(theme(), expanded, sections());
    let k = small::scale(out, w, h);
    ((w as f32 * k).ceil() as u32, (h as f32 * k).ceil() as u32)
}
pub(super) struct Job {
    pub view: Arc<View>,
    pub expanded: bool,
    pub epoch: u64,
}
#[derive(Default)]
struct Inbox {
    job: Option<Job>,
    closed: bool,
}
pub(super) struct Sink(Arc<(Mutex<Inbox>, Condvar)>);
impl Sink {
    pub fn send(&self, job: Job) {
        let (lock, wake) = &*self.0;
        lock.lock().unwrap_or_else(|e| e.into_inner()).job = Some(job);
        wake.notify_one();
    }
}
impl Drop for Sink {
    fn drop(&mut self) {
        let (lock, wake) = &*self.0;
        lock.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        wake.notify_one();
    }
}
pub(super) fn worker() -> Sink {
    let inbox = Arc::new((Mutex::new(Inbox::default()), Condvar::new()));
    let work = inbox.clone();
    let _ = std::thread::Builder::new()
        .name("kadrift-f9-paint".into())
        .spawn(move || {
            loop {
                let job = {
                    let (lock, wake) = &*work;
                    let state = lock.lock().unwrap_or_else(|e| e.into_inner());
                    let mut state = wake
                        .wait_while(state, |s| !s.closed && s.job.is_none())
                        .unwrap_or_else(|e| e.into_inner());
                    if state.closed {
                        break;
                    }
                    let Some(job) = state.job.take() else {
                        continue;
                    };
                    job
                };
                if !super::perf::current(job.epoch) {
                    continue;
                }
                let out = output().unwrap_or((1920, 1080)); // layout bootstrap only, never reported as a reading
                let skin = theme();
                let parts = sections();
                let (lw, lh) = layout::dimensions_for(skin, job.expanded, parts);
                let scale = small::scale(out, lw, lh);
                let (w, h) = (
                    (lw as f32 * scale).ceil() as u32,
                    (lh as f32 * scale).ceil() as u32,
                );
                let mut c = canvas::Canvas::new(w, h);
                c.k = scale;
                c.face = canvas::Face::Ui;
                layout::draw_for_tint(
                    &mut c,
                    skin,
                    job.expanded,
                    parts,
                    &job.view,
                    |key| larp_core::i18n::text(key),
                    super::panels::opacity(),
                    super::panels::f9_tint(),
                );
                let pixels = paint::straight(&c.px);
                super::perf::publish(
                    job.epoch,
                    Arc::new(move |width, height| {
                        OUTPUT.store(
                            (u64::from(width) << 32) | u64::from(height),
                            Ordering::Relaxed,
                        );
                        ((width, height) == out).then(|| (w, h, pixels.clone()))
                    }),
                );
            }
        });
    Sink(inbox)
}
