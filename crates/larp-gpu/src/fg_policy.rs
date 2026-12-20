//! Decisions that never touch a graphics object. Shared with the platform-independent tests.

pub(crate) fn wants_xess_inputs(proxy: bool, named: bool, multiplier: u32) -> bool {
    proxy && named && multiplier > 1
}

/// Only this present can establish new output. One/zero or unknown is not a sticky multiplier.
pub(crate) fn observed_multiplier(
    dxgi_ok: bool,
    tagged: bool,
    enabled: bool,
    queried: bool,
    sdk_enabled: bool,
    result: i32,
    frames: u32,
) -> u32 {
    if dxgi_ok && tagged && enabled && queried && sdk_enabled && result == 0 && frames > 1 {
        frames
    } else {
        0
    }
}

pub(crate) fn acknowledged_enabled(previous: bool, requested: bool, status: i32) -> bool {
    if status == 0 { requested } else { previous }
}

/// Count only measured output. DXGI supplies a fallback when the SDK's status
/// does not confirm generation. Discard outliers from a change of state.
pub(crate) fn xess_output_count(eligible: bool, limit: u32, sdk_count: u32, dxgi_delta: Option<u32>) -> u32 {
    if !eligible {
        return 0;
    }
    [Some(sdk_count), dxgi_delta].into_iter().flatten()
        .find(|count| (2..=limit).contains(count))
        .unwrap_or(0)
}

pub(crate) fn can_release(last_submitted: u64, completed: u64) -> bool {
    // D3D12's removed-device sentinel is also >= the last submitted value.
    completed >= last_submitted
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn switch_sequence() {
        let path = [
            (false, false, 2, false),
            (false, true, 2, false),
            (false, false, 1, false),
            (true, true, 2, true),
            (true, true, 1, false),
            (true, true, 3, true),
            (true, false, 2, false),
        ];
        for (proxy, named, m, copy) in path {
            assert_eq!(wants_xess_inputs(proxy, named, m), copy);
        }
    }
    #[test]
    fn observation_not_configuration() {
        for mask in 0..32_u8 {
            for result in [-1, 0, 1] {
                for count in 0..=4 {
                    let b = |i: u8| mask & (1 << i) != 0;
                    let shown = observed_multiplier(b(0), b(1), b(2), b(3), b(4), result, count);
                    assert_eq!(
                        shown,
                        if mask == 31 && result == 0 && count > 1 {
                            count
                        } else {
                            0
                        }
                    );
                }
            }
        }
    }

    #[test]
    fn xess_output_uses_measured_counts() {
        assert_eq!(xess_output_count(true, 4, 3, Some(4)), 3);
        assert_eq!(xess_output_count(true, 4, 0, Some(4)), 4);
        assert_eq!(xess_output_count(true, 4, 0, Some(1)), 0);
        assert_eq!(xess_output_count(true, 4, 0, Some(53)), 0);
        assert_eq!(xess_output_count(true, 4, 0, None), 0);
        assert_eq!(xess_output_count(false, 4, 4, Some(4)), 0);
    }
    #[test]
    fn disable_and_reenable_are_acknowledged() {
        let mut enabled = false;
        for (want, code, after) in [
            (true, -1, false),
            (true, 0, true),
            (false, -2, true),
            (false, 0, false),
            (true, 0, true),
        ] {
            enabled = acknowledged_enabled(enabled, want, code);
            assert_eq!(enabled, after);
        }
    }
    #[test]
    fn late_fence_never_releases() {
        assert!(!can_release(9, 8));
        assert!(can_release(9, 9));
        assert!(can_release(9, u64::MAX));
        for n in 0..1000 {
            assert!(can_release(n, n));
            if n > 0 {
                assert!(!can_release(n, n - 1));
            }
        }
    }
}
