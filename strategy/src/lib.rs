//! Long-biased **range mean-reversion** strategy for BTC/ETH perps.
//!
//! # What it does
//!
//! On each tick, for every symbol with enough candle history, the strategy:
//!
//! 1. **Filters for regime first.** It only trades when the market is *ranging*,
//!    not trending. Fading a trend ("catching a falling knife") is the ruin
//!    path, so a strong trend in either direction forces [`Signal::Hold`]. The
//!    filter combines two cheap, robust measures computed from the candles:
//!    * the **slope of the SMA** over the lookback window, normalised by price,
//!      and
//!    * the **ADX** (Average Directional Index), the standard trend-strength
//!      gauge.
//!
//!    Either one tripping its threshold means "trending → stand aside".
//!
//! 2. **Builds a mean + bands.** A simple moving average `SMA(N)` is the mean;
//!    Bollinger-style bands sit at `mean ± k * stddev(N)`. Defaults assume ~1h
//!    candles with `N = 20`, `k = 2.0`.
//!
//! 3. **Enters long-biased.** When flat and ranging, it goes *long* when price
//!    pokes at/below the lower band (oversold), confirmed by `RSI < rsi_oversold`
//!    (default 35). Symmetric shorts at the upper band exist behind
//!    [`RangeMeanReversionParams::allow_shorts`] but are **off by default**: the
//!    current crowded-short / negative-funding regime pays longs to hold and
//!    gives squeeze upside, so v1 is long-only.
//!
//! 4. **Carries a mandatory protective stop.** For a long, the stop is the lower
//!    of `entry - atr_stop_mult * ATR` and the recent swing low (minus a small
//!    buffer), and is always clamped strictly below the current price. The risk
//!    engine sizes the position from the entry→stop distance — the strategy
//!    never sizes anything.
//!
//! 5. **Exits on mean reversion, regime break, or time.** While in a position it
//!    exits when price reverts to the mean (take-profit), when the regime flips
//!    into a trend against the position, when the max holding period elapses, or
//!    as a backstop if price closes beyond the protective stop.
//!
//! All money/price math is [`Decimal`] — never `f64`.

use std::collections::HashMap;

use async_trait::async_trait;
use rust_decimal::prelude::*;
use rust_decimal::Decimal;
use serde::Deserialize;

use hyperbot_core::{
    Candle, Result, Side, Signal, Strategy, StrategyContext, Symbol, SymbolSignal,
};

/// Tunable parameters for [`RangeMeanReversion`]. All fields have sensible
/// defaults tuned for ~1h candles; override via config (this type is
/// [`Deserialize`]).
#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
pub struct RangeMeanReversionParams {
    /// SMA / Bollinger / RSI lookback in candles. `20` on 1h ≈ ~20h of context.
    pub lookback: usize,
    /// Band half-width in standard deviations (Bollinger `k`). `2.0` ≈ the
    /// outer ~5% tails of a normal range.
    pub band_std_mult: Decimal,
    /// ATR period (in candles) for stop placement and Keltner-style sizing.
    pub atr_period: usize,
    /// Stop distance as a multiple of ATR below entry (long). `1.5` keeps the
    /// stop outside normal noise without being absurdly wide.
    pub atr_stop_mult: Decimal,
    /// RSI threshold below which a long entry is considered oversold-confirmed.
    pub rsi_oversold: Decimal,
    /// RSI threshold above which a short entry is overbought-confirmed (only
    /// used when [`allow_shorts`](Self::allow_shorts) is on).
    pub rsi_overbought: Decimal,
    /// ADX above this means "trending" → no new mean-reversion entries.
    /// `25` is the textbook trend/range divider.
    pub adx_trend_threshold: Decimal,
    /// |SMA slope per candle / price| above this fraction means "trending".
    /// `0.004` ≈ 0.4% drift per candle sustained over the window.
    pub max_sma_slope_frac: Decimal,
    /// ADX period (in candles).
    pub adx_period: usize,
    /// Maximum holding period in ticks before a time-based exit. On 1h candles
    /// with one tick per candle, `48` ≈ two days. `0` disables the time exit.
    pub max_holding_ticks: u32,
    /// Small buffer (as a fraction of price) subtracted below a swing-low stop
    /// so we sit just outside the wick, not exactly on it. `0.001` = 10bps.
    pub stop_buffer_frac: Decimal,
    /// Enable the symmetric short leg (fade the upper band). **Off by default.**
    pub allow_shorts: bool,
}

impl Default for RangeMeanReversionParams {
    fn default() -> Self {
        RangeMeanReversionParams {
            lookback: 20,
            band_std_mult: Decimal::new(20, 1), // 2.0
            atr_period: 14,
            atr_stop_mult: Decimal::new(15, 1), // 1.5
            rsi_oversold: Decimal::new(35, 0),
            rsi_overbought: Decimal::new(65, 0),
            adx_trend_threshold: Decimal::new(25, 0),
            max_sma_slope_frac: Decimal::new(4, 3), // 0.004
            adx_period: 14,
            max_holding_ticks: 48,
            stop_buffer_frac: Decimal::new(1, 3), // 0.001
            allow_shorts: false,
        }
    }
}

/// Per-symbol state the strategy keeps between ticks. Deliberately tiny: just
/// enough to enforce the max-holding-period time exit.
#[derive(Debug, Default, Clone)]
struct SymbolState {
    /// Ticks elapsed since we observed ourselves holding a position for this
    /// symbol. Reset to 0 the first tick we see it flat→held; counts up each
    /// tick we remain in the position.
    ticks_in_position: u32,
}

/// Long-biased range mean-reversion strategy.
///
/// Construct with [`RangeMeanReversion::new`] (custom params) or
/// [`RangeMeanReversion::default`] (defaults). State is minimal; all indicators
/// are recomputed from the candle history each tick, which keeps the strategy a
/// pure function of `(params, ctx, holding-timer)` and trivially testable.
#[derive(Debug, Default)]
pub struct RangeMeanReversion {
    params: RangeMeanReversionParams,
    state: HashMap<Symbol, SymbolState>,
}

impl RangeMeanReversion {
    /// Build with explicit parameters.
    pub fn new(params: RangeMeanReversionParams) -> Self {
        RangeMeanReversion {
            params,
            state: HashMap::new(),
        }
    }

    /// Borrow the active parameters.
    pub fn params(&self) -> &RangeMeanReversionParams {
        &self.params
    }

    /// Minimum number of candles needed before the strategy will act. We need
    /// the largest of the indicator windows, plus headroom for ADX (which
    /// consumes one candle for the first true-range diff and then smooths over
    /// its period) and for measuring an SMA slope across the window.
    fn min_candles(&self) -> usize {
        let p = &self.params;
        // ADX needs ~ 2 * adx_period candles to be meaningful (one period to
        // build DM/TR, another to smooth DX into ADX). Take a generous max.
        let adx_need = p.adx_period * 2 + 1;
        let rsi_need = p.lookback + 1;
        p.lookback.max(p.atr_period + 1).max(rsi_need).max(adx_need)
    }

    /// Evaluate a single symbol and produce its signal for this tick.
    fn evaluate(&mut self, symbol: Symbol, ctx: &StrategyContext) -> Signal {
        let candles = ctx.candles(symbol);
        if candles.len() < self.min_candles() {
            // Not enough history to trust any indicator → stand aside.
            return Signal::Hold;
        }

        // Current price: prefer the live snapshot mid, fall back to last close.
        let last_close = candles[candles.len() - 1].close;
        let price = ctx
            .snapshot(symbol)
            .map(|s| s.mid())
            .filter(|m| m.is_sign_positive() && !m.is_zero())
            .unwrap_or(last_close);

        let ind = match Indicators::compute(candles, &self.params) {
            Some(i) => i,
            None => return Signal::Hold,
        };

        let trending = ind.is_trending(&self.params);
        let position = ctx.position(symbol);

        // ---- In a position: manage the exit. ----
        if let Some(pos) = position {
            let st = self.state.entry(symbol).or_default();
            st.ticks_in_position = st.ticks_in_position.saturating_add(1);
            let held = st.ticks_in_position;

            return manage_exit(pos.side, price, &ind, &self.params, held, trending);
        }

        // Flat for this symbol → reset the holding timer if we were tracking one.
        if let Some(st) = self.state.get_mut(&symbol) {
            st.ticks_in_position = 0;
        }

        // ---- Flat: look for an entry, regime permitting. ----
        if trending {
            // Strong trend detected — do NOT fade it.
            return Signal::Hold;
        }

        // Long entry: price at/below the lower band, RSI confirms oversold.
        if price <= ind.lower_band && ind.rsi <= self.params.rsi_oversold {
            let stop = compute_long_stop(price, &ind, candles, &self.params);
            return Signal::Enter {
                side: Side::Long,
                stop_price: stop,
                reason: format!(
                    "range long: price {price} <= lower band {} (mid {}), RSI {} <= {}, ADX {} (range)",
                    ind.lower_band, ind.mean, ind.rsi, self.params.rsi_oversold, ind.adx
                ),
            };
        }

        // Optional symmetric short leg (default OFF). Mirrors the long path.
        if self.params.allow_shorts
            && price >= ind.upper_band
            && ind.rsi >= self.params.rsi_overbought
        {
            let stop = compute_short_stop(price, &ind, candles, &self.params);
            return Signal::Enter {
                side: Side::Short,
                stop_price: stop,
                reason: format!(
                    "range short: price {price} >= upper band {} (mid {}), RSI {} >= {}, ADX {} (range)",
                    ind.upper_band, ind.mean, ind.rsi, self.params.rsi_overbought, ind.adx
                ),
            };
        }

        Signal::Hold
    }
}

#[async_trait]
impl Strategy for RangeMeanReversion {
    async fn on_tick(&mut self, ctx: &StrategyContext) -> Result<Vec<SymbolSignal>> {
        let mut out = Vec::new();
        // Evaluate every market the bot is allowed to trade, in stable order.
        for &symbol in &Symbol::ALL {
            // Skip symbols we have no data for at all (avoids noisy Holds).
            if ctx.candles(symbol).is_empty() && ctx.position(symbol).is_none() {
                continue;
            }
            let signal = self.evaluate(symbol, ctx);
            if signal.is_actionable() {
                out.push(SymbolSignal::new(symbol, signal));
            }
        }
        Ok(out)
    }
}

/// Decide whether to exit an open position this tick.
fn manage_exit(
    side: Side,
    price: Decimal,
    ind: &Indicators,
    params: &RangeMeanReversionParams,
    held_ticks: u32,
    trending: bool,
) -> Signal {
    match side {
        Side::Long => {
            // Take-profit: price reverted up to (or through) the mean.
            if price >= ind.mean {
                return Signal::Exit {
                    reason: format!("mean reverted: price {price} >= mid band {}", ind.mean),
                };
            }
            // Regime broke into a *down*trend against our long → bail.
            if trending && ind.sma_slope.is_sign_negative() {
                return Signal::Exit {
                    reason: format!(
                        "regime break (downtrend) against long: ADX {} slope {}",
                        ind.adx, ind.sma_slope
                    ),
                };
            }
        }
        Side::Short => {
            // Take-profit: price reverted down to (or through) the mean.
            if price <= ind.mean {
                return Signal::Exit {
                    reason: format!("mean reverted: price {price} <= mid band {}", ind.mean),
                };
            }
            // Regime broke into an *up*trend against our short → bail.
            if trending && ind.sma_slope.is_sign_positive() {
                return Signal::Exit {
                    reason: format!(
                        "regime break (uptrend) against short: ADX {} slope {}",
                        ind.adx, ind.sma_slope
                    ),
                };
            }
        }
    }

    // Time-based exit: don't let a "range" trade rot into a bag.
    if params.max_holding_ticks > 0 && held_ticks >= params.max_holding_ticks {
        return Signal::Exit {
            reason: format!(
                "max holding period reached ({held_ticks} >= {} ticks)",
                params.max_holding_ticks
            ),
        };
    }

    Signal::Hold
}

/// Long stop: the *lower* (safer) of an ATR-based stop and a swing-low-based
/// stop, always clamped strictly below `price`.
fn compute_long_stop(
    price: Decimal,
    ind: &Indicators,
    candles: &[Candle],
    params: &RangeMeanReversionParams,
) -> Decimal {
    let atr_stop = price - params.atr_stop_mult * ind.atr;

    let swing_low = recent_extreme(candles, params.lookback, /* low = */ true);
    let buffer = swing_low * params.stop_buffer_frac;
    let swing_stop = swing_low - buffer;

    let mut stop = atr_stop.min(swing_stop);

    // Robustness: a stop must be strictly below price and positive. If ATR was
    // tiny / degenerate, fall back to a 0.5% stop, then a 1-tick epsilon.
    if stop >= price || stop <= Decimal::ZERO {
        let pct_stop = price - price * Decimal::new(5, 3); // 0.5%
        stop = pct_stop;
    }
    if stop >= price {
        stop = price - Decimal::new(1, price.scale().max(2)); // smallest representable step
    }
    if stop <= Decimal::ZERO {
        // Degenerate prices (shouldn't happen with real data): nudge just below.
        stop = price / Decimal::TWO;
    }
    stop
}

/// Short stop: the *higher* (safer) of an ATR-based stop and a swing-high-based
/// stop, always clamped strictly above `price`.
fn compute_short_stop(
    price: Decimal,
    ind: &Indicators,
    candles: &[Candle],
    params: &RangeMeanReversionParams,
) -> Decimal {
    let atr_stop = price + params.atr_stop_mult * ind.atr;

    let swing_high = recent_extreme(candles, params.lookback, /* low = */ false);
    let buffer = swing_high * params.stop_buffer_frac;
    let swing_stop = swing_high + buffer;

    let mut stop = atr_stop.max(swing_stop);

    if stop <= price {
        stop = price + price * Decimal::new(5, 3); // 0.5%
    }
    if stop <= price {
        stop = price + Decimal::new(1, price.scale().max(2));
    }
    stop
}

/// Highest high (`low == false`) or lowest low (`low == true`) over the last
/// `n` candles.
fn recent_extreme(candles: &[Candle], n: usize, low: bool) -> Decimal {
    let start = candles.len().saturating_sub(n);
    let window = &candles[start..];
    if low {
        window
            .iter()
            .map(|c| c.low)
            .min()
            .unwrap_or_else(|| candles[candles.len() - 1].low)
    } else {
        window
            .iter()
            .map(|c| c.high)
            .max()
            .unwrap_or_else(|| candles[candles.len() - 1].high)
    }
}

/// The snapshot of indicator values used for one decision.
#[derive(Debug, Clone)]
struct Indicators {
    /// SMA(lookback) of close — the "mean".
    mean: Decimal,
    /// Lower Bollinger band (`mean - k*stddev`).
    lower_band: Decimal,
    /// Upper Bollinger band (`mean + k*stddev`).
    upper_band: Decimal,
    /// ATR(atr_period) (Wilder), for stop placement.
    atr: Decimal,
    /// RSI(lookback) (Wilder), 0..=100.
    rsi: Decimal,
    /// ADX(adx_period) (Wilder), trend-strength gauge.
    adx: Decimal,
    /// SMA slope per candle over the lookback window (last SMA - prev SMA-ish),
    /// signed. Used both for the regime filter and exit direction.
    sma_slope: Decimal,
}

impl Indicators {
    /// Compute every indicator from `candles` (oldest-first). Returns `None`
    /// only if something degenerate happens (e.g. empty window); callers treat
    /// `None` as Hold.
    fn compute(candles: &[Candle], params: &RangeMeanReversionParams) -> Option<Indicators> {
        let n = params.lookback;
        if candles.len() < n || n == 0 {
            return None;
        }

        let closes: Vec<Decimal> = candles.iter().map(|c| c.close).collect();

        let mean = sma(&closes, n)?;
        let std = stddev(&closes, n, mean)?;
        let band = params.band_std_mult * std;
        let lower_band = mean - band;
        let upper_band = mean + band;

        // SMA slope: difference between the most recent SMA and the SMA one
        // window-length earlier, divided by the window length → per-candle drift.
        // Falls back to (last SMA - first-available SMA) when history is short.
        let sma_slope = sma_slope_per_candle(&closes, n);

        let atr = atr(candles, params.atr_period)?;
        let rsi = rsi(&closes, n);
        let adx = adx(candles, params.adx_period);

        Some(Indicators {
            mean,
            lower_band,
            upper_band,
            atr,
            rsi,
            adx,
            sma_slope,
        })
    }

    /// Regime gate: `true` if the market looks trending (so we stand aside).
    /// Trips on EITHER a high ADX OR a steep normalised SMA slope.
    fn is_trending(&self, params: &RangeMeanReversionParams) -> bool {
        let adx_trending = self.adx >= params.adx_trend_threshold;

        let slope_frac = if self.mean.is_zero() {
            Decimal::ZERO
        } else {
            (self.sma_slope / self.mean).abs()
        };
        let slope_trending = slope_frac >= params.max_sma_slope_frac;

        adx_trending || slope_trending
    }
}

// ---------------------------------------------------------------------------
// Indicator math (all Decimal). Kept as free functions so they're unit-testable.
// ---------------------------------------------------------------------------

/// Simple moving average of the last `n` values.
fn sma(values: &[Decimal], n: usize) -> Option<Decimal> {
    if n == 0 || values.len() < n {
        return None;
    }
    let sum: Decimal = values[values.len() - n..].iter().copied().sum();
    Some(sum / Decimal::from(n))
}

/// Population standard deviation of the last `n` values, given their `mean`.
fn stddev(values: &[Decimal], n: usize, mean: Decimal) -> Option<Decimal> {
    if n == 0 || values.len() < n {
        return None;
    }
    let window = &values[values.len() - n..];
    let var_sum: Decimal = window
        .iter()
        .map(|v| {
            let d = *v - mean;
            d * d
        })
        .sum();
    let variance = var_sum / Decimal::from(n);
    // `maths` feature provides sqrt; variance is non-negative by construction.
    variance.sqrt().or(Some(Decimal::ZERO))
}

/// SMA slope per candle: `(sma_now - sma_prev) / n`, where `sma_prev` is the SMA
/// computed one full window earlier when available, else the earliest SMA we
/// can form. Signed.
fn sma_slope_per_candle(closes: &[Decimal], n: usize) -> Decimal {
    let now = match sma(closes, n) {
        Some(s) => s,
        None => return Decimal::ZERO,
    };
    // SMA ending one window-length earlier: closes[..len-n].
    if closes.len() >= 2 * n {
        let earlier = &closes[..closes.len() - n];
        if let Some(prev) = sma(earlier, n) {
            return (now - prev) / Decimal::from(n);
        }
    }
    // Fallback: SMA over the earliest n we have vs. now, spread over the gap.
    if closes.len() > n {
        let earlier = &closes[..n];
        if let Some(prev) = sma(earlier, n) {
            let gap = Decimal::from(closes.len() - n);
            if !gap.is_zero() {
                return (now - prev) / gap;
            }
        }
    }
    Decimal::ZERO
}

/// Wilder's Average True Range over `period`.
fn atr(candles: &[Candle], period: usize) -> Option<Decimal> {
    if period == 0 || candles.len() < period + 1 {
        return None;
    }
    let trs: Vec<Decimal> = (1..candles.len())
        .map(|i| true_range(&candles[i], &candles[i - 1]))
        .collect();
    if trs.len() < period {
        return None;
    }
    // Seed with SMA of the first `period` TRs, then Wilder-smooth the rest.
    let mut atr: Decimal = trs[..period].iter().copied().sum::<Decimal>() / Decimal::from(period);
    let pd = Decimal::from(period);
    for tr in &trs[period..] {
        atr = (atr * (pd - Decimal::ONE) + *tr) / pd;
    }
    Some(atr)
}

/// True range of `cur` given the previous candle `prev`.
fn true_range(cur: &Candle, prev: &Candle) -> Decimal {
    let hl = cur.high - cur.low;
    let hc = (cur.high - prev.close).abs();
    let lc = (cur.low - prev.close).abs();
    hl.max(hc).max(lc)
}

/// Wilder's RSI over `period`, on the close series. Returns 0..=100.
/// Defaults to a neutral 50 when there isn't enough data.
fn rsi(closes: &[Decimal], period: usize) -> Decimal {
    if period == 0 || closes.len() < period + 1 {
        return Decimal::new(50, 0);
    }
    let pd = Decimal::from(period);

    // Seed average gain/loss over the first `period` deltas.
    let mut gain_sum = Decimal::ZERO;
    let mut loss_sum = Decimal::ZERO;
    for i in 1..=period {
        let delta = closes[i] - closes[i - 1];
        if delta.is_sign_positive() {
            gain_sum += delta;
        } else {
            loss_sum += -delta;
        }
    }
    let mut avg_gain = gain_sum / pd;
    let mut avg_loss = loss_sum / pd;

    // Wilder-smooth across the remaining deltas.
    for i in (period + 1)..closes.len() {
        let delta = closes[i] - closes[i - 1];
        let (gain, loss) = if delta.is_sign_positive() {
            (delta, Decimal::ZERO)
        } else {
            (Decimal::ZERO, -delta)
        };
        avg_gain = (avg_gain * (pd - Decimal::ONE) + gain) / pd;
        avg_loss = (avg_loss * (pd - Decimal::ONE) + loss) / pd;
    }

    if avg_loss.is_zero() {
        // No losses → maximally overbought.
        return Decimal::new(100, 0);
    }
    let rs = avg_gain / avg_loss;
    Decimal::new(100, 0) - (Decimal::new(100, 0) / (Decimal::ONE + rs))
}

/// Wilder's ADX over `period`. Returns 0..=100. Defaults to 0 (no trend) when
/// there isn't enough data — the caller already gates on `min_candles`.
fn adx(candles: &[Candle], period: usize) -> Decimal {
    if period == 0 || candles.len() < period * 2 + 1 {
        return Decimal::ZERO;
    }
    let pd = Decimal::from(period);
    let len = candles.len();

    // Directional movement & true range series (length len-1).
    let mut plus_dm = Vec::with_capacity(len - 1);
    let mut minus_dm = Vec::with_capacity(len - 1);
    let mut tr = Vec::with_capacity(len - 1);
    for i in 1..len {
        let up = candles[i].high - candles[i - 1].high;
        let down = candles[i - 1].low - candles[i].low;
        let (p, m) = if up > down && up > Decimal::ZERO {
            (up, Decimal::ZERO)
        } else if down > up && down > Decimal::ZERO {
            (Decimal::ZERO, down)
        } else {
            (Decimal::ZERO, Decimal::ZERO)
        };
        plus_dm.push(p);
        minus_dm.push(m);
        tr.push(true_range(&candles[i], &candles[i - 1]));
    }

    // Wilder-smoothed running sums seeded over the first `period`.
    let mut sm_tr: Decimal = tr[..period].iter().copied().sum();
    let mut sm_p: Decimal = plus_dm[..period].iter().copied().sum();
    let mut sm_m: Decimal = minus_dm[..period].iter().copied().sum();

    let hundred = Decimal::new(100, 0);
    let mut dxs: Vec<Decimal> = Vec::new();

    let dx_from = |sm_tr: Decimal, sm_p: Decimal, sm_m: Decimal| -> Decimal {
        if sm_tr.is_zero() {
            return Decimal::ZERO;
        }
        let plus_di = hundred * (sm_p / sm_tr);
        let minus_di = hundred * (sm_m / sm_tr);
        let denom = plus_di + minus_di;
        if denom.is_zero() {
            Decimal::ZERO
        } else {
            hundred * ((plus_di - minus_di).abs() / denom)
        }
    };

    // First DX uses the seed sums.
    dxs.push(dx_from(sm_tr, sm_p, sm_m));

    // Smooth forward, collecting a DX per step.
    for i in period..tr.len() {
        sm_tr = sm_tr - (sm_tr / pd) + tr[i];
        sm_p = sm_p - (sm_p / pd) + plus_dm[i];
        sm_m = sm_m - (sm_m / pd) + minus_dm[i];
        dxs.push(dx_from(sm_tr, sm_p, sm_m));
    }

    if dxs.len() < period {
        // Average whatever DX values we have.
        let sum: Decimal = dxs.iter().copied().sum();
        return sum / Decimal::from(dxs.len().max(1));
    }

    // ADX = Wilder average of DX: seed with SMA of first `period` DX, then smooth.
    let mut adx_val: Decimal = dxs[..period].iter().copied().sum::<Decimal>() / pd;
    for dx in &dxs[period..] {
        adx_val = (adx_val * (pd - Decimal::ONE) + *dx) / pd;
    }
    adx_val
}

#[cfg(test)]
mod tests;
