//! Deterministic, offline integration test for the paper-execution + decision
//! path. No network: a stub [`MarketData`] returns canned candles and a
//! settable ticker, so we can drive the strategy, risk engine, paper simulator,
//! and the engine's protective stop check end to end.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use hyperbot_core::{
    Candle, Decimal, Execution, Interval, MarketData, MarketSnapshot, Mode, Position, Result,
    RiskDecision, RiskEngine, Side, Signal, Strategy, StrategyContext, Symbol, Ticker,
};
use hyperbot_risk::HardRiskEngine;
use hyperbot_strategy::RangeMeanReversion;
use rust_decimal_macros::dec;

use crate::config::AppConfig;
use crate::engine::Engine;
use crate::paper::PaperExecution;

// --- Stub MarketData -------------------------------------------------------

/// Canned market-data feed. Returns a fixed candle series for BTC and a
/// settable mid price (drives both the ticker and the strategy snapshot mid).
struct StubMarketData {
    candles: Vec<Candle>,
    /// Settable mid price, shared so the test can move it between steps.
    mid: Mutex<Decimal>,
}

impl StubMarketData {
    fn new(candles: Vec<Candle>, initial_mid: Decimal) -> Self {
        StubMarketData {
            candles,
            mid: Mutex::new(initial_mid),
        }
    }

    fn set_mid(&self, mid: Decimal) {
        *self.mid.lock().unwrap() = mid;
    }
}

#[async_trait]
impl MarketData for StubMarketData {
    async fn fetch_candles(
        &self,
        symbol: Symbol,
        _interval: Interval,
        limit: usize,
    ) -> Result<Vec<Candle>> {
        if symbol != Symbol::Btc {
            return Ok(Vec::new());
        }
        let mut c = self.candles.clone();
        if c.len() > limit {
            let cut = c.len() - limit;
            c.drain(0..cut);
        }
        Ok(c)
    }

    async fn fetch_ticker(&self, symbol: Symbol) -> Result<Ticker> {
        let mid = *self.mid.lock().unwrap();
        Ok(Ticker {
            symbol,
            bid: mid,
            ask: mid,
            mid,
            funding_rate: dec!(0),
            ts: Utc::now(),
        })
    }
}

// --- Synthetic candle helpers (mirrors the strategy's own test fixtures) ---

fn ts(i: usize) -> chrono::DateTime<Utc> {
    Utc.timestamp_opt(1_700_000_000 + (i as i64) * 3600, 0)
        .single()
        .expect("valid ts")
}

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

fn series_from_closes(closes: &[Decimal], wick: Decimal) -> Vec<Candle> {
    closes
        .iter()
        .enumerate()
        .map(|(i, &c)| candle_at(i, c, wick))
        .collect()
}

/// Clean oscillating range around `mid` (triangle wave), as the strategy tests
/// use, to keep ADX low and SMA slope ~0 so the regime filter permits entries.
fn ranging_series(mid: Decimal, amp: Decimal, len: usize, period: usize) -> Vec<Decimal> {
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

/// An oversold candle series whose last close pokes below the lower Bollinger
/// band (price 88, mean ~100), forcing a long entry.
fn oversold_candles() -> Vec<Candle> {
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(88);
    series_from_closes(&closes, dec!(1))
}

/// A reverted candle series whose last close is back at/above the mean (104,
/// mean ~100), so a held long takes profit (mean-reversion exit).
fn reverted_candles() -> Vec<Candle> {
    let mut closes = ranging_series(dec!(100), dec!(4), 80, 12);
    let n = closes.len();
    closes[n - 1] = dec!(104);
    series_from_closes(&closes, dec!(1))
}

fn ctx_for(candles: &[Candle], mid: Decimal, positions: &[Position]) -> StrategyContext {
    let mut snapshots = HashMap::new();
    snapshots.insert(
        Symbol::Btc,
        MarketSnapshot {
            ticker: Ticker {
                symbol: Symbol::Btc,
                bid: mid,
                ask: mid,
                mid,
                funding_rate: dec!(0),
                ts: ts(0),
            },
            last_candle: candles.last().cloned(),
        },
    );
    let mut candle_map = HashMap::new();
    candle_map.insert(Symbol::Btc, candles.to_vec());
    let mut pos_map = HashMap::new();
    for p in positions {
        pos_map.insert(p.symbol, p.clone());
    }
    StrategyContext {
        snapshots,
        candles: candle_map,
        positions: pos_map,
    }
}

fn ticker(mid: Decimal) -> Ticker {
    Ticker {
        symbol: Symbol::Btc,
        bid: mid,
        ask: mid,
        mid,
        funding_rate: dec!(0),
        ts: Utc::now(),
    }
}

fn test_config() -> AppConfig {
    let mut c = AppConfig::default();
    c.bot.poll_interval_secs = 1;
    c
}

// --- The integration test --------------------------------------------------

#[tokio::test]
async fn paper_decision_path_open_exit_and_stop() {
    let candles = oversold_candles();

    // (i) Stub feed at the oversold mid 88 -> strategy must Enter Long.
    let md = Arc::new(StubMarketData::new(candles.clone(), dec!(88)));
    let market_data: Arc<dyn MarketData> = md.clone();

    let mut strategy = RangeMeanReversion::default();
    let mut risk = HardRiskEngine::new(test_config().bot.risk.clone());

    // 1000 start equity; 5bps slippage; 4.5bps taker fee.
    let paper = Arc::new(PaperExecution::new(
        dec!(1000),
        market_data.clone(),
        dec!(5),
        dec!(4.5),
    ));

    // Strategy emits Enter Long at the lower band.
    let ctx = ctx_for(&candles, dec!(88), &[]);
    let signals = strategy.on_tick(&ctx).await.unwrap();
    let entry = signals
        .iter()
        .find(|s| s.symbol == Symbol::Btc)
        .expect("a BTC signal");
    let (stop_price, side) = match &entry.signal {
        Signal::Enter {
            side, stop_price, ..
        } => {
            assert_eq!(*side, Side::Long, "must be a long entry");
            assert!(*stop_price < dec!(88), "stop {stop_price} must be below 88");
            (*stop_price, *side)
        }
        other => panic!("expected Enter Long, got {other:?}"),
    };

    // (ii) Size it through the risk engine.
    let account0 = paper.fetch_account_state().await.unwrap();
    assert_eq!(account0.equity, dec!(1000));
    let decision = risk
        .evaluate(&entry.signal, &account0, &ticker(dec!(88)))
        .await
        .unwrap();
    let order = match decision {
        RiskDecision::Approve { order } => order,
        other => panic!("expected Approve, got {other:?}"),
    };
    // equity 1000, 2% risk = 20; stop distance = 88 - stop. size = 20/dist,
    // clamped so notional <= 1000 (size <= ~11.36).
    let expected_size = (dec!(1000) * dec!(0.02)) / (dec!(88) - stop_price);
    let clamp = dec!(1000) / dec!(88);
    let expected_size = expected_size.min(clamp);
    assert_eq!(order.size, expected_size, "risk sizing");
    assert_eq!(order.side, Side::Long);
    assert!(!order.reduce_only);

    // (iii) Place on the paper simulator: position opens, cash debited by fee.
    let fill = paper.place_order(order.clone()).await.unwrap();
    assert_eq!(fill.side, Side::Long);
    assert_eq!(fill.filled_size, order.size);
    // Buy fill price = mid * (1 + 5bps).
    let expected_fill_px = dec!(88) * (Decimal::ONE + dec!(5) / dec!(10000));
    assert_eq!(fill.avg_price, expected_fill_px);
    let expected_fee = order.size * expected_fill_px * (dec!(4.5) / dec!(10000));
    assert_eq!(fill.fee, expected_fee, "taker fee");

    let (_realized0, fees0, cash0) = paper.pnl_summary().await;
    assert_eq!(fees0, expected_fee);
    assert_eq!(cash0, dec!(1000) - expected_fee, "cash debited by fee only");

    // Position is open at the fill price, sized correctly.
    let after_open = paper.fetch_account_state().await.unwrap();
    let pos = after_open
        .position(Symbol::Btc)
        .expect("open long position");
    assert_eq!(pos.side, Side::Long);
    assert_eq!(pos.size, order.size);
    assert_eq!(pos.entry_price, expected_fill_px);

    // (iv) Move price up to the mean (~104): strategy exits, realized PnL > 0.
    md.set_mid(dec!(104));
    let account_at_100 = paper.fetch_account_state().await.unwrap();
    let exit_candles = reverted_candles();
    let ctx_exit = ctx_for(&exit_candles, dec!(104), std::slice::from_ref(pos));
    let exit_signals = strategy.on_tick(&ctx_exit).await.unwrap();
    let exit = exit_signals
        .iter()
        .find(|s| s.symbol == Symbol::Btc)
        .expect("a BTC exit signal");
    assert!(
        matches!(exit.signal, Signal::Exit { .. }),
        "expected Exit at mean, got {:?}",
        exit.signal
    );
    let exit_decision = risk
        .evaluate(&exit.signal, &account_at_100, &ticker(dec!(104)))
        .await
        .unwrap();
    let exit_order = match exit_decision {
        RiskDecision::Approve { order } => order,
        other => panic!("expected exit Approve, got {other:?}"),
    };
    assert!(exit_order.reduce_only, "exit must be reduce-only");
    assert_eq!(exit_order.side, Side::Short, "closing a long sells");

    let close = paper.place_order(exit_order).await.unwrap();
    assert_eq!(close.filled_size, order.size, "full close");

    let after_close = paper.fetch_account_state().await.unwrap();
    assert!(
        after_close.position(Symbol::Btc).is_none(),
        "position should be flat after exit"
    );
    let (realized, _fees, _cash) = paper.pnl_summary().await;
    assert!(
        realized > Decimal::ZERO,
        "realized PnL should be positive after selling above entry, got {realized}"
    );
    // Equity should exceed the start equity minus a bit of round-trip fees but
    // the gross move (entry ~88 -> exit ~100) dominates -> net profit.
    assert!(
        after_close.equity > dec!(1000),
        "net equity should be up after a profitable round trip, got {}",
        after_close.equity
    );

    // (v) Stop check: reopen a long, record its stop, drop price below the stop,
    // and assert the engine's protective stop check flattens it.
    md.set_mid(dec!(88));
    let reopen_acct = paper.fetch_account_state().await.unwrap();
    let reopen_decision = risk
        .evaluate(&entry.signal, &reopen_acct, &ticker(dec!(88)))
        .await
        .unwrap();
    let reopen_order = reopen_decision.approved_order().unwrap().clone();
    paper.place_order(reopen_order).await.unwrap();
    assert!(paper
        .fetch_account_state()
        .await
        .unwrap()
        .position(Symbol::Btc)
        .is_some());

    // Build an engine over the same stub feed + paper execution; record the
    // stop; move price below it; run the stop check.
    let mut engine = Engine::new(
        test_config(),
        market_data.clone(),
        paper.clone(),
        Box::new(RangeMeanReversion::default()),
        Box::new(HardRiskEngine::new(test_config().bot.risk.clone())),
    );
    engine.record_stop_for_test(Symbol::Btc, stop_price, side);

    // Price breaches the stop (long: mid <= stop).
    md.set_mid(stop_price - dec!(1));
    let acct_before_stop = paper.fetch_account_state().await.unwrap();
    assert!(acct_before_stop.position(Symbol::Btc).is_some());
    engine
        .run_stop_check_for_test(&acct_before_stop)
        .await
        .unwrap();

    let acct_after_stop = paper.fetch_account_state().await.unwrap();
    assert!(
        acct_after_stop.position(Symbol::Btc).is_none(),
        "stop check must flatten the position when the stop is breached"
    );
}

// --- Smaller unit tests on the paper simulator ------------------------------

#[tokio::test]
async fn reduce_only_while_flat_is_rejected() {
    let md = Arc::new(StubMarketData::new(oversold_candles(), dec!(100)));
    let market_data: Arc<dyn MarketData> = md;
    let paper = PaperExecution::new(dec!(1000), market_data, dec!(5), dec!(4.5));
    let order = hyperbot_core::Order::market(Symbol::Btc, Side::Short, dec!(1)).reduce_only(true);
    let res = paper.place_order(order).await;
    assert!(res.is_err(), "reduce-only while flat must be rejected");
}

#[tokio::test]
async fn flatten_when_flat_returns_none() {
    let md = Arc::new(StubMarketData::new(oversold_candles(), dec!(100)));
    let market_data: Arc<dyn MarketData> = md;
    let paper = PaperExecution::new(dec!(1000), market_data, dec!(5), dec!(4.5));
    let res = paper.flatten(Symbol::Btc).await.unwrap();
    assert!(res.is_none(), "flatten while flat returns None");
}

#[tokio::test]
async fn add_to_position_averages_entry() {
    let md = Arc::new(StubMarketData::new(oversold_candles(), dec!(100)));
    let market_data: Arc<dyn MarketData> = md.clone();
    let paper = PaperExecution::new(dec!(100000), market_data, dec!(0), dec!(0));

    // Buy 1 @ 100.
    md.set_mid(dec!(100));
    paper
        .place_order(hyperbot_core::Order::market(
            Symbol::Btc,
            Side::Long,
            dec!(1),
        ))
        .await
        .unwrap();
    // Buy 1 @ 200 -> avg entry 150, size 2.
    md.set_mid(dec!(200));
    paper
        .place_order(hyperbot_core::Order::market(
            Symbol::Btc,
            Side::Long,
            dec!(1),
        ))
        .await
        .unwrap();

    md.set_mid(dec!(200));
    let acct = paper.fetch_account_state().await.unwrap();
    let pos = acct.position(Symbol::Btc).unwrap();
    assert_eq!(pos.size, dec!(2));
    assert_eq!(pos.entry_price, dec!(150));
    // uPnL at mark 200 with entry 150, size 2 = 100.
    assert_eq!(pos.unrealized_pnl, dec!(100));
}

#[tokio::test]
async fn config_default_is_paper() {
    let c = AppConfig::default();
    assert_eq!(c.bot.mode, Mode::Paper);
}
