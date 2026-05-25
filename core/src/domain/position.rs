//! Open positions and overall account state.

use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

use super::{Side, Symbol};

/// An open perpetual position.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Position {
    /// Market.
    pub symbol: Symbol,
    /// Direction of exposure.
    pub side: Side,
    /// Position size in base units (always positive; `side` carries
    /// direction).
    pub size: Decimal,
    /// Average entry price.
    pub entry_price: Decimal,
    /// Unrealized PnL in quote currency (USDC) at the last mark.
    pub unrealized_pnl: Decimal,
    /// Effective leverage on this position (the bot mandates `1x`).
    pub leverage: Decimal,
}

impl Position {
    /// Notional value of the position at `entry_price` (`size * entry_price`).
    pub fn notional(&self) -> Decimal {
        self.size * self.entry_price
    }
}

/// A snapshot of the trading account, returned by
/// [`Execution::fetch_account_state`](crate::traits::Execution::fetch_account_state).
///
/// This is the input the risk engine uses to enforce the daily-loss halt and
/// the drawdown kill-switch, so it carries equity explicitly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountState {
    /// Total account equity in quote currency (USDC): balance + unrealized PnL.
    pub equity: Decimal,
    /// Free balance available to open new positions, in quote currency.
    pub available_balance: Decimal,
    /// Currently open positions.
    pub positions: Vec<Position>,
}

impl AccountState {
    /// Look up the open position for `symbol`, if any.
    pub fn position(&self, symbol: Symbol) -> Option<&Position> {
        self.positions.iter().find(|p| p.symbol == symbol)
    }

    /// Total unrealized PnL across all open positions.
    pub fn total_unrealized_pnl(&self) -> Decimal {
        self.positions.iter().map(|p| p.unrealized_pnl).sum()
    }
}
