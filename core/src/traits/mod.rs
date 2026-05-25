//! The trait **contract** — the heart of this crate.
//!
//! Four async traits define the seams of the bot. Downstream crates implement
//! them; the `app` wires concrete impls together. The key architectural rule:
//!
//! > [`MarketData`] (the real price feed) is **separate** from [`Execution`]
//! > (order placement). Paper and live modes share the same `MarketData` and
//! > differ only in their `Execution` impl. This is what makes paper trading
//! > against real prices a first-class, type-enforced capability.
//!
//! All async methods use [`async_trait`] and return [`crate::Result`].

mod execution;
mod market_data;
mod risk_engine;
mod strategy;

pub use execution::Execution;
pub use market_data::MarketData;
pub use risk_engine::RiskEngine;
pub use strategy::{Strategy, StrategyContext};
