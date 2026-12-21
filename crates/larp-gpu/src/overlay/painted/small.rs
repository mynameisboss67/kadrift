//! Scale the portable logical drawing once; use the existing GDI text cache and backbuffer.
use super::canvas::{Align, Canvas};
use super::layout::{Draw, Rgb};

pub(super) fn scale(out: (u32, u32), w: u32, h: u32) -> f32 {
    let requested = (out.1 as f32 / 1080.).max(0.35) * super::super::panels::scale();
    let margin = (14 * out.1).div_ceil(941).saturating_mul(2);
    requested
        .min(out.0.saturating_sub(margin) as f32 / w as f32)
        .min(out.1.saturating_sub(margin) as f32 / h as f32)
        .clamp(0.05, 4.)
}
impl Draw for Canvas {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb, alpha: f32) {
        let k = self.k;
        self.rect(x * k, y * k, w * k, h * k, rgb, alpha);
    }
    fn text(&mut self, x: f32, y: f32, px: f32, weight: i32, rgb: Rgb, value: &str) {
        let k = self.k;
        self.text(x * k, y * k, px * k, weight, rgb, 1., Align::Left, value);
    }
}
