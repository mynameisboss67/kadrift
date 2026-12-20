//! CPU-only checks for preparation before the host send callback.
use super::*;

#[test]
fn detached_queues_reuse_storage_and_merge_only_current_entries() {
    let mut shards = [vec![], vec![2u64, 5, 7], vec![], vec![]];
    let donated = shards[1].as_ptr();
    let mut out = Vec::with_capacity(8);
    let spare = out.as_ptr();
    merge_in_seq(&mut out, &mut shards, |&seq| seq);
    assert_eq!(out, [2, 5, 7]);
    assert_eq!(out.as_ptr(), donated);
    assert_eq!(shards[1].as_ptr(), spare);
    assert!(shards.iter().all(Vec::is_empty));

    out.clear();
    out.extend([11, 18]);
    shards[1].extend([10, 14, 17]);
    shards[3].extend([12, 16]);
    merge_in_seq(&mut out, &mut shards, |&seq| seq);
    assert_eq!(out, [10, 11, 12, 14, 16, 17, 18]);
    assert!(shards.iter().all(Vec::is_empty));
    assert_eq!(shards[1].as_ptr(), spare);

    out.clear();
    shards[0].extend([20, 21]);
    shards[3].push(25);
    merge_in_seq(&mut out, &mut shards, |&seq| seq);
    merge_in_seq(&mut out, &mut shards, |&seq| seq);
    assert_eq!(out, [20, 21, 25]);
}

#[test]
fn snapshot_keeps_prefix_across_growth_and_reuse() {
    let mut scratch = vec![0xabu8; 3];
    let mut expected = scratch.clone();
    let mut bytes = vec![0u8; SMALL_MAX];
    for n in [1, 7, 31, 63, 64, 127, 128, 129, SMALL_MAX] {
        for (i, b) in bytes[..n].iter_mut().enumerate() {
            *b = (i ^ n) as u8;
        }
        let off = snapshot(&mut scratch, bytes.as_ptr() as usize, n);
        assert_eq!(off, expected.len());
        expected.extend_from_slice(&bytes[..n]);
        bytes.fill(0xee);
        assert_eq!(scratch, expected);
    }
    scratch.clear();
    assert_eq!(snapshot(&mut scratch, bytes.as_ptr() as usize, 37), 0);
    assert_eq!(scratch, [0xee; 37]);
}

fn entry(at: u64, seq: u64, len: u16) -> ShardedSmallWrite {
    ShardedSmallWrite { at, seq, len, scratch_off: 0, shard: 0 }
}

#[test]
fn repeated_destinations_keep_separate_epochs_even_when_callback_compacts() {
    let mut writes = [
        entry(1, 31, 8), entry(6, 11, 4), entry(1, 15, 2), entry(1, 12, 7),
        entry(1, 24, 4), entry(1, 27, 8), entry(1, 32, 8),
    ];
    let mut epochs = Vec::new();
    for_each_epoch(&mut writes, &[1, 20, 21, 30], |epoch| {
        assert!(epoch.is_sorted_by_key(|w| (w.at, w.seq)));
        let kept = retain_visible(epoch);
        epochs.push(kept.iter().map(|w| w.seq).collect::<Vec<_>>());
        kept.reverse();
    });
    assert_eq!(epochs, [vec![12, 15, 11], vec![27], vec![32]]);
}

#[test]
fn barrier_cursor_matches_independent_half_open_queries() {
    let ranges = [(1, 3), (6, 12), (15, 16), (18, 19), (20, 30), (90, 110)];
    let mut rest = ranges.as_slice();
    for (a, b) in [(0, 1), (2, 3), (3, 6), (7, 8), (9, 10), (16, 18), (31, 90), (91, 92), (110, 115)] {
        let expected = ranges.iter().any(|&(lo, hi)| lo < b && hi > a);
        assert_eq!(gap_blocked(a, b, &mut rest), expected, "{a}..{b}");
    }
    assert!(rest.is_empty());
}

#[test]
fn split_chains_and_bridged_gaps_match_bytewise_sequence_replay() {
    const BASE: usize = 0x1000;
    let own = [(BASE + 52, BASE + 60), (BASE + 108, BASE + 112)];
    let mut seed = 0x0123_4567u32;
    let mut next = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        seed >> 8
    };
    let mut buf = Vec::new();
    let mut groups = Vec::new();
    for count in [1, 5, 14, 39, 97, 257] {
        let mut writes = Vec::new();
        let mut scratch = [Vec::new(), Vec::new(), Vec::new()];
        let mut reference = [0xadu8; 160];
        let mut covered = [false; 160];
        for seq in 1..=count {
            let at = [0, 60, 112][next() as usize % 3] + next() as usize % 36;
            let len = 1 + next() as usize % 13;
            let shard = next() as usize % 3;
            let off = scratch[shard].len();
            for i in at..at + len {
                let byte = (seq as u8).wrapping_add(i as u8);
                reference[i] = byte;
                covered[i] = true;
                scratch[shard].push(byte);
            }
            writes.push(ShardedSmallWrite {
                at: at as u64, seq, len: len as u16, shard: shard as u8, scratch_off: off as u32,
            });
        }
        writes.reverse();
        prepare_sharded_writes(&[], &mut writes, 0, 160, &mut Vec::new(), &mut Vec::new(), &mut groups);
        let visible = retain_visible(&mut writes);
        let mut blocks = Vec::new();
        plan_sorted(visible, BASE, &own, 32, 17, 60, &mut blocks);
        let mut actual = [0xadu8; 160];
        for b in blocks {
            assert!(b.end - b.start <= 17);
            let start = b.start as usize;
            let end = b.end as usize;
            assert!(own.iter().all(|&(a, z)| end + BASE <= a || start + BASE >= z));
            let group = &mut visible[b.first..b.first + b.count];
            let highest = group.iter().map(|w| w.seq).max().unwrap();
            let latest = assemble_block_with(
                b.start, b.end, group, &mut buf,
                |w| {
                    let off = w.scratch_off as usize;
                    &scratch[w.shard as usize][off..off + w.len as usize]
                },
                |at, dst| {
                    let at = at as usize;
                    assert!(covered[at..at + dst.len()].iter().all(|&v| !v));
                    dst.fill(0xad);
                },
            );
            assert_eq!(latest, highest);
            actual[start..end].copy_from_slice(&buf);
        }
        assert_eq!(actual, reference, "batch of {count}");
    }
}
