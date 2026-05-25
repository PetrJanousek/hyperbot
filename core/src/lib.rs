//! # hyperbot-core
//!
//! The shared **contract** for the Hyperbot Hyperliquid trading bot.
//!
//! This crate defines the domain vocabulary (prices, orders, positions,
//! account state), the strategy/risk output enums, the configuration types,
//! and — most importantly — the async **traits** every other crate implements
//! against:
//!
//! * [`MarketData`](traits::MarketData) — real price feed, shared by paper and
//!   live modes.
//! * [`Execution`](traits::Execution) — order placement & account queries; one
//!   impl is the paper simulator, one is live Hyperliquid.
//! * [`Strategy`](traits::Strategy) — turns market context into [`Signal`]s.
//! * [`RiskEngine`](traits::RiskEngine) — turns a [`Signal`] into a
//!   [`RiskDecision`], sizing positions and enforcing the hard risk rules.
//!
//! ## Money is `Decimal`, never `f64`
//!
//! Every price, size, and monetary amount uses [`rust_decimal::Decimal`]. This
//! is non-negotiable: floating point rounding is unacceptable when real funds
//! are at stake.
//!
//! ## Design intent: clean separation of data and execution
//!
//! Paper trading must run against **real** live market data with **simulated**
//! execution. The contract therefore keeps [`MarketData`](traits::MarketData)
//! (the shared real feed) strictly separate from [`Execution`](traits::Execution)
//! (paper simulator vs. live venue). The app wires one `MarketData` to whichever
//! `Execution` the configured [`Mode`](config::Mode) selects.

pub mod config;
pub mod domain;
pub mod error;
pub mod risk;
pub mod signal;
pub mod traits;

// Flat re-exports so downstream crates can `use hyperbot_core::{...}` ergonomically.
pub use config::{BotConfig, Mode, RiskParams};
pub use domain::{
    AccountState, Candle, Fill, Interval, MarketSnapshot, Order, OrderResult, OrderType, Position,
    Side, Symbol, Ticker,
};
pub use error::{Error, Result};
pub use risk::RiskDecision;
pub use signal::{Signal, SymbolSignal};
pub use traits::{Execution, MarketData, RiskEngine, Strategy, StrategyContext};

/// Convenience re-export of [`rust_decimal::Decimal`] so downstream crates have
/// one canonical money/size type to import from the contract.
pub use rust_decimal::Decimal;
