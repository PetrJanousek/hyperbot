//! Market-data value types: candles, tickers, and point-in-time snapshots.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::Symbol;

/// Candle/kline interval requested from a [`MarketData`](crate::traits::MarketData)
/// source. Closed enum so impls map cleanly to venue strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Interval {
    /// One minute.
    M1,
    /// Five minutes.
    M5,
    /// Fifteen minutes.
    M15,
    /// One hour.
    H1,
    /// Four hours.
    H4,
    /// One day.
    D1,
}

impl Interval {
    /// Venue interval string (Hyperliquid candle interval), e.g. `"1m"`.
    pub fn as_venue_str(self) -> &'static str {
        match self {
            Interval::M1 => "1m",
            Interval::M5 => "5m",
            Interval::M15 => "15m",
            Interval::H1 => "1h",
            Interval::H4 => "4h",
            Interval::D1 => "1d",
        }
    }
}

/// One OHLCV candle. All prices and the volume are [`Decimal`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candle {
    /// Market this candle belongs to.
    pub symbol: Symbol,
    /// Candle interval.
    pub interval: Interval,
    /// Open time of the candle (UTC).
    pub open_time: DateTime<Utc>,
    /// Open price.
    pub open: Decimal,
    /// Highest traded price.
    pub high: Decimal,
    /// Lowest traded price.
    pub low: Decimal,
    /// Close price.
    pub close: Decimal,
    /// Traded volume over the candle, in base units.
    pub volume: Decimal,
}

/// A lightweight current-price quote for a single symbol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ticker {
    /// Market.
    pub symbol: Symbol,
    /// Best bid price.
    pub bid: Decimal,
    /// Best ask price.
    pub ask: Decimal,
    /// Mid price `(bid + ask) / 2`. Stored explicitly so consumers don't
    /// recompute and so paper fills have a single source of truth.
    pub mid: Decimal,
    /// Current perp funding rate (per funding interval, as a fraction —
    /// e.g. `0.0001` = 1bp). Relevant to a low-turnover carry-aware strategy.
    pub funding_rate: Decimal,
    /// Quote timestamp (UTC).
    pub ts: DateTime<Utc>,
}

impl Ticker {
    /// Bid/ask spread (`ask - bid`).
    pub fn spread(&self) -> Decimal {
        self.ask - self.bid
    }
}

/// A richer point-in-time view of one market: the ticker plus the most recent
/// candle (if available). Handed to the strategy as part of its context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarketSnapshot {
    /// Current quote.
    pub ticker: Ticker,
    /// Most recently closed candle for this market, if the source provides one.
    pub last_candle: Option<Candle>,
}

impl MarketSnapshot {
    /// Convenience accessor for the market this snapshot describes.
    pub fn symbol(&self) -> Symbol {
        self.ticker.symbol
    }

    /// Convenience accessor for the current mid price.
    pub fn mid(&self) -> Decimal {
        self.ticker.mid
    }
}
