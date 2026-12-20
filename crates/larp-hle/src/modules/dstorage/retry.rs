//! A second read of a zlib record whose first decode failed.
//!
//! A plain file read that inflates to garbage is read again, past the
//! Windows file cache (the file reopened for unbuffered, sector-aligned
//! reads; the buffered reader if that cannot be had), and decoded with
//! zlib-rs. Only a whole stream whose checksum holds turns the failed
//! request into one that succeeds; the first decode's partial writes stay
//! as they were otherwise. Some 64 KiB records of `.rpf` archives leave the
//! end of their Adler-32 trailer out of the source size: those get it read
//! from the file (never past its end).
//!
//! Adapted from vodka-rdna v1.5.0-pre.2, after upstream vodka and
//! @faisalkindi's recompdev/tequila#8 (GPL-3.0-or-later).

use super::{HRESULT, Instance, Request, ZLIB, from_win32};

const MIB: usize = 1024 * 1024;
/// The largest record (and destination) a retry reads and decodes.
const MAX_RECORD_BYTES: usize = 4 * MIB;
/// The sector size unbuffered reads are aligned to.
const ALIGN: usize = 4096;

/// After the first decode of a plain file request failed: the request read
/// again and decoded into `out`, or why not.
#[cold]
pub(super) fn recover(
    request: &Request,
    source: &[u8],
    out: &mut [u8],
) -> Result<usize, &'static str> {
    if request.options != ZLIB {
        return Err("no archive retry for this request");
    }
    let file: *mut Instance<super::File> =
        request.file_source().ok_or("no file for archive retry")?;
    // SAFETY: a queued file request holds its file until it completes.
    let entry = unsafe { &(*file).state };
    let _permit = super::file_read_limit().map(super::FileReadLimit::acquire);
    retry_archive(
        source,
        out,
        entry.id.as_ref().and_then(super::store::FileId::basename),
        request.offset,
        entry.file.metadata().ok().map(|m| m.len()),
        |buf, at| read_retry(&entry.file, buf, at),
    )
}

fn reopen_uncached(file: &std::fs::File) -> Option<std::fs::File> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use windows_sys::Win32::Foundation::{GENERIC_READ, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_NO_BUFFERING, FILE_SHARE_READ, ReOpenFile,
    };

    // SAFETY: the request keeps the original handle open through the retry.
    let handle = unsafe {
        ReOpenFile(
            file.as_raw_handle(),
            GENERIC_READ,
            FILE_SHARE_READ,
            FILE_FLAG_NO_BUFFERING,
        )
    };
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return None;
    }
    // SAFETY: a new handle ReOpenFile gave this File alone.
    Some(unsafe { std::fs::File::from_raw_handle(handle) })
}

/// `out` read at `offset` through an unbuffered handle: whole sectors into
/// an aligned buffer, then the bytes asked for. `None` for a short read.
fn read_aligned(reader: &std::fs::File, out: &mut [u8], offset: u64) -> Option<()> {
    use std::os::windows::fs::FileExt;

    if out.is_empty() || out.len() > MAX_RECORD_BYTES {
        return None;
    }
    let skip = (offset % ALIGN as u64) as usize;
    let start = offset - skip as u64;
    let end = skip.checked_add(out.len())?;
    let span = end.checked_next_multiple_of(ALIGN)?;
    if start.checked_add(span as u64)? > i64::MAX as u64 {
        return None;
    }
    let size = span.checked_add(ALIGN - 1)?;
    let mut bytes = Vec::<u8>::new();
    bytes.try_reserve_exact(size).ok()?;
    bytes.resize(size, 0);
    let pad = bytes.as_ptr().align_offset(ALIGN);
    let aligned = bytes.get_mut(pad..pad.checked_add(span)?)?;
    // The end of the file may cut the padding off, never the record. An
    // unbuffered read takes whole sectors: one call for the span.
    if reader.seek_read(aligned, start).ok()? < end {
        return None;
    }
    out.copy_from_slice(&aligned[skip..end]);
    Some(())
}

/// `out` filled from `file` at `offset`, or the bytes read and the error.
fn read_exact_at(
    file: &std::fs::File,
    out: &mut [u8],
    offset: u64,
) -> Result<(), (usize, HRESULT)> {
    use std::os::windows::fs::FileExt;

    let mut done = 0;
    while done < out.len() {
        match file.seek_read(&mut out[done..], offset + done as u64) {
            Ok(0) => return Err((done, super::END_OF_FILE)),
            Ok(n) => done += n,
            Err(error) => return Err((done, from_win32(&error))),
        }
    }
    Ok(())
}

#[cold]
fn read_retry(file: &std::fs::File, out: &mut [u8], offset: u64) -> Result<(), (usize, HRESULT)> {
    if let Some(reader) = reopen_uncached(file)
        && read_aligned(&reader, out, offset).is_some()
    {
        return Ok(());
    }
    read_exact_at(file, out, offset)
}

fn decode(source: &[u8], out: &mut [u8]) -> Result<usize, &'static str> {
    super::inflate_into(source, out).map_err(|_| "the record does not inflate")
}

/// A read or size check can fail after the first decode's failure; only the
/// decoder's own can say anything of the record's bytes.
#[derive(Debug, PartialEq, Eq)]
enum RetryError {
    Decode(&'static str),
    Other(&'static str),
}

impl From<&'static str> for RetryError {
    fn from(why: &'static str) -> Self {
        Self::Other(why)
    }
}

impl RetryError {
    fn reason(&self) -> &'static str {
        match *self {
            Self::Decode(why) | Self::Other(why) => why,
        }
    }
}

fn finish_record(source: &mut Vec<u8>, out: &mut [u8], tail: &[u8]) -> Result<usize, RetryError> {
    let tail = &tail[..tail.len().min(4)];
    if source.len() > MAX_RECORD_BYTES - tail.len() {
        return Err(RetryError::Other(
            "record size outside archive retry limits",
        ));
    }
    // Vec's growth could double the buffer for four bytes.
    source
        .try_reserve_exact(tail.len())
        .map_err(|_| "no memory for retry")?;
    source.extend_from_slice(tail);
    let n = decode(source, out).map_err(RetryError::Decode)?;
    if n != out.len() {
        return Err(RetryError::Other(
            "completed record did not fill destination",
        ));
    }
    Ok(n)
}

/// The record (`source`, as the first read had it, at `offset` in
/// `archive`'s file of `length` bytes) read again with `read` and decoded
/// into `output`. A record of zeros on both reads is told apart in the
/// result: a lasting bad record, not a passing read fault.
#[cold]
fn retry_archive(
    source: &[u8],
    output: &mut [u8],
    archive: Option<&str>,
    offset: u64,
    length: Option<u64>,
    mut read: impl FnMut(&mut [u8], u64) -> Result<(), (usize, HRESULT)>,
) -> Result<usize, &'static str> {
    // Both scratch buffers are bounded before reading, whatever the record.
    if source.is_empty() || source.len() > MAX_RECORD_BYTES || output.len() > MAX_RECORD_BYTES {
        return Err("record size outside archive retry limits");
    }
    let mut fresh = vec![0; source.len()];
    // An I/O error can itself be ERROR_INVALID_DATA: never taken for a
    // decoder's, and no trailer added to a part read.
    let mut read_part = |buf: &mut [u8], at, part| {
        read(buf, at).map_err(|(done, hr)| {
            tracing::warn!(
                archive,
                offset,
                part,
                at,
                requested = buf.len(),
                read = done,
                retry_hr = format_args!("{:#010x}", hr as u32),
                "dstorage: archive retry read failed"
            );
            "archive retry read failed"
        })
    };
    read_part(&mut fresh, offset, "record")?;
    let changed = source != fresh;
    // The first decode's writes stay as they are unless this one succeeds.
    let mut decoded = Vec::new();
    decoded
        .try_reserve_exact(output.len())
        .map_err(|_| "no memory for retry")?;
    decoded.resize(output.len(), 0);
    let mut trailer_read = 0;
    let result = decode(&fresh, &mut decoded).or_else(|why| {
        // Some 64 KiB .rpf records leave the end of the four-byte Adler-32
        // trailer out of their size.
        if output.len() != 65536 || !archive.is_some_and(|name| name.ends_with(".rpf")) {
            return Err(RetryError::Decode(why));
        }
        let at = offset
            .checked_add(source.len() as u64)
            .ok_or("record offset overflow")?;
        let available = length.ok_or("archive length unknown")?.saturating_sub(at);
        let tail = available.min(4) as usize;
        if tail == 0 {
            return Err(RetryError::Decode(why));
        }
        let mut extra = [0; 4];
        read_part(&mut extra[..tail], at, "trailer")?;
        trailer_read = tail;
        finish_record(&mut fresh, &mut decoded, &extra[..tail])
    });
    tracing::warn!(
        archive, offset, requested = source.len(), trailer_read,
        changed, written = result.as_ref().ok().copied(),
        recovered = result.is_ok(), reason = result.as_ref().err().map(RetryError::reason),
        "dstorage: retried archive read with zlib-rs"
    );
    let n = result.map_err(|error| match error {
        RetryError::Decode(_) if !changed && source.iter().all(|&byte| byte == 0) => {
            "archive record was all zeros on both reads"
        }
        _ => error.reason(),
    })?;
    output[..n].copy_from_slice(&decoded[..n]);
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    const READ_FAILED: HRESULT = super::super::INVALID_DATA;

    fn compressed(len: usize) -> Vec<u8> {
        let mut output = vec![0; zlib_rs::compress_bound(len)];
        let (stream, code) =
            zlib_rs::compress_slice(&mut output, &vec![0x33; len], Default::default());
        assert_eq!(code, zlib_rs::ReturnCode::Ok);
        stream.to_vec()
    }

    #[test]
    fn oversized_retry_is_skipped_before_rereading_or_writing() {
        let mut oversized = vec![0xa5; MAX_RECORD_BYTES + 1];
        let mut small = [0x33; 16];
        assert_eq!(
            retry_archive(&small, &mut oversized, None, 0, None, |_, _| panic!(
                "unexpected reread"
            )),
            Err("record size outside archive retry limits")
        );
        assert_eq!(
            retry_archive(&oversized, &mut small, None, 0, None, |_, _| panic!(
                "unexpected reread"
            )),
            Err("record size outside archive retry limits")
        );
        assert!(oversized.iter().all(|&b| b == 0xa5));
        assert_eq!(small, [0x33; 16]);

        oversized.truncate(MAX_RECORD_BYTES);
        assert_eq!(
            finish_record(&mut oversized, &mut small, &[0; 4]),
            Err(RetryError::Other(
                "record size outside archive retry limits"
            ))
        );
        assert_eq!(oversized.len(), MAX_RECORD_BYTES);
    }

    #[test]
    fn file_retry_requires_a_complete_valid_stream() {
        let good = compressed(4096);
        let mut bad = good.clone();
        *bad.last_mut().unwrap() ^= 1;
        let mut output = vec![0; 8192];
        assert!(decode(&bad, &mut output).is_err());
        let retry = retry_archive(&bad, &mut output, None, 123, None, |buf, _| {
            buf.copy_from_slice(&bad);
            Ok(())
        });
        assert_eq!(retry, Err("the record does not inflate"));
        output.fill(0xa5);
        let n = retry_archive(&bad, &mut output, Some("test.rpf"), 123, None, |buf, _| {
            buf.copy_from_slice(&good);
            Ok(())
        })
        .unwrap();
        assert_eq!(n, 4096);
        assert!(output[..n].iter().all(|&b| b == 0x33));
        assert!(output[n..].iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn zero_records_are_told_apart_only_when_both_reads_agree() {
        let zeros = [0; 32];
        let mut damaged = zeros;
        damaged[31] = 1;
        let mut out = [0xa5; 4096];
        for (first, second, expected) in [
            (zeros, zeros, "archive record was all zeros on both reads"),
            (damaged, zeros, "the record does not inflate"),
            (zeros, damaged, "the record does not inflate"),
        ] {
            let result = retry_archive(&first, &mut out, None, 0, None, |buf, _| {
                buf.copy_from_slice(&second);
                Ok(())
            });
            assert_eq!(result, Err(expected));
            assert_eq!(out, [0xa5; 4096]);
        }
        assert_eq!(
            retry_archive(&zeros, &mut out, None, 0, None, |_, _| Err((
                8,
                READ_FAILED
            ))),
            Err("archive retry read failed")
        );
    }

    #[test]
    fn a_missing_trailer_is_read_from_the_file_for_64_kib_rpf_records() {
        let record = compressed(65536);
        let cut = record.len() - 2;
        let mut out = vec![0xa5; 65536];
        // The file past the record: its last two bytes, then zeros.
        let n = retry_archive(
            &record[..cut],
            &mut out,
            Some("x64a.rpf"),
            100,
            Some(1 << 20),
            |buf, at| {
                let at = (at - 100) as usize;
                buf.fill(0);
                let have = record.len().saturating_sub(at).min(buf.len());
                buf[..have].copy_from_slice(&record[at..at + have]);
                Ok(())
            },
        );
        assert_eq!(n, Ok(65536));
        assert!(out.iter().all(|&b| b == 0x33));
        // Not for another kind of file: nothing is read past the record.
        out.fill(0xa5);
        let result = retry_archive(
            &record[..cut],
            &mut out,
            Some("x.bin"),
            100,
            Some(1 << 20),
            |buf, at| {
                assert_eq!(at, 100);
                buf.copy_from_slice(&record[..buf.len()]);
                Ok(())
            },
        );
        assert!(result.is_err());
        assert!(out.iter().all(|&b| b == 0xa5));
    }

    #[test]
    fn a_failed_reread_never_replaces_the_first_writes() {
        let record = compressed(65536);
        let mut out = vec![0xa5; 65536];
        let mut calls = 0;
        let result = retry_archive(
            &record,
            &mut out,
            Some("test.rpf"),
            123,
            Some(4096),
            |buf, at| {
                calls += 1;
                assert_eq!(at, 123);
                buf[..8].copy_from_slice(&record[..8]);
                Err((8, READ_FAILED))
            },
        );
        assert_eq!(result, Err("archive retry read failed"));
        assert_eq!(calls, 1);
        assert!(out.iter().all(|&b| b == 0xa5));
    }
}
