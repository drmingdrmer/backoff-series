//! Properties of [`BackoffSeries::parse()`]: an arbitrary string never panics, a rendered config
//! parses back to its series and cap, and a one-token change is rejected.

use std::time::Duration;

use proptest::collection::vec;
use proptest::option;
use proptest::prop_assert;
use proptest::prop_assert_eq;
use proptest::prop_oneof;
use proptest::proptest;
use proptest::sample::select;
use proptest::strategy::Strategy;
use proptest::test_runner::TestCaseError;

use crate::BackoffSeries;

/// The units the parser accepts, with their length in nanoseconds.
const UNITS: [(&str, u64); 7] = [
    ("ns", 1),
    ("us", 1_000),
    ("µs", 1_000),
    ("ms", 1_000_000),
    ("s", 1_000_000_000),
    ("m", 60_000_000_000),
    ("h", 3_600_000_000_000),
];

/// Commas and whitespace, single or repeated.
const SEPARATORS: [&str; 8] = [" ", ",", ", ", " , ", "\t", "\n", "  ", ",,"];

/// Tokens that are not durations: no unit, no number, an unknown unit, a sign, also on zero, a
/// malformed or non-ASCII number, and a unit followed by more text.
const BAD_TOKENS: [&str; 15] = [
    "5", "ms", "5xs", "5MS", "-1ms", "-0ms", "+1ms", "1.2.3ms", "1e3ms", "5ms5", "abc", "0x10ms", "1_000ms", "５ms",
    "1µ",
];

/// Fragments that steer an arbitrary string into the parser's branches.
const FRAGMENTS: [&str; 20] = [
    "0",
    "1",
    "9",
    ".",
    "..",
    "...",
    "ns",
    "us",
    "µs",
    "ms",
    "s",
    "m",
    "h",
    " ",
    ",",
    "\t",
    "e",
    "-",
    "x",
    "99999999999999999999999",
];

/// A duration, and the index in [`UNITS`] of the unit to write it in.
#[derive(Debug, Clone, Copy)]
struct Token {
    nanos: u64,
    unit: usize,
}

impl Token {
    /// The text of the duration, and whether it is an integer. The value is an integer when the
    /// unit divides it, and a decimal otherwise. A decimal in minutes or hours would not end, so
    /// it is written in seconds.
    fn render(self) -> (String, bool) {
        let (unit, unit_nanos) = UNITS[self.unit];
        if self.nanos % unit_nanos == 0 {
            return (format!("{}{unit}", self.nanos / unit_nanos), true);
        }

        let (unit, unit_nanos) = if unit_nanos > 1_000_000_000 {
            UNITS[4]
        } else {
            (unit, unit_nanos)
        };
        if self.nanos % unit_nanos == 0 {
            return (format!("{}{unit}", self.nanos / unit_nanos), true);
        }
        let digits = unit_nanos.ilog10() as usize;
        let fraction = format!("{:0digits$}", self.nanos % unit_nanos);
        let text = format!("{}.{}{unit}", self.nanos / unit_nanos, fraction.trim_end_matches('0'));
        (text, false)
    }

    /// Whether the parser may return `parsed` for this token: the exact value for an integer,
    /// and the exact value or 1 ns less for a decimal, because the parser multiplies in `f64` and
    /// truncates.
    fn accepts(self, parsed: Duration) -> bool {
        let exact = Duration::from_nanos(self.nanos);
        parsed == exact || (!self.render().1 && parsed == exact - Duration::from_nanos(1))
    }
}

/// The `..` or `...` that introduces the cap, the separators around it, and the cap.
#[derive(Debug, Clone)]
struct Cap {
    before: &'static str,
    dots: &'static str,
    after: &'static str,
    token: Token,
}

/// A config: a leading separator, the series with the separator after each value, an optional
/// cap, and a trailing separator. The separator after the last value is not used.
#[derive(Debug, Clone)]
struct Config {
    leading: &'static str,
    series: Vec<(Token, &'static str)>,
    cap: Option<Cap>,
    trailing: &'static str,
}

impl Config {
    fn parts(&self) -> Parts {
        Parts {
            leading: self.leading,
            series: self.series.iter().map(|(token, sep)| (token.render().0, *sep)).collect(),
            cap: self
                .cap
                .as_ref()
                .map(|cap| (format!("{}{}{}", cap.before, cap.dots, cap.after), cap.token.render().0)),
            trailing: self.trailing,
        }
    }
}

/// The text of a config in parts that a [`Change`] edits. The cap is the text that introduces
/// it, and its value.
struct Parts {
    leading: &'static str,
    series: Vec<(String, &'static str)>,
    cap: Option<(String, String)>,
    trailing: &'static str,
}

impl Parts {
    fn text(&self) -> String {
        let mut text = String::from(self.leading);
        for (i, (value, sep)) in self.series.iter().enumerate() {
            text.push_str(value);
            if i + 1 < self.series.len() {
                text.push_str(sep);
            }
        }
        if let Some((intro, value)) = &self.cap {
            text.push_str(intro);
            text.push_str(value);
        }
        text.push_str(self.trailing);
        text
    }
}

/// A one-token change that makes a config invalid. A change to the cap adds `..1s` first when
/// the config has none.
#[derive(Debug, Clone)]
enum Change {
    /// Replace the series value at this index, modulo the count, or add one to an empty series.
    BadValue(usize, &'static str),
    /// Replace the cap.
    BadCap(&'static str),
    /// Add a second `..` or `...` and a cap after the first cap.
    SecondDots(&'static str),
    /// Add a second value after the cap.
    SecondCap,
    /// Drop the cap and keep its dots.
    NoCap,
}

impl Change {
    fn apply(&self, parts: &mut Parts) {
        let cap = || (" ..".to_string(), "1s".to_string());
        match *self {
            Change::BadValue(i, bad) => match parts.series.len() {
                0 => parts.series.push((bad.to_string(), " ")),
                n => parts.series[i % n].0 = bad.to_string(),
            },
            Change::BadCap(bad) => parts.cap.get_or_insert_with(cap).1 = bad.to_string(),
            Change::SecondDots(dots) => parts.cap.get_or_insert_with(cap).1.push_str(&format!(" {dots}5ms")),
            Change::SecondCap => parts.cap.get_or_insert_with(cap).1.push_str(" 5ms"),
            Change::NoCap => parts.cap.get_or_insert_with(cap).1.clear(),
        }
    }
}

/// Values below 2^40 ns, about 18 minutes, and whole hours, seconds and microseconds below
/// 2^53 ns. Below 2^40 ns the `f64` product of a decimal is off by far less than 1 ns, and below
/// 2^53 ns the product of an integer is exact.
fn token_strategy() -> impl Strategy<Value = Token> {
    let nanos = prop_oneof![
        4 => 0u64..1 << 40,
        1 => (0u64..2_500).prop_map(|hours| hours * 3_600_000_000_000),
        1 => (0u64..1 << 20).prop_map(|secs| secs * 1_000_000_000),
        1 => (0u64..10_000).prop_map(|micros| micros * 1_000),
    ];
    (nanos, 0..UNITS.len()).prop_map(|(nanos, unit)| Token { nanos, unit })
}

fn separator_strategy() -> impl Strategy<Value = &'static str> {
    select(SEPARATORS.to_vec())
}

/// A separator, or nothing.
fn optional_separator_strategy() -> impl Strategy<Value = &'static str> {
    prop_oneof![select(vec![""]), separator_strategy()]
}

fn config_strategy() -> impl Strategy<Value = Config> {
    let cap = (
        optional_separator_strategy(),
        select(vec!["..", "..."]),
        optional_separator_strategy(),
        token_strategy(),
    )
        .prop_map(|(before, dots, after, token)| Cap {
            before,
            dots,
            after,
            token,
        });
    (
        optional_separator_strategy(),
        vec((token_strategy(), separator_strategy()), 0..=6),
        option::of(cap),
        optional_separator_strategy(),
    )
        .prop_map(|(leading, series, cap, trailing)| Config {
            leading,
            series,
            cap,
            trailing,
        })
}

fn change_strategy() -> impl Strategy<Value = Change> {
    prop_oneof![
        3 => (0usize..8, select(BAD_TOKENS.to_vec())).prop_map(|(i, bad)| Change::BadValue(i, bad)),
        1 => select(BAD_TOKENS.to_vec()).prop_map(Change::BadCap),
        1 => select(vec!["..", "..."]).prop_map(Change::SecondDots),
        1 => select(vec![()]).prop_map(|()| Change::SecondCap),
        1 => select(vec![()]).prop_map(|()| Change::NoCap),
    ]
}

/// Any printable string, or a string of fragments that the parser treats specially.
fn text_strategy() -> impl Strategy<Value = String> {
    prop_oneof![
        "\\PC{0,40}",
        vec(select(FRAGMENTS.to_vec()), 0..24).prop_map(|fragments| fragments.concat()),
    ]
}

proptest! {
    /// Parsing an arbitrary string returns a result, and never panics.
    #[test]
    fn prop_parse_never_panics(text in text_strategy()) {
        let _ = BackoffSeries::parse(&text);
    }

    /// A rendered config parses back to its series and cap. Without a cap, the cap is 1000 ms.
    #[test]
    fn prop_rendered_config_parses_back(config in config_strategy()) {
        let text = config.parts().text();
        let parsed = BackoffSeries::parse(&text).map_err(|e| TestCaseError::fail(format!("{text:?}: {e}")))?;

        prop_assert_eq!(parsed.series().len(), config.series.len(), "{:?}", text);
        for ((token, _), &got) in config.series.iter().zip(parsed.series()) {
            prop_assert!(token.accepts(got), "{:?}: {:?} parses to {:?}", text, token, got);
        }
        match &config.cap {
            Some(cap) => {
                prop_assert!(cap.token.accepts(parsed.max()), "{:?}: cap {:?} parses to {:?}", text, cap.token, parsed.max());
            }
            None => prop_assert_eq!(parsed.max(), Duration::from_millis(1000), "{:?}", text),
        }
    }

    /// A one-token change to a rendered config is rejected.
    #[test]
    fn prop_one_token_change_is_rejected(config in config_strategy(), change in change_strategy()) {
        let mut parts = config.parts();
        change.apply(&mut parts);
        let text = parts.text();
        prop_assert!(BackoffSeries::parse(&text).is_err(), "{:?} parses", text);
    }
}
