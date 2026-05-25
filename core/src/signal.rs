//! Strategy output: the [`Signal`] a [`Strategy`](crate::traits::Strategy)
//! emits per symbol, before any risk sizing.
//!
//! A signal expresses *intent direction*, not a sized order. The strategy
//! decides "I want to enter long here with a stop at X"; the
//! [`RiskEngine`](crate::traits::RiskEngine) decides *how big* (position
//! sizing) and whether it is allowed at all. This keeps the strategy free of
//! bankroll/risk concerns.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use crate::domain::{Side, Symbol};

/// A strategy's intent for a single symbol on a given tick.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Signal {
    /// Open (or add to) a position.
    Enter {
        /// Desired direction. Strategy is long-biased but the type is general.
        side: Side,
        /// Mandatory protective stop price. The risk engine uses the distance
        /// between current price and this stop to size the position so that the
        /// loss-if-stopped stays within the per-trade risk budget. Every entry
        /// MUST carry a stop — there is no `Option` here by design.
        stop_price: Decimal,
        /// Human-readable rationale, for logs and audit.
        reason: String,
    },
    /// Close any open position for this symbol.
    Exit {
        /// Human-readable rationale, for logs and audit.
        reason: String,
    },
    /// Do nothing this tick.
    Hold,
}

impl Signal {
    /// `true` for anything other than [`Signal::Hold`].
    pub fn is_actionable(&self) -> bool {
        !matches!(self, Signal::Hold)
    }
}

/// A [`Signal`] tagged with the [`Symbol`] it applies to.
///
/// [`Strategy::on_tick`](crate::traits::Strategy::on_tick) returns a
/// `Vec<SymbolSignal>` so a single tick can act on BTC and ETH independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolSignal {
    /// Market the signal applies to.
    pub symbol: Symbol,
    /// The signal.
    pub signal: Signal,
}

impl SymbolSignal {
    /// Construct a tagged signal.
    pub fn new(symbol: Symbol, signal: Signal) -> Self {
        SymbolSignal { symbol, signal }
    }
}
