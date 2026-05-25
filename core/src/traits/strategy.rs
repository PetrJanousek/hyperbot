//! The [`Strategy`] trait and its input [`StrategyContext`].

use async_trait::async_trait;
use std::collections::HashMap;

use crate::domain::{Candle, MarketSnapshot, Position, Symbol};
use crate::error::Result;
use crate::signal::SymbolSignal;

/// Everything a [`Strategy`] needs to decide on one tick, assembled by the app
/// from the [`MarketData`](super::MarketData) feed and current
/// [`Execution`](super::Execution) account state.
///
/// The strategy is given a read-only view: market snapshots, recent candle
/// history, and currently open positions, keyed by [`Symbol`]. It does **not**
/// see bankroll or risk parameters — sizing and limits are the
/// [`RiskEngine`](super::RiskEngine)'s job.
#[derive(Debug, Clone, Default)]
pub struct StrategyContext {
    /// Current market snapshot per symbol.
    pub snapshots: HashMap<Symbol, MarketSnapshot>,
    /// Recent candle history per symbol, oldest-first (length is up to the
    /// app's configured lookback).
    pub candles: HashMap<Symbol, Vec<Candle>>,
    /// Currently open positions per symbol (absent = flat).
    pub positions: HashMap<Symbol, Position>,
}

impl StrategyContext {
    /// Borrow the snapshot for `symbol`, if present.
    pub fn snapshot(&self, symbol: Symbol) -> Option<&MarketSnapshot> {
        self.snapshots.get(&symbol)
    }

    /// Borrow the candle history for `symbol` (empty slice if none).
    pub fn candles(&self, symbol: Symbol) -> &[Candle] {
        self.candles.get(&symbol).map(Vec::as_slice).unwrap_or(&[])
    }

    /// Borrow the open position for `symbol`, if any.
    pub fn position(&self, symbol: Symbol) -> Option<&Position> {
        self.positions.get(&symbol)
    }
}

/// A trading strategy: maps market context to [`SymbolSignal`]s.
///
/// The bot's strategy is long-biased range mean-reversion on BTC/ETH, but this
/// trait is generic over that. `on_tick` takes `&mut self` so a strategy may
/// keep internal state (e.g. rolling indicators) between ticks.
///
/// Implementations must be `Send + Sync`.
#[async_trait]
pub trait Strategy: Send + Sync {
    /// Evaluate the current [`StrategyContext`] and emit zero or more
    /// per-symbol [`SymbolSignal`]s. Returning an empty vec (or `Hold` signals)
    /// means "do nothing this tick".
    async fn on_tick(&mut self, ctx: &StrategyContext) -> Result<Vec<SymbolSignal>>;
}
