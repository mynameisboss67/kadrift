//! The small performance panel: one line in the style of the others, the frame rate (and with frame
//! generation the rate shown), then unless hidden the frame time and the 1 % low, then how busy the
//! card is, its memory and the game's.

use super::super::panels::{self, Part};
use super::canvas::{Align, Canvas};
use super::paint::{S_ACCENT, S_LABEL, S_TEXT, Snapshot};

/// The reference's height: layouts are drawn for a screen of this many pixels and scaled to the
/// screen's own.
const REF_H: f32 = 941.0;

/// Reference units to pixels for a screen `height` high.
pub(super) fn scale(height: u32) -> f32 {
    (height as f32 / REF_H).max(0.5)
}

/// The small panel: one small line in the launcher's look (Segoe UI, off-white figures after grey
/// labels, its amber for the rate frame generation shows): the frame rate, then unless hidden the
/// frame time and the 1 % low, then how busy the card is, its memory and the game's.
pub(super) fn paint(s: &Snapshot, height: u32) -> Canvas {
    let k = scale(height) * panels::scale();
    // (text, whether it is a figure, colour); a label that names the figure after it starts a group.
    let mut parts: Vec<(String, bool, [u8; 3])> = vec![(format!("{:.0}", s.fps), true, S_TEXT), ("fps".into(), false, S_LABEL)];
    let group = |parts: &mut Vec<(String, bool, [u8; 3])>, label: &str, figure: String, colour: [u8; 3]| {
        parts.push((label.to_owned(), false, S_LABEL));
        parts.push((figure, true, colour));
    };
    if s.generation.0 > 1 {
        group(&mut parts, "FG", format!("{:.0}", s.screen_fps), S_ACCENT);
    } else if s.xess_waiting {
        group(&mut parts, "FG", "—".into(), S_LABEL);
    }
    if panels::shows(Part::SmallDetail) {
        parts.push((format!("{:.1}", s.frame_ms), true, S_TEXT));
        parts.push(("ms".into(), false, S_LABEL));
        if s.counted {
            group(&mut parts, "1%", format!("{:.0}", s.low1_fps), S_TEXT);
        }
    }
    let queue = larp_core::i18n::text("perf.gpu_queue");
    let gib = larp_core::i18n::text("perf.gib");
    group(&mut parts, queue, super::super::perf::queue_percent(s.busy), S_TEXT);
    group(&mut parts, "VRAM", s.vram.compact(), S_TEXT);
    group(&mut parts, "RAM", if s.ram > 0.0 { format!("{:.1} {gib}", s.ram) } else { "—".into() }, S_TEXT);
    let groups = ["FG", "1%", queue, "VRAM", "RAM"];
    let size = 11.0;
    let pad = 9.0;
    let gaps: Vec<f32> = parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            if i == 0 {
                0.0
            } else if groups.contains(&p.0.as_str()) || (p.1 && !parts[i - 1].1 && !groups.contains(&parts[i - 1].0.as_str())) {
                12.0
            } else {
                4.0
            }
        })
        .collect();
    // Drawn on a wide picture first, then cut to what it took: the same room at both ends.
    let h = (22.0 * k).ceil() as u32;
    let mut c = Canvas::new((1100.0 * k).ceil() as u32, h);
    c.k = k;
    c.face = super::canvas::Face::Ui;
    let mut x = pad;
    for (i, (t, figure, colour)) in parts.iter().enumerate() {
        x += gaps[i];
        // (Below 600 the canvas draws in its own face, not the menu's narrow figures.)
        let weight = if *figure { 590 } else { 400 };
        x += c.text(x * k, (11.0 - size * 0.66) * k, size * k, weight, *colour, 1.0, Align::Left, t) / k;
    }
    let w = (((x + pad) * k).ceil() as u32).min(c.w);
    let mut out = Canvas::new(w, h);
    out.k = k;
    for row in 0..h {
        let from = (row * c.w * 4) as usize;
        let to = (row * w * 4) as usize;
        out.px[to..to + (w * 4) as usize].copy_from_slice(&c.px[from..from + (w * 4) as usize]);
    }
    out
}
