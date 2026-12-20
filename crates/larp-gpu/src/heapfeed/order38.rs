//! Sort a compact key instead of repeatedly moving 24-byte write descriptions.
//! Low 16 bits select the original slot, middle 16 carry the sequence
//! relative to the batch's minimum. Out of range batches always use the full key.
use super::ShardedSmallWrite as Write;
use std::cell::RefCell;

#[derive(Default)]
struct Scratch { keys: Vec<u64>, original: Vec<Write> }
thread_local! { static LOCAL: RefCell<Scratch> = RefCell::new(Scratch::default()); }
const MAX: usize = 16384;

pub(super) fn sort(items: &mut [Write]) {
    if items.len() < 128 || items.len() > MAX {
        items.sort_unstable_by_key(|w| (w.at, w.seq));
        return;
    }
    // Ordered announcements are common. Strictly increasing destinations
    // are already ordered regardless of global numbering.
    if items.windows(2).all(|p| p[0].at < p[1].at) { return; }
    let mut lo = u64::MAX;
    let mut hi = 0;
    let mut max_addr = 0;
    for w in items.iter() {
        lo = lo.min(w.seq);
        hi = hi.max(w.seq);
        max_addr = max_addr.max(w.at);
    }
    if hi - lo > u16::MAX as u64 || max_addr > u32::MAX as u64 {
        items.sort_unstable_by_key(|w| (w.at, w.seq));
        return;
    }
    LOCAL.with_borrow_mut(|tmp| {
        let Scratch { keys, original } = tmp;
        original.clear();
        original.extend_from_slice(items);
        keys.clear();
        keys.extend(original.iter().enumerate().map(|(i,w)| (w.at << 32) | ((w.seq-lo)<<16) | i as u64));
        keys.sort_unstable();
        for (out,&key) in items.iter_mut().zip(keys.iter()) {
            *out=original[key as u16 as usize];
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_ties_full_width_fallback_and_shard_order(){
        for n in [0,1,16,127,128,255,4096,MAX,MAX+1] {
            for mode in 0..6 {
                let mut v=(0..n as u64).rev().map(|i|Write{
                    at:match mode {1=>u32::MAX as u64+(i%3),2=>u64::MAX-i,3=>0,_=>(i*2531)%113},
                    seq:match mode {4=>i*65536,5=>u64::MAX-i,_=>i+4_000_000_000},
                    scratch_off:i as u32,len:8,shard:(i%8)as u8}).collect::<Vec<_>>();
                let mut expected=v.clone();
                expected.sort_unstable_by_key(|w|(w.at,w.seq));
                sort(&mut v);
                assert_eq!(v,expected);
            }
        }
    }
}
