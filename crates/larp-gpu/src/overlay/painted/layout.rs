//! Single production drawing for GDI and deterministic, non-gameplay previews.
//! Coordinates are logical pixels at 1080p. Text coordinates are top left.
pub type Rgb = [u8; 3];

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    #[default]
    Standard,
    Studio,
}
impl Theme {
    pub fn parse(token: &str) -> Self {
        if token.trim().eq_ignore_ascii_case("studio") {
            Self::Studio
        } else {
            Self::Standard
        }
    }
}

pub trait Draw {
    fn rect(&mut self, x: f32, y: f32, w: f32, h: f32, rgb: Rgb, alpha: f32);
    fn text(&mut self, x: f32, y: f32, px: f32, weight: i32, rgb: Rgb, value: &str);
}

pub struct View {
    pub base: String,
    pub output: String,
    pub source: String,
    pub fg: String,
    pub up: String,
    pub frame: String,
    pub low: String,
    pub queue: String,
    pub vram: String,
    pub ram: String,
    pub render: String,
    pub display: String,
    pub graph_ms: Vec<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Parts {
    pub graph: bool,
    pub memory: bool,
    pub resolutions: bool,
    pub queue: bool,
}
impl Parts {
    pub const ALL: Self = Self {
        graph: true,
        memory: true,
        resolutions: true,
        queue: true,
    };
}

pub fn dimensions(theme: Theme, expanded: bool) -> (u32, u32) {
    dimensions_for(theme, expanded, Parts::ALL)
}
pub fn dimensions_for(theme: Theme, expanded: bool, parts: Parts) -> (u32, u32) {
    let (w, h) = match (theme, expanded) {
        (Theme::Standard, false) => (264, 149),
        (Theme::Standard, true) => (264, 389),
        (Theme::Studio, false) => (248, 167),
        (Theme::Studio, true) => (248, 402),
    };
    if !expanded {
        return (w, h);
    }
    let (graph, queue, memory, res) = if theme == Theme::Standard {
        (65, 20, 40, 52)
    } else {
        (63, 21, 40, 51)
    };
    let hidden = if parts.graph { 0 } else { graph }
        + if parts.queue { 0 } else { queue }
        + if parts.memory { 0 } else { memory }
        + if parts.resolutions { 0 } else { res };
    (w, h - hidden)
}

#[derive(Clone, Copy)]
struct Palette {
    top: Rgb,
    bottom: Rgb,
    text: Rgb,
    sub: Rgb,
    accent: Rgb,
    line: Rgb,
}
const STANDARD: Palette = Palette {
    top: [13, 18, 22],
    bottom: [5, 9, 12],
    text: [244, 247, 247],
    sub: [192, 204, 205],
    accent: [121, 213, 201],
    line: [96, 117, 119],
};
const STUDIO: Palette = Palette {
    top: [23, 18, 16],
    bottom: [10, 9, 9],
    text: [245, 238, 222],
    sub: [206, 191, 177],
    accent: [240, 172, 111],
    line: [128, 105, 90],
};

/// Small flat strips approximate a smoked vertical gradient in the same RGBA bitmap.
/// No texture, GPU resource, driver query or separate rendering pass is introduced.
fn back(d: &mut impl Draw, p: &Palette, w: f32, h: f32, alpha: f32) {
    let bands = 16;
    for i in 0..bands {
        let f = i as f32 / (bands - 1) as f32;
        let mix = |a: u8, b: u8| (a as f32 * (1. - f) + b as f32 * f).round() as u8;
        let rgb = std::array::from_fn(|j| mix(p.top[j], p.bottom[j]));
        let y = (h * i as f32 / bands as f32).round();
        let end = (h * (i + 1) as f32 / bands as f32).round();
        d.rect(0., y, w, end - y, rgb, alpha);
    }
}
fn rule(d: &mut impl Draw, x: f32, y: f32, w: f32, p: &Palette) {
    d.rect(x, y, w, 1., p.line, 0.68);
}
fn row(d: &mut impl Draw, y: f32, col: f32, label: &str, value: &str, p: &Palette) {
    d.text(
        13.,
        y,
        if label.chars().count() > 16 { 12. } else { 13. },
        450,
        p.sub,
        label,
    );
    d.text(
        col,
        y - 0.8,
        if value.chars().count() > 16 { 12. } else { 14. },
        600,
        p.text,
        value,
    );
}
fn readout(d: &mut impl Draw, x: f32, y: f32, label: &str, value: &str, p: &Palette) {
    d.text(x, y, 12., 450, p.sub, label);
    d.text(x, y + 15., 20., 600, p.text, value);
}
fn plot(d: &mut impl Draw, pos: (f32, f32, f32, f32), v: &View, p: &Palette) {
    let (x, y, w, h) = pos;
    let values = &v.graph_ms[v.graph_ms.len().saturating_sub(96)..];
    let top = values
        .iter()
        .copied()
        .filter(|x| x.is_finite())
        .fold(1000. / 30., f32::max);
    for f in [0., 0.5, 1.] {
        d.rect(
            x,
            y + h * f,
            w,
            1.,
            p.line,
            if f == 1. { 0.64 } else { 0.25 },
        );
    }
    if values.is_empty() {
        d.text(x + 3., y + 4., 15., 500, p.sub, "—");
        return;
    }
    let step = (w - 2.) / 95.;
    let start = x + 1. + (96 - values.len()) as f32 * step;
    let mut prev = None;
    for (i, &ms) in values.iter().enumerate() {
        if !ms.is_finite() || ms <= 0. {
            prev = None;
            continue;
        }
        let xx = start + i as f32 * step;
        let yy = y + h - (ms / top).clamp(0., 1.) * (h - 2.);
        d.rect(
            xx,
            y + (yy - y).min(h),
            step.min(w - (xx - x)),
            (y + h - yy).max(0.),
            p.accent,
            0.11,
        );
        if let Some((ax, ay)) = prev {
            // Column strokes join the real interval samples. A spike stays a
            // spike; no interpolation of the numerical timing measurements.
            let (dx, dy): (f32, f32) = (xx - ax, yy - ay);
            let steps = dx.abs().max(dy.abs()).ceil().max(1.) as u32;
            for k in 0..=steps {
                let t = k as f32 / steps as f32;
                d.rect(ax + dx * t, ay + dy * t, 1.35, 1.35, p.accent, 0.98);
            }
        } else {
            d.rect(xx, yy, 1.5, 1.5, p.accent, 1.);
        }
        prev = Some((xx, yy));
    }
}

pub fn draw(
    d: &mut impl Draw,
    theme: Theme,
    expanded: bool,
    v: &View,
    t: impl Fn(&'static str) -> &'static str,
    strength: f32,
) {
    draw_mask(d, theme, expanded, Parts::ALL, v, t, strength)
}
pub fn draw_mask(
    d: &mut impl Draw,
    theme: Theme,
    expanded: bool,
    parts: Parts,
    v: &View,
    t: impl Fn(&'static str) -> &'static str,
    strength: f32,
) {
    draw_for_tint(d, theme, expanded, parts, v, t, strength, None)
}

/// Color changes temper the same dark plate, not the accents, text or data.
#[allow(clippy::too_many_arguments)]
pub fn draw_for_tint(
    d: &mut impl Draw,
    theme: Theme,
    expanded: bool,
    parts: Parts,
    v: &View,
    t: impl Fn(&'static str) -> &'static str,
    strength: f32,
    tint: Option<[[f32; 3]; 4]>,
) {
    let (w, h) = dimensions_for(theme, expanded, parts);
    let (w, h) = (w as f32, h as f32);
    let mut palette = if theme == Theme::Standard {
        STANDARD
    } else {
        STUDIO
    };
    if let Some([tl, tr, bl, br]) = tint {
        // A 42% pigment mix stays dark even with a saturated legacy F10 palette.
        let pigment = |ink: Rgb, a: [f32; 3], b: [f32; 3]| {
            std::array::from_fn(|i| {
                (f32::from(ink[i]) * 0.58 + (a[i] + b[i]).clamp(0., 510.) * 0.21)
                    .round()
                    .clamp(0., 255.) as u8
            })
        };
        palette.top = pigment(palette.top, tl, tr);
        palette.bottom = pigment(palette.bottom, bl, br);
    }
    let p = &palette;
    back(d, p, w, h, strength.clamp(0., 1.));
    if theme == Theme::Standard {
        // Original three-run mark, a tiny masthead and two explicit rate fields.
        for (i, y) in [10., 8., 6.].into_iter().enumerate() {
            d.rect(13. + i as f32 * 3.6, y, 2., 14. - y + 4., p.accent, 0.94);
        }
        d.text(28., 5., 12., 650, p.text, "KADRIFT");
        d.text(
            208.,
            5.,
            12.,
            550,
            p.sub,
            if expanded { "F9 / 02" } else { "F9 / 01" },
        );
        rule(d, 13., 25., w - 26., p);
        d.text(13., 31., 14., 500, p.sub, t("k9.output"));
        d.text(149., 31., 14., 500, p.sub, t("k9.base"));
        d.text(11., 45., 38., 600, p.text, &v.output);
        d.text(147., 52., 29., 600, p.accent, &v.base);
        rule(d, 13., 88., w - 26., p);
        row(d, 94., 139., t("k9.fg"), &v.fg, p);
        row(d, 112., 139., t("perf.upscaler"), &v.up, p);
        d.text(13., 131., 11.5, 450, p.sub, t("k9.source"));
        d.text(122., 131., 11.5, 500, p.sub, &v.source);
        if !expanded {
            return;
        }
        rule(d, 13., 151., w - 26., p);
        readout(d, 13., 158., t("k9.frame"), &v.frame, p);
        readout(d, 149., 158., t("perf.1pct_low"), &v.low, p);
        let mut y = 204.;
        if parts.graph {
            d.text(13., 199., 12., 450, p.sub, t("k9.intervals"));
            plot(d, (13., 217., w - 26., 40.), v, p);
            y += 65.;
        }
        if parts.queue {
            row(d, y, 149., t("perf.gpu_queue"), &v.queue, p);
            y += 20.;
        }
        if parts.memory {
            row(d, y, 149., t("k9.ram"), &v.ram, p);
            row(d, y + 20., 149., t("k9.vram"), &v.vram, p);
            y += 40.;
        }
        if parts.resolutions {
            rule(d, 13., y + 4., w - 26., p);
            row(d, y + 13., 149., t("k9.render"), &v.render, p);
            row(d, y + 34., 149., t("k9.display"), &v.display, p);
        }
    } else {
        // Studio: a stacked split-flap readout instead of the twin-column face.
        d.rect(0., 0., 3., h, p.accent, 0.8);
        d.text(13., 6., 12., 650, p.accent, "K / STUDIO");
        d.text(
            190.,
            6.,
            12.,
            500,
            p.sub,
            if expanded { "F9 : 02" } else { "F9 : 01" },
        );
        rule(d, 13., 26., w - 26., p);
        d.text(13., 39., 16., 500, p.sub, t("k9.output"));
        d.text(137., 26., 39., 600, p.accent, &v.output);
        d.text(13., 75., 15., 500, p.sub, t("k9.base"));
        d.text(137., 67., 27., 600, p.text, &v.base);
        rule(d, 13., 100., w - 26., p);
        row(d, 106., 124., t("k9.fg"), &v.fg, p);
        row(d, 125., 124., t("perf.upscaler"), &v.up, p);
        d.text(13., 148., 11.5, 450, p.sub, t("k9.source"));
        d.text(109., 148., 11.5, 500, p.sub, &v.source);
        if !expanded {
            return;
        }
        rule(d, 13., 168., w - 26., p);
        let mut y = 175.;
        if parts.graph {
            d.text(13., 175., 12., 450, p.sub, t("k9.intervals"));
            plot(d, (13., 194., w - 26., 35.), v, p);
            y += 63.;
        }
        readout(d, 13., y, t("k9.frame"), &v.frame, p);
        readout(d, 137., y, t("perf.1pct_low"), &v.low, p);
        y += 52.;
        if parts.memory || parts.queue {
            rule(d, 13., y - 8., w - 26., p);
        }
        if parts.queue {
            row(d, y, 147., t("perf.gpu_queue"), &v.queue, p);
            y += 21.;
        }
        if parts.memory {
            row(d, y, 147., t("k9.vram"), &v.vram, p);
            row(d, y + 20., 147., t("k9.ram"), &v.ram, p);
            y += 40.;
        }
        if parts.resolutions {
            rule(d, 13., y + 1., w - 26., p);
            row(d, y + 8., 147., t("k9.render"), &v.render, p);
            row(d, y + 28., 147., t("k9.display"), &v.display, p);
        }
    }
}

#[cfg(test)]
mod tint_tests {
    use super::*;
    #[test]
    fn tint_changes_only_plate_not_labels_or_live_values() {
        #[derive(Default)]
        struct Check(Vec<(Rgb, u32)>, Vec<(Rgb, String)>);
        impl Draw for Check {
            fn rect(&mut self, _: f32, _: f32, _: f32, _: f32, rgb: Rgb, a: f32) {
                self.0.push((rgb, a.to_bits()));
            }
            fn text(&mut self, _: f32, _: f32, _: f32, _: i32, rgb: Rgb, s: &str) {
                self.1.push((rgb, s.into()));
            }
        }
        let v = View {
            base: "30".into(),
            output: "53".into(),
            source: "DXGI".into(),
            fg: "on".into(),
            up: "FSR".into(),
            frame: String::new(),
            low: String::new(),
            queue: String::new(),
            vram: String::new(),
            ram: String::new(),
            render: String::new(),
            display: String::new(),
            graph_ms: vec![],
        };
        for theme in [Theme::Standard, Theme::Studio] {
            let (mut original, mut custom) = (Check::default(), Check::default());
            draw_mask(&mut original, theme, false, Parts::ALL, &v, |x| x, 0.5);
            draw_for_tint(
                &mut custom,
                theme,
                false,
                Parts::ALL,
                &v,
                |x| x,
                0.5,
                Some([[100., 25., 70.]; 4]),
            );
            assert_eq!(original.1, custom.1);
            assert_ne!(original.0[0].0, custom.0[0].0);
            assert_eq!(original.0[0].1, 0.5f32.to_bits());
            assert_eq!(original.0[0].1, custom.0[0].1);
        }
    }
}
