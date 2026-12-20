//! On low-memory configurations the title creates the new alias pool
//! while the old allocations are still referenced by earlier frames.
//! Keep the saved choice separate from the running one until next boot.
use larp_game::settings::{Setting, Target, When};

pub(super) fn should_defer(def: &Setting, guard: bool) -> bool {
    guard && (matches!(def.when, When::Reset)
        || matches!(def.target, Target::FrameGenerator)
        || def.key == "texture_detail")
}

#[cfg(test)]
mod tests {
    use super::*;
    use larp_game::settings::SETTINGS;
    #[test]
    fn memory_heavy_changes_can_be_saved_without_resetting_the_scene() {
        for def in SETTINGS {
            assert!(!should_defer(def, false));
            if def.when == When::Reset { assert!(should_defer(def, true), "{}", def.key); }
        }
        for (k, next) in [("scaling_mode", true), ("upscaler_mode", true), ("texture_detail", true),
                ("frame_generator", true), ("frame_rate", false), ("frame_generation", false),
                ("upscaler_sharpening", false)] {
            let def = SETTINGS.iter().find(|d| d.key == k).unwrap();
            assert_eq!(should_defer(def, true), next, "{k}");
        }
    }
}
