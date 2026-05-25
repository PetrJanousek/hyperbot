//! Domain vocabulary: the nouns the whole bot speaks in.
//!
//! Organized into focused submodules and flat-re-exported so callers can write
//! `use hyperbot_core::domain::Order` (or the top-level `hyperbot_core::Order`).
//!
//! All money, size, and price fields are [`rust_decimal::Decimal`].

mod market;
mod order;
mod position;
mod symbol;

pub use market::{Candle, Interval, MarketSnapshot, Ticker};
pub use order::{Fill, Order, OrderResult, OrderType};
pub use position::{AccountState, Position};
pub use symbol::{Side, Symbol};
