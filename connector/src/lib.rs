//! Hyperliquid connector.
//!
//! This crate provides the **real** [`MarketData`](hyperbot_core::MarketData)
//! feed (shared by paper and live modes) and the **live**
//! [`Execution`](hyperbot_core::Execution) backend that signs with the agent
//! wallet.
//!
//! TODO(agent): implement against the `hyperbot_core` contract. The stubs below
//! exist only so the workspace compiles; replace their bodies. Add the
//! Hyperliquid SDK to `Cargo.toml`.

use async_trait::async_trait;
use hyperbot_core::{
    AccountState, Candle, Execution, Interval, MarketData, Order, OrderResult, Symbol, Ticker,
};
use hyperbot_core::{Error, Result};

/// Real Hyperliquid market-data feed. Shared by paper and live modes.
#[derive(Debug, Default)]
pub struct HyperliquidMarketData {
    // TODO(agent): http/ws client, base url, etc.
}

#[async_trait]
impl MarketData for HyperliquidMarketData {
    async fn fetch_candles(
        &self,
        _symbol: Symbol,
        _interval: Interval,
        _limit: usize,
    ) -> Result<Vec<Candle>> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidMarketData::fetch_candles".into(),
        ))
    }

    async fn fetch_ticker(&self, _symbol: Symbol) -> Result<Ticker> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidMarketData::fetch_ticker".into(),
        ))
    }
}

/// Live Hyperliquid execution backend (signs with the agent wallet).
#[derive(Debug, Default)]
pub struct HyperliquidExecution {
    // TODO(agent): signer/agent wallet, http client, base url, etc.
}

#[async_trait]
impl Execution for HyperliquidExecution {
    async fn place_order(&self, _order: Order) -> Result<OrderResult> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidExecution::place_order".into(),
        ))
    }

    async fn cancel_order(&self, _order_id: &str) -> Result<()> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidExecution::cancel_order".into(),
        ))
    }

    async fn flatten(&self, _symbol: Symbol) -> Result<Option<OrderResult>> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidExecution::flatten".into(),
        ))
    }

    async fn fetch_account_state(&self) -> Result<AccountState> {
        // TODO(agent): implement.
        Err(Error::NotImplemented(
            "HyperliquidExecution::fetch_account_state".into(),
        ))
    }
}
