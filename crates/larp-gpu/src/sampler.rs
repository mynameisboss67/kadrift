//! Samplers as the host describes them, from the console's sampler
//! description (`CreateSamplerX`), which names the hardware's sampler
//! fields. (Immediate samplers in shader code come decoded with the
//! translation.)

use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;

enum MipBias {
    Auto,
    AutoSoft,
    Offset(f32),
    Off,
}

fn mip_bias_offset() -> f32 {
    static MODE: OnceLock<MipBias> = OnceLock::new();
    let mode = MODE.get_or_init(|| {
        let value = std::env::var("LARP_MIP_BIAS").unwrap_or_default();
        match value.trim().to_ascii_lowercase().as_str() {
            // Not set: the title's own level bias is its upscaler's already (its secondary bias, `level_bias`:
            // -1 at the full size, -1.59 at two thirds, -2 at half, as the upscaler's formula gives), so the
            // layer adds none. 4.7 to 4.7.3 added the same again and sampled every texture about a level and
            // a half finer than the console does: shimmer under the upscaler, and streaming asked for mips
            // the picture did not need (larp-amd 1153, 1164, 1190). The layer's own only where the title's
            // is left out (`LARP_SECONDARY_BIAS=0`), as before the title's was read.
            "" => {
                if secondary_bias_on() {
                    tracing::info!(
                        "samplers: the layer adds no level bias of its own, the title's is its upscaler's \
                         (LARP_MIP_BIAS=auto adds the layer's too, as 4.7 to 4.7.3 did)"
                    );
                    MipBias::Off
                } else {
                    MipBias::Auto
                }
            }
            "auto" => MipBias::Auto,
            "auto-soft" => MipBias::AutoSoft,
            "off" => MipBias::Off,
            value => match value.parse::<f32>() {
                Ok(offset) if offset.is_finite() => MipBias::Offset(offset),
                _ => {
                    tracing::warn!(value, "sampler: invalid LARP_MIP_BIAS, using auto");
                    MipBias::Auto
                }
            },
        }
    });
    if matches!(mode, MipBias::Off) {
        return 0.0;
    }
    let Some(ratio) = crate::dlss::render_ratio() else {
        static SAID: std::sync::Once = std::sync::Once::new();
        SAID.call_once(|| tracing::info!("sampler: no render ratio, extra LARP_MIP_BIAS offset inactive"));
        return 0.0;
    };
    match mode {
        MipBias::Auto => ratio.log2() - 1.0,
        MipBias::AutoSoft => ratio.log2(),
        MipBias::Offset(offset) => *offset,
        MipBias::Off => 0.0,
    }
}

/// The fields both forms share.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Fields {
    /// Point 0, bilinear 1, anisotropic point 2, anisotropic bilinear 3.
    mag: u32,
    min: u32,
    /// None 0, point 1, linear 2.
    mip: u32,
    /// Plain 0, minimum 1, maximum 2.
    mode: u32,
    /// Host address modes.
    address: [u32; 3],
    anisotropy: u32,
    /// Host comparison function.
    compare: u32,
    min_lod: f32,
    max_lod: f32,
    bias: f32,
    border: [f32; 4],
}

impl Fields {
    fn host(&self, mip_bias_offset: impl FnOnce() -> f32) -> D3D12_SAMPLER_DESC {
        let linear = |f: u32| u32::from(f == 1 || f == 3);
        let aniso = self.mag >= 2 || self.min >= 2;
        // The console compares when the instruction says so, with the
        // sampler's function; the host needs a comparison sampler for that.
        // A sampler given a real test (less ... greater-or-equal) is one;
        // never, always and none are plain samplers.
        const LESS: u32 = 2;
        const GREATER_EQUAL: u32 = 7;
        let compares = (LESS..=GREATER_EQUAL).contains(&self.compare);
        let reduction = match self.mode {
            1 => 2,
            2 => 3,
            _ => u32::from(compares),
        };
        let filter = if aniso {
            0x55
        } else {
            linear(self.min) << 4 | linear(self.mag) << 2 | u32::from(self.mip == 2)
        };
        let mut bias = self.bias;
        if reduction == 0
            && self.compare < LESS
            && self.mip != 0
            && self.min_lod < self.max_lod
            && (aniso || linear(self.min) != 0 || linear(self.mag) != 0)
        {
            let offset = mip_bias_offset();
            if offset != 0.0 {
                bias = (bias + offset).clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX);
            }
        }
        D3D12_SAMPLER_DESC {
            Filter: D3D12_FILTER((reduction << 7 | filter) as i32),
            AddressU: D3D12_TEXTURE_ADDRESS_MODE(self.address[0] as i32),
            AddressV: D3D12_TEXTURE_ADDRESS_MODE(self.address[1] as i32),
            AddressW: D3D12_TEXTURE_ADDRESS_MODE(self.address[2] as i32),
            MipLODBias: bias,
            MaxAnisotropy: if aniso {
                raised(self.anisotropy.clamp(1, 16), true, anisotropy_floor())
            } else {
                1
            },
            ComparisonFunc: D3D12_COMPARISON_FUNC(self.compare.max(1) as i32),
            BorderColor: self.border,
            MinLOD: self.min_lod,
            // Without a mip filter the console samples mip 0 only.
            MaxLOD: if self.mip == 0 {
                self.min_lod
            } else {
                self.max_lod
            },
        }
    }
}

/// `LARP_SECONDARY_BIAS=0` (or `off`) leaves out the title's secondary bias
/// (word 12), as before; on unless so set.
fn secondary_bias_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var("LARP_SECONDARY_BIAS")
            .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
        if off {
            tracing::info!("samplers: the title's secondary level bias is left out (LARP_SECONDARY_BIAS=0)");
        }
        !off
    })
}

// Two descriptors with the same input can differ after the filter guard.
// Remember the last four triples per worker so alternating filters do not
// enter the global lock on every descriptor.
type BiasKey = (u32, u32, u32);

fn note_bias(first: f32, second: f32, bias: f32) {
    use std::sync::Mutex;
    static SEEN: Mutex<Vec<BiasKey>> = Mutex::new(Vec::new());
    thread_local! {
        static RECENT: std::cell::Cell<[Option<BiasKey>; 4]> = const { std::cell::Cell::new([None; 4]) };
    }
    let key = (first.to_bits(), second.to_bits(), bias.to_bits());
    let mut recent = RECENT.get();
    if recent.contains(&Some(key)) { return; }
    recent.rotate_right(1);
    recent[0] = Some(key);
    RECENT.set(recent);
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 16 && !seen.contains(&key) {
        seen.push(key);
        drop(seen);
        tracing::info!(first, second, host = bias, "samplers: the title's level bias (its upscaler's is the second)");
    }
}

/// The title's level bias as the host takes it: words 11 and 12 (see
/// [`level_bias`]), the second left out under `LARP_SECONDARY_BIAS=0`.
pub(crate) fn title_bias(words: &[u32; 27]) -> f32 {
    let second = if secondary_bias_on() { f32::from_bits(words[12]) } else { 0.0 };
    let secondary = if adaptive_secondary() { eased_secondary(second) } else { second };
    level_bias(f32::from_bits(words[11]), secondary)
}

// Scale-dependent secondary bias following vodka-rdna 1.4.2 sampler.rs
// (GPL-3.0). Both descriptor paths consume title_bias, including ALWAYS
// samplers that the old offset closure never reached. No stacking with
// R35/R37 or a manual MIP bias. Primary material bias is left intact.
fn adaptive_secondary() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        let on = secondary_bias_on()
            && std::env::var("LARP_KTO312_ADAPTIVE_MIP").as_deref() == Ok("1")
            && std::env::var("LARP_MIP_BIAS").unwrap_or_default().trim().is_empty();
        if on {
            tracing::info!("Kto 3.12: scaled secondary texture bias, no additive R35/R37 offsets");
        }
        on
    })
}

fn eased_secondary(secondary: f32) -> f32 {
    if !secondary.is_finite() { return 0.0; }
    let raw = secondary.clamp(-2.0, 31.0 / 16.0);
    if raw >= 0.0 { return raw; }
    // Clamping the console field to -2 bounds the compensation at one level.
    let compensation = ((-1.0 - raw) * 100.0).round().max(58.0) * 0.01;
    (raw + compensation).min(0.0)
}

#[test]
fn secondary_bias_applied_once_without_changing_primary() {
    for (input, expected) in [
        (-2.67, -1.0), (-1.678072, -0.998072), (-1.58, -1.0),
        (-1.0, -0.42), (-0.4, 0.0), (0.0, 0.0), (0.75, 0.75),
        (f32::NAN, 0.0), (f32::INFINITY, 0.0),
    ] {
        let adjusted = eased_secondary(input);
        assert!((adjusted - expected).abs() < 1e-5);
        assert!((level_bias(0.125, adjusted) - adjusted - 0.125).abs() < 1e-6);
    }
}

/// The host's level bias for the console description's two, its LOD bias
/// (word 11) and its secondary LOD bias (word 12): their sum, within what
/// the host takes.
///
/// The console's sampler has both: `LOD_BIAS` (signed 5.8) and
/// `LOD_BIAS_SEC` (signed 1.4), each added to the computed level. The
/// second holds no more than -2 to 1.9375, so a larger one stops there as
/// the hardware's field does. A word that is no number is no bias.
///
/// The second is where the title puts the bias of its upscaler (-1.58 at
/// two thirds, -2 at half). Left out, every texture is sampled as the
/// render size would sample it, not the output's. From SousaTrashBin/larp
/// 6827d49.
fn level_bias(first: f32, second: f32) -> f32 {
    /// `LOD_BIAS_SEC`'s range: six bits, four of them fraction.
    const SECOND: (f32, f32) = (-2.0, 31.0 / 16.0);
    let number = |v: f32| if v.is_finite() { v } else { 0.0 };
    let sum = number(first) + number(second).clamp(SECOND.0, SECOND.1);
    sum.clamp(D3D12_MIP_LOD_BIAS_MIN, D3D12_MIP_LOD_BIAS_MAX)
}

/// The console's sampler description (27 words): flags, magnification,
/// minification, mip and depth filters, filter mode, three address modes,
/// minimum and maximum LOD, LOD bias, secondary bias, anisotropy, its bias
/// and threshold, comparison, border color, then tuning words.
pub(crate) fn console(words: &[u32; 27]) -> D3D12_SAMPLER_DESC {
    let f = |i: usize| f32::from_bits(words[i]);
    let fields = Fields {
        mag: words[1],
        min: words[2],
        mip: words[3],
        mode: words[5],
        address: [words[6], words[7], words[8]],
        min_lod: f(9),
        max_lod: f(10),
        bias: title_bias(words),
        anisotropy: words[13],
        compare: words[16],
        border: [f(17), f(18), f(19), f(20)],
    };
    static FIX: OnceLock<(bool, bool)> = OnceLock::new();
    let &(stable, fine) = FIX.get_or_init(|| {
        let eligible = secondary_bias_on()
            && std::env::var("LARP_MIP_BIAS").unwrap_or_default().trim().is_empty();
        let enabled = |key| std::env::var(key).as_deref() == Ok("1");
        (eligible && enabled("LARP_R35_STABLE_MIPS"), eligible && enabled("LARP_R37_FINE_MIPS"))
    });
    let result = fields.host(|| {
        if adaptive_secondary() {
            return 0.0;
        }
        // The secondary word already carries the scale when the descriptor
        // is made. Do not rely on a previous dispatch or touch the scale latch.
        if fine && fields.mode == 0 && fields.mip == 2 && fields.min_lod == 0.0
            && fields.max_lod >= 2.0 && matches!(fields.min, 1 | 3)
            && crate::dlss::upscaler() == crate::dlss::FSR
            && let Some(offset) = fine_offset(f(11), f(12))
        {
            return offset;
        }
        if stable { stable_mip_offset(f(11), f(12)) } else { mip_bias_offset() }
    });
    note_bias(f(11), f(12), result.MipLODBias);
    result
}

// Compare -0.75 with the owner's -1.0 at 1200/1920. Replace the old
// correction, never add both. Removing R37 restores the R35 selection.
fn fine_offset(primary: f32, secondary: f32) -> Option<f32> {
    let owner = 0.625_f32.log2() - 1.0;
    (primary == 0.0 && (secondary - owner).abs() <= 1e-6).then_some(-0.75 - secondary)
}

#[test]
fn fine_mips_only_replace_the_owner_secondary() {
    let owner = -1.6780719757080078_f32;
    assert_eq!(owner + fine_offset(0., owner).unwrap(), -0.75);
    assert_eq!(owner + stable_mip_offset(0., owner), -1.);
    assert_eq!(fine_offset(-0.1, owner), None);
    for other in [-2., -1.585, -1., 0., f32::NAN] {
        assert_eq!(fine_offset(0., other), None);
    }
}

// The default upscale bias is log2(scale)-1. Remove the extra
// octave only for its strongly negative secondary component. A descriptor
// keeps the same result even if made before the first dispatch. No override
// of custom primary bias, comparison samplers, reduction filters or mip 0.
fn stable_mip_offset(primary: f32, secondary: f32) -> f32 {
    if primary == 0.0 && (-2.0..-1.0).contains(&secondary) {
        // The FSR ratio changes with the profile. Hold the resulting bias
        // at -1 for these filters, including 62.5% and Quality. Inspired by
        // VGLALALA/vodka-rdna v1.4.2 and larp-more-better v0.6.3. Never
        // soften a native image or a deliberately biased primary sampler.
        -1.0 - secondary
    } else { 0.0 }
}

#[test]
fn secondary_bias_guard_preserves_custom_and_native_levels() {
    for s in [0.0, -1.0, 0.1, -3.0, f32::NAN, f32::INFINITY] {
        assert_eq!(stable_mip_offset(0.,s),0.);
    }
    assert_eq!(stable_mip_offset(-0.2,-1.585),0.);
    assert_eq!(stable_mip_offset(0.,-2.),1.0);
    assert!((stable_mip_offset(0.,-1.585)-0.585).abs()<0.00001);
    let mut last = -3.;
    for i in -200..=0 {
        let s = i as f32 * 0.01;
        let corrected = s + stable_mip_offset(0.,s);
        if s <= -1.0 { assert_eq!(corrected, -1.0); }
        assert!(corrected >= last && corrected <= 0.);
        last = corrected;
    }
}

#[cfg(test)]
mod tests {
    use super::Fields;

    #[test]
    fn bias_only_changes_mipmapped_texture_filters() {
        let linear = Fields {
            mag: 1,
            min: 1,
            mip: 2,
            mode: 0,
            address: [1; 3],
            anisotropy: 8,
            compare: 1,
            min_lod: 0.0,
            max_lod: 8.0,
            bias: 0.5,
            border: [0.0; 4],
        };
        let offset = || -1.5;
        assert_eq!(linear.host(offset).MipLODBias, -1.0);
        assert_eq!(Fields { min: 3, ..linear }.host(offset).MipLODBias, -1.0);
        for excluded in [
            Fields { compare: 2, ..linear },
            Fields { mode: 1, ..linear },
            Fields { mode: 2, ..linear },
            Fields { mip: 0, ..linear },
            Fields { max_lod: 0.0, ..linear },
            Fields { mag: 0, min: 0, ..linear },
        ] {
            assert_eq!(excluded.host(offset).MipLODBias, linear.bias);
        }
    }

    #[test]
    fn owner_scale_stabilizes_linear_but_preserves_comparison_and_fixed_lod() {
        let own = crate::mip_bias::offset(crate::mip_bias::Mode::Auto, Some(1200.0 / 1920.0));
        assert!((own + 1.678072).abs() < 1e-6);
        let f = Fields {
            mag: 1, min: 1, mip: 2, mode: 0, address: [1; 3], anisotropy: 1,
            compare: 1, min_lod: 0.0, max_lod: 8.0, bias: own, border: [0.0; 4],
        };
        let correction = || super::stable_mip_offset(0., own);
        assert_eq!(f.host(|| 0.).MipLODBias, own);
        assert_eq!(f.host(correction).MipLODBias, -1.);
        for keep in [Fields { compare: 4, ..f }, Fields { mip: 0, ..f }, Fields { max_lod: 0., ..f }] {
            assert_eq!(keep.host(correction).MipLODBias, own);
        }
    }

    /// A console description with these two bias words and nothing else.
    fn described(first: f32, second: f32) -> [u32; 27] {
        let mut words = [0u32; 27];
        words[11] = first.to_bits();
        words[12] = second.to_bits();
        words
    }

    #[test]
    fn the_secondary_bias_reaches_the_host_sampler() {
        use super::title_bias;
        // As the title writes its upscaler's bias: the second word alone.
        assert_eq!(title_bias(&described(0.0, -2.0)), -2.0);
        assert_eq!(title_bias(&described(0.0, -1.585)), -1.585);
        // A description with none has none.
        assert_eq!(title_bias(&described(0.0, 0.0)), 0.0);
        // The first alone, as before, and the two together.
        assert_eq!(title_bias(&described(0.5, 0.0)), 0.5);
        assert_eq!(title_bias(&described(0.5, -1.5)), -1.0);
    }

    #[test]
    fn a_bias_stays_within_what_the_hardware_and_the_host_take() {
        use super::level_bias;
        // The second stops at its field's ends.
        assert_eq!(level_bias(0.0, -2.585), -2.0);
        assert_eq!(level_bias(0.0, 3.0), 1.9375);
        // The sum stops at the host's.
        assert_eq!(level_bias(-15.0, -2.0), -16.0);
        assert_eq!(level_bias(15.0, 1.0), 15.99);
        // A word that is no number is none.
        assert_eq!(level_bias(f32::NAN, -2.0), -2.0);
        assert_eq!(level_bias(0.5, f32::INFINITY), 0.5);
    }
}

/// `LARP_ANISOTROPY=<2..16>`: samplers the title made anisotropic filter at
/// this level at least (the console build asks for 2x to 8x): sharper ground
/// and road textures at flat angles; other samplers stay as they are. Unset,
/// `0` or `off`: the title's levels, on every card. From SousaTrashBin/larp a46b0a1 (larp-winner b615502).
pub(crate) fn anisotropy_floor() -> Option<u32> {
    static FLOOR: OnceLock<Option<u32>> = OnceLock::new();
    *FLOOR.get_or_init(|| {
        let text = std::env::var("LARP_ANISOTROPY").ok();
        let floor = match text.as_deref() {
            // (Unasked, the title's own level on every card: the console's picture. The source of
            // this, vodka-rdna abd7f390, raises it to 16 on AMD.)
            None => None,
            text => parse_floor(text),
        };
        if let Some(n) = floor {
            tracing::info!("samplers: anisotropic ones filter at {n}x at least (LARP_ANISOTROPY)");
        }
        floor
    })
}

fn parse_floor(text: Option<&str>) -> Option<u32> {
    let n: u32 = text?.trim().trim_end_matches(['x', 'X']).parse().ok()?;
    (2..=16).contains(&n).then_some(n)
}

/// The level a sampler filters at on the host: the title's `level`, raised
/// to `floor` when the sampler is anisotropic (its filter says so and its
/// level is over 1).
pub(crate) fn raised(level: u32, anisotropic: bool, floor: Option<u32>) -> u32 {
    match floor {
        Some(n) if anisotropic && level > 1 => level.max(n).min(16),
        _ => level,
    }
}

#[cfg(test)]
mod anisotropy_tests {
    use super::{parse_floor, raised};

    #[test]
    fn the_switch_reads_a_level_from_2_to_16() {
        assert_eq!(parse_floor(None), None);
        assert_eq!(parse_floor(Some("16")), Some(16));
        assert_eq!(parse_floor(Some(" 8x ")), Some(8));
        for bad in ["", "0", "1", "17", "on", "off", "-4"] {
            assert_eq!(parse_floor(Some(bad)), None, "{bad}");
        }
    }

    #[test]
    fn only_anisotropic_samplers_are_raised_and_never_lowered() {
        assert_eq!(raised(4, true, None), 4);
        assert_eq!(raised(4, true, Some(16)), 16);
        assert_eq!(raised(2, true, Some(8)), 8);
        assert_eq!(raised(16, true, Some(8)), 16);
        assert_eq!(raised(1, true, Some(16)), 1);
        assert_eq!(raised(4, false, Some(16)), 4);
    }
}
