use std::collections::HashSet;
use std::path::{Path, PathBuf};

const MAX_PATHS: usize = 32_768;
const MAX_PATH_BYTES: usize = 4 << 20;

/// File names only, scoped to this one scan and never persisted. The
/// authoritative set remains the full content digests from the first pass.
pub(super) struct Index {
    names: Option<HashSet<PathBuf>>,
    bytes: usize,
}

impl Index {
    pub(super) fn new(on: bool) -> Self {
        Self {
            names: on.then(HashSet::new),
            bytes: 0,
        }
    }

    pub(super) fn note(&mut self, path: &Path) {
        let Some(names) = self.names.as_mut() else {
            return;
        };
        let len = path.as_os_str().as_encoded_bytes().len();
        if names.contains(path) {
            return;
        }
        if names.len() >= MAX_PATHS || len > MAX_PATH_BYTES.saturating_sub(self.bytes) {
            self.names = None;
            self.bytes = 0;
            return;
        }
        names.insert(path.to_path_buf());
        self.bytes += len;
    }

    /// Keep walking current files as normal; membership is only a read hint.
    /// If contents moved or an indexed file disappeared, retry the normal
    /// unfiltered walk only for digests the first pass counted but not yet seen.
    pub(super) fn replay(&self, mut scan: impl FnMut(Option<&HashSet<PathBuf>>) -> bool) -> bool {
        let complete = scan(self.names.as_ref());
        if !complete && self.names.is_some() {
            scan(None)
        } else {
            complete
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, io};

    #[test]
    fn disabled_and_capacity_overflow_use_one_full_scan_not_two() {
        for on in [false, true] {
            let mut s = Index::new(on);
            if on {
                for n in 0..=MAX_PATHS {
                    s.note(&PathBuf::from(n.to_string()));
                }
            }
            let mut calls = 0;
            assert!(!s.replay(|names| {
                assert!(names.is_none());
                calls += 1;
                false
            }));
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn path_bytes_and_repeated_roots_are_bounded() {
        let mut s = Index::new(true);
        s.note(Path::new("one"));
        s.note(Path::new("one"));
        assert_eq!(s.bytes, 3);
        s.note(Path::new(&"a".repeat(MAX_PATH_BYTES)));
        assert!(s.names.is_none());
        s.note(Path::new("x"));
        assert!(s.names.is_none());
    }

    #[test]
    fn stable_files_avoid_second_read_and_changed_files_fall_back_by_content() -> io::Result<()> {
        let tmp = std::env::temp_dir().join(format!(
            "larp-prepare-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&tmp)?;
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _d = Remove(tmp.clone());
        let names = ["A", "B", "C", "D"].map(|s| tmp.join(s));
        let content = [
            b"@shader-1".as_slice(),
            b"no shaders",
            b"@shader-2",
            b"none",
        ];
        for (p, b) in names.iter().zip(content) {
            fs::write(p, b)?;
        }
        let mut index = Index::new(true);
        let mut baseline = HashSet::new();
        for p in &names {
            let b = fs::read(p)?;
            if b.first() == Some(&b'@') {
                index.note(p);
                baseline.insert(b);
            }
        }
        for moved in [false, true] {
            if moved {
                // Both files still have the same paths; the shader itself moved.
                fs::write(&names[0], b"@unknown!")?;
                fs::write(&names[1], b"@shader-1")?;
            }
            let mut pending = baseline.clone();
            let mut made = Vec::new();
            let mut reads = 0;
            let mut passes = 0;
            let complete = index.replay(|filter| {
                passes += 1;
                for p in &names {
                    if filter.is_some_and(|f| !f.contains(p)) {
                        continue;
                    }
                    reads += 1;
                    let data = fs::read(p).unwrap();
                    if pending.remove(&data) {
                        made.push(data);
                    }
                }
                pending.is_empty()
            });
            assert!(complete);
            assert_eq!(made.len(), 2);
            assert_eq!(made.into_iter().collect::<HashSet<_>>(), baseline);
            assert_eq!((passes, reads), if moved { (2, 6) } else { (1, 2) });
        }
        Ok(())
    }
}
