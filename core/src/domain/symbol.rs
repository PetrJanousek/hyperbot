//! Tradable instruments and trade direction.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// The perpetual markets this bot is allowed to trade.
///
/// Deliberately a closed enum (not a free-form string): the strategy is
/// BTC/ETH-only by mandate, and the risk engine enforces that. Adding a market
/// is an intentional code change, not a config typo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Symbol {
    /// Bitcoin perpetual.
    Btc,
    /// Ethereum perpetual.
    Eth,
}

impl Symbol {
    /// All symbols the bot knows about, in a stable order.
    pub const ALL: [Symbol; 2] = [Symbol::Btc, Symbol::Eth];

    /// The venue ticker string (Hyperliquid coin name), e.g. `"BTC"`.
    pub fn as_venue_str(self) -> &'static str {
        match self {
            Symbol::Btc => "BTC",
            Symbol::Eth => "ETH",
        }
    }
}

impl fmt::Display for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_venue_str())
    }
}

impl FromStr for Symbol {
    type Err = crate::error::Error;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_uppercase().as_str() {
            "BTC" | "BTC-PERP" | "BTCUSD" => Ok(Symbol::Btc),
            "ETH" | "ETH-PERP" | "ETHUSD" => Ok(Symbol::Eth),
            other => Err(crate::error::Error::Config(format!(
                "unsupported symbol {other:?} (bot trades BTC/ETH only)"
            ))),
        }
    }
}

/// Direction of a trade or position.
///
/// The strategy is long-biased, but `Short` exists in the type so the contract
/// is complete and the risk engine can reason about both legs explicitly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Side {
    /// Buy / long exposure.
    Long,
    /// Sell / short exposure.
    Short,
}

impl Side {
    /// The opposite side — useful for building a closing/reduce-only order.
    pub fn opposite(self) -> Side {
        match self {
            Side::Long => Side::Short,
            Side::Short => Side::Long,
        }
    }

    /// Signed multiplier (+1 long, -1 short) for PnL/notional math.
    pub fn sign(self) -> rust_decimal::Decimal {
        match self {
            Side::Long => rust_decimal::Decimal::ONE,
            Side::Short => rust_decimal::Decimal::NEGATIVE_ONE,
        }
    }
}

impl fmt::Display for Side {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Side::Long => f.write_str("LONG"),
            Side::Short => f.write_str("SHORT"),
        }
    }
}
