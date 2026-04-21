# backoff-series

Backoff iterator from an anchor series with closed-form extrapolation.

`BackoffSeries` takes an explicit series of retry delays plus a max cap, and
produces an infinite iterator of `Duration`s: it yields the series verbatim,
then extends it with a closed-form tail fitted from the last anchor points —
exponential `k · aˣ + t` by default, linear `k · x + t` when the tail is flat,
linear, or otherwise degenerate — clamped to the max cap.

## Usage

```rust
use std::time::Duration;

use backoff_series::BackoffSeries;

// Two anchors imply doubling, capped at 5 s.
let policy = BackoffSeries::parse("100ms 200ms ...5s").unwrap();

let delays: Vec<Duration> = policy.build().take(8).collect();
// 100 ms, 200 ms, 400 ms, 800 ms, 1.6 s, 3.2 s, 5 s, 5 s
```

### Config string format

- Series values: durations separated by `,` and/or whitespace
  (e.g. `"1ms, 2ms 3ms"`).
- Max cap: optional `..` or `...` before the final value
  (e.g. `"1ms 2ms ...5s"`). Defaults to `1000ms` when omitted.
- Duration units: `ns`, `us` (or `µs`), `ms`, `s`, `m`, `h`; the numeric
  part accepts decimals like `1.5ms`.

For programmatic construction use
[`BackoffSeries::new`](https://docs.rs/backoff-series/latest/backoff_series/struct.BackoffSeries.html#method.new)
instead.

## Fitting rules

Given an explicit series, the tail is derived as:

- **Empty series** `[]` → doubles from 1 ms: `1ms, 2ms, 4ms, 8ms, …`.
- **Single anchor** `[200ms]` → doubles from the anchor: `200ms, 400ms, 800ms,
  …`.
- **Two anchors** `[100ms, 200ms]` → fit `k · aˣ` through both (here `a = 2`):
  `100ms, 200ms, 400ms, 800ms, …`. If the first value is zero (e.g. `[0ms,
  500ms]`), fall back to a line.
- **Three or more anchors** `[100ms, 200ms, 400ms]` → fit the 3-parameter
  exponential through the **last three** points. Fall back to a line through
  the last two when the tail is flat (`[1ms, 500ms, 500ms]` → stays at 500 ms),
  linear (`[1ms, 2ms, 3ms]` → continues `4ms, 5ms, …`), or otherwise
  degenerate.

All extrapolated values are clamped to `max`.

## License

Licensed under the Apache License, Version 2.0. See [LICENSE](LICENSE).
