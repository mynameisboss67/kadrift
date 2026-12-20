use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

#[path = "cache_flight.rs"]
mod flight;

use anyhow::{Context, Result};

use crate::Converter;

/// Identifies one conversion result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct CacheKey(blake3::Hash);

impl CacheKey {
    pub fn new(converter: &dyn Converter, input: &[u8]) -> Self {
        let mut h = blake3::Hasher::new();
        h.update(converter.id().as_bytes());
        h.update(&[0]);
        h.update(&converter.version().to_le_bytes());
        h.update(input);
        CacheKey(h.finalize())
    }

    pub fn to_hex(&self) -> String {
        self.0.to_hex().to_string()
    }
}

/// Content-addressed store under the user's cache directory.
#[derive(Debug, Clone)]
pub struct Cache {
    root: PathBuf,
    flights: Option<Arc<flight::Flights<CacheKey>>>,
}

impl Cache {
    /// Opens (creating) a cache at `root`. Refuses locations inside the repo.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        larp_core::ensure_outside_repo(&root)?;
        std::fs::create_dir_all(&root).with_context(|| format!("creating {}", root.display()))?;
        let enabled = std::env::var("LARP_SHADER_SINGLEFLIGHT").ok().as_deref() == Some("1");
        let flights = enabled.then(|| Arc::new(flight::Flights::default()));
        Ok(Cache { root, flights })
    }

    pub fn path_for(&self, key: &CacheKey) -> PathBuf {
        let hex = key.to_hex();
        self.root.join(&hex[..2]).join(&hex[2..])
    }

    /// Returns the cached output for `input`, converting it first if needed.
    pub fn get_or_convert(&self, converter: &dyn Converter, input: &[u8]) -> Result<PathBuf> {
        let looking = larp_tracy::zone!("cache: look up");
        let key = CacheKey::new(converter, input);
        let path = self.path_for(&key);
        let found = path.is_file();
        drop(looking);
        crate::pso_trace::cache_probe(converter.id(), found);
        if found {
            tracing::trace!(converter = converter.id(), key = %key.to_hex(), "cache: hit");
            return Ok(path);
        }
        let publish = || -> Result<()> {
            let timer = crate::shader_stats::begin(converter.id());
            let made = crate::pso_trace::phase(crate::pso_trace::Phase::ShaderConvert, || converter.convert(input));
            crate::shader_stats::finish(timer, made.is_err());
            let output = made.with_context(|| {
                format!("converter {} v{}", converter.id(), converter.version())
            })?;
            let _zone = larp_tracy::zone!("cache: write");
            flight::publish(&path, |f| f.write_all(&output))?;
            Ok(())
        };
        if let Some(flights) = &self.flights {
            flights
                .run(key, || {
                    // A previous cohort or another process may have published
                    // between the initial miss and the grant.
                    if path.is_file() {
                        Ok(())
                    } else {
                        publish().map_err(|e| format!("{e:#}"))
                    }
                })
                .map_err(anyhow::Error::msg)?;
        } else {
            publish()?;
        }
        Ok(path)
    }
}

#[cfg(test)]
mod key_contract {
    use super::*;
    struct Probe(&'static str, u32);
    impl Converter for Probe {
        fn id(&self) -> &'static str {
            self.0
        }
        fn version(&self) -> u32 {
            self.1
        }
        fn convert(&self, _: &[u8]) -> anyhow::Result<Vec<u8>> {
            unreachable!()
        }
    }

    #[test]
    fn reused_disk_keys_keep_converter_and_all_shader_inputs_separate() {
        let standard = Probe("shader.dxil", 2);
        // shader_cache::cached: translator build, wave flag, diagnostic flag,
        // per-program rules/postfx, learned-device-removal flag, raw container.
        let mut input = vec![0u8; 32 + 1 + 1 + 32 + 1 + 16];
        let k = CacheKey::new(&standard, &input);
        let mut legacy = blake3::Hasher::new();
        legacy.update(b"shader.dxil\0");
        legacy.update(&2u32.to_le_bytes());
        legacy.update(&input);
        assert_eq!(k.to_hex(), legacy.finalize().to_hex().to_string());
        assert_eq!(k, CacheKey::new(&standard, &input));
        assert_ne!(k, CacheKey::new(&Probe("shader-quad-mask.dxil", 2), &input));
        assert_ne!(k, CacheKey::new(&Probe("shader.dxil", 3), &input));
        for i in [0, 31, 32, 33, 34, 65, 66, 67, 82] {
            input[i] = 1;
            assert_ne!(k, CacheKey::new(&standard, &input), "input byte {i}");
            input[i] = 0;
        }
    }
}
