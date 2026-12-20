/// Record fixed words and individually padded payloads for a single list call.
#[inline]
pub(super) fn put_with(words: &mut Vec<u64>, op: u64, args: &[u64], blobs: &[&[u8]]) {
    let count = args.len() + blobs.iter().map(|blob| blob.len().div_ceil(8)).sum::<usize>();
    words.reserve(1 + count);
    words.push(op | (count as u64) << 16);
    words.extend_from_slice(args);
    for blob in blobs {
        let len = words.len();
        let payload = blob.len().div_ceil(8);
        let padding = payload * 8 - blob.len();
        let dst = words.spare_capacity_mut().as_mut_ptr().cast::<u8>();
        // SAFETY: the command was reserved as a whole. Each payload has its own
        // padded words. Both writes initialize exactly those words before set_len.
        unsafe {
            std::ptr::copy_nonoverlapping(blob.as_ptr(), dst, blob.len());
            dst.add(blob.len()).write_bytes(0, padding);
            words.set_len(len + payload);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_each_payload_and_zeros_only_its_padding() {
        let mut words = vec![u64::MAX; 32];
        words.truncate(1);
        let large: Vec<_> = (0..4095).map(|i| (i % 251) as u8).collect();
        for blobs in [&[&[][..], &[1, 2, 3], &[4; 8], &[5; 9]][..], &[&large[..]][..]] {
            let from = words.len();
            put_with(&mut words, 17, &[19, 23], blobs);
            let mut expected = Vec::new();
            for blob in blobs {
                expected.extend_from_slice(blob);
                expected.resize(expected.len().next_multiple_of(8), 0);
            }
            assert_eq!(words[0], u64::MAX);
            assert_eq!(words[from], 17 | ((2 + expected.len() / 8) as u64) << 16);
            assert_eq!(&words[from + 1..from + 3], &[19, 23]);
            let bytes: Vec<_> = words[from + 3..].iter().flat_map(|w| w.to_ne_bytes()).collect();
            assert_eq!(bytes, expected);
        }
    }
}
