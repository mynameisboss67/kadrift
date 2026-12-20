//! A new handle can replace a live whole range. Its own shown level is
//! empty even when part (or all) of the requested chain is already resident.

use super::{Arc, Hosted, Name, Record, Shape, Store, r39_stream, single_plane_subresources};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
};

/// One partition for storage, detiling and the subsequent card copy.
/// The title can only skip a whole read, never a suffix of a request.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Plan {
    pub(super) detile: (u32, u32),
    pub(super) covered: bool,
    pub(super) detail: bool,
}

impl Plan {
    pub(super) fn new(
        new: (u32, u32),
        shown: Option<u32>,
        source: Option<u32>,
        cpu_read: bool,
    ) -> Self {
        let (first, end) = new;
        let source = source.filter(|&held| !cpu_read && held < end);
        let until = source.map_or(end, |held| first.max(held));
        Self {
            detile: (first, until),
            covered: source.is_some_and(|held| held <= first),
            detail: r39_stream::detail(first, shown.or(source), cpu_read),
        }
    }

    pub(super) fn copies(&self, levels: u32) -> std::ops::Range<u32> {
        self.detile.1..levels
    }
}

/// Search only the other first levels of this content, never the handle
/// table or the LRU. A finer chain covers the entire request. A coarser
/// chain only helps on a fresh handle (in-place changes keep their own).
fn select<T>(
    name: Name,
    levels: u32,
    fresh: bool,
    mut lookup: impl FnMut(Name) -> Option<(T, bool)>,
) -> Option<(u32, T)> {
    let first = name.first;
    if first >= levels || levels > u16::BITS {
        return None;
    }
    for level in (0..first).rev() {
        if let Some((source, _)) = lookup(Name {
            first: level,
            ..name
        }) {
            return Some((level, source));
        }
    }
    if fresh {
        for level in first + 1..levels {
            // Idle coarser sets are neither current demand nor worth
            // pinning across a file read.
            if let Some((source, true)) = lookup(Name {
                first: level,
                ..name
            }) {
                return Some((level, source));
            }
        }
    }
    None
}

/// Validate the entire suffix before the front end can skip a read. A
/// block-compressed host texture can start at zero even when its first
/// populated level is higher. Compare dimensions at the first *copy*.
fn compatible(
    levels: u32,
    first_copy: u32,
    src: (&D3D12_RESOURCE_DESC, (u32, u32)),
    dst: (&D3D12_RESOURCE_DESC, (u32, u32)),
) -> bool {
    let extent = |(d, (base, held)): (&D3D12_RESOURCE_DESC, (u32, u32))| {
        if base > held
            || held > first_copy
            || first_copy >= levels
            || levels > u16::BITS
            || d.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
            || d.DepthOrArraySize != 1
            || d.Width == 0
            || d.Height == 0
            || single_plane_subresources(d)? != levels - base
        {
            return None;
        }
        let shift = first_copy - base;
        Some(((d.Width >> shift).max(1), (d.Height >> shift).max(1)))
    };
    src.0.Format == dst.0.Format
        && src.0.SampleDesc == dst.0.SampleDesc
        && extent(src).is_some_and(|size| Some(size) == extent(dst))
}

/// The store contains only complete, immutable chains. Keep the actual
/// allocation through the queued copy even if its handle is released or
/// the cache entry is evicted. No store user or new idle cache is needed.
pub(super) fn source(
    store: &Store,
    record: &Record,
    name: Name,
    shape: &Shape,
    into: &Hosted,
) -> Option<(Arc<Shape>, Arc<Hosted>)> {
    let layout = shape.layout();
    if !record.changes.is_empty()
        || record.range.shifted
        || record.range.cpu_read
        || super::kept_check()
        || layout.desc.dimension != larp_formats::texture::Dimension::Tex2d
        || layout.slices != 1
        || layout.thick
        || layout.desc.samples != 1
        || shape.levels().1 != name.first
    {
        return None;
    }
    let levels = layout.desc.mips;
    let (first, old) = select(name, levels, record.next_change == 0, |candidate| {
        let entry = store.by_name.get(&candidate)?;
        (entry.key == record.key && entry.hosted.made().is_some() && entry.hosted.settled())
            .then_some((&entry.hosted, entry.users != 0))
    })?;
    let old_shape = crate::texevents::handle_shape(&record.key, first)?;
    if old_shape.levels().1 != first
        || !compatible(
            levels,
            first.max(name.first),
            (old.desc(), old_shape.levels()),
            (into.desc(), shape.levels()),
        )
    {
        return None;
    }
    Some((old_shape, old.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Graphics::Dxgi::Common::*;

    const REQUEST: Name = Name {
        path: 19,
        index: 4,
        first: 2,
    };

    #[test]
    fn replacement_upgrades_keep_the_read_and_detile_only_the_finer_prefix() {
        let old = Name {
            first: 4,
            ..REQUEST
        };
        let (held, _) = select(REQUEST, 10, true, |name| {
            (name == old).then_some(((), true))
        })
        .unwrap();
        let plan = Plan::new((2, 10), None, Some(held), false);
        assert!(plan.detail);
        assert!(!plan.covered);
        assert_eq!(plan.detile, (2, 4));
        assert_eq!(plan.copies(10), 4..10);
        assert_eq!(super::super::missing_in_range(&[1 << 2], plan.detile, 1), 1);
        assert_eq!(super::super::missing_in_range(&[0b1100], plan.detile, 1), 0);
    }

    #[test]
    fn a_covering_chain_avoids_the_read_even_for_an_in_place_upgrade() {
        for fresh in [true, false] {
            let (held, _) = select(REQUEST, 10, fresh, |name| match name.first {
                0 | 1 => Some(((), false)),
                3 => Some(((), true)),
                _ => None,
            })
            .unwrap();
            assert_eq!(held, 1);
            let end = if fresh { 10 } else { 5 };
            let plan = Plan::new((2, end), (!fresh).then_some(5), Some(held), false);
            assert!(plan.covered);
            assert_eq!(plan.detile, (2, 2));
            assert_eq!(plan.copies(10), 2..10);
        }
    }

    #[test]
    fn unrelated_content_idle_coarser_sets_and_in_place_tails_do_not_match() {
        let idle = Name {
            first: 3,
            ..REQUEST
        };
        assert_eq!(
            select(REQUEST, 10, true, |n| (n == idle).then_some(((), false))),
            None
        );
        assert_eq!(
            select(REQUEST, 10, false, |n| (n == idle).then_some(((), true))),
            None
        );
        let mut probes = 0;
        let other_file = Name {
            path: 20,
            first: 1,
            ..REQUEST
        };
        let other_index = Name {
            index: 5,
            first: 1,
            ..REQUEST
        };
        assert_eq!(
            select(REQUEST, 16, true, |n| {
                probes += 1;
                [REQUEST, other_file, other_index]
                    .contains(&n)
                    .then_some(((), true))
            }),
            None
        );
        assert_eq!(probes, 15);
        for levels in [0, 2, 17, u32::MAX] {
            assert!(select::<()>(REQUEST, levels, true, |_| panic!("invalid range")).is_none());
        }
    }

    #[test]
    fn ordinary_changes_and_cpu_reads_keep_their_original_ranges() {
        let cold = Plan::new((2, 10), None, None, false);
        assert!(!cold.detail && !cold.covered);
        assert_eq!(cold.detile, (2, 10));
        assert!(cold.copies(10).is_empty());
        assert_eq!(Plan::new((2, 10), None, Some(1), true), cold);
        let grow = Plan::new((2, 4), Some(4), None, false);
        assert!(grow.detail && !grow.covered);
        assert_eq!(grow.detile, (2, 4));
        assert_eq!(grow.copies(10), 4..10);
        let drop = Plan::new((4, 4), Some(2), None, false);
        assert!(!drop.detail && !drop.covered);
        assert_eq!(drop.copies(10), 4..10);
    }

    #[test]
    fn every_replacement_level_is_supplied_exactly_once() {
        for levels in 1..=16 {
            for first in 0..levels {
                for held in 0..levels {
                    let plan = Plan::new((first, levels), None, Some(held), false);
                    assert_eq!(plan.covered, held <= first);
                    assert_eq!(plan.detail, held > first);
                    let (lo, hi) = plan.detile;
                    let copies = plan.copies(levels);
                    assert!(copies.start >= held);
                    assert!((lo..hi).chain(copies).eq(first..levels));
                }
            }
        }
    }

    fn texture(width: u64, height: u32, mips: u16) -> D3D12_RESOURCE_DESC {
        D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: width,
            Height: height,
            DepthOrArraySize: 1,
            MipLevels: mips,
            Format: DXGI_FORMAT_BC7_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            ..Default::default()
        }
    }

    #[test]
    fn copy_checks_host_base_and_every_level_before_suppressing_storage() {
        let whole = texture(512, 256, 10);
        let small = texture(128, 64, 8);
        let fits = |d: &D3D12_RESOURCE_DESC| compatible(10, 2, (d, (0, 1)), (&small, (2, 2)));
        assert!(fits(&whole));
        assert!(compatible(10, 2, (&small, (2, 2)), (&whole, (0, 1))));
        assert!(!compatible(10, 2, (&whole, (0, 3)), (&small, (2, 2))));
        assert!(!fits(&texture(512, 256, 9)));
        assert!(!fits(&texture(512, 128, 10)));
        assert!(!fits(&D3D12_RESOURCE_DESC {
            DepthOrArraySize: 2,
            ..whole
        }));
        assert!(!fits(&D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_BC1_UNORM,
            ..whole
        }));
        let planar = D3D12_RESOURCE_DESC {
            Format: DXGI_FORMAT_NV12,
            ..whole
        };
        assert!(!compatible(10, 2, (&planar, (0, 1)), (&planar, (0, 2))));
        let msaa = D3D12_RESOURCE_DESC {
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 2,
                Quality: 0,
            },
            ..whole
        };
        assert!(!compatible(10, 2, (&msaa, (0, 1)), (&msaa, (0, 2))));
    }
}
