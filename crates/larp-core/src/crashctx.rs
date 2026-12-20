//! The run's context for crash reports (`larp_loader` appends it to `crashes.log`): its settings,
//! how long the run and the world had been going, and the layer's last events. Here, not in the
//! loader, so that every crate can note an event.

/// What a crash report says about the run besides the crash: the run's settings, set once
/// at the start ([`set_context`]), how long the run and the world had been going, and the
/// layer's last events ([`note_event`]). A player's report then names its options without
/// a second question (8 December: most reports came without them).
static CONTEXT: std::sync::OnceLock<String> = std::sync::OnceLock::new();
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static WORLD: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
static EVENTS: std::sync::Mutex<std::collections::VecDeque<(std::time::Instant, String)>> =
    std::sync::Mutex::new(std::collections::VecDeque::new());
const EVENT_LINES: usize = 24;

/// The run's settings for crash reports (one or a few lines); the first call holds.
pub fn set_context(text: String) {
    let _ = STARTED.set(std::time::Instant::now());
    let _ = CONTEXT.set(text);
}

/// The world was entered (the title's render phases are built): crash reports then say how
/// long before the crash.
pub fn note_world() {
    if WORLD.set(std::time::Instant::now()).is_ok() {
        note_event("the world was entered (render phases built)");
    }
}

/// True after the title's first verified render-phases hook marks world entry.
/// This remains false on a build that cannot report that transition.
pub fn world_entered() -> bool {
    WORLD.get().is_some()
}

/// One of the layer's events for the next crash report (a generator switch, a setting
/// changed in the menu): the last [`EVENT_LINES`] are kept.
pub fn note_event(what: &str) {
    let mut events = EVENTS.lock().unwrap_or_else(|e| e.into_inner());
    if events.len() == EVENT_LINES {
        events.pop_front();
    }
    events.push_back((std::time::Instant::now(), what.to_owned()));
}

/// The context lines for a report; the events only if no other thread holds them (it may
/// be the one that faulted).
pub fn context() -> String {
    let mut out = String::new();
    if let Some(started) = STARTED.get() {
        out.push_str(&format!("  run: {} s since the start", started.elapsed().as_secs()));
        match WORLD.get() {
            Some(world) => out.push_str(&format!(", {} s since the world was entered\n", world.elapsed().as_secs())),
            None => out.push_str(", before the world was entered (title screen or loading)\n"),
        }
    }
    if let Some(text) = CONTEXT.get() {
        for line in text.lines() {
            out.push_str(&format!("  {line}\n"));
        }
    }
    if let Ok(events) = EVENTS.try_lock() {
        for (at, what) in events.iter() {
            out.push_str(&format!("  event {} s before: {what}\n", at.elapsed().as_secs()));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_report_names_the_settings_the_world_and_the_last_events() {
        set_context("settings: frame_generation=2x\noptions: LARP_FG_PROXY=0".to_owned());
        for i in 0..(EVENT_LINES + 3) {
            note_event(&format!("event {i}"));
        }
        note_world();
        let text = context();
        assert!(text.contains("s since the start"), "{text}");
        assert!(text.contains("s since the world was entered"), "{text}");
        assert!(text.contains("  settings: frame_generation=2x\n"), "{text}");
        assert!(text.contains("  options: LARP_FG_PROXY=0\n"), "{text}");
        // Only the last EVENT_LINES are kept: the first few are gone, the world's is the last.
        assert!(!text.contains("event 0\n"), "{text}");
        assert!(text.trim_end().ends_with("the world was entered (render phases built)"), "{text}");
        assert_eq!(text.matches("  event ").count(), EVENT_LINES);
    }
}
