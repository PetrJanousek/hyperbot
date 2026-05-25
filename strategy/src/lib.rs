//! Range mean-reversion strategy (long-biased, low turnover, BTC/ETH).
//!
//! TODO(agent): implement [`Strategy`](hyperbot_core::Strategy) against the
//! `hyperbot_core` contract. The stub below compiles and emits no signals;
//! replace `on_tick` with the real logic (entries when price stretches below a
//! range, exits on mean reversion, each entry carrying a protective stop).

use async_trait::async_trait;
use hyperbot_core::{Result, Strategy, StrategyContext, SymbolSignal};

/// Long-biased range mean-reversion strategy.
#[derive(Debug, Default)]
pub struct RangeMeanReversion {
    // TODO(agent): rolling range/indicator state, params (lookback, bands), etc.
}

#[async_trait]
impl Strategy for RangeMeanReversion {
    async fn on_tick(&mut self, _ctx: &StrategyContext) -> Result<Vec<SymbolSignal>> {
        // TODO(agent): implement. For now, emit no signals.
        Ok(Vec::new())
    }
}
