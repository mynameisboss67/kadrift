//! Counter arithmetic. Inputs are accepted outputs, never a requested multiplier.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Route {
    #[default]
    Native,
    AmdProxy,
    Intel,
}
#[derive(Clone, Copy, Default, Debug)]
pub struct Counts {
    pub ordinary_calls: u64,
    pub ordinary_ok: u64,
    pub amd_callbacks: u64,
    pub native_generated: u64,
    pub intel_calls: u64,
    pub intel_reports: u64,
    pub intel_pictures: u64,
    pub intel_generated: u64,
    pub intel_unknown: u64,
}
impl Counts {
    pub fn window(
        self,
        earlier: Self,
        route: Route,
        seconds: f32,
        unchanged: bool,
    ) -> (Option<f32>, bool) {
        if !unchanged || !seconds.is_finite() || seconds <= 0. {
            return (None, false);
        }
        let d = |a: u64, b: u64| a.checked_sub(b);
        let sample = || -> Option<(u64, bool)> {
            match route {
                Route::Intel => {
                    let calls = d(self.intel_calls, earlier.intel_calls)?;
                    if calls == 0
                        || calls != d(self.intel_reports, earlier.intel_reports)?
                        || d(self.intel_unknown, earlier.intel_unknown)? != 0
                    {
                        return None;
                    }
                    Some((
                        d(self.intel_pictures, earlier.intel_pictures)?,
                        d(self.intel_generated, earlier.intel_generated)? != 0,
                    ))
                }
                Route::Native | Route::AmdProxy => {
                    if d(self.ordinary_calls, earlier.ordinary_calls)? == 0 {
                        return None;
                    }
                    let accepted = d(self.ordinary_ok, earlier.ordinary_ok)?;
                    if route == Route::AmdProxy {
                        let add = d(self.amd_callbacks, earlier.amd_callbacks)?;
                        Some((accepted.checked_add(add)?, add != 0))
                    } else {
                        Some((
                            accepted,
                            d(self.native_generated, earlier.native_generated)? != 0,
                        ))
                    }
                }
            }
        };
        sample().map_or((None, false), |(n, extra)| {
            (Some(n as f32 / seconds), extra)
        })
    }
}
/// Same definition in the F9 expanded panel and F10 overview. No partial tail is displayed.
pub fn one_percent<I: ExactSizeIterator<Item = f32>>(
    times: I,
    scratch: &mut Vec<f32>,
) -> Option<f32> {
    let count = times.len();
    if count < 100 {
        return None;
    }
    scratch.clear();
    scratch.extend(times);
    let tail = count.div_ceil(100);
    scratch.select_nth_unstable_by(tail - 1, |a, b| b.total_cmp(a));
    let ms = scratch[..tail].iter().sum::<f32>() / (tail as f32);
    (ms.is_finite() && ms > 0.).then(|| 1000. / ms)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn different_sources_never_add_intel_twice_or_multiply_requests() {
        let c = Counts {
            ordinary_calls: 30,
            ordinary_ok: 25,
            amd_callbacks: 18,
            native_generated: 9,
            intel_calls: 30,
            intel_reports: 30,
            intel_pictures: 53,
            intel_generated: 23,
            ..Default::default()
        };
        assert_eq!(
            c.window(Counts::default(), Route::Native, 1., true),
            (Some(25.), true)
        );
        assert_eq!(
            c.window(Counts::default(), Route::AmdProxy, 1., true),
            (Some(43.), true)
        );
        assert_eq!(
            c.window(Counts::default(), Route::Intel, 1., true),
            (Some(53.), true)
        );
        for n in [
            Counts {
                intel_unknown: 1,
                ..c
            },
            Counts {
                intel_reports: 29,
                ..c
            },
        ] {
            assert_eq!(
                n.window(Counts::default(), Route::Intel, 1., true),
                (None, false)
            );
        }
    }
    #[test]
    fn paused_failed_and_missing_are_distinct() {
        let native = Counts {
            ordinary_calls: 32,
            ordinary_ok: 29,
            ..Default::default()
        };
        assert_eq!(
            native.window(Counts::default(), Route::Native, 1., true),
            (Some(29.), false)
        );
        assert_eq!(
            Counts {
                ordinary_ok: 0,
                ..native
            }
            .window(Counts::default(), Route::Native, 1., true),
            (Some(0.), false)
        );
        assert_eq!(
            Counts::default().window(Counts::default(), Route::Native, 1., true),
            (None, false)
        );
        assert_eq!(
            native.window(Counts::default(), Route::Native, 1., false),
            (None, false)
        );
        assert_eq!(
            native.window(Counts::default(), Route::Native, 0., true),
            (None, false)
        );
    }
    #[test]
    fn low_waits_for_100_and_uses_whole_tail() {
        let mut scratch = Vec::new();
        let mut a = [10.; 200];
        a[1] = 90.;
        assert_eq!(one_percent(a[..99].iter().copied(), &mut scratch), None);
        assert_eq!(one_percent(a.iter().copied(), &mut scratch), Some(20.));
    }
}
