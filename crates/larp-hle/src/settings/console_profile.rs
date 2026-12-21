use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use larp_game::settings::{Page, SETTINGS};

use crate::console;

/// Console quality choices. The PS5 Pro preset uses the Series X title settings as its base.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Profile {
    SeriesX,
    SeriesS,
    Ps5Pro,
}

static PRO_ACTIVE: AtomicBool = AtomicBool::new(false);

const PRO_SETTINGS: &str = include_str!("ps5-pro.ini");

const PRO_8_GIB_SETTINGS: &[(&str, &str)] = &[
    ("bvh_quality", "high"),
    ("reflection_quality", "medium"),
    ("rt_lod_light_shadows", "off"),
    ("volumetrics_raymarch_resolution_unclamped", "off"),
    ("vehicle_texture_limit", "high"),
    ("vehicle_hd_count", "1"),
];

pub(super) fn detail_keys() -> impl Iterator<Item = &'static str> {
    PRO_SETTINGS.lines().filter_map(|line| line.split_once('=').map(|(key, _)| key.trim()))
}

impl Profile {
    pub const ALL: [Self; 3] = [Self::SeriesX, Self::SeriesS, Self::Ps5Pro];

    pub fn from_token(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|profile| profile.token() == value)
    }

    pub const fn token(self) -> &'static str {
        match self {
            Self::SeriesX => "series-x",
            Self::SeriesS => "series-s",
            Self::Ps5Pro => "ps5-pro",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::SeriesX => "Xbox Series X",
            Self::SeriesS => "Xbox Series S",
            Self::Ps5Pro => "PS5 Pro (experimental)",
        }
    }

    pub fn activate(self) {
        console::set(if self == Self::SeriesS { console::Console::SeriesS } else { console::Console::SeriesX });
        PRO_ACTIVE.store(self == Self::Ps5Pro, Ordering::Relaxed);
    }

    pub fn current() -> Self {
        if PRO_ACTIVE.load(Ordering::Relaxed) {
            Self::Ps5Pro
        } else if console::current() == console::Console::SeriesS {
            Self::SeriesS
        } else {
            Self::SeriesX
        }
    }

    pub fn settings_path(self, base: &Path) -> PathBuf {
        if self == Self::Ps5Pro { base.with_file_name("settings-ps5-pro.ini") } else { base.to_path_buf() }
    }

    /// Seed the independent Pro settings once, carrying over the player's other options.
    pub fn prepare_settings(self, base: &Path, dedicated_vram: Option<u64>) -> io::Result<PathBuf> {
        let path = self.settings_path(base);
        if self != Self::Ps5Pro || path.try_exists()? {
            return Ok(path);
        }
        let base = match super::read_text(base) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => super::file::default_text(),
            Err(e) => return Err(e),
        };
        super::save(&path, &pro_settings(&base, dedicated_vram)?)?;
        Ok(path)
    }
}

fn pro_settings(base: &str, dedicated_vram: Option<u64>) -> io::Result<String> {
    let mut settings = super::file::File::parse(base);
    for entry in super::file::File::parse(PRO_SETTINGS).entries() {
        let def = SETTINGS.iter().find(|def| def.key == entry.key && super::parse(def, entry.value).is_some())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, format!("invalid PS5 Pro setting: {}", entry.key)))?;
        settings.set(def.key, entry.value, def.page);
    }
    if dedicated_vram.is_some_and(|bytes| bytes > 0 && bytes <= 8 << 30) {
        for &(key, value) in PRO_8_GIB_SETTINGS {
            settings.set(key, value, Page::Untested);
        }
    }
    // Use a sharper input for the Pro preset at 1080p where the adapter has memory headroom.
    let value_is = |key, value| super::layer_value_in(base, key).as_deref() == Some(value);
    if dedicated_vram.is_some_and(|bytes| bytes >= 12 << 30)
        && value_is("resolution", "1920x1080")
        && value_is("upscaler", "fsr")
        && value_is("upscaler_mode", "balanced")
    {
        settings.set("upscaler_mode", "quality", Page::Picture);
    }
    Ok(settings.text())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn donor_settings_are_valid_and_the_radeon_adjustments_are_limited() {
        let base = "[picture]\nresolution = 1920x1080\nupscaler = fsr\nupscaler_mode = balanced\nframe_generation = 5x\n";
        let donor = pro_settings(base, None).unwrap();
        let small = pro_settings(base, Some(8 << 30)).unwrap();
        let large = pro_settings(base, Some(16 << 30)).unwrap();
        let get = |text, key| super::super::layer_value_in(text, key).unwrap();
        assert_eq!(detail_keys().count(), 47);
        for field in super::super::file::File::parse(PRO_SETTINGS).entries() {
            assert_eq!(get(&donor, field.key), field.value, "{}", field.key);
            assert_eq!(get(&large, field.key), field.value, "{}", field.key);
            let budget_value = PRO_8_GIB_SETTINGS.iter().find(|entry| entry.0 == field.key)
                .map_or(field.value, |entry| entry.1);
            assert_eq!(get(&small, field.key), budget_value, "{}", field.key);
        }
        assert_eq!(get(&small, "vehicle_hd_count"), "1");
        assert_eq!(get(&small, "vehicle_texture_limit"), "high");
        assert_eq!(get(&small, "bvh_quality"), "high");
        assert_eq!(get(&small, "reflection_quality"), "medium");
        assert_eq!(get(&small, "rt_lod_light_shadows"), "off");
        assert_eq!(get(&small, "volumetrics_raymarch_resolution_unclamped"), "off");
        assert_eq!(get(&small, "upscaler_mode"), "balanced");
        assert_eq!(get(&large, "upscaler_mode"), "quality");
        assert_eq!(get(&large, "frame_generation"), "5x");
    }

    #[test]
    fn pro_profile_seeds_separately_and_preserves_a_later_edit() {
        let folder = std::env::temp_dir().join(format!("kadrift-pro-profile-{}", std::process::id()));
        std::fs::create_dir(&folder).unwrap();
        let base = folder.join("settings.ini");
        let original = "[untested]\nlighting_quality = low\n";
        std::fs::write(&base, original).unwrap();
        let pro = Profile::Ps5Pro.prepare_settings(&base, None).unwrap();
        assert_eq!(super::super::layer_value(&pro, "lighting_quality").as_deref(), Some("high"));
        let edited = "[untested]\nlighting_quality = medium\n";
        std::fs::write(&pro, edited).unwrap();
        assert_eq!(Profile::Ps5Pro.prepare_settings(&base, Some(8 << 30)).unwrap(), pro);
        assert_eq!(std::fs::read_to_string(&pro).unwrap(), edited);
        assert_eq!(Profile::SeriesS.prepare_settings(&base, None).unwrap(), base);
        assert_eq!(Profile::SeriesX.prepare_settings(&base, None).unwrap(), base);
        assert_eq!(std::fs::read_to_string(&base).unwrap(), original);
        std::fs::remove_file(pro).unwrap();
        std::fs::remove_file(base).unwrap();
        std::fs::remove_dir(folder).unwrap();
    }
}
