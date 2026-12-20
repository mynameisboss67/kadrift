//! Short-lived working set for ordinary zlib requests. Changing the camera can
//! repeatedly request the same compressed blocks, even when the file data is
//! already in the OS cache. BCPack uses the separate persistent store.
use super::{HRESULT, MEMORY_SOURCE, Request, ZLIB};
use super::mip_policy::{FileRead, JOIN_WINDOW};
mod reuse;
use reuse::{Bucket, Path};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

const SHARDS: usize = 16;
const MIB: usize = 1 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Source {
    File(FileRead),
    Memory([u8; 32]),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Key {
    source: Source,
    size: u32,
}

fn budget_mb(ram: Option<u64>) -> usize {
    match ram {
        Some(48..) => 768,
        Some(24..) => 512,
        Some(15..) => 192,
        _ => 0,
    }
}

fn budget() -> usize {
    static BYTES: OnceLock<usize> = OnceLock::new();
    *BYTES.get_or_init(|| {
        let mb = std::env::var("LARP_INFLATE_CACHE_MB")
            .ok()
            .and_then(|s| s.parse::<usize>().ok())
            .unwrap_or_else(|| budget_mb(super::total_ram_gib()))
            .min(2048);
        tracing::info!(mb, "dstorage: decoded zlib working set");
        mb * MIB / SHARDS
    })
}

fn shard(key: &Key) -> &'static Bucket<Key> {
    static CACHE: OnceLock<[Bucket<Key>; SHARDS]> = OnceLock::new();
    let shards = CACHE.get_or_init(|| std::array::from_fn(|_| Bucket::default()));
    let seed = match key.source {
        Source::File(FileRead {
            generation, offset, ..
        }) => offset ^ generation.wrapping_mul(0x9e3779b97f4a7c15),
        Source::Memory(bytes) => u64::from_le_bytes(bytes[..8].try_into().unwrap()),
    };
    &shards[(seed.wrapping_mul(0x9e3779b97f4a7c15) >> 60) as usize]
}

fn merge_wait(memory: bool, opt_in: bool) -> Option<Duration> {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    if memory {
        return None;
    }
    let enabled =
        *ENABLED.get_or_init(|| std::env::var("LARP_INFLATE_MERGE").as_deref() == Ok("1"));
    (enabled || opt_in).then_some(JOIN_WINDOW)
}

fn count(path: Path, decoded_bytes: usize, memory: bool) {
    static REPORT: OnceLock<bool> = OnceLock::new();
    if !*REPORT.get_or_init(|| std::env::var("LARP_INFLATE_STATS").as_deref() == Ok("1")) {
        return;
    }
    static REQUESTS: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicU64 = AtomicU64::new(0);
    static HITS: AtomicU64 = AtomicU64::new(0);
    static BYTES: AtomicU64 = AtomicU64::new(0);
    static INITIAL_MISSES: AtomicU64 = AtomicU64::new(0);
    static SHARED: AtomicU64 = AtomicU64::new(0);
    static TIMEOUTS: AtomicU64 = AtomicU64::new(0);
    static RELEASED: AtomicU64 = AtomicU64::new(0);
    static FULL: AtomicU64 = AtomicU64::new(0);
    if matches!(path, Path::Cached | Path::Shared) {
        HITS.fetch_add(1, Relaxed);
        BYTES.fetch_add(decoded_bytes as u64, Relaxed);
    }
    if path != Path::Cached {
        INITIAL_MISSES.fetch_add(1, Relaxed);
    }
    match path {
        Path::Shared => {
            SHARED.fetch_add(1, Relaxed);
        }
        Path::Timeout => {
            TIMEOUTS.fetch_add(1, Relaxed);
        }
        Path::Released => {
            RELEASED.fetch_add(1, Relaxed);
        }
        Path::Full => {
            FULL.fetch_add(1, Relaxed);
        }
        _ => {}
    }
    if memory {
        MEMORY.fetch_add(1, Relaxed);
    }
    let requests = REQUESTS.fetch_add(1, Relaxed) + 1;
    if requests % 1024 == 0 {
        tracing::info!(
            requests,
            memory = MEMORY.load(Relaxed),
            hits = HITS.load(Relaxed),
            initial_misses = INITIAL_MISSES.load(Relaxed),
            shared = SHARED.load(Relaxed),
            timeouts = TIMEOUTS.load(Relaxed),
            independent_after_release = RELEASED.load(Relaxed),
            pending_full = FULL.load(Relaxed),
            reused_payload_bytes = BYTES.load(Relaxed),
            "dstorage: zlib reuse"
        );
    }
}

/// File reads are stable for the life of the open, read-only, FILE_SHARE_READ
/// handle. A new open always receives a fresh generation, even at the same
/// path and object address. Memory sources can be overwritten between reads.
pub(super) fn serve(request: &Request, mip: bool, detail: bool) -> Option<Result<Arc<Vec<u8>>, HRESULT>> {
    let limit = budget();
    // Reuse the pager's 2/3 GiB hysteresis. Keep smaller user budgets
    // (including disabled) intact. Shards shrink on traffic, never on a timer.
    let limit = if larp_gpu::cardmem::stream_low_ram() {
        limit.min(96 * MIB / SHARDS)
    } else {
        limit
    };
    serve_with_limit(request, limit, mip, detail)
}

fn serve_with_limit(request: &Request, limit: usize, mip: bool, detail: bool) -> Option<Result<Arc<Vec<u8>>, HRESULT>> {
    if request.options != ZLIB && request.options != (ZLIB | MEMORY_SOURCE) {
        return None;
    }
    let size = request.destination_size;
    if !(4096..=4 * 1024 * 1024).contains(&size)
        || size as usize > limit
        || request.source_size == 0
        || request.source.is_null()
    {
        return None;
    }
    let memory = request.options & MEMORY_SOURCE != 0;
    let source = if memory {
        // SAFETY: request validation and lifetime are the same as read_source.
        let bytes = unsafe {
            std::slice::from_raw_parts(request.source.cast::<u8>(), request.source_size as usize)
        };
        Source::Memory(*blake3::hash(bytes).as_bytes())
    } else {
        // SAFETY: file reference is held by this worker until completion.
        let file = unsafe { &*request.source.cast::<super::Instance<super::File>>() };
        if file.state.generation == 0 {
            return None;
        }
        Source::File(FileRead {
            generation: file.state.generation,
            offset: request.offset,
            source_bytes: request.source_size,
        })
    };
    let key = Key { source, size };
    let bucket = shard(&key);
    let opt_in = mip && !memory && larp_gpu::mips::r39_mip_merge();
    let (path, result) = bucket.load_with_wait_span(
        key,
        limit,
        merge_wait(memory, opt_in),
        opt_in && detail,
        super::stats::file_wait_span,
        || {
            let compressed = super::unpacked_source(request, 0)?;
            let mut data = vec![0; size as usize];
            let n = super::inflate_request(request, &compressed, &mut data)?;
            data.truncate(n);

            Ok(Arc::new(data))
        },
    );
    if mip && larp_gpu::mips::stream_trace::enabled() {
        use larp_gpu::mips::stream_trace;
        // Key fields describe the same work regardless of destination.
        // Use the file's session-local generation, never a path or pointer.
        if let Source::File(file) = source {
            let disposition = match path {
                Path::Cached => 1, Path::Shared => 2, Path::Own => 3,
                Path::Timeout => 4, Path::Released => 5, Path::Full => 6,
            };
            stream_trace::event("mip_decode", [
                stream_trace::io_id(), file.generation, file.offset, u64::from(file.source_bytes),
                u64::from(size), disposition, result.is_ok() as u64, 0,
            ]);
        }
    }
    count(path, result.as_ref().map_or(0, |v| v.len()), memory);
    Some(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn key(i: u64) -> Key {
        Key {
            source: Source::File(FileRead {
                generation: i,
                offset: 0,
                source_bytes: 4,
            }),
            size: 8,
        }
    }
    #[test]
    fn small_ram_disables_the_working_set() {
        assert_eq!(budget_mb(Some(8)), 0);
    }

    #[test]
    fn repeated_decode_matches_bytes_and_never_reuses_a_mutated_memory_source() {
        // Two equal-size compressed streams at the same address, shorter than
        // the destination. A cache hit must not change either written length.
        let mut src: [u8; 28] = [
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 108, 239, 95, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 255, 173, 16, 61,
        ];
        let mut req = Request {
            options: ZLIB | MEMORY_SOURCE,
            source: src.as_ptr().cast(),
            offset: 0,
            source_size: src.len() as u32,
            destination_size: 8192,
            intermediate_size: 0,
            destination: std::ptr::null_mut(),
            _page_offset: 0,
            tag: 0,
            name: std::ptr::null(),
        };
        assert!(serve_with_limit(&req, 0, true, true).is_none());
        let first = serve_with_limit(&req, MIB, true, true).unwrap().unwrap();
        let again = serve_with_limit(&req, MIB, true, true).unwrap().unwrap();
        assert!(Arc::ptr_eq(&first, &again));
        assert_eq!(first.as_slice(), &[0x41; 4096]);
        src.copy_from_slice(&[
            120, 156, 237, 193, 1, 13, 0, 0, 0, 194, 160, 110, 239, 31, 202, 30, 14, 40, 0, 0, 0,
            160, 115, 3, 15, 60, 32, 61,
        ]);
        req.source = src.as_ptr().cast();
        let changed = serve_with_limit(&req, MIB, true, true).unwrap().unwrap();
        assert_eq!(changed.as_slice(), &[0x42; 4096]);
        req.options |= super::super::BCPACK;
        assert!(serve_with_limit(&req, MIB, true, true).is_none());
    }

    #[test]
    fn source_ranges_and_output_limits_distinguish_entries() {
        let original = key(1);
        let mut other = original;
        if let Source::File(FileRead { ref mut offset, .. }) = other.source {
            *offset = 65536;
        }
        assert_ne!(original, other);
        if let Source::File(FileRead {
            ref mut offset,
            ref mut source_bytes,
            ..
        }) = other.source
        {
            *offset = 0;
            *source_bytes += 1;
        }
        assert_ne!(original, other);
        assert_ne!(original, key(2));
        assert_ne!(original, Key { size: 9, ..original });
    }
}
