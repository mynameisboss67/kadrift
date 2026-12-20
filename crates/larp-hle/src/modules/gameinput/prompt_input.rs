//! Physical-input detection for experimental last-used prompt selection.
use super::{KeyState, PadState};
use std::sync::{Mutex, OnceLock};

fn axis_activity(before: f32, now: f32, deadzone: f32) -> bool {
    now.is_finite() && before.is_finite() && now.abs() > deadzone
        && (before.abs() <= deadzone || (now - before).abs() >= 0.04)
}

pub(super) fn pad_activity(before: &PadState, now: &PadState) -> bool {
    now.buttons & !before.buttons != 0
        || axis_activity(before.left_trigger, now.left_trigger, 0.15)
        || axis_activity(before.right_trigger, now.right_trigger, 0.15)
        || [
            (before.left_x, now.left_x), (before.left_y, now.left_y),
            (before.right_x, now.right_x), (before.right_y, now.right_y),
        ].into_iter().any(|(before, now)| axis_activity(before, now, 0.25))
}

pub(super) fn keys(keys: &[KeyState]) {
    if !larp_game::prompts::follows_input() { return; }
    static BOUND: OnceLock<Vec<u8>> = OnceLock::new();
    static HELD: Mutex<[bool; 256]> = Mutex::new([false; 256]);
    let bound = BOUND.get_or_init(|| {
        // The keys the player bound (the LarpCity input layer's `controls.ini`), while mouse and keyboard is on.
        let mut keys: Vec<u8> = if super::mouse::mnk_enabled() {
            super::mouse::bound_keys().into_iter().flat_map(|(_, keys)| keys).collect()
        } else {
            Vec::new()
        };
        keys.extend(super::FALLBACK_BUTTONS.iter().map(|(key, _)| *key));
        keys.extend_from_slice(b"WASDIJKLZC");
        // Mouse clicks and wheel events are tracked separately in Raw Input.
        keys
    });
    let mut held = HELD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut current = [false; 256];
    for key in keys {
        let vk = key.virtual_key;
        let generic = match vk { 0xA0 | 0xA1 => 0x10, 0xA2 | 0xA3 => 0x11, 0xA4 | 0xA5 => 0x12, _ => vk };
        if bound.contains(&vk) || bound.contains(&generic) { current[usize::from(vk)] = true; }
    }
    let pressed = current.iter().zip(held.iter()).any(|(&now, &old)| now && !old);
    *held = current;
    drop(held);
    if pressed { larp_game::prompts::note_input(larp_game::prompts::InputStyle::KeyCaps); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drift_release_and_held_controls_do_not_take_prompts_back() {
        let idle = PadState::default();
        let drift = PadState { left_x: 0.2, right_y: -0.2, left_trigger: 0.1, ..idle };
        assert!(!pad_activity(&idle, &drift));
        let held = PadState { buttons: 4, left_x: 0.8, ..idle };
        assert!(pad_activity(&idle, &held));
        assert!(!pad_activity(&held, &held));
        assert!(!pad_activity(&held, &idle));
        assert!(!pad_activity(&held, &PadState { left_x: 0.81, ..held }));
        assert!(pad_activity(&held, &PadState { left_x: -0.8, ..held }));
    }
    #[test]
    fn triggers_buttons_and_nonfinite_axes() {
        let idle = PadState::default();
        assert!(pad_activity(&idle, &PadState { right_trigger: 0.4, ..idle }));
        assert!(pad_activity(&idle, &PadState { buttons: 1, ..idle }));
        assert!(!pad_activity(&idle, &PadState { right_x: f32::NAN, ..idle }));
    }
}
