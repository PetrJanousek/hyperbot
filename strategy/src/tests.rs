//! Deterministic unit tests for [`RangeMeanReversion`].
//!
//! The strategy is pure logic over candle history, so every test builds a
//! synthetic `Vec<Candle>` and asserts on the emitted [`Signal`].

use super::*;
use chrono::{DateTime, TimeZone, Utc};
use hyperbot_core::{Interval, MarketSnapshot, Position, Ticker};
use rust_decimal_macros::dec;
use std::collections::HashMap;

// --- Synthetic data helpers ------------------------------------------------

fn ts(i: usize) -> DateTime<Utc> {
    // One candle per hour starting from a fixed epoch; ordering is all that
    // matters for the strategy.
    Utc.timestamp_opt(1_700_000_000 + (i as i64) * 3600, 0)
        .single()
        .expect("valid ts")
}

/// Build a candle from a close price. high/low straddle the close by `wick`
/// (default-ish noise) so ATR/RSI/ADX have something to chew on. open == prev
/// close conceptually but we just use close for both open and a symmetric wick.
fn candle_at(i: usize, close: Decimal, wick: Decimal) -> Candle {
    Candle {
        symbol: Symbol::Btc,
        interval: Interval::H1,
        open_time: ts(i),
        open: close,
        high: close + wick,
        low: close - wick,
        close,
        volume: dec!(1),
    }
}

/// Convert a slice of close prices into a candle series with a fixed wick.
fn series_from_closes(closes: &[Decimal], wick: Decimal) -> Vec<Candle> {
    closes
        .iter()
        .enumerate()
        .map(|(i, &c)| candle_at(i, c, wick))
        .collect()
}

/// A clean oscillating range around `mid` with half-amplitude `amp`, `len`
/// candles, period `period`. Stays inside [mid-amp, mid+amp]. Ends `phase`
/// fraction into the cycle so we can land the last close where we want.
fn ranging_series(mid: Decimal, amp: Decimal, len: usize, period: usize) -> Vec<Decimal> {
    // Triangle wave (no floats): walk up `amp` then down `amp` repeatedly.
    let step = amp / Decimal::from(period / 2).max(Decimal::ONE);
    let mut out = Vec::with_capacity(len);
    let mut v = mid;
    let mut going_up = true;
    let half = (period / 2).max(1);
    let mut cnt = 0usize;
    for _ in 0..len {
        out.push(v);
        if going_up {
            v += step;
        } else {
            v -= step;
        }
        cnt += 1;
        if cnt >= half {
            cnt = 0;
            going_up = !going_up;
        }
    }
    out
}

fn ctx_with(symbol: Symbol, candles: Vec<Candle>, position: Option<Position>) -> StrategyContext {
    let mut candle_map = HashMap::new();
    let last_close = candles.last().map(|c| c.close).unwrap_or(dec!(0));
    candle_map.insert(symbol, candles);

    let mut snapshots = HashMap::new();
    snapshots.insert(
        symbol,
        MarketSnapshot {
            ticker: Ticker {
                symbol,
                bid: last_close,
                ask: last_close,
                mid: last_close,
                funding_rate: dec!(0),
                ts: ts(0),
            },
            last_candle: None,
        },
    );

    let mut positions = HashMap::new();
    if let Some(p) = position {
        positions.insert(symbol, p);
    }

    StrategyContext {
        snapshots,
        candles: candle_map,
        positions,
    }
}

/// Override the snapshot mid for a context (simulates intraday price away from
/// last close).
fn set_mid(ctx: &mut StrategyContext, symbol: Symbol, mid: Decimal) {
    if let Some(s) = ctx.snapshots.get_mut(&symbol) {
        s.ticker.bid = mid;
        s.ticker.ask = mid;
        s.ticker.mid = mid;
    }
}

fn long_position(entry: Decimal) -> Position {
    Position {
        symbol: Symbol::Btc,
        side: Side::Long,
        size: dec!(1),
        entry_price: entry,
        unrealized_pnl: dec!(0),
        leverage: dec!(1),
    }
}

async fn run(strat: &mut RangeMeanReversion, ctx: &StrategyContext) -> Vec<SymbolSignal> {
    strat.on_tick(ctx).await.expect("on_tick ok")
}

fn signal_for(out: &[SymbolSignal], symbol: Symbol) -> Signal {
    out.iter()
        .find(|s| s.symbol == symbol)
        .map(|s| s.signal.clone())
        .unwrap_or(Signal::Hold)
}

// --- Tests -----------------------------------------------------------------

#[tokio::test]
async fn holds_when_insufficient_data() {
    let mut strat = RangeMeanReversion::default();
    // Far fewer candles than min_candles().
    let closes = vec![dec!(100); 5];
    let candles = series_from_closes(&closes, dec!(1));
    let ctx = ctx_with(Symbol::Btc, candles, None);

    let out = run(&mut strat, &ctx).await;
    // No actionable signals at all.
    assert!(out.is_empty(), "expected no signals, got {out:?}");
    assert_eq!(signal_for(&out, Symbol::Btc), Signal::Hold);
}

#[tokio::test]
async fn enters_long_at_lower_band_in_clean_range() {
    let mut strat = RangeMeanReversion::default();

    // Build a long, clean oscillating range so ADX stays low and SMA slope ~0.
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    // Force the final price hard below the lower band to trigger oversold:
    // push the last several closes down sharply but briefly (a dip), keeping
    // the long-run mean near 100. A single deep last close drives RSI down and
    // price below the lower Bollinger band.
    let n = closes.len();
    closes[n - 1] = dec!(88);
    let candles = series_from_closes(&closes, dec!(1));
    let mut ctx = ctx_with(Symbol::Btc, candles, None);
    set_mid(&mut ctx, Symbol::Btc, dec!(88));

    let out = run(&mut strat, &ctx).await;
    let sig = signal_for(&out, Symbol::Btc);

    match sig {
        Signal::Enter {
            side,
            stop_price,
            reason,
        } => {
            assert_eq!(side, Side::Long, "must be a long entry");
            assert!(
                stop_price < dec!(88),
                "stop {stop_price} must be strictly below price 88; reason: {reason}"
            );
            assert!(stop_price > dec!(0), "stop must be positive: {stop_price}");
        }
        other => panic!("expected Enter Long, got {other:?}"),
    }
}

#[tokio::test]
async fn holds_during_strong_uptrend() {
    let mut strat = RangeMeanReversion::default();

    // Relentless uptrend: each close steps up. ADX should be high and slope
    // steep → regime filter must suppress any entry.
    let mut closes = Vec::new();
    let mut v = dec!(100);
    for _ in 0..80 {
        closes.push(v);
        v += dec!(2);
    }
    let candles = series_from_closes(&closes, dec!(1));
    let ctx = ctx_with(Symbol::Btc, candles, None);

    let out = run(&mut strat, &ctx).await;
    assert_eq!(
        signal_for(&out, Symbol::Btc),
        Signal::Hold,
        "must not trade into a strong uptrend"
    );
}

#[tokio::test]
async fn holds_during_strong_downtrend_no_falling_knife() {
    let mut strat = RangeMeanReversion::default();

    // Relentless downtrend: price keeps making new lows (always below the lower
    // band, RSI very low). A naive mean-reverter would buy every candle; the
    // regime filter MUST keep us out (no catching the falling knife).
    let mut closes = Vec::new();
    let mut v = dec!(300);
    for _ in 0..80 {
        closes.push(v);
        v -= dec!(2);
    }
    let candles = series_from_closes(&closes, dec!(1));
    let mut ctx = ctx_with(Symbol::Btc, candles, None);
    let last = *closes.last().unwrap();
    set_mid(&mut ctx, Symbol::Btc, last);

    let out = run(&mut strat, &ctx).await;
    assert_eq!(
        signal_for(&out, Symbol::Btc),
        Signal::Hold,
        "must NOT catch a falling knife"
    );
}

#[tokio::test]
async fn exits_long_when_price_reverts_to_mean() {
    let mut strat = RangeMeanReversion::default();

    // Clean range with the last close back near/above the mean while we hold a
    // long entered lower. Mean ~100; put last close at 102 (>= mean) to trigger
    // the take-profit exit.
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(104);
    let candles = series_from_closes(&closes, dec!(1));
    let mut ctx = ctx_with(Symbol::Btc, candles, Some(long_position(dec!(90))));
    set_mid(&mut ctx, Symbol::Btc, dec!(104));

    let out = run(&mut strat, &ctx).await;
    let sig = signal_for(&out, Symbol::Btc);
    match sig {
        Signal::Exit { .. } => {}
        other => panic!("expected Exit on mean reversion, got {other:?}"),
    }
}

#[tokio::test]
async fn exits_long_on_max_holding_period() {
    // Configure a tiny holding window and verify the time-based exit fires even
    // though price has NOT reverted to the mean.
    let params = RangeMeanReversionParams {
        max_holding_ticks: 3,
        ..Default::default()
    };
    let mut strat = RangeMeanReversion::new(params);

    // Range where the last price is BELOW the mean (no TP, no regime break).
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(96); // below mean ~100, inside bands
    let candles = series_from_closes(&closes, dec!(1));
    let ctx = ctx_with(Symbol::Btc, candles, Some(long_position(dec!(97))));

    // First two ticks: still within holding window → Hold (no actionable exit).
    let _ = run(&mut strat, &ctx).await;
    let _ = run(&mut strat, &ctx).await;
    // Third tick: held_ticks reaches 3 → time exit.
    let out = run(&mut strat, &ctx).await;
    match signal_for(&out, Symbol::Btc) {
        Signal::Exit { reason } => assert!(
            reason.contains("max holding"),
            "expected max-holding reason, got {reason:?}"
        ),
        other => panic!("expected time-based Exit, got {other:?}"),
    }
}

#[tokio::test]
async fn shorts_disabled_by_default_at_upper_band() {
    let mut strat = RangeMeanReversion::default();

    // Range with last close well ABOVE the upper band + high RSI. With shorts
    // off (default), this must NOT produce a short entry.
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(112);
    let candles = series_from_closes(&closes, dec!(1));
    let mut ctx = ctx_with(Symbol::Btc, candles, None);
    set_mid(&mut ctx, Symbol::Btc, dec!(112));

    let out = run(&mut strat, &ctx).await;
    // Either Hold or, at most, not a Short.
    match signal_for(&out, Symbol::Btc) {
        Signal::Enter { side, .. } => {
            assert_ne!(side, Side::Short, "shorts must be disabled by default")
        }
        _ => {}
    }
}

#[tokio::test]
async fn shorts_enabled_enters_short_at_upper_band() {
    let params = RangeMeanReversionParams {
        allow_shorts: true,
        ..Default::default()
    };
    let mut strat = RangeMeanReversion::new(params);

    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(112);
    let candles = series_from_closes(&closes, dec!(1));
    let mut ctx = ctx_with(Symbol::Btc, candles, None);
    set_mid(&mut ctx, Symbol::Btc, dec!(112));

    let out = run(&mut strat, &ctx).await;
    match signal_for(&out, Symbol::Btc) {
        Signal::Enter {
            side, stop_price, ..
        } => {
            assert_eq!(side, Side::Short);
            assert!(
                stop_price > dec!(112),
                "short stop {stop_price} must be strictly above price 112"
            );
        }
        other => panic!("expected Enter Short with shorts enabled, got {other:?}"),
    }
}

// --- Indicator-level sanity checks -----------------------------------------

#[test]
fn sma_and_stddev_are_correct() {
    let v = vec![dec!(2), dec!(4), dec!(6), dec!(8), dec!(10)];
    let m = sma(&v, 5).unwrap();
    assert_eq!(m, dec!(6));
    let sd = stddev(&v, 5, m).unwrap();
    // population stddev of 2,4,6,8,10 = sqrt(8) ~= 2.8284
    assert!(
        (sd - dec!(2.8284271)).abs() < dec!(0.001),
        "stddev was {sd}"
    );
}

#[test]
fn rsi_is_100_on_pure_uptrend_and_low_on_downtrend() {
    let up: Vec<Decimal> = (0..30).map(|i| Decimal::from(100 + i * 2)).collect();
    let r_up = rsi(&up, 14);
    assert_eq!(r_up, dec!(100), "pure uptrend RSI should be 100");

    let down: Vec<Decimal> = (0..30).map(|i| Decimal::from(200 - i * 2)).collect();
    let r_down = rsi(&down, 14);
    assert!(
        r_down < dec!(10),
        "pure downtrend RSI should be near 0, got {r_down}"
    );
}

#[test]
fn adx_high_on_trend_low_on_range() {
    // Strong trend.
    let trend = series_from_closes(
        &(0..60)
            .map(|i| Decimal::from(100 + i * 2))
            .collect::<Vec<_>>(),
        dec!(1),
    );
    let adx_trend = adx(&trend, 14);
    assert!(
        adx_trend >= dec!(25),
        "trend ADX should be >= 25, got {adx_trend}"
    );

    // Tight range.
    let range = series_from_closes(&ranging_series(dec!(100), dec!(3), 60, 10), dec!(1));
    let adx_range = adx(&range, 14);
    assert!(
        adx_range < dec!(25),
        "range ADX should be < 25, got {adx_range}"
    );
}
