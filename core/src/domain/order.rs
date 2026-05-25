//! Order intent and execution results.

use chrono::{DateTime, Utc};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::{Side, Symbol};

/// How an order should be matched.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum OrderType {
    /// Take liquidity at the current market price.
    Market,
    /// Rest at a specific limit `price`.
    Limit {
        /// Limit price the order rests at.
        price: Decimal,
    },
}

impl OrderType {
    /// The limit price, if this is a limit order.
    pub fn limit_price(&self) -> Option<Decimal> {
        match self {
            OrderType::Market => None,
            OrderType::Limit { price } => Some(*price),
        }
    }
}

/// An order *intent* — what the bot wants to do. Produced by the risk engine
/// (which approves a strategy signal into a concrete, sized order) and consumed
/// by an [`Execution`](crate::traits::Execution) backend.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Order {
    /// Market to trade.
    pub symbol: Symbol,
    /// Direction.
    pub side: Side,
    /// Order size in base units (e.g. BTC). Always positive; `side` carries
    /// direction.
    pub size: Decimal,
    /// Market vs. limit.
    pub order_type: OrderType,
    /// If `true`, the order may only reduce an existing position (used for
    /// exits and stops, never to open/flip).
    pub reduce_only: bool,
    /// Optional client-assigned id for idempotency / reconciliation.
    pub client_id: Option<String>,
}

impl Order {
    /// Build a plain market order (not reduce-only, no client id).
    pub fn market(symbol: Symbol, side: Side, size: Decimal) -> Self {
        Order {
            symbol,
            side,
            size,
            order_type: OrderType::Market,
            reduce_only: false,
            client_id: None,
        }
    }

    /// Build a plain limit order at `price`.
    pub fn limit(symbol: Symbol, side: Side, size: Decimal, price: Decimal) -> Self {
        Order {
            symbol,
            side,
            size,
            order_type: OrderType::Limit { price },
            reduce_only: false,
            client_id: None,
        }
    }

    /// Builder: mark this order reduce-only.
    pub fn reduce_only(mut self, reduce_only: bool) -> Self {
        self.reduce_only = reduce_only;
        self
    }

    /// Builder: attach a client id.
    pub fn with_client_id(mut self, id: impl Into<String>) -> Self {
        self.client_id = Some(id.into());
        self
    }
}

/// A single fill against an order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    /// Size filled in this fill, in base units.
    pub size: Decimal,
    /// Price of this fill.
    pub price: Decimal,
    /// Fee charged for this fill, in quote currency (USDC). Positive = paid.
    pub fee: Decimal,
    /// Fill timestamp (UTC).
    pub ts: DateTime<Utc>,
}

/// The outcome of submitting an [`Order`] to an
/// [`Execution`](crate::traits::Execution) backend.
///
/// Aggregates fills so callers get the realized size/price in one place. For a
/// fully-filled market order there is typically one fill; partial fills append
/// more.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrderResult {
    /// Venue-assigned order id (or simulator id in paper mode).
    pub order_id: String,
    /// Echo of the client id, if one was supplied.
    pub client_id: Option<String>,
    /// Market.
    pub symbol: Symbol,
    /// Direction.
    pub side: Side,
    /// Total size filled across all `fills`, in base units.
    pub filled_size: Decimal,
    /// Volume-weighted average fill price.
    pub avg_price: Decimal,
    /// Total fee paid across all `fills`, in quote currency.
    pub fee: Decimal,
    /// Individual fills, in chronological order.
    pub fills: Vec<Fill>,
    /// Time the order reached its terminal state (UTC).
    pub ts: DateTime<Utc>,
}
