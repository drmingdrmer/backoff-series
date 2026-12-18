//! Backoff iterator from an anchor series with closed-form extrapolation.
//!
//! [`BackoffSeries`] takes an explicit series of retry delays plus a max cap, and produces an
//! infinite iterator of [`Duration`]s: it yields the series verbatim, then extends it with a
//! closed-form tail fitted from the last anchor points — exponential `k · aˣ + t` by default,
//! linear `k · x + t` when the tail is flat, linear, or otherwise degenerate — clamped to the
//! max cap.
//!
//! Build one programmatically with [`BackoffSeries::new`], or from a config string with
//! [`BackoffSeries::parse`].
//!
//! # Example
//!
//! ```
//! use std::time::Duration;
//!
//! use backoff_series::BackoffSeries;
//!
//! // Two anchors imply doubling, capped at 5 s.
//! let policy = BackoffSeries::new(
//!     vec![Duration::from_millis(100), Duration::from_millis(200)],
//!     Duration::from_secs(5),
//! );
//!
//! let delays: Vec<Duration> = policy.build().take(5).collect();
//! assert_eq!(delays, vec![
//!     Duration::from_millis(100),
//!     Duration::from_millis(200),
//!     Duration::from_millis(400),
//!     Duration::from_millis(800),
//!     Duration::from_millis(1600),
//! ]);
//! ```
//!
//! The same policy from a config string:
//!
//! ```
//! use backoff_series::BackoffSeries;
//!
//! let policy = BackoffSeries::parse("100ms 200ms ...5s").unwrap();
//! assert_eq!(policy.build().nth(4).unwrap(), std::time::Duration::from_millis(1600));
//! ```
//!
//! # Fitting rules
//!
//! Given an explicit series, the tail is derived as:
//!
//! - **Empty series** `[]` → doubles from 1 ms: `1ms, 2ms, 4ms, 8ms, …`.
//! - **Single anchor** `[200ms]` → doubles from the anchor: `200ms, 400ms, 800ms, …`.
//! - **Two anchors** `[100ms, 200ms]` → fit `k · aˣ` through both (here `a = 2`): `100ms, 200ms,
//!   400ms, 800ms, …`. If the first value is zero (e.g. `[0ms, 500ms]`), fall back to a line.
//! - **Three or more anchors** `[100ms, 200ms, 400ms]` → fit the 3-parameter exponential through
//!   the **last three** points. Fall back to a line through the last two when the tail is flat
//!   (`[1ms, 500ms, 500ms]` → stays at 500 ms), linear (`[1ms, 2ms, 3ms]` → continues `4ms, 5ms,
//!   …`), or otherwise degenerate.
//!
//! All extrapolated values are clamped to the configured max.
//!
//! [`Duration`]: std::time::Duration

use std::time::Duration;

mod extrapolation;
#[cfg(test)]
mod fit_prop_test;
mod parse_error;
#[cfg(test)]
mod parse_prop_test;
#[cfg(test)]
mod tail_prop_test;

use crate::extrapolation::Extrapolation;
use crate::extrapolation::duration_to_ms;
use crate::extrapolation::fit;
pub use crate::parse_error::ParseError;

/// Default maximum backoff used when a config string does not specify one.
const DEFAULT_MAX_BACKOFF: Duration = Duration::from_millis(1000);

/// A backoff specification: an explicit series of retry delays plus a max cap applied to any
/// extrapolated values beyond the series.
///
/// See the [crate-level docs](crate) for the fitting rules.
#[derive(Clone, Debug)]
#[derive(PartialEq, Eq)]
pub struct BackoffSeries {
    series: Vec<Duration>,
    max: Duration,
}

impl BackoffSeries {
    /// Create a new `BackoffSeries` from an explicit series and a max cap.
    pub fn new(series: Vec<Duration>, max: Duration) -> Self {
        Self { series, max }
    }

    /// The explicit initial delays, yielded verbatim by [`build`](Self::build).
    pub fn series(&self) -> &[Duration] {
        &self.series
    }

    /// The upper bound applied to extrapolated delays.
    pub fn max(&self) -> Duration {
        self.max
    }

    /// Build an infinite iterator of backoff durations.
    ///
    /// Yields each item of [`series`](Self::series) verbatim, then extrapolates using a closed
    /// form derived from the series — exponential when the tail supports it, otherwise linear —
    /// with each value clamped to [`max`](Self::max).
    pub fn build(&self) -> BackoffIter {
        BackoffIter {
            series_iter: self.series.clone().into_iter(),
            extrapolation: fit(&self.series),
            max_ms: duration_to_ms(self.max),
            next_x: self.series.len(),
        }
    }

    /// Parse a `BackoffSeries` from a config string.
    ///
    /// # Format
    ///
    /// ```text
    /// <dur>(<sep><dur>)*                    // series only, max defaults to 1000 ms
    /// <dur>(<sep><dur>)*<sep><dots><dur>    // trailing `<dots><dur>` sets the max cap
    ///
    /// <sep>  = `,` and/or whitespace (interchangeable, repeatable)
    /// <dots> = `..` or `...`
    /// ```
    ///
    /// `<dur>` is a number (integer or decimal, e.g. `1.5s`) followed by a unit suffix:
    /// `ns`, `us` (or `µs`), `ms`, `s`, `m`, `h`.
    ///
    /// # Examples
    ///
    /// | Input                         | Series             | Max      |
    /// |-------------------------------|--------------------|----------|
    /// | `"200ms"`                     | `[200ms]`          | `1000ms` |
    /// | `"1ms, 2ms, 3ms"`             | `[1ms, 2ms, 3ms]`  | `1000ms` |
    /// | `"1ms 2ms 3ms"`               | `[1ms, 2ms, 3ms]`  | `1000ms` |
    /// | `"1ms, 2ms, 3ms, ...1500ms"`  | `[1ms, 2ms, 3ms]`  | `1500ms` |
    /// | `"1.5ms 3ms ...1s"`           | `[1.5ms, 3ms]`     | `1000ms` |
    /// | `"1ms 2ms..3ms"`              | `[1ms, 2ms]`       | `3ms`    |
    pub fn parse(s: &str) -> Result<Self, ParseError> {
        // Normalize separators so split_whitespace yields clean tokens:
        // - `...` and `..` both introduce the max cap; rewrite as the standalone token `..`.
        // - `,` is interchangeable with whitespace.
        // `...` must be handled before `..` because `...` contains `..`.
        let normalized = s.replace("...", " .. ").replace("..", " .. ").replace(',', " ");

        let tokens: Vec<&str> = normalized.split_whitespace().collect();

        let separator_positions: Vec<usize> =
            tokens.iter().enumerate().filter_map(|(i, &t)| (t == "..").then_some(i)).collect();

        if separator_positions.len() > 1 {
            return Err(ParseError::new(s, "only one '..' or '...' separator is allowed"));
        }

        let (series_tokens, max_tokens): (&[&str], Option<&[&str]>) = match separator_positions.first() {
            Some(&idx) => (&tokens[..idx], Some(&tokens[idx + 1..])),
            None => (&tokens[..], None),
        };

        let series = series_tokens.iter().copied().map(parse_duration).collect::<Result<Vec<_>, _>>()?;

        let max = match max_tokens {
            Some([m]) => parse_duration(m)?,
            Some([]) => return Err(ParseError::new(s, "max value missing after '..'")),
            Some(_) => return Err(ParseError::new(s, "only one max value may follow '..'")),
            None => DEFAULT_MAX_BACKOFF,
        };

        Ok(Self { series, max })
    }
}

/// Parses a duration with a unit suffix: `ns`, `us` (or `µs`), `ms`, `s`, `m`, `h`.
///
/// The numeric part accepts integer or decimal notation (e.g. `1.5s`, `0.25ms`).
fn parse_duration(s: &str) -> Result<Duration, ParseError> {
    let invalid = || ParseError::new(s, "expected a duration like '200ms' or '1.5s'");

    // Split at the first non-digit, non-period character — everything before is the numeric
    // part, everything after is the unit suffix. Must handle non-ASCII characters (e.g. `µ`).
    let split = s.find(|c: char| !c.is_ascii_digit() && c != '.').ok_or_else(invalid)?;
    let (num_str, unit) = s.split_at(split);
    let value: f64 = num_str.parse().map_err(|_| invalid())?;
    if !value.is_finite() || value < 0.0 {
        return Err(invalid());
    }

    let nanos_per_unit: f64 = match unit {
        "ns" => 1.0,
        "us" | "µs" => 1_000.0,
        "ms" => 1_000_000.0,
        "s" => 1_000_000_000.0,
        "m" => 60.0 * 1_000_000_000.0,
        "h" => 3_600.0 * 1_000_000_000.0,
        _ => return Err(invalid()),
    };

    let nanos = (value * nanos_per_unit).min(u64::MAX as f64) as u64;
    Ok(Duration::from_nanos(nanos))
}

/// Infinite iterator produced by [`BackoffSeries::build`].
///
/// Yields the explicit series first, then the extrapolated tail clamped to the max cap.
#[derive(Clone, Debug)]
pub struct BackoffIter {
    series_iter: std::vec::IntoIter<Duration>,
    extrapolation: Extrapolation,
    max_ms: f64,
    next_x: usize,
}

impl Iterator for BackoffIter {
    type Item = Duration;

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(d) = self.series_iter.next() {
            return Some(d);
        }
        let raw = self.extrapolation.eval(self.next_x);
        // Saturate, because the iterator never ends: wrapping after `usize::MAX` retries, 2^32 − 1
        // on a 32-bit target, would restart the tail at retry 0.
        self.next_x = self.next_x.saturating_add(1);
        Some(ms_to_duration(raw.clamp(0.0, self.max_ms)))
    }
}

fn ms_to_duration(ms: f64) -> Duration {
    if !ms.is_finite() || ms <= 0.0 {
        return Duration::ZERO;
    }
    let nanos = (ms * 1_000_000.0).min(u64::MAX as f64) as u64;
    Duration::from_nanos(nanos)
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::BackoffSeries;
    use super::parse_duration;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn take(series: Vec<Duration>, max: Duration, n: usize) -> Vec<Duration> {
        BackoffSeries::new(series, max).build().take(n).collect()
    }

    #[test]
    fn empty_series_doubles_from_1ms() {
        // No anchors → f(x) = 2^x ms, capped at 1000ms from x=10.
        assert_eq!(take(vec![], ms(1000), 13), vec![
            ms(1),
            ms(2),
            ms(4),
            ms(8),
            ms(16),
            ms(32),
            ms(64),
            ms(128),
            ms(256),
            ms(512),
            ms(1000),
            ms(1000),
            ms(1000),
        ]);
    }

    #[test]
    fn one_value_doubles_from_anchor() {
        // Single anchor → f(x) = 200 * 2^x, capped at 1000ms.
        assert_eq!(take(vec![ms(200)], ms(1000), 5), vec![
            ms(200),
            ms(400),
            ms(800),
            ms(1000),
            ms(1000)
        ]);
    }

    #[test]
    fn two_value_exponential() {
        // k = y0 = 100, a = y1/y0 = 2 → f(x) = 100 * 2^x.
        assert_eq!(take(vec![ms(100), ms(200)], Duration::from_secs(10), 5), vec![
            ms(100),
            ms(200),
            ms(400),
            ms(800),
            ms(1600),
        ]);
    }

    #[test]
    fn two_value_zero_start_is_linear() {
        // y0 = 0 collapses the exponential — fall back to linear k=500, t=0 → f(x) = 500 * x.
        assert_eq!(take(vec![Duration::ZERO, ms(500)], ms(1000), 4), vec![
            Duration::ZERO,
            ms(500),
            ms(1000),
            ms(1000),
        ]);
    }

    #[test]
    fn three_value_exponential() {
        // Clean three-point exponential fit: a=2, k=100, t=0 → f(x) = 100 * 2^x.
        assert_eq!(take(vec![ms(100), ms(200), ms(400)], Duration::from_secs(10), 6), vec![
            ms(100),
            ms(200),
            ms(400),
            ms(800),
            ms(1600),
            ms(3200)
        ],);
    }

    #[test]
    fn three_value_decreasing_exponential() {
        // a < 1 is still a valid exponential fit — here a = 0.5, giving a halving decay.
        assert_eq!(take(vec![ms(1000), ms(500), ms(250)], Duration::from_secs(5), 6), vec![
            ms(1000),
            ms(500),
            ms(250),
            Duration::from_micros(125_000), // 125ms
            Duration::from_micros(62_500),  // 62.5ms
            Duration::from_micros(31_250),  // 31.25ms
        ],);
    }

    #[test]
    fn three_value_linear_tail_is_linear() {
        // Linear tail (d1 = d2 = 1) → fallback linear fit k=1, t=1 → f(x) = x + 1.
        assert_eq!(take(vec![ms(1), ms(2), ms(3)], ms(1000), 5), vec![
            ms(1),
            ms(2),
            ms(3),
            ms(4),
            ms(5)
        ],);
    }

    #[test]
    fn three_value_linear_tail_in_microseconds_is_linear() {
        // The steps are equal in nanoseconds but differ by an ulp in f64 milliseconds. The tail
        // continues the line, 1 ns low where the f64 value truncates down.
        let policy = BackoffSeries::parse("100us 200us 300us").unwrap();
        assert_eq!(policy.build().skip(3).take(4).collect::<Vec<_>>(), vec![
            Duration::from_nanos(399_999),
            Duration::from_nanos(499_999),
            Duration::from_nanos(599_999),
            Duration::from_micros(700),
        ]);
    }

    #[test]
    fn three_value_flat_tail_is_constant() {
        // Flat tail (d2 = 0) → linear fallback with k=0, t=500 → constant 500ms.
        assert_eq!(take(vec![ms(1), ms(500), ms(500)], Duration::from_secs(5), 4), vec![
            ms(1),
            ms(500),
            ms(500),
            ms(500)
        ],);
    }

    #[test]
    fn many_values_use_only_last_three() {
        // The first two entries are arbitrary noise — extrapolation must depend only on the
        // last three entries (2ms, 4ms, 8ms), giving a clean 2^x doubling.
        assert_eq!(
            take(
                vec![ms(999), ms(500), ms(1), ms(2), ms(4), ms(8)],
                Duration::from_secs(10),
                8
            ),
            vec![ms(999), ms(500), ms(1), ms(2), ms(4), ms(8), ms(16), ms(32)],
        );
    }

    #[test]
    fn series_yielded_verbatim_even_above_max() {
        // The explicit series is returned as-is; only extrapolated values are clamped to max.
        let got: Vec<Duration> = BackoffSeries::new(
            vec![Duration::from_secs(2), Duration::from_secs(3), Duration::from_secs(4)],
            ms(500),
        )
        .build()
        .take(5)
        .collect();
        assert_eq!(got[0], Duration::from_secs(2));
        assert_eq!(got[1], Duration::from_secs(3));
        assert_eq!(got[2], Duration::from_secs(4));
        // x=3,4: extrapolated — these are clamped to the 500ms cap.
        assert_eq!(got[3], ms(500));
        assert_eq!(got[4], ms(500));
    }

    #[test]
    fn extrapolation_clamped_to_max() {
        // Without a max, 2^x ms would blow up. The cap stops it — here at 5ms.
        assert_eq!(take(vec![], ms(5), 8), vec![
            ms(1),
            ms(2),
            ms(4),
            ms(5),
            ms(5),
            ms(5),
            ms(5),
            ms(5),
        ]);
    }

    #[test]
    fn accessors_return_inputs_unchanged() {
        let policy = BackoffSeries::new(vec![ms(1), ms(2)], ms(1000));
        assert_eq!(policy.series(), &[ms(1), ms(2)]);
        assert_eq!(policy.max(), ms(1000));
    }

    #[test]
    fn build_is_repeatable() {
        // `build(&self)` must not consume the spec — calling it twice yields identical iterators.
        let policy = BackoffSeries::new(vec![ms(100), ms(200)], ms(1000));
        let a: Vec<Duration> = policy.build().take(4).collect();
        let b: Vec<Duration> = policy.build().take(4).collect();
        assert_eq!(a, b);
    }

    // ============================================================================================
    // parse_duration — the single-token helper
    // ============================================================================================

    #[test]
    fn parse_duration_accepts_all_units() {
        assert_eq!(parse_duration("200ns").unwrap(), Duration::from_nanos(200));
        assert_eq!(parse_duration("500us").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("500µs").unwrap(), Duration::from_micros(500));
        assert_eq!(parse_duration("200ms").unwrap(), ms(200));
        assert_eq!(parse_duration("1s").unwrap(), Duration::from_secs(1));
        assert_eq!(parse_duration("2m").unwrap(), Duration::from_secs(120));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(parse_duration("0ms").unwrap(), Duration::ZERO);
    }

    #[test]
    fn parse_duration_accepts_decimal_values() {
        // Decimal notation is valid for every unit.
        assert_eq!(parse_duration("1.5ms").unwrap(), Duration::from_micros(1_500));
        assert_eq!(parse_duration("1.5s").unwrap(), Duration::from_millis(1_500));
        assert_eq!(parse_duration("0.25ms").unwrap(), Duration::from_micros(250));
        assert_eq!(parse_duration("2.5us").unwrap(), Duration::from_nanos(2_500));
        assert_eq!(parse_duration("0.5m").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("1.5h").unwrap(), Duration::from_secs(5_400));
    }

    #[test]
    fn parse_duration_truncates_decimal_values() {
        // The value is multiplied in f64 and truncated, so a decimal can come out 1 ns low.
        assert_eq!(parse_duration("1.001ms").unwrap(), Duration::from_nanos(1_000_999));
        assert_eq!(parse_duration("1.002ms").unwrap(), Duration::from_nanos(1_002_000));
    }

    #[test]
    fn parse_duration_rejects_bad_tokens() {
        for bad in ["", "200", "ms", "-1ms", "abc", "5xy", "1.2.3ms", "NaNms"] {
            assert!(parse_duration(bad).is_err(), "expected error for {bad:?}");
        }
    }

    // ============================================================================================
    // BackoffSeries::parse — separator forms, max cap, rejections
    // ============================================================================================

    #[test]
    fn parse_all_separator_forms_equivalent() {
        // All of these inputs differ only in separator style and parse to the same policy.
        let expected = BackoffSeries::new(vec![ms(1), ms(2), ms(3)], ms(1500));

        assert_eq!(BackoffSeries::parse("1ms,2ms,3ms...1500ms").unwrap(), expected);
        assert_eq!(BackoffSeries::parse("1ms,2ms,3ms,...1500ms").unwrap(), expected);
        assert_eq!(BackoffSeries::parse("1ms 2ms 3ms ... 1500ms").unwrap(), expected);
        assert_eq!(BackoffSeries::parse("1ms 2ms 3ms..1500ms").unwrap(), expected);
        assert_eq!(BackoffSeries::parse("1ms 2ms 3ms .. 1500ms").unwrap(), expected);
        assert_eq!(BackoffSeries::parse("1ms, 2ms 3ms ... 1500ms").unwrap(), expected);
        assert_eq!(
            BackoffSeries::parse("  1ms , 2ms , 3ms , ... 1500ms  ").unwrap(),
            expected
        );
        assert_eq!(BackoffSeries::parse("1ms\t2ms\n3ms\t..\t1500ms").unwrap(), expected);
    }

    #[test]
    fn parse_default_max_is_1000ms() {
        // When the `..<max>` suffix is absent, max defaults to 1000ms.
        assert_eq!(BackoffSeries::parse("200ms").unwrap().max(), ms(1000));
        assert_eq!(BackoffSeries::parse("1ms 2ms").unwrap().max(), ms(1000));
        assert_eq!(BackoffSeries::parse("").unwrap().max(), ms(1000));
    }

    #[test]
    fn parse_mixed_units() {
        // Different units can be freely mixed within one string.
        let p = BackoffSeries::parse("100ms 1s ...10s").unwrap();
        assert_eq!(p.series(), &[ms(100), Duration::from_secs(1)]);
        assert_eq!(p.max(), Duration::from_secs(10));
    }

    #[test]
    fn parse_accepts_decimal_in_series() {
        // Decimals mix with whole values without issue.
        let p = BackoffSeries::parse("1.5ms 3ms 6ms ...1s").unwrap();
        assert_eq!(p.series(), &[Duration::from_micros(1_500), ms(3), ms(6)]);
        assert_eq!(p.max(), Duration::from_secs(1));
    }

    #[test]
    fn parse_edge_shapes() {
        // Empty string → empty series, default max.
        assert_eq!(BackoffSeries::parse("").unwrap(), BackoffSeries::new(vec![], ms(1000)));
        // Max-only, with either dot form.
        assert_eq!(
            BackoffSeries::parse("...500ms").unwrap(),
            BackoffSeries::new(vec![], ms(500))
        );
        assert_eq!(
            BackoffSeries::parse("..500ms").unwrap(),
            BackoffSeries::new(vec![], ms(500))
        );
        // Zero in the series is allowed.
        assert_eq!(
            BackoffSeries::parse("0ms 100ms").unwrap(),
            BackoffSeries::new(vec![Duration::ZERO, ms(100)], ms(1000)),
        );
    }

    #[test]
    fn parse_rejects_bad_inputs() {
        for bad in [
            "200ms...",       // dots without a max
            "200ms..",        // dots without a max
            "1ms..2ms..3ms",  // multiple `..` separators
            "1ms...2ms..3ms", // mixed separators also count as multiple
            "abc",            // not a duration
            "1ms abc",        // valid prefix, invalid token
            "1ms ..",         // dots with nothing after
            "1ms .. 2ms 3ms", // more than one max token
        ] {
            assert!(BackoffSeries::parse(bad).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn parse_then_build_round_trip() {
        // End-to-end: a parsed spec drives the same iterator as the explicit constructor.
        let parsed: Vec<Duration> = BackoffSeries::parse("100ms 200ms ...5s").unwrap().build().take(5).collect();
        let built: Vec<Duration> =
            BackoffSeries::new(vec![ms(100), ms(200)], Duration::from_secs(5)).build().take(5).collect();
        assert_eq!(parsed, built);
    }
}
