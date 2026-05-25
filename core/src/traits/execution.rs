//! The [`Execution`] trait: order placement and account queries.

use async_trait::async_trait;

use crate::domain::{AccountState, Order, OrderResult, Symbol};
use crate::error::Result;

/// An execution venue: somewhere orders go and account state comes from.
///
/// Two implementations are planned, both behind this trait:
///
/// * a **paper simulator** that fills orders against real
///   [`MarketData`](super::MarketData) prices and tracks a synthetic account, and
/// * a **live Hyperliquid** backend signing with the agent wallet.
///
/// Because both satisfy the same contract, the rest of the bot is identical in
/// paper and live modes. Implementations must be `Send + Sync`.
#[async_trait]
pub trait Execution: Send + Sync {
    /// Submit an [`Order`] and return its [`OrderResult`] once it reaches a
    /// terminal state (filled, partially filled, or rejected -> `Err`).
    async fn place_order(&self, order: Order) -> Result<OrderResult>;

    /// Cancel a resting order by its venue/simulator id.
    ///
    /// Returns `Ok(())` if the order was cancelled or already gone. Backends
    /// that only place market orders may return [`Error::NotImplemented`].
    ///
    /// [`Error::NotImplemented`]: crate::error::Error::NotImplemented
    async fn cancel_order(&self, order_id: &str) -> Result<()>;

    /// Flatten (fully close) any open position for `symbol` with a reduce-only
    /// market order. Returns the closing [`OrderResult`], or `Ok(None)` if
    /// there was nothing to close. Used by exits and by the kill-switch.
    async fn flatten(&self, symbol: Symbol) -> Result<Option<OrderResult>>;

    /// Fetch the current [`AccountState`] (equity, available balance, open
    /// positions). The risk engine relies on this for its halt/kill checks.
    async fn fetch_account_state(&self) -> Result<AccountState>;
}
