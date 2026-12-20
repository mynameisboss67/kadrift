// Ported from the author's own panels for VIctory and Darner (their `hud.rs`): the palette.
//! What a painted panel is drawn from: the figures of the moment ([`Snapshot`]) and the palette.

/// The figures a painted panel is drawn from, taken every half second.
#[derive(Clone)]
pub(super) struct Snapshot {
    /// The title's frame rate, its frame time and the 1 % low's rate.
    pub(super) fps: f64,
    pub(super) frame_ms: f64,
    pub(super) low1_fps: f64,
    /// Frame generation: frames shown for each of the title's (0: off), and whether it is AMD's.
    pub(super) generation: (u32, bool),
    pub(super) xess_waiting: bool,
    /// The frames a second the screen shows (generated ones included).
    pub(super) screen_fps: f64,
    /// Whether any frame counts yet (until then the figures show "--").
    pub(super) counted: bool,
    /// Time with work queued during the last meter interval (not hardware utilization).
    /// Memory: one DXGI sample in bytes; process RAM below in GiB.
    pub(super) busy: Option<f32>,
    pub(super) vram: super::super::perf::VideoMemory,
    pub(super) ram: f64,
    pub(super) height: u32,
}

// The small performance panel's palette, the launcher's: its text, its labels, its accent, its ground.
pub(super) const S_TEXT: [u8; 3] = [233, 231, 226];
pub(super) const S_LABEL: [u8; 3] = [163, 168, 174];
pub(super) const S_ACCENT: [u8; 3] = [240, 164, 60];
pub(super) const S_GROUND: [f32; 3] = [16.0, 18.0, 20.0];

// Palette (sRGB 0..255), the settings menu's.
pub(super) const O_WHITE: [u8; 3] = [255, 255, 255];
pub(super) const O_LABEL: [u8; 3] = [213, 162, 212];
pub(super) const O_CYAN: [u8; 3] = [253, 116, 175];
