//! Sparse, explicit F9 preference writes. The launcher and F10 share the existing
//! menu_style.ini; preserve other keys, comments, line endings and UTF encoding.
use std::io::{self, ErrorKind};
use std::path::Path;

pub(super) fn save_view(path: &Path, token: &str) -> io::Result<()> {
    if !matches!(token, "0" | "mini" | "1") {
        return Err(io::Error::new(ErrorKind::InvalidInput, "not an F9 size"));
    }
    let old = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(e),
    };
    let malformed = || io::Error::new(ErrorKind::InvalidData, "profile is not valid UTF-8/UTF-16");
    let (bom, body) = if let Some(b) = old.strip_prefix(&[0xFF, 0xFE]) {
        (2, b)
    } else if let Some(b) = old.strip_prefix(&[0xFE, 0xFF]) {
        (3, b)
    } else if let Some(b) = old.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        (1, b)
    } else {
        (0, old.as_slice())
    };
    let text = if bom < 2 {
        std::str::from_utf8(body)
            .map_err(|_| malformed())?
            .to_owned()
    } else {
        if body.len() % 2 != 0 {
            return Err(malformed());
        }
        let units: Vec<_> = body
            .chunks_exact(2)
            .map(|p| {
                if bom == 2 {
                    u16::from_le_bytes([p[0], p[1]])
                } else {
                    u16::from_be_bytes([p[0], p[1]])
                }
            })
            .collect();
        String::from_utf16(&units).map_err(|_| malformed())?
    };
    let new = perf_text(&text, token);
    if text == new {
        return Ok(());
    }
    let mut output = old[..old.len() - body.len()].to_vec();
    if bom < 2 {
        output.extend_from_slice(new.as_bytes());
    } else {
        for ch in new.encode_utf16() {
            let two = if bom == 2 {
                ch.to_le_bytes()
            } else {
                ch.to_be_bytes()
            };
            output.extend_from_slice(&two);
        }
    }
    // F9 and F10 writers own the same settings mutex, including during rename.
    super::save_bytes(path, &output)
}

pub(super) fn perf_text(original: &str, token: &str) -> String {
    let mut matched = false;
    let mut out = String::with_capacity(original.len() + 24);
    for line in original.split_inclusive('\n') {
        let plain = line.trim_end_matches(['\r', '\n']);
        if let Some((key, value)) = plain.split_once('=')
            && key.trim() == "perf_overlay"
        {
            let at = value.find([';', '#']).unwrap_or(value.len());
            let replacement = value[..at].trim();
            let indent = value.len() - value.trim_start().len();
            if !replacement.is_empty() {
                let left = key.len() + 1 + indent;
                out.push_str(&line[..left]);
                out.push_str(token);
                out.push_str(&line[left + replacement.len()..]);
            } else {
                out.push_str(key);
                out.push_str("= ");
                out.push_str(token);
                if at < value.len() {
                    out.push(' ');
                    out.push_str(&value[at..]);
                }
                out.push_str(&line[plain.len()..]);
            }
            matched = true;
        } else {
            out.push_str(line);
        }
    }
    if !matched {
        let nl = if original.contains("\r\n") {
            "\r\n"
        } else {
            "\n"
        };
        if !out.is_empty() && !out.ends_with('\n') {
            out.push_str(nl);
        }
        out.push_str("perf_overlay = ");
        out.push_str(token);
        out.push_str(nl);
    }
    out
}
#[cfg(test)]
#[test]
fn f9_edits_only_one_profile_key() {
    let s = "; keep me\r\nstyle = new\r\nperf_overlay  =  mini   ; choice\r\nforeign = true\r\n";
    assert_eq!(perf_text(s, "1"), s.replace("mini", "1"));
    assert_eq!(perf_text("# keep", "0"), "# keep\nperf_overlay = 0\n");
    assert_eq!(
        perf_text("perf_overlay = ; empty\n", "1"),
        "perf_overlay = 1 ; empty\n"
    );
}

#[cfg(test)]
#[test]
fn persisted_profile_reopens_in_its_original_encoding() {
    let dir = std::env::temp_dir().join(format!("kadrift-f9-pref-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("menu_style.ini");
    let encode = |text: &str| {
        let mut raw = vec![0xff, 0xfe];
        for n in text.encode_utf16() {
            raw.extend(n.to_le_bytes());
        }
        raw
    };
    let original = "; профиль\r\nstyle = new\r\nperf_overlay = mini\r\nother = keep\r\n";
    std::fs::write(&path, encode(original)).unwrap();
    for token in ["1", "0", "mini"] {
        save_view(&path, token).unwrap();
        assert_eq!(
            std::fs::read(&path).unwrap(),
            encode(&original.replace("mini", token))
        );
    }
    std::fs::write(&path, [0xff, 0xfa, 0x80]).unwrap();
    assert!(save_view(&path, "1").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfa, 0x80]);
    std::fs::remove_file(path).unwrap();
    std::fs::remove_dir(dir).unwrap();
}
