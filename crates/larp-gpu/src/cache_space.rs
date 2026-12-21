use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

const MIN_FREE: u64 = 6 << 30;

/// A space check for a cache stored on one volume. Most cache writes use the
/// cached result. A writer never needs to wait for another writer's disk query.
pub struct CacheSpace {
    last_check_ms: AtomicU64,
    free: AtomicU64,
    refresh: Mutex<()>,
}

impl CacheSpace {
    pub const fn new() -> Self {
        Self { last_check_ms: AtomicU64::new(u64::MAX), free: AtomicU64::new(u64::MAX), refresh: Mutex::new(()) }
    }

    pub fn can_write(&self, cache_dir: &Path) -> bool {
        let now = unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() };
        if now.wrapping_sub(self.last_check_ms.load(Relaxed)) >= 5_000
            && let Ok(_refresh) = self.refresh.try_lock()
            && now.wrapping_sub(self.last_check_ms.load(Relaxed)) >= 5_000
        {
            let path: Vec<u16> = cache_dir.as_os_str().encode_wide().chain([0]).collect();
            let mut available = 0;
            // SAFETY: NUL-terminated path and live output. The other outputs are optional.
            let ok = unsafe { GetDiskFreeSpaceExW(path.as_ptr(), &mut available, std::ptr::null_mut(), std::ptr::null_mut()) };
            if ok != 0 {
                let before = self.free.swap(available, Relaxed);
                if available < MIN_FREE && before >= MIN_FREE {
                    tracing::warn!(mib = available >> 20, "disk cache: pausing optional writes while disk space is low");
                }
            }
            self.last_check_ms.store(now, Relaxed);
        }
        self.free.load(Relaxed) >= MIN_FREE
    }
}
