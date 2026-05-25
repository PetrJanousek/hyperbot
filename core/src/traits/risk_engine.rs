//! The [`RiskEngine`] trait: turns signals into sized, vetted orders and
//! enforces the hard risk rules.

use async_trait::async_trait;

use crate::domain::{AccountState, Ticker};
use crate::error::Result;
use crate::risk::RiskDecision;
use crate::signal::Signal;

/// The risk engine sits between the [`Strategy`](super::Strategy) and
/// [`Execution`](super::Execution). It is the *only* component allowed to size
/// positions and the sole authority on whether a trade may happen.
///
/// Responsibilities:
/// * **Position sizing**: from a [`Signal::Enter`](crate::signal::Signal::Enter)'s
///   stop distance and the account equity, compute a size keeping loss-if-stopped
///   within `max_risk_per_trade_pct`, and emit a concrete
///   [`Order`](crate::domain::Order) (with the protective stop) via
///   [`RiskDecision::Approve`].
/// * **Per-trade guards**: symbol allow-list, 1x leverage cap, reduce-only on
///   exits.
/// * **Portfolio tripwires**: daily -4% loss -> [`RiskDecision::Halt`];
///   -20% from high-water mark -> [`RiskDecision::KillSwitch`].
///
/// `evaluate` takes `&mut self` because the engine maintains state across ticks
/// (high-water mark, daily anchor equity, locked flag).
///
/// Implementations must be `Send + Sync`.
#[async_trait]
pub trait RiskEngine: Send + Sync {
    /// Evaluate one [`Signal`] for `ticker.symbol` against the current
    /// `account_state`, returning a [`RiskDecision`].
    ///
    /// For an `Enter`, an approval carries a fully-sized order with its stop;
    /// for an `Exit`, an approval carries a reduce-only closing order. The
    /// engine may instead reject, halt, or trip the kill-switch.
    async fn evaluate(
        &mut self,
        signal: &Signal,
        account_state: &AccountState,
        ticker: &Ticker,
    ) -> Result<RiskDecision>;

    /// Update internal tripwire state from the latest `account_state` and
    /// report whether trading is currently blocked.
    ///
    /// This is the standalone halt/kill-switch check the app runs each tick
    /// *before* evaluating signals: it refreshes the high-water mark and daily
    /// anchor, and returns the governing [`RiskDecision`] — typically
    /// [`RiskDecision::Approve`] of nothing-to-do (treated as "clear"),
    /// [`RiskDecision::Halt`], or [`RiskDecision::KillSwitch`].
    async fn check_guards(&mut self, account_state: &AccountState) -> Result<RiskDecision>;

    /// Manually re-enable the bot after a kill-switch lock (human-in-the-loop).
    /// Clears the locked flag; no-op if not locked.
    fn reset_kill_switch(&mut self);
}
