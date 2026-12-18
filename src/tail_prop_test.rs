//! Properties of the extrapolated tail of [`BackoffIter`], at retry indexes up to `usize::MAX`.
//!
//! [`tail()`] jumps the iterator to a retry index, because iterating 2^31 times is too slow.
//!
//! [`BackoffIter`]: crate::BackoffIter

use std::time::Duration;

use proptest::arbitrary::any;
use proptest::collection::vec;
use proptest::prop_assert;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::strategy::Just;
use proptest::strategy::Strategy;

use crate::BackoffSeries;

/// The delays of the tail at each of `indexes` and at the retry after it, in increasing index
/// order. An index inside the explicit series moves to the first retry of the tail, and the retry
/// after `usize::MAX` stays at `usize::MAX`.
fn tail(policy: &BackoffSeries, indexes: Vec<usize>) -> Vec<(usize, Duration)> {
    let first = policy.series().len();
    let mut indexes: Vec<usize> = indexes.into_iter().map(|x| x.max(first)).collect();
    indexes.sort_unstable();
    indexes.dedup();

    let mut tail = Vec::new();
    for x in indexes {
        let mut iter = policy.build();
        iter.series_iter = Vec::new().into_iter();
        iter.next_x = x;
        tail.push((x, iter.next().expect("the iterator never ends")));
        tail.push((x.saturating_add(1), iter.next().expect("the iterator never ends")));
    }
    tail
}

/// Durations up to about 584 years, mostly below 10 s.
pub(super) fn duration_strategy() -> impl Strategy<Value = Duration> {
    prop_oneof![
        3 => 0u64..=10_000_000_000,
        1 => any::<u64>(),
    ]
    .prop_map(Duration::from_nanos)
}

/// Caps below 2^52 ns, about 52 days, mostly below 10 s. The tail converts the cap to `f64`
/// milliseconds and back. Below 2^52 ns that round trip can only lose nanoseconds; from 2^52 ns on
/// it can also gain some, and a delay at the cap comes out above it.
fn cap_strategy() -> impl Strategy<Value = Duration> {
    prop_oneof![
        3 => 0u64..=10_000_000_000,
        1 => 0u64..1 << 52,
    ]
    .prop_map(Duration::from_nanos)
}

/// Retry indexes up to `usize::MAX`: small ones, ones near each power of two from 2^31 on, and
/// any.
fn retry_index_strategy() -> impl Strategy<Value = usize> {
    prop_oneof![
        0usize..64,
        (31..usize::BITS, -2isize..=2).prop_map(|(bit, offset)| (1usize << bit).saturating_add_signed(offset)),
        Just(usize::MAX),
        any::<usize>(),
    ]
}

/// `"1ms 2ms 4ms ..1s"` reaches its cap long before retry 2^31 − 1, and keeps it after.
#[test]
fn test_tail_keeps_the_cap_after_2_pow_31_retries() {
    let policy = BackoffSeries::parse("1ms 2ms 4ms ..1s").unwrap();
    for (x, delay) in tail(&policy, vec![(1 << 31) - 1, 1 << 31, usize::MAX]) {
        assert_eq!(delay, Duration::from_secs(1), "retry {x}");
    }
}

proptest! {
    /// After a non-decreasing series, the tail never falls, and it never exceeds the cap.
    #[test]
    fn prop_tail_after_a_rising_series_never_falls(
        mut series in vec(duration_strategy(), 0..=6),
        max in cap_strategy(),
        indexes in vec(retry_index_strategy(), 1..16),
    ) {
        series.sort_unstable();
        let tail = tail(&BackoffSeries::new(series, max), indexes);

        for pair in tail.windows(2) {
            let ((x0, d0), (x1, d1)) = (pair[0], pair[1]);
            prop_assert!(d0 <= d1, "retry {}: {:?}, then retry {}: {:?}", x0, d0, x1, d1);
        }
        for (x, delay) in tail {
            prop_assert!(delay <= max, "retry {}: {:?} is above the cap {:?}", x, delay, max);
        }
    }

    /// After a non-increasing series of two or more values, the tail never rises. A single value
    /// doubles instead.
    #[test]
    fn prop_tail_after_a_falling_series_never_rises(
        mut series in vec(duration_strategy(), 2..=6),
        max in duration_strategy(),
        indexes in vec(retry_index_strategy(), 1..16),
    ) {
        series.sort_unstable_by(|a, b| b.cmp(a));
        let tail = tail(&BackoffSeries::new(series, max), indexes);

        for pair in tail.windows(2) {
            let ((x0, d0), (x1, d1)) = (pair[0], pair[1]);
            prop_assert!(d0 >= d1, "retry {}: {:?}, then retry {}: {:?}", x0, d0, x1, d1);
        }
    }
}
