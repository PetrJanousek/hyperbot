//! Hyperbot entrypoint.
//!
//! Sets up tracing and prints a startup banner. The real run loop — load
//! config, build the shared [`MarketData`] feed, select the [`Execution`]
//! backend from the configured [`Mode`], then loop {tick -> strategy -> risk ->
//! execution} — is left to wire up.
//!
//! TODO(agent): wire the full run loop per the notes in `run`.

use hyperbot_core::{BotConfig, Mode};
use tracing::info;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();

    // TODO(agent): load BotConfig from TOML/env instead of defaults.
    let config = BotConfig::default();

    info!("====================================");
    info!(" Hyperbot — Hyperliquid trading bot");
    info!("====================================");
    info!(mode = ?config.mode, api_url = %config.api_url, "starting up");
    info!(
        max_risk_per_trade_pct = %config.risk.max_risk_per_trade_pct,
        daily_loss_limit_pct = %config.risk.daily_loss_limit_pct,
        max_drawdown_pct = %config.risk.max_drawdown_pct,
        max_leverage = %config.risk.max_leverage,
        "risk parameters loaded"
    );

    match config.mode {
        Mode::Paper => {
            info!("PAPER mode: real prices, simulated execution. No real funds at risk.")
        }
        Mode::Live => info!("LIVE mode: real funds at risk."),
    }

    run(&config).await?;

    info!("shutdown complete");
    Ok(())
}

/// The main run loop. Stubbed for now.
async fn run(_config: &BotConfig) -> anyhow::Result<()> {
    // TODO(agent): wire the components against the hyperbot_core contract:
    //   1. Build a shared MarketData feed (hyperbot_connector::HyperliquidMarketData).
    //   2. Select Execution by mode:
    //        Mode::Paper -> paper simulator (fills against the real MarketData),
    //        Mode::Live  -> hyperbot_connector::HyperliquidExecution.
    //   3. Build the Strategy (hyperbot_strategy::RangeMeanReversion) and
    //      RiskEngine (hyperbot_risk::HardRiskEngine::new(config.risk.clone())).
    //   4. Loop every config.poll_interval_secs:
    //        - fetch account state; risk.check_guards() -> maybe halt/kill;
    //        - build StrategyContext from candles/tickers/positions;
    //        - strategy.on_tick() -> signals;
    //        - for each signal: risk.evaluate() -> RiskDecision;
    //        - on Approve, execution.place_order(); on KillSwitch, flatten all + lock.
    info!("run loop not yet implemented; exiting cleanly");
    Ok(())
}

/// Initialize `tracing` with an env-controlled filter (`RUST_LOG`), defaulting
/// to `info`.
fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();
}
