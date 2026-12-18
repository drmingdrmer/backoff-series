//! Properties of [`fit()`]: the extrapolation passes through the anchors it is fitted to, and
//! equal steps give a line.
//!
//! [`fit()`]: crate::extrapolation::fit

use std::ops::Range;
use std::time::Duration;

use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::proptest;

use crate::BackoffSeries;
use crate::extrapolation::Extrapolation;
use crate::extrapolation::duration_to_ms;
use crate::extrapolation::fit;
use crate::tail_prop_test::duration_strategy;

/// A ratio this close to 1 makes the exponential ill-conditioned: `k` grows as `1 / (a - 1)`, and
/// its rounding error swamps the anchors. Only equal steps turn into a line.
const NEAR_ONE: f64 = 1e-6;

/// The indexes of the anchors that `fitted` must pass through, or `None` for an exponential whose
/// ratio is within [`NEAR_ONE`] of 1.
fn anchors(series_len: usize, fitted: Extrapolation) -> Option<Range<usize>> {
    match (series_len, fitted) {
        (2, _) => Some(0..2),
        (_, Extrapolation::Linear { .. }) => Some(series_len - 2..series_len),
        (_, Extrapolation::Exponential { a, .. }) if (a - 1.0).abs() < NEAR_ONE => None,
        (_, Extrapolation::Exponential { .. }) => Some(series_len - 3..series_len),
    }
}

proptest! {
    /// A series of two values fits through both. A longer one fits through its last three values,
    /// or its last two when it falls back to a line. Each anchor comes back within a relative
    /// error of 1e-9 of the largest one.
    #[test]
    fn prop_fit_passes_through_its_anchors(series in vec(duration_strategy(), 0..=6)) {
        let fitted = fit(&series);
        let ys: Vec<f64> = series.iter().copied().map(duration_to_ms).collect();

        match series.len() {
            0 => {
                prop_assert_eq!(fitted.eval(0), 1.0);
                prop_assert_eq!(fitted.eval(1), 2.0);
            }
            1 => {
                prop_assert_eq!(fitted.eval(0), ys[0]);
                prop_assert_eq!(fitted.eval(1), 2.0 * ys[0]);
            }
            n => {
                let Some(anchors) = anchors(n, fitted) else {
                    return Ok(());
                };
                let scale = ys[anchors.clone()].iter().fold(0.0, |max: f64, y| max.max(y.abs()));
                for i in anchors {
                    let got = fitted.eval(i);
                    prop_assert!(
                        (got - ys[i]).abs() <= 1e-9 * scale,
                        "{:?}: anchor {} is {} ms, the fit gives {} ms",
                        fitted, i, ys[i], got
                    );
                }
            }
        }
    }

    /// Three or more values with equal steps in nanoseconds, rising, falling or flat, fit a line,
    /// and the tail continues it. A delay can come out a few nanoseconds off, because the line is
    /// computed in `f64` milliseconds and truncated to nanoseconds.
    #[test]
    fn prop_equal_steps_fit_a_line(
        first in 0u64..1 << 50,
        step in 0u64..=10_000_000_000,
        len in 3u64..=6,
        rising in any::<bool>(),
    ) {
        let nanos = |i: u64| if rising { first + i * step } else { first + (len - 1 - i) * step };
        let series: Vec<Duration> = (0..len).map(|i| Duration::from_nanos(nanos(i))).collect();

        let fitted = fit(&series);
        prop_assert!(matches!(fitted, Extrapolation::Linear { .. }), "{:?} fits {:?}", series, fitted);

        let last = nanos(len - 1);
        let policy = BackoffSeries::new(series, Duration::from_nanos(u64::MAX));
        for (m, delay) in (1..=4u64).zip(policy.build().skip(len as usize)) {
            let want = if rising { last + m * step } else { last.saturating_sub(m * step) };
            let got = u64::try_from(delay.as_nanos()).expect("below the cap");
            prop_assert!(
                got.abs_diff(want) <= 2 + want / (1 << 40),
                "retry {} after the series: want {} ns, got {} ns", len - 1 + m, want, got
            );
        }
    }
}
