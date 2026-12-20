//! Connected ranges of small, strictly overlapping writes. Endpoints
//! that merely touch do not conflict. Chronology is restored by the
//! original per-epoch path before replay; no new gap is made writable.
use super::ShardedSmallWrite as Write;
#[derive(Clone,Copy)]
pub(super) struct Group { start:u64, end:u64, through:usize }

pub(super) fn partition(
    large: impl Iterator<Item=(u64,u64,u64)>, writes:&mut Vec<Write>,
    overlap:&mut Vec<Write>, boundaries:&mut Vec<u64>,
    groups: &mut Vec<Group>,
) {
    // Retain preserves this order for the clean batch. A chain extends
    // through the furthest end reached by any of its members.
    super::sort_writes(writes);
    groups.clear();
    groups.reserve(writes.len().min(4096));
    for w in writes.iter() {
        let end = w.at + u64::from(w.len);
        if let Some(last) = groups.last_mut() && w.at < last.end {
            last.end = last.end.max(end);
        } else {
            groups.push(Group { start:w.at, end, through:0 });
        }
    }
    // Mark a whole interval of groups using two binary searches. A single
    // forward sweep propagates its end; touching many groups costs no more.
    for (lo,hi,seq) in large {
        let first = groups.partition_point(|g| g.end <= lo);
        if first == groups.len() || groups[first].start >= hi { continue; }
        let end = first + groups[first..].partition_point(|g| g.start < hi);
        groups[first].through = groups[first].through.max(end);
        boundaries.push(seq);
    }
    if boundaries.is_empty() { return; }
    boundaries.sort_unstable();
    boundaries.dedup();
    let mut at = 0;
    let mut through = 0;
    writes.retain(|w| {
        while w.at >= groups[at].end { at += 1; }
        through = through.max(groups[at].through);
        if at < through { overlap.push(*w); false } else { true }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    fn item(at:u64,len:u16,seq:u64)->Write {
        Write {at, len, seq, scratch_off:0, shard:0}
    }
    #[test]
    fn chains_overlap_but_adjacent_bytes_stay_separate() {
        let mut v = vec![item(13,2,1),item(9,3,2),item(7,3,3),item(11,2,4),item(15,1,5)];
        let (mut o, mut b) = (Vec::new(),Vec::new());
        let mut groups = Vec::new();
        partition([(7,8,7),(14,15,12),(15,16,10)].into_iter(),&mut v,&mut o,&mut b, &mut groups);
        assert!(v.is_empty());
        assert_eq!(b,[7,10,12]);
        partition([(7,8,7)].into_iter(), &mut o, &mut v, &mut Vec::new(), &mut groups);
        assert_eq!(v.len(),3);
        assert_eq!(o.len(),2);
        assert_eq!(o[0].at,13);
    }
    #[test]
    fn randomized_against_transitive_closure() {
        let mut seed=98382938u64;
        let mut next=|| {seed=seed.wrapping_mul(6364136223846793005).wrapping_add(1);seed>>24};
        let mut groups = Vec::new();
        for n in 1..160u64 {
            let mut s:Vec<_>=(0..n).map(|i|item(next()%3000,(1+next()%48) as u16,i)).collect();
            let big:Vec<_>=(0..n%24).map(|i|{let a=next()%3000;(a,a+1+next()%124,i)}).collect();
            let expected:Vec<_>=big.iter().filter(|&&(a,b,_)|s.iter().any(|w|w.at<b && w.at+u64::from(w.len)>a)).map(|r|r.2).collect();
            let mut active=big.clone();
            let mut hit=vec![false;n as usize];
            loop {
                let old=active.len();
                for w in &s {
                    let end=w.at+u64::from(w.len);
                    if !hit[w.seq as usize] && active.iter().any(|&(a,b,_)|w.at<b && end>a) {
                        active.push((w.at,end,w.seq)); hit[w.seq as usize]=true;
                    }
                }
                if old==active.len(){break;}
            }
            let (mut o,mut b)=(Vec::new(),Vec::new());
            partition(big.into_iter(),&mut s,&mut o,&mut b,&mut groups);
            assert!(s.is_sorted_by_key(|w| (w.at, w.seq)));
            assert_eq!(b,expected);
            assert!(s.iter().all(|w| !hit[w.seq as usize]));
            assert!(o.iter().all(|w| hit[w.seq as usize]));
            assert_eq!(s.len()+o.len(),n as usize);
        }
    }
}
