//! The layer's settings for the title (`larp_game::settings`): the
//! settings file beside the saves, the values it gives put into the
//! title's settings blocks at the title's own points, and the menu over
//! the game that changes them (F10, [`input`]).
//!
//! How a value reaches the title: at the entry of every
//! `frame_settings_mgr_apply` ([`applying`]), the block the title is about
//! to make current gets every value of ours, so the boot apply has them
//! before anything reads them. What this run puts in is fixed at the start
//! for an option that takes effect at the next start. An option that takes
//! effect while the title runs is changed the way the title's menu pages
//! change a setting: at the entry of the condition of the settings
//! manager's update ([`asking`]), which the title asks every frame, a copy
//! of the current block with the new value goes to the manager's set. The set keeps it as
//! pending, which the update then commits through the apply, or, for a
//! field of the title's restart list, as restart-pending with a frame
//! reset asked for, which the render thread commits at its next frame
//! boundary before it makes the renderer's resources again
//! (`larp_game::settings::When::Reset`).

mod reset_policy;
mod extra;
mod f9_profile;
mod file;
mod look;
mod menu;
mod share;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};

use larp_game::hooks::SettingsManager;
use larp_game::settings::{BLOCK_SIZE, Kind, SETTINGS, Setting, Target, When, size, size_of};

pub use menu::{
    BACK, CONFIRM, DOWN, FIRST_PERSON, LEFT, NEXT_PAGE, PREV_PAGE, RESET, RESET_ALL, RIGHT, TOGGLE, UP, from_pad,
    input_with_state, is_open,
};
#[cfg(test)]
pub(crate) use menu::{SWALLOW_MAX, Swallow};

/// An option's value: one of its choices, or `None`, the title's own (the
/// layer's, for one of the layer's options).
type Pick = Option<usize>;

struct Opt {
    def: &'static Setting,
    /// The file's value.
    wanted: Pick,
    /// What this run puts into the title: the file's value at the start for
    /// an option that takes effect at the next start, the last one given to
    /// the title for one that takes effect at once.
    running: Pick,
    /// A change of an option that takes effect at once, waiting for the
    /// manager's next update.
    queued: Option<Pick>,
    /// The title's own value as its blocks carry it where ours is not in
    /// them (read at its first apply for every option).
    title: Option<f64>,
    /// The environment's value, when a variable fixes the option: its text
    /// and the number.
    env: Option<(String, f64)>,
}

impl Opt {
    /// The number this run writes, if any.
    fn written(&self) -> Option<f64> {
        self.env
            .as_ref()
            .map(|e| e.1)
            .or_else(|| self.running.map(|i| self.def.choices[i].value))
    }

    /// When a change takes effect in this run. One of the layer's own
    /// options does not go through the title's settings manager.
    fn when(&self, live: bool) -> When {
        if self.def.target == Target::FrameGenerator {
            let xess = |pick: Pick| pick.is_some_and(|i| self.def.choices[i].text == "xess");
            if xess(self.running) != xess(self.wanted) {
                return When::Start("XeSS frame generation uses a swap chain chosen at startup");
            }
        }
        static GUARD: OnceLock<bool> = OnceLock::new();
        if reset_policy::should_defer(self.def, *GUARD.get_or_init(||
            std::env::var("LARP_R32_DEFER_RESET").as_deref() == Ok("1")
        )) {
            return When::Start("avoid simultaneous render pools on an 8 GiB GPU");
        }
        match self.def.when {
            When::Now | When::Reset if !live && self.def.target.in_block() => {
                When::Start("no hook of the condition of the settings manager's update")
            }
            When::Reset if matches!(self.def.target, Target::Upscaler | Target::UpscalerScale) && !larp_gpu::dlss::live() => {
                When::Start("neither DLSS nor FSR is there, or no hook of the title's frame reset")
            }
            w => w,
        }
    }

    fn text(&self, pick: Pick) -> String {
        match pick {
            Some(i) if matches!(self.def.target, Target::Upscaler) && self.def.choices[i].text == "off" => {
                "Game Default (TAAU)".to_owned()
            }
            Some(i) => self.def.choices[i].text.to_owned(),
            None if let Some(ours) = self.def.target.layer_default() => format!("default ({ours})"),
            None if self.def.key == "taa" && larp_gpu::dlss::external_active() && !keep_game_taa() => {
                "default (0)".to_owned()
            }
            None => match self.title {
                Some(v) => format!("title ({})", self.number(v)),
                None => "title".to_owned(),
            },
        }
    }

    /// Display text for the F10 overlay menu (localised, unlike [`Self::text`]).
    fn display_text(&self, pick: Pick) -> String {
        match pick {
            Some(i) => display_choice(self.def.target, self.def.choices[i].text),
            None if let Some(ours) = self.def.target.layer_default() => {
                let default_word = larp_core::i18n::text("menu.value.default");
                let ours_label = match self.def.target {
                    Target::Upscaler | Target::FrameGenerator => {
                        larp_core::i18n::text("menu.default.dlss_or_fsr").to_owned()
                    }
                    _ => display_choice(self.def.target, ours),
                };
                format!("{default_word} ({ours_label})")
            }
            None if self.def.key == "taa" && larp_gpu::dlss::external_active() && !keep_game_taa() => {
                format!("{} (0)", larp_core::i18n::text("menu.value.default"))
            }
            None => {
                let title_word = larp_core::i18n::text("menu.value.title");
                match self.title {
                    Some(v) => format!("{title_word} ({})", self.number(v)),
                    None => title_word.to_owned(),
                }
            }
        }
    }

    /// A number as its choice's text if one has it.
    fn number(&self, v: f64) -> String {
        if let Some(c) = self.def.choices.iter().find(|c| (c.value - v).abs() < 1e-4) {
            return c.text.to_owned();
        }
        if let Target::OutputSize { .. } = self.def.target {
            let (w, h) = size_of(v);
            return format!("{w}x{h}");
        }
        let t = format!("{v:.3}");
        t.trim_end_matches('0').trim_end_matches('.').to_owned()
    }
}

struct State {
    path: PathBuf,
    file: file::File,
    opts: Vec<Opt>,
    menu: menu::Menu,
    /// The title's settings manager as the hooks found it, and whether its
    /// update is hooked (changes at once).
    manager: Option<&'static SettingsManager>,
    live: bool,
    /// The title's first apply was seen.
    applied: bool,
}

static STATE: Mutex<Option<State>> = Mutex::new(None);
/// A change waits for the manager's update: the one thing the update's
/// hook reads while none does.
static QUEUED: AtomicBool = AtomicBool::new(false);
/// Whether the F10 settings menu overlay is currently open (lock-free read).
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

pub(super) fn menu_open() -> bool {
    MENU_OPEN.load(Ordering::Relaxed)
}

pub(super) fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
    if !open { larp_gpu::overlay::perf::dashboard_visible(false); }
}

/// Opens the menu at the benchmark's tab with `note` shown: a recording or a run has ended
/// (`crate::modules::gameinput::bench`).
pub(crate) fn show_benchmark(note: String) {
    menu::show_benchmark(note);
}

#[cfg(test)]
pub(crate) fn set_menu_open_for_test(open: bool) {
    set_menu_open(open);
}

/// Opt-in (`LARP_KEEP_GAME_TAA=1`) to keep the title's own TAA pass enabled
/// when DLSS, FSR, or XeSS is active instead of bypassing it.
fn keep_game_taa() -> bool {
    static KEEP: OnceLock<bool> = OnceLock::new();
    *KEEP.get_or_init(|| {
        std::env::var("LARP_KEEP_GAME_TAA").is_ok_and(|v| {
            let trimmed = v.trim();
            trimmed == "1"
                || trimmed.eq_ignore_ascii_case("true")
                || trimmed.eq_ignore_ascii_case("on")
                || trimmed.eq_ignore_ascii_case("yes")
        })
    })
}

// Diagnostic parity with vodka-rdna 1.4.2 / larp-more-better 0.6.3.
// Keep the owner's choices in the INI. The benchmark can isolate retail tree
// limits without changing the saved graphics profile or any other setting.
fn vegetation_limit(key: &str, requested: Option<f64>, original: Option<f64>, enabled: bool) -> Option<f64> {
    if !enabled { return requested; }
    match (key, requested, original) {
        ("tree_quality" | "imposter_quality", Some(q), Some(retail)) => Some(q.min(retail)),
        ("tree_tessellation_enabled", None, _) => Some(0.0),
        _ => requested,
    }
}

// Compare with the title values recorded by 4.7.4. This is a process-only
// benchmark treatment. Never write these values back to the owner's profile.
fn use_title_setting(group: &str, key: &str) -> bool {
    let pick = match key {
        "object_detail_distance" => "distance",
        "pom_quality" | "decal_quality" | "deepsurface_quality" => "surface",
        "alpha_transmission" | "people_texture_limit" | "people_props_texture_limit"
            | "subsurface_scatter_quality" | "fur_display_quality" => "people",
        "global_illumination_quality" | "lighting_quality" | "directional_shadow_quality"
            | "shadow_soft_shadows" | "shadow_particle_shadows" => "light",
        "tree_quality" | "grass_lod" => "trees",
        "water_lighting_quality" | "water_reflection_ssr" | "water_simulation_quality"
            | "water_surface_wave_sim_quality" => "water",
        _ => return false,
    };
    group == "world" || group == pick
}

#[test]
fn vegetation_control_retail_groups_do_not_change_scale_or_unique_overrides() {
    for k in ["upscaler_mode", "frame_rate", "resolution", "rt_dynamic_shadows", "taa", "motion_blur"] {
        assert!(!use_title_setting("world", k));
    }
    assert!(use_title_setting("world", "decal_quality"));
    assert!(use_title_setting("surface", "pom_quality"));
    assert!(!use_title_setting("distance", "decal_quality"));
    assert!(!use_title_setting("", "pom_quality"));
}

fn vegetation_value(key: &str, requested: Option<f64>, original: Option<f64>) -> Option<f64> {
    static CONTROL: OnceLock<String> = OnceLock::new();
    let control = CONTROL.get_or_init(|| {
        if std::env::var_os("LARP_BENCH_ID").is_none() {
            return String::new();
        }
        let group = std::env::var("LARP_KTO312_TITLE_GROUP").unwrap_or_default();
        if !group.is_empty() {
            tracing::info!(%group, "Kto 3.12: title graphics control");
        }
        group
    });
    if !control.is_empty() && requested.is_some() && use_title_setting(control, key) {
        return original.or(requested);
    }
    static USE_RETAIL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let enabled = *USE_RETAIL.get_or_init(|| {
        let on = std::env::var("LARP_KTO312_RETAIL_TREES").as_deref() == Ok("1")
            && std::env::var_os("LARP_BENCH_ID").is_some();
        if on { tracing::info!("Kto 3.12: visual control using retail tree limits"); }
        on
    });
    vegetation_limit(key, requested, original, enabled)
}

#[test]
fn vegetation_control_leaves_other_settings_and_manual_tessellation_alone() {
    assert_eq!(vegetation_limit("tree_quality", Some(3.), Some(1.), true), Some(1.));
    assert_eq!(vegetation_limit("tree_quality", Some(3.), Some(1.), false), Some(3.));
    assert_eq!(vegetation_limit("imposter_quality", Some(1.), Some(2.), true), Some(1.));
    assert_eq!(vegetation_limit("tree_tessellation_enabled", None, Some(1.), true), Some(0.));
    assert_eq!(vegetation_limit("tree_tessellation_enabled", Some(1.), Some(0.), true), Some(1.));
    assert_eq!(vegetation_limit("texture_detail", Some(3.), Some(1.), true), Some(3.));
}

fn effective_block_value(
    key: &str,
    explicit: Option<f64>,
    external_upscaler_active: bool,
    keep_taa: bool,
) -> Option<f64> {
    if explicit.is_some() {
        return explicit;
    }
    if key == "taa" && external_upscaler_active && !keep_taa {
        return Some(0.0);
    }
    None
}

fn state() -> std::sync::MutexGuard<'static, Option<State>> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn output_size_alias(text: &str) -> &str {
    let t = text.trim();
    if t.eq_ignore_ascii_case("4k") || t.eq_ignore_ascii_case("2160p") {
        "3840x2160"
    } else if t.eq_ignore_ascii_case("1440p") {
        "2560x1440"
    } else if t.eq_ignore_ascii_case("1080p") {
        "1920x1080"
    } else if t.eq_ignore_ascii_case("936p") {
        "1664x936"
    } else if t.eq_ignore_ascii_case("720p") {
        "1280x720"
    } else {
        t
    }
}

/// The choice of `s` whose text is `value` (any case) or whose number it
/// is; `Some(None)` for `default`, `None` if it is neither.
fn parse(s: &Setting, value: &str) -> Option<Pick> {
    if value.eq_ignore_ascii_case("default")
        || (s.target == Target::Upscaler && value.eq_ignore_ascii_case("dittosr"))
    {
        return Some(None);
    }
    let lookup = if matches!(s.target, Target::OutputSize { .. }) {
        output_size_alias(value)
    } else {
        value
    };
    if let Some(i) = s
        .choices
        .iter()
        .position(|c| c.text.eq_ignore_ascii_case(lookup))
    {
        return Some(Some(i));
    }
    let n = value.parse::<f64>().ok()?;
    s.choices
        .iter()
        .position(|c| (c.value - n).abs() < 1e-4)
        .map(Some)
}

/// The environment's value for `s`, if a variable fixes it.
fn env(s: &Setting) -> Option<(String, f64)> {
    let var = s.env?;
    let text = if matches!(s.target, Target::OutputSize { .. }) {
        ["LARP_NATIVE_OUTPUT", "LARP_NATIVE_SIZE", var]
            .into_iter()
            .find_map(|name| std::env::var(name).ok())?
    } else {
        std::env::var(var).ok()?
    };
    let value = match s.target {
        // One of the option's own values, by its text (as `settings.ini`
        // takes it), or a part of the output's size.
        Target::UpscalerScale => {
            let t = text.trim();
            s.choices
                .iter()
                .find(|c| c.text.eq_ignore_ascii_case(t))
                .map(|c| c.value)
                .or_else(|| t.parse::<f64>().ok().filter(|v| (0.33..=1.0).contains(v)))
        }
        Target::Field { .. } => text
            .trim()
            .parse::<u32>()
            .ok()
            .filter(|r| (1..=1000).contains(r))
            .map(f64::from),
        // One of the option's own values, by its text, or its number; off
        // (`off` or `0`) also leaves the title's upscaler unhooked
        // (`larp_gpu::dlss::wanted`).
        Target::Upscaler | Target::FrameGenerator => match text.trim() {
            "0" if s.target == Target::Upscaler => Some(0.0),
            "1" => Some(1.0),
            "2" => Some(2.0),
            "3" => Some(3.0),
            "4" if s.target == Target::FrameGenerator => Some(4.0),
            "5" if s.target == Target::FrameGenerator => Some(5.0),
            "6" if s.target == Target::FrameGenerator => Some(6.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // A strength from 0 to 1, or off.
        Target::Sharpening => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v)),
        },
        Target::Borderless => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Exposure => match text.trim() {
            t if t.eq_ignore_ascii_case("off") => Some(0.0),
            t => t.parse::<f64>().ok().filter(|v| (-2.0..=2.0).contains(v)),
        },
        // One of the option's own values, by its text.
        Target::Reflex => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(text.trim())).map(|c| c.value),
        // Also the switch's old numbers, which the documented variable
        // takes: 0 off, 1 on.
        Target::AntiLag2 => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // The same, or the variable's numbers: 0 none, 1 or 2 one picture
        // to each frame, 3 two, 4 three, 5 four, 6 five.
        Target::FrameGeneration => match text.trim() {
            "0" => Some(0.0),
            "1" | "2" => Some(1.0),
            "3" => Some(2.0),
            "4" => Some(3.0),
            "5" => Some(4.0),
            "6" => Some(5.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        // One of the title's sizes, by its text (`2560x1440`) or shorthand (`1440p`).
        Target::OutputSize { .. } => {
            let key = output_size_alias(&text);
            s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(key)).map(|c| c.value)
        }
        // The levels down, 0 to 2 (0 or 1 for a switch), or one of the
        // option's own values.
        Target::ScreenEffect(_) => match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "false" | "no" => Some(0.0),
            "1" | "on" | "true" | "yes" => Some(1.0),
            _ => None,
        },
        Target::TextureDetail | Target::FirstPerson => match text.trim() {
            "0" => Some(0.0),
            "1" => Some(1.0),
            "2" if s.target == Target::TextureDetail => Some(2.0),
            t => s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(t)).map(|c| c.value),
        },
        Target::Language => {
            let trimmed = text.trim();
            if trimmed.eq_ignore_ascii_case("auto") || trimmed.eq_ignore_ascii_case("system") {
                Some(-1.0)
            } else {
                larp_core::i18n::language_tag(trimmed)
                    .and_then(|tag| s.choices.iter().find(|c| c.text.eq_ignore_ascii_case(tag)))
                    .map(|c| c.value)
            }
        }
    };
    match value {
        Some(v) => Some((text.trim().to_owned(), v)),
        None => {
            tracing::warn!("settings: {var}={text} is not a value this option takes, not used");
            None
        }
    }
}

/// Gives the layer the value of one of its own options that takes effect
/// while the title runs (`None`: its default); nothing for the others.
fn ours(target: Target, value: Option<f64>) {
    use larp_gpu::reflex::{self, Mode};
    match target {
        Target::Reflex => reflex::set(match value {
            Some(0.0) => Mode::Off,
            Some(2.0) => Mode::Boost,
            _ => Mode::On,
        }),
        Target::AntiLag2 => larp_gpu::antilag::set(value == Some(1.0)),
        Target::FrameGeneration => {
            larp_gpu::dlssfg::ask(value.unwrap_or(0.0) as u32);
        }
        Target::Upscaler => larp_gpu::dlss::ask_upscaler(value.map(|v| v as u32)),
        Target::UpscalerScale => larp_gpu::dlss::ask_scale(value.unwrap_or(0.5)),
        Target::Sharpening => larp_gpu::sharpen::ask(value.unwrap_or(0.0)),
        Target::Exposure => larp_gpu::planes::ask_exposure(value.unwrap_or(0.0)),
        Target::Borderless => larp_gpu::ask_borderless(value.map(|v| v >= 0.5)),
        Target::FrameGenerator => larp_gpu::dlssfg::ask_generator(value.map(|v| v as u32)),
        Target::TextureDetail => larp_gpu::cardmem::ask_texture_drop(value.unwrap_or(0.0) as u32),
        Target::FirstPerson => crate::firstperson::set(value == Some(1.0)),
        // Read once, at the first translation: a change takes effect at the next start.
        Target::ScreenEffect(effect) => {
            use larp_game::settings::ScreenEffect;
            let kept = value.is_none_or(|v| v >= 0.5);
            match effect {
                ScreenEffect::DepthOfField => larp_gpu::shader_cache::ask_depth_of_field(kept),
                ScreenEffect::Vignette => larp_gpu::shader_cache::ask_vignette(kept),
                ScreenEffect::DarkEdges => larp_gpu::shader_cache::ask_dark_edges(kept),
                ScreenEffect::HeatHaze => larp_gpu::shader_cache::ask_heat_haze(kept),
            }
        }
        Target::Language => {
            const LANG_TAGS: [&str; 11] =
                ["en", "de", "fr", "pl", "tr", "zh-CN", "zh-TW", "es", "pt-BR", "ru", "it"];
            let tag = match value {
                Some(v) if v >= 0.0 => LANG_TAGS.get(v as usize).copied(),
                Some(_) => Some("system"),
                None => None,
            };
            larp_core::i18n::set_language(tag);
        }
        Target::Field { .. } | Target::OutputSize { .. } => {}
    }
}

fn display_choice(target: Target, text: &str) -> String {
    if target == Target::Language {
        return larp_core::i18n::language_name(text).unwrap_or(text).to_owned();
    }
    let key = match text {
        "off" => Some("menu.choice.off"),
        "on" => Some("menu.choice.on"),
        "low" => Some("menu.choice.low"),
        "medium" => Some("menu.choice.medium"),
        "high" => Some("menu.choice.high"),
        "ultra" => Some("menu.choice.ultra"),
        "native" => Some("menu.choice.native"),
        "ultra quality" => Some("menu.choice.ultra_quality"),
        "quality" => Some("menu.choice.quality"),
        "balanced" => Some("menu.choice.balanced"),
        "performance" => Some("menu.choice.performance"),
        "ultra performance" => Some("menu.choice.ultra_performance"),
        "boost" => Some("menu.choice.boost"),
        "full" => Some("menu.choice.full"),
        "1 level down" => Some("menu.choice.1_level_down"),
        "2 levels down" => Some("menu.choice.2_levels_down"),
        "auto" => Some("menu.choice.auto"),
        _ => None,
    };
    key.map_or_else(|| text.to_owned(), |k| larp_core::i18n::text(k).to_owned())
}

/// How one of the layer's own options stands, where it can say: a line
/// for the menu, empty with nothing to say.
fn ours_status(target: Target) -> String {
    match target {
        Target::Reflex => larp_gpu::reflex::status(),
        Target::AntiLag2 => larp_gpu::antilag::menu_status(),
        Target::FrameGeneration => larp_gpu::dlssfg::status(),
        Target::Upscaler | Target::UpscalerScale => larp_gpu::dlss::status(),
        Target::Sharpening => larp_gpu::sharpen::status(),
        Target::Exposure => larp_gpu::planes::exposure_status(),
        Target::Borderless => larp_gpu::borderless_status(),
        Target::FrameGenerator => larp_gpu::dlssfg::status(),
        Target::TextureDetail => larp_gpu::cardmem::texture_drop_status(),
        Target::Language | Target::FirstPerson | Target::ScreenEffect(_) | Target::Field { .. } | Target::OutputSize { .. } => String::new(),
    }
}

pub use extra::{set_by_menu, shader_heap_is};

/// The menu's own file beside the settings file (`menu::menu_file`).
fn menu_path(settings: &Path) -> PathBuf {
    settings.with_file_name("menu_style.ini")
}

/// A settings file's text, decoded as `controls.ini` is
/// (`mouse::decode_controls`): UTF-16 by its byte order mark, else UTF-8
/// with any byte that is not (a code page's accented letter in a comment)
/// replaced, and without a leading byte order mark. Read as strict UTF-8,
/// such a file was refused whole: none of its values was used, and the
/// menu's next change wrote it anew from what it had, nothing.
fn read_text(path: &Path) -> std::io::Result<String> {
    let text = crate::modules::gameinput::mouse::decode_controls(&std::fs::read(path)?);
    Ok(match text.strip_prefix('\u{FEFF}') {
        Some(rest) => rest.to_owned(),
        None => text,
    })
}

/// The menu's own file as key and value.
fn menu_values(settings: &Path) -> std::collections::BTreeMap<String, String> {
    let text = read_text(&menu_path(settings)).unwrap_or_default();
    text.lines()
        .filter_map(|l| {
            let (k, v) = l.split_once('=')?;
            let k=k.trim();
            let v=if k=="perf_overlay"{v.split([';', '#']).next().unwrap_or("")}else{v};
            Some((k.to_owned(), v.trim().to_owned()))
        })
        .filter(|(k, v)| !k.is_empty() && !v.is_empty())
        .collect()
}

/// A value of the menu's own file beside `settings`.
pub fn menu_value(settings: &Path, key: &str) -> Option<String> {
    menu_values(settings).remove(key)
}

/// The settings file's keys that are the layer's own and no option of the
/// menu: `larp run` reads them before the title starts ([`layer_value`]).
pub const LAYER_KEYS: &[&str] = &["pipeline_cache_dir", "keep_graphics_pipelines"];

/// The value of one of the layer's own keys ([`LAYER_KEYS`]) in the
/// settings file at `settings`, as written (its last line); none without
/// the file or the key.
pub fn layer_value(settings: &Path, key: &str) -> Option<String> {
    let text = read_text(settings).ok()?;
    // A value with a replaced byte (a folder named in a code page) names
    // no folder that is there: as if the key were not written.
    let value = layer_value_in(&text, key)?;
    if value.contains('\u{FFFD}') {
        tracing::warn!(
            "settings: {} `{key}` has a byte that is not text in UTF-8 or UTF-16, so it is not used",
            settings.display()
        );
        return None;
    }
    Some(value)
}

fn layer_value_in(text: &str, key: &str) -> Option<String> {
    let file = file::File::parse(text);
    let mut value = None;
    for e in file.entries() {
        if e.key == key {
            value = Some(e.value.to_owned());
        }
    }
    value
}

#[cfg(test)]
mod layer_tests {
    use super::{LAYER_KEYS, SETTINGS, file, layer_value, layer_value_in, menu_value};

    #[test]
    fn a_layer_key_is_read_as_written_whatever_its_section() {
        let text = "[picture]\nresolution = default\n\n[layer]\npipeline_cache_dir = D:\\larp cache\\pipelines ; mine\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some(r"D:\larp cache\pipelines"));
    }

    #[test]
    fn the_last_line_of_a_layer_key_counts_and_a_missing_key_is_none() {
        let text = "pipeline_cache_dir = D:\\a\npipeline_cache_dir = default\n";
        assert_eq!(layer_value_in(text, "pipeline_cache_dir").as_deref(), Some("default"));
        assert_eq!(layer_value_in("[picture]\n", "pipeline_cache_dir"), None);
    }

    /// A settings file saved as UTF-16 (PowerShell 5's `>` and `Out-File`,
    /// Notepad's "Unicode") or with one code-page byte (an accented comment
    /// saved as ANSI) is read, as `controls.ini` is; a value with a byte
    /// that is not UTF-8 is taken as not written.
    #[test]
    fn a_settings_file_that_is_not_utf8_is_read() {
        let dir = std::env::temp_dir().join(format!("larp-settings-text-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch folder");
        let settings = dir.join("settings.ini");
        let utf16 = |text: &str| {
            let mut bytes = vec![0xFF, 0xFE];
            bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
            bytes
        };

        let text = "keep_graphics_pipelines = 0\r\npipeline_cache_dir = D:\\cache\r\n";
        std::fs::write(&settings, utf16(text)).unwrap();
        let from_utf16 = (
            layer_value(&settings, "keep_graphics_pipelines"),
            layer_value(&settings, "pipeline_cache_dir"),
        );

        std::fs::write(&settings, b"; r\xE9glages\npipeline_cache_dir = D:\\cache\n").unwrap();
        let beside_a_code_page_comment = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(&settings, b"pipeline_cache_dir = D:\\cach\xE9\n").unwrap();
        let a_code_page_path = layer_value(&settings, "pipeline_cache_dir");

        std::fs::write(dir.join("menu_style.ini"), utf16("console = series-s\n")).unwrap();
        let menu = menu_value(&settings, "console");

        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(from_utf16, (Some("0".to_owned()), Some(r"D:\cache".to_owned())));
        assert_eq!(beside_a_code_page_comment.as_deref(), Some(r"D:\cache"));
        assert_eq!(a_code_page_path, None);
        assert_eq!(menu.as_deref(), Some("series-s"));
    }

    #[test]
    fn layer_keys_are_no_menu_options_and_the_default_file_has_each() {
        let text = file::default_text();
        for key in LAYER_KEYS {
            assert!(SETTINGS.iter().all(|s| s.key != *key), "{key} is also an option");
            assert_eq!(layer_value_in(&text, key).as_deref(), Some("default"), "{key}");
        }
    }
}

/// The console chosen in the settings menu for the next start: true for
/// Series S, false for Series X, none if not chosen.
pub fn chosen_console(settings: &Path) -> Option<bool> {
    match menu_value(settings, "console")?.as_str() {
        "series-s" => Some(true),
        "series-x" | "ps5-pro" => Some(false),
        _ => None,
    }
}

pub mod console_profile;

static CONSOLE_FROM_COMMAND_LINE: AtomicBool = AtomicBool::new(false);

/// Whether the command line chose the console (the menu's choice is then
/// not used).
pub fn console_from_command_line(given: bool) {
    CONSOLE_FROM_COMMAND_LINE.store(given, Ordering::Relaxed);
}

/// Writes the file's text, through a new file put in its place.
fn save(path: &Path, text: &str) -> std::io::Result<()> {
    save_bytes(path,text.as_bytes())
}
fn save_bytes(path:&Path, bytes:&[u8])->std::io::Result<()> {
    let new = path.with_extension("ini.new");
    std::fs::write(&new, bytes)?;
    std::fs::rename(&new, path)
}

/// Reads the settings file at `path`, writing it with its defaults first
/// if there is none, and says in the log what it changes. Call before the
/// title runs.
/// Returns the explicitly requested output resolution `(width, height)` from
/// `LARP_RESOLUTION` or `settings.ini`, or `None` when left at default.
/// The options set in the settings file, as the log's head names them: for crash reports.
pub static SUMMARY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

pub fn requested_resolution() -> Option<(u32, u32)> {
    let guard = state();
    let s = guard.as_ref()?;
    for o in &s.opts {
        if matches!(o.def.target, Target::OutputSize { .. }) {
            let val = o
                .env
                .as_ref()
                .map(|(_, v)| *v)
                .or_else(|| o.running.map(|i| o.def.choices[i].value));
            if let Some(v) = val {
                return Some(size_of(v));
            }
        }
    }
    None
}

// F9 input can be polled by a thread holding renderer locks. Never take the
// settings lock or do file I/O there. One bounded notification coalesces keys;
// the writer reads the latest size under the same settings lock used by F10.
static F9_DIRTY: AtomicBool = AtomicBool::new(false);
fn queue_f9(_size: larp_gpu::overlay::perf::Size) {
    use std::sync::mpsc::{SyncSender,sync_channel};
    static WRITER: OnceLock<SyncSender<()>> = OnceLock::new();
    F9_DIRTY.store(true,Ordering::Release);
    let tx=WRITER.get_or_init(||{
        let (tx,rx)=sync_channel(1);
        let spawn=std::thread::Builder::new().name("kadrift-f9-profile".into()).spawn(move||{
            while rx.recv().is_ok(){ flush_f9(); }
        });
        if let Err(e)=spawn {tracing::warn!(%e,"F9 writer unavailable; will retry on normal exit");}
        tx
    });
    let _=tx.try_send(());
}
fn save_pending_f9(s:&mut State) {
    if F9_DIRTY.swap(false,Ordering::AcqRel) {
        menu::save_perf(s,larp_gpu::overlay::perf::size().token());
    }
}
/// Finish a pending explicit press at a normal exit, not a periodic disk write.
pub(crate) fn flush_f9() {
    // Always take the lock: a writer may have cleared DIRTY and still be saving.
    if let Some(s)=state().as_mut(){ save_pending_f9(s); }
}
pub fn load(path: PathBuf) {
    larp_gpu::overlay::perf::on_size_key(queue_f9);
    let text = match read_text(&path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let text = file::default_text();
            match save(&path, &text) {
                Ok(()) => println!(
                    "settings       {} written with its defaults",
                    path.display()
                ),
                Err(e) => tracing::warn!(
                    "settings: {} not written ({e}), the defaults are used",
                    path.display()
                ),
            }
            text
        }
        Err(e) => {
            tracing::warn!(
                "settings: {} not read ({e}), the defaults are used",
                path.display()
            );
            String::new()
        }
    };
    // Read lossily: a menu change saves the file as UTF-8, and such a byte
    // stays U+FFFD from then on, so say where it is while it can be fixed.
    for (i, line) in text.lines().enumerate() {
        if line.contains('\u{FFFD}') {
            tracing::warn!(
                "settings: {} line {}: a byte that is not text in UTF-8 or UTF-16, read as U+FFFD (a change in the menu saves it that way)",
                path.display(),
                i + 1
            );
        }
    }
    let file = file::File::parse(&text);
    let mut opts: Vec<Opt> = SETTINGS
        .iter()
        .map(|def| Opt {
            def,
            wanted: None,
            running: None,
            queued: None,
            title: None,
            env: env(def),
        })
        .collect();
    for line in file.strays() {
        tracing::warn!(
            "settings: {} line {line}: not a `key = value` line, ignored",
            path.display()
        );
    }
    for e in file.entries() {
        // Read by `larp run` before the title starts.
        if LAYER_KEYS.contains(&e.key) {
            continue;
        }
        let Some(o) = opts.iter_mut().find(|o| o.def.key == e.key) else {
            tracing::warn!(
                "settings: {} line {}: unknown key `{}`, ignored",
                path.display(),
                e.line,
                e.key
            );
            continue;
        };
        match parse(o.def, e.value) {
            Some(pick) => o.wanted = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} ({}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                file::values(o.def)
            ),
        }
    }
    for o in &mut opts {
        o.running = o.wanted;
        if o.def.target != Target::Language || o.written().is_some() {
            ours(o.def.target, o.written());
        }
    }
    let set: Vec<String> = opts
        .iter()
        .filter(|o| o.wanted.is_some())
        .map(|o| format!("{}={}", o.def.key, o.text(o.wanted)))
        .collect();
    let fixed: Vec<String> = opts
        .iter()
        .filter_map(|o| {
            o.env
                .as_ref()
                .map(|(t, _)| format!("{}={t} ({})", o.def.key, o.def.env.unwrap_or_default()))
        })
        .collect();
    let _ = SUMMARY.set(set.join(", "));
    println!(
        "settings       {}: {}{}",
        path.display(),
        if set.is_empty() {
            "every option at default (the title's own values)".to_owned()
        } else {
            format!(
                "{} of {} options set: {}",
                set.len(),
                opts.len(),
                set.join(", ")
            )
        },
        if fixed.is_empty() {
            String::new()
        } else {
            format!("; fixed by the environment: {}", fixed.join(", "))
        }
    );
    // larp-amd sizes the swap chain itself (native ultrawide): no present size is asked here.
    for o in opts.iter().filter(|o| matches!(o.def.target, Target::OutputSize { .. })) {
        let given = match (&o.env, o.running) {
            (Some((_, v)), _) => format!("{} from {}", o.number(*v), o.def.env.unwrap_or_default()),
            (None, Some(i)) => format!("{} from {}", o.def.choices[i].text, path.display()),
            (None, None) => "the title's own, its saved setting".to_owned(),
        };
        println!("resolution     the title's output size this run: {given}");
    }
    *state() = Some(State {
        path,
        file,
        opts,
        menu: menu::Menu::default(),
        manager: None,
        live: false,
        applied: false,
    });
}

/// Alt+Enter switched the window, on the window's thread (`larp_gpu::on_alt_enter`).
#[allow(dead_code)] // larp-amd's Alt+Enter has no callback to the menu.
fn alt_enter_switched(borderless: bool) {
    if let Some(s) = state().as_mut() {
        extra::alt_enter_switched(s, borderless);
    }
}

/// The title's settings manager is hooked: its apply always, its update's
/// condition if `live` (else every change waits for the next start).
pub fn hooked(manager: &'static SettingsManager, live: bool) {
    if let Some(s) = state().as_mut() {
        s.manager = Some(manager);
        s.live = live;
    }
    #[cfg(feature = "diagnostics")]
    if live {
        let _ = count::TABLE.set(manager);
        larp_gpu::on_report(count::report);
    }
}

/// Diagnostics: what the hooks of the manager's update and of its condition
/// saw since the last report, so a run's log says whether a change made in
/// the menu was given, held by a flag of the manager ([`asking`] gives
/// nothing while either is set), and committed by an update.
#[cfg(feature = "diagnostics")]
mod count {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

    use larp_game::hooks::SettingsManager;

    /// The manager's offsets, read at every entry without the state's lock.
    pub(super) static TABLE: OnceLock<&'static SettingsManager> = OnceLock::new();
    /// Updates entered, and times the update's condition was asked.
    static CALLS: AtomicU64 = AtomicU64::new(0);
    static ASKED: AtomicU64 = AtomicU64::new(0);
    /// Of them, with the pending flag set and with the restart flag set at
    /// entry, whether or not a change of ours waited.
    static PENDING: AtomicU64 = AtomicU64::new(0);
    static RESTART: AtomicU64 = AtomicU64::new(0);
    /// Of them, with a change of ours waiting, and of those held by a flag.
    static WAITING: AtomicU64 = AtomicU64::new(0);
    static HELD: AtomicU64 = AtomicU64::new(0);
    /// Sets of ours given, and of those the title took as no change.
    static GIVEN: AtomicU64 = AtomicU64::new(0);
    static UNCHANGED: AtomicU64 = AtomicU64::new(0);

    /// At the update's entry.
    ///
    /// # Safety
    /// As [`super::updating`].
    pub(super) unsafe fn entered(manager: usize) {
        CALLS.fetch_add(1, Relaxed);
        let Some(m) = TABLE.get() else { return };
        // SAFETY: the manager's flag bytes (the caller; offsets of the table).
        let (pending, restart) = unsafe {
            (
                ((manager + m.pending_flag_at) as *const u8).read() != 0,
                ((manager + m.restart_flag_at) as *const u8).read() != 0,
            )
        };
        PENDING.fetch_add(u64::from(pending), Relaxed);
        RESTART.fetch_add(u64::from(restart), Relaxed);
    }

    pub(super) fn asked() {
        ASKED.fetch_add(1, Relaxed);
    }

    pub(super) fn waiting() {
        WAITING.fetch_add(1, Relaxed);
    }

    pub(super) fn held() {
        HELD.fetch_add(1, Relaxed);
    }

    pub(super) fn given(changed: bool) {
        GIVEN.fetch_add(1, Relaxed);
        UNCHANGED.fetch_add(u64::from(!changed), Relaxed);
    }

    /// The report's line: when the update ran or a change of ours waits.
    pub(super) fn report() {
        let take = |c: &AtomicU64| c.swap(0, Relaxed);
        let (calls, asked) = (take(&CALLS), take(&ASKED));
        let (pending, restart) = (take(&PENDING), take(&RESTART));
        let (waiting, held) = (take(&WAITING), take(&HELD));
        let (given, unchanged) = (take(&GIVEN), take(&UNCHANGED));
        let queued = super::QUEUED.load(Relaxed);
        if calls == 0 && given == 0 && !queued {
            return;
        }
        tracing::debug!(
            "settings manager's update since the last report: {calls} calls, at entry the pending flag set in \
             {pending} and the restart flag in {restart}; its condition asked {asked} times, {waiting} with a \
             change of ours waiting, {held} of them held by a flag; {given} sets given ({unchanged} taken as no \
             change); a change of ours waiting now: {}",
            if queued { "yes" } else { "no" }
        );
    }
}

/// Reads a field of a settings block.
///
/// # Safety
/// `block` must be a settings block of [`BLOCK_SIZE`] bytes.
unsafe fn read(block: *const u8, at: usize, kind: Kind) -> f64 {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => f64::from(p.read()),
            Kind::U32 => f64::from(p.cast::<u32>().read_unaligned()),
            Kind::I32 => f64::from(p.cast::<i32>().read_unaligned()),
            Kind::F32 => f64::from(p.cast::<f32>().read_unaligned()),
        }
    }
}

/// Writes a field of a settings block.
///
/// # Safety
/// As [`read`], and the block writable.
unsafe fn write(block: *mut u8, at: usize, kind: Kind, v: f64) {
    // SAFETY: inside the block, by the caller and the table.
    unsafe {
        let p = block.add(at);
        match kind {
            Kind::Bool => p.write(u8::from(v != 0.0)),
            Kind::U32 => p.cast::<u32>().write_unaligned(v as u32),
            Kind::I32 => p.cast::<i32>().write_unaligned(v as i32),
            Kind::F32 => p.cast::<f32>().write_unaligned(v as f32),
        }
    }
}

/// The value an option has in a settings block; `None` for one of the
/// layer's own options.
///
/// # Safety
/// As [`read`].
unsafe fn get(block: *const u8, target: Target) -> Option<f64> {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => Some(read(block, at, kind)),
            Target::OutputSize { width_at, height_at } => Some(size(
                read(block, width_at, Kind::U32) as u32,
                read(block, height_at, Kind::U32) as u32,
            )),
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::ScreenEffect(_)
            | Target::Language => None,
        }
    }
}

/// Puts an option's value into a settings block; nothing for one of the
/// layer's own options.
///
/// # Safety
/// As [`write`].
unsafe fn put(block: *mut u8, target: Target, v: f64) {
    // SAFETY: the caller's block; the offsets lie inside it (the table).
    unsafe {
        match target {
            Target::Field { at, kind } => write(block, at, kind, v),
            Target::OutputSize { width_at, height_at } => {
                let (w, h) = size_of(v);
                write(block, width_at, Kind::U32, f64::from(w));
                write(block, height_at, Kind::U32, f64::from(h));
                // When rendering 16:9 below 4K (e.g. 2560x1440 or 1920x1080 on Series X), enable
                // the title's legacy 4K UI layout flag (+0x638) and size (+0x63C/+0x640) so
                // HUD/menus scale properly and match the patched UI memory pool (Issues #7, #14).
                // For non-16:9 ultrawide outputs (e.g. 3440x1440), keep the single-plane UI so
                // the ultrawide UI-root scaling patches preserve native 21:9 HUD proportions.
                let is_non_16_9 = h > 0 && ((f64::from(w) / f64::from(h)) - (16.0 / 9.0)).abs() > 0.02;
                if (w, h) != (3840, 2160) && !is_non_16_9 {
                    write(block, 0x638, Kind::Bool, 1.0);
                    // larp-amd has no virtual HUD (LarpCity's hud_layout): always the 4K layout.
                    let legacy = legacy_ui_size(None);
                    write(block, 0x63C, Kind::U32, f64::from(legacy.0));
                    write(block, 0x640, Kind::U32, f64::from(legacy.1));
                }
            }
            Target::UpscalerScale
            | Target::Reflex
            | Target::AntiLag2
            | Target::Upscaler
            | Target::Sharpening
            | Target::Exposure
            | Target::Borderless
            | Target::FrameGeneration
            | Target::FrameGenerator
            | Target::TextureDetail
            | Target::FirstPerson
            | Target::ScreenEffect(_)
            | Target::Language => {}
        }
    }
}

/// Every option with the value this run has in effect, a line `key = value` each, for a
/// benchmark's record: the file's choice, the environment's where a variable fixes the option,
/// else the title's own (`title (high)`).
pub(crate) fn snapshot() -> String {
    let state = state();
    let Some(s) = state.as_ref() else { return String::new() };
    let mut text = String::new();
    for o in &s.opts {
        let value = match &o.env {
            Some((given, _)) => format!("{given} (environment)"),
            None => o.text(o.running),
        };
        text.push_str(&format!("{} = {}\r\n", o.def.key, value));
    }
    text
}

/// Writes the title's own value of every option of its settings block, as the block carried
/// them at the title's first apply of this run, to `title-values.ini` beside the settings file:
/// what `default` stands for in `settings.ini`, for the launcher to show beside "game default"
/// (it reads files only and cannot ask the title). A value is written as the choice it is
/// (`high`), else as its number. The console profile decides many of them, so the file is this
/// run's and is written anew at every start.
fn write_title_values(s: &State) {
    let Some(dir) = s.path.parent() else { return };
    let mut text = String::from(
        "; The game's own values of its settings in the last run (what `default` stands for in settings.ini).\n\
         ; Written by larp at every start, read by the launcher. Not read by larp: changing it does nothing.\n",
    );
    for o in &s.opts {
        let Some(v) = o.title else { continue };
        let value = o.def.choices.iter().find(|c| c.value == v).map_or_else(|| o.number(v), |c| c.text.to_owned());
        text.push_str(&format!("{} = {}\n", o.def.key, value));
    }
    if let Err(e) = std::fs::write(dir.join("title-values.ini"), text) {
        tracing::debug!(error = %e, "settings: the title's own values were not written for the launcher");
    }
}

/// At the entry of `frame_settings_mgr_apply(manager, block, flag)`: our
/// values into `block`, which the title is about to make current; the
/// title's own values read from it first where ours are not in it.
///
/// # Safety
/// `block` must be the title's settings block, [`BLOCK_SIZE`] bytes,
/// writable, and not read by another thread meanwhile.
pub unsafe fn applying(block: *mut u8) {
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let first = !s.applied;
    s.applied = true;
    let external_upscaler = larp_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    let mut ours = Vec::new();
    for o in &mut s.opts {
        // SAFETY: the caller's block.
        let Some(was) = (unsafe { get(block, o.def.target) }) else {
            continue;
        };
        let requested = vegetation_value(o.def.key, o.written(), o.title.or(Some(was)));
        match effective_block_value(o.def.key, requested, external_upscaler, keep_taa) {
            None => o.title = Some(was),
            Some(v) => {
                if first {
                    o.title = Some(was);
                }
                // SAFETY: as above, and writable (the caller).
                unsafe { put(block, o.def.target, v) };
                if first {
                    ours.push(format!(
                        "{} {} (the title's {})",
                        o.def.key,
                        o.number(v),
                        o.number(was)
                    ));
                }
                if o.def.env == Some("LARP_FRAME_RATE") && o.env.is_some() && was != v {
                    println!(
                        "frame rate     the title's settings held a cap of {was} frames a second: made {v} (LARP_FRAME_RATE)"
                    );
                }
            }
        }
    }
    if first {
        write_title_values(s);
        println!(
            "settings       the title's first settings apply: {}",
            if ours.is_empty() {
                "nothing of ours in it".to_owned()
            } else {
                format!("ours put in: {}", ours.join(", "))
            }
        );
    }
}

/// At the entry of `frame_settings_mgr_update(manager)`, in a diagnostics
/// build: counted.
///
/// # Safety
/// `manager` must be the title's settings manager.
#[cfg(feature = "diagnostics")]
pub unsafe fn updating(manager: usize) {
    // SAFETY: the caller's.
    unsafe { count::entered(manager) };
}

/// At the entry of `frame_settings_mgr_needs_update(manager)`: a change
/// waiting to take effect in this run goes to the manager's set in a copy
/// of its current block, unless the manager holds a pending or a
/// restart-pending block of its own (then at a later frame).
///
/// The place is the title's: the manager's update is a node of a job
/// graph the title begins every frame, and this function is the node's
/// condition. With the settings file idle and nothing pending it answers
/// no and the update is not entered, which is every frame of the world;
/// the update itself is no place to hand a change over. The condition is
/// asked every frame, after the frame before's run of the graph was waited
/// for and before this one's update can be queued, so the set races with
/// no update, and its answer then has the pending flag the set raised:
/// the update commits the change in the same frame. A change of the
/// restart list needs no update (`larp_game::settings::When::Reset`).
///
/// # Safety
/// `manager` must be the title's settings manager, at the entry of its
/// update's condition.
pub unsafe fn asking(manager: usize) {
    #[cfg(feature = "diagnostics")]
    count::asked();
    if !QUEUED.load(Ordering::Acquire) {
        return;
    }
    #[cfg(feature = "diagnostics")]
    count::waiting();
    let mut guard = state();
    let Some(s) = guard.as_mut() else { return };
    let Some(m) = s.manager else { return };
    // SAFETY: the manager's flag bytes (the caller; offsets of the table).
    let busy = unsafe {
        ((manager + m.pending_flag_at) as *const u8).read() != 0
            || ((manager + m.restart_flag_at) as *const u8).read() != 0
    };
    if busy {
        #[cfg(feature = "diagnostics")]
        count::held();
        return;
    }
    // Aligned as the title's own blocks; a copy the title only reads.
    let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
    let block = copy.as_mut_ptr().cast::<u8>();
    // SAFETY: the manager's current block, BLOCK_SIZE bytes; written only
    // on this thread (by the apply).
    unsafe {
        std::ptr::copy_nonoverlapping((manager + m.current_at) as *const u8, block, BLOCK_SIZE)
    };
    let mut given = Vec::new();
    let external_upscaler = larp_gpu::dlss::external_active();
    let keep_taa = keep_game_taa();
    let mut live_frame_rate: Option<Option<u32>> = None;
    let mut render_reset = false;
    for o in &mut s.opts {
        let Some(pick) = o.queued.take() else {
            continue;
        };
        render_reset |= o.def.when == When::Reset && o.running != pick;
        o.running = pick;
        if o.def.target.in_block()
            && let Some(v) = effective_block_value(
                o.def.key,
                vegetation_value(o.def.key, pick.map(|i| o.def.choices[i].value), o.title),
                external_upscaler,
                keep_taa,
            )
            .or(o.title)
        {
            // SAFETY: our copy, BLOCK_SIZE bytes.
            unsafe { put(block, o.def.target, v) };
            given.push(format!("{}={}", o.def.key, o.number(v)));
            if o.def.key == "frame_rate" {
                live_frame_rate = Some(Some(v.round() as u32));
            }
        } else if o.def.key == "frame_rate" {
            live_frame_rate = Some(None);
        }
    }
    QUEUED.store(false, Ordering::Release);
    drop(guard);
    if given.is_empty() {
        return;
    }
    if let Some(fps) = live_frame_rate {
        larp_gpu::frame::apply_live_fps(fps);
    }
    // SAFETY: the manager's vtable and its set slot (the table); the set
    // reads the copy (frame_settings_copy into its pending block) and does
    // not keep it.
    let changed = unsafe {
        let vtable = *(manager as *const usize);
        let set: extern "system" fn(usize, usize) -> u8 =
            std::mem::transmute(*((vtable + m.set_slot) as *const usize));
        set(manager, block as usize)
    };
    if render_reset && changed & 1 != 0 {
        larp_gpu::cardmem::graphics_settings_changed();
    }
    #[cfg(feature = "diagnostics")]
    count::given(changed & 1 != 0);
    println!(
        "settings       given at once to the title's settings manager ({}): {}{}",
        thread(),
        given.join(", "),
        if changed & 1 != 0 {
            ""
        } else {
            "; it took no change"
        }
    );
    drop(copy);
}

/// Resolves the legacy UI surface size (`+0x63C/+0x640`) for sub-4K outputs.
/// Only uses a virtual HUD layout when `ultrawide_output` actually installed one;
/// standard sub-4K Series X/S outputs (`2560x1440`, `1920x1080`, `1664x936`, `1280x720`)
/// use `(3840, 2160)` to match the patched UI memory pool.
fn legacy_ui_size(active_virtual: Option<(u32, u32)>) -> (u32, u32) {
    active_virtual.unwrap_or((3840, 2160))
}

/// The calling thread, for the log.
fn thread() -> String {
    // SAFETY: a plain query.
    let id = unsafe { windows_sys::Win32::System::Threading::GetCurrentThreadId() };
    format!("thread {id}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn taa_bypass_follows_external_upscaler_and_explicit_overrides() {
        // Default TAA is bypassed to 0 when an external upscaler (DLSS/FSR/DittoSR) is active.
        assert_eq!(effective_block_value("taa", None, true, false), Some(0.0));
        // Title's own upscaler leaves TAA untouched so the title's default (1) applies.
        assert_eq!(effective_block_value("taa", None, false, false), None);
        // Explicit user choice (menu or options.ini) always wins over automatic bypass.
        assert_eq!(effective_block_value("taa", Some(1.0), true, false), Some(1.0));
        assert_eq!(effective_block_value("taa", Some(2.0), true, false), Some(2.0));
        // LARP_KEEP_GAME_TAA=1 opt-out preserves the title's TAA pass even with external upscaling.
        assert_eq!(effective_block_value("taa", None, true, true), None);
        // Other settings are unaffected.
        assert_eq!(effective_block_value("sharpen", None, true, false), None);
    }

    use std::path::PathBuf;

    use larp_game::settings::{BLOCK_SIZE, SETTINGS, Setting, Target, size_of};


    #[test]
    fn output_size_parses_exact_and_shorthand_presets() {
        let res = SETTINGS
            .iter()
            .find(|s| matches!(s.target, Target::OutputSize { .. }))
            .expect("resolution setting exists");
        let parsed_dims = |raw: &str| {
            parse(res, raw)
                .flatten()
                .map(|idx| size_of(res.choices[idx].value))
        };
        assert_eq!(parsed_dims("2560x1440"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1440p"), Some((2560, 1440)));
        assert_eq!(parsed_dims("1080P"), Some((1920, 1080)));
        assert_eq!(parsed_dims("936p"), Some((1664, 936)));
        assert_eq!(parsed_dims("720p"), Some((1280, 720)));
        assert_eq!(parsed_dims("4k"), Some((3840, 2160)));
        assert_eq!(parsed_dims("2160p"), Some((3840, 2160)));
        assert_eq!(parse(res, "default"), Some(None));
        assert_eq!(parse(res, "800x600"), None);
    }

    #[test]
    fn legacy_ui_size_only_uses_active_virtual_hud() {
        assert_eq!(legacy_ui_size(None), (3840, 2160));
        assert_eq!(legacy_ui_size(Some((5160, 2160))), (5160, 2160));
    }

    /// The title's first [`applying`] of a block holding its own `taa`:
    /// with `taa` at default the block keeps the title's value (nothing of
    /// ours goes in); an explicit 0, 1 or 2 is written over it. Either way
    /// the title's value is read first. The only test of this module that
    /// sets [`super::STATE`].
    #[test]
    fn taa_at_default_leaves_the_titles_value_untouched() {
        let taa = SETTINGS
            .iter()
            .find(|s| s.key == "taa")
            .expect("setting exists");
        let values: Vec<f64> = taa.choices.iter().map(|c| c.value).collect();
        assert_eq!(values, [0.0, 1.0, 2.0]);
        // Non-zero title value (`1` or `2` depending on profile).
        const TITLE: f64 = 2.0;
        // With `taa` at `pick`: the block's `taa` after the apply, and the
        // title's value as read.
        let apply = |pick: Pick| {
            *state() = Some(State {
                path: PathBuf::new(),
                file: file::File::parse(""),
                opts: vec![Opt {
                    def: taa,
                    wanted: pick,
                    running: pick,
                    queued: None,
                    title: None,
                    env: None,
                }],
                menu: menu::Menu::default(),
                manager: None,
                live: false,
                applied: false,
            });
            let mut copy = vec![0u128; BLOCK_SIZE.div_ceil(16)];
            let block = copy.as_mut_ptr().cast::<u8>();
            // SAFETY: our copy, BLOCK_SIZE bytes, on this thread only.
            let after = unsafe {
                put(block, taa.target, TITLE);
                applying(block);
                get(block, taa.target)
            };
            let title = state().take().and_then(|s| s.opts[0].title);
            (after, title)
        };
        assert_eq!(apply(None), (Some(TITLE), Some(TITLE)));
        for (i, c) in taa.choices.iter().enumerate() {
            assert_eq!(apply(Some(i)), (Some(c.value), Some(TITLE)), "taa {}", c.text);
        }
    }

    #[test]
    fn antilag2_takes_its_two_values_by_text_or_number() {
        let s = SETTINGS.iter().find(|s| s.key == "antilag2").expect("the anti-lag option");
        assert_eq!(parse(s, "off"), Some(Some(0)));
        assert_eq!(parse(s, "on"), Some(Some(1)));
        assert_eq!(parse(s, "0"), Some(Some(0)));
        assert_eq!(parse(s, "1"), Some(Some(1)));
        assert_eq!(parse(s, "boost"), None);
    }

    /// `upscaler_mode` read from a variable of its own, so no other test
    /// or the user's environment can race it.
    fn scale_from_env(value: &str) -> Option<(String, f64)> {
        const VAR: &str = "LARP_TEST_663_UPSCALER_SCALE";
        let def = SETTINGS
            .iter()
            .find(|s| s.target == Target::UpscalerScale)
            .unwrap();
        let s = Setting {
            env: Some(VAR),
            ..*def
        };
        // SAFETY: only this test reads or writes this variable.
        unsafe { std::env::set_var(VAR, value) };
        let got = env(&s);
        // SAFETY: as above.
        unsafe { std::env::remove_var(VAR) };
        got
    }

    #[test]
    fn upscaler_scale_env_takes_the_choice_names() {
        assert_eq!(
            scale_from_env("quality"),
            Some(("quality".to_owned(), 2.0 / 3.0))
        );
        assert_eq!(
            scale_from_env(" Ultra Performance "),
            Some(("Ultra Performance".to_owned(), 1.0 / 3.0))
        );
        assert_eq!(scale_from_env("NATIVE"), Some(("NATIVE".to_owned(), 1.0)));
        // A number still works, in range only.
        assert_eq!(scale_from_env("0.75"), Some(("0.75".to_owned(), 0.75)));
        assert_eq!(scale_from_env("0.2"), None);
        assert_eq!(scale_from_env("junk"), None);
    }
}
