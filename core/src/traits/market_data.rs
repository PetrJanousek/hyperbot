//! The [`MarketData`] trait: a read-only source of real market prices.

use async_trait::async_trait;

use crate::domain::{Candle, Interval, Symbol, Ticker};
use crate::error::Result;

/// A source of **real** market data.
///
/// This trait is shared by both paper and live modes: paper trading runs the
/// strategy against the very same live prices the live bot would see, then
/// routes the resulting orders to a simulated [`Execution`](super::Execution)
/// instead of the venue. There is exactly one real implementation (the
/// Hyperliquid connector); paper mode does not get a fake feed.
///
/// Implementations must be `Send + Sync` so they can be shared across tasks.
#[async_trait]
pub trait MarketData: Send + Sync {
    /// Fetch up to `limit` of the most recent candles for `symbol` at
    /// `interval`, oldest-first.
    ///
    /// Implementations should return at most `limit` candles and may return
    /// fewer if the venue has less history.
    async fn fetch_candles(
        &self,
        symbol: Symbol,
        interval: Interval,
        limit: usize,
    ) -> Result<Vec<Candle>>;

    /// Fetch the current [`Ticker`] (bid/ask/mid/funding) for `symbol`.
    async fn fetch_ticker(&self, symbol: Symbol) -> Result<Ticker>;
}
