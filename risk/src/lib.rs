//! Risk engine: position sizing and enforcement of the hard risk rules.
//!
//! TODO(agent): implement [`RiskEngine`](hyperbot_core::RiskEngine) against the
//! `hyperbot_core` contract. The stub below compiles but blocks everything
//! (fails safe). Replace with: 2%/trade sizing from stop distance, 1x leverage
//! cap, BTC/ETH allow-list, daily -4% halt, -20% drawdown kill-switch with
//! high-water-mark tracking and a manual-reset lock.

use async_trait::async_trait;
use hyperbot_core::{AccountState, Result, RiskDecision, RiskEngine, RiskParams, Signal, Ticker};

/// Hard-rule risk engine. Holds tripwire state (high-water mark, daily anchor,
/// locked flag) between ticks.
#[derive(Debug, Default)]
pub struct HardRiskEngine {
    params: RiskParams,
    // TODO(agent): high_water_mark, daily_anchor_equity, locked flag, day boundary.
}

impl HardRiskEngine {
    /// Construct with the given risk parameters.
    pub fn new(params: RiskParams) -> Self {
        HardRiskEngine { params }
    }

    /// The configured risk parameters.
    pub fn params(&self) -> &RiskParams {
        &self.params
    }
}

#[async_trait]
impl RiskEngine for HardRiskEngine {
    async fn evaluate(
        &mut self,
        _signal: &Signal,
        _account_state: &AccountState,
        _ticker: &Ticker,
    ) -> Result<RiskDecision> {
        // TODO(agent): implement sizing + guards. Fail safe until then.
        Ok(RiskDecision::Reject {
            reason: "risk engine not yet implemented".into(),
        })
    }

    async fn check_guards(&mut self, _account_state: &AccountState) -> Result<RiskDecision> {
        // TODO(agent): implement halt/kill-switch tracking. Fail safe until then.
        Ok(RiskDecision::Halt {
            reason: "risk engine not yet implemented".into(),
        })
    }

    fn reset_kill_switch(&mut self) {
        // TODO(agent): clear locked flag.
    }
}
