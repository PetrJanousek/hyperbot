//! Hyperbot entrypoint.
//!
//! Loads config, sets up tracing, selects the execution backend from the
//! configured [`Mode`], then runs the orchestration loop in [`engine::Engine`].
//!
//! PAPER is the default and always safe. LIVE requires an explicit
//! acknowledgement flag (`--i-understand-live-risk`) or it refuses to start.

mod config;
mod engine;
mod paper;

#[cfg(test)]
mod tests;

use std::sync::Arc;

use clap::Parser;
use hyperbot_connector::{HyperliquidExecution, HyperliquidMarketData};
use hyperbot_core::{Execution, MarketData, Mode};
use hyperbot_risk::HardRiskEngine;
use hyperbot_strategy::RangeMeanReversion;
use tracing::{info, warn};
use tracing_subscriber::EnvFilter;

use crate::config::AppConfig;
use crate::engine::Engine;
use crate::paper::PaperExecution;

/// Hyperbot — a Hyperliquid trading bot. Defaults to PAPER mode (real prices,
/// simulated execution, no real funds at risk).
#[derive(Debug, Parser)]
#[command(name = "hyperbot", version, about)]
struct Cli {
    /// Path to the TOML config file.
    #[arg(long, default_value = "config.toml")]
    config: String,

    /// Override the config mode. PAPER is always safe; LIVE needs the risk ack.
    #[arg(long, value_enum)]
    mode: Option<CliMode>,

    /// Required acknowledgement to run in LIVE mode (real funds at risk).
    #[arg(long = "i-understand-live-risk", default_value_t = false)]
    i_understand_live_risk: bool,
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
enum CliMode {
    Paper,
    Live,
}

impl From<CliMode> for Mode {
    fn from(m: CliMode) -> Self {
        match m {
            CliMode::Paper => Mode::Paper,
            CliMode::Live => Mode::Live,
        }
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    init_tracing();
    let cli = Cli::parse();

    // Load config; fall back to defaults only if the default path is absent.
    let mut config = match AppConfig::load(&cli.config) {
        Ok(c) => c,
        Err(e) => {
            if cli.config == "config.toml" && !std::path::Path::new(&cli.config).exists() {
                warn!("no config.toml found; using built-in defaults (PAPER mode)");
                AppConfig::default()
            } else {
                anyhow::bail!("failed to load config: {e}");
            }
        }
    };

    // CLI mode override.
    if let Some(m) = cli.mode {
        config.bot.mode = m.into();
    }

    // SAFETY GATE: LIVE requires the explicit ack flag.
    if config.bot.mode == Mode::Live && !cli.i_understand_live_risk {
        anyhow::bail!(
            "refusing to start in LIVE mode without --i-understand-live-risk \
             (real funds at risk). Re-run with that flag to proceed, or use --mode paper."
        );
    }

    banner(&config);

    run(config).await?;

    info!("shutdown complete");
    Ok(())
}

/// Build the components for the configured mode and run the engine.
async fn run(config: AppConfig) -> anyhow::Result<()> {
    // MarketData: real Hyperliquid feed in BOTH modes.
    let market_data: Arc<dyn MarketData> =
        Arc::new(HyperliquidMarketData::new(config.bot.api_url.clone()).await?);
    info!(api_url = %config.bot.api_url, "connected to Hyperliquid market data");

    // Execution: paper simulator vs. live venue. In paper mode we keep a typed
    // handle so the engine can print a richer PnL summary on shutdown.
    let mut paper_handle: Option<Arc<PaperExecution>> = None;
    let execution: Arc<dyn Execution> = match config.bot.mode {
        Mode::Paper => {
            info!(
                start_equity = %config.paper.start_equity,
                slippage_bps = %config.paper.slippage_bps,
                taker_fee_bps = %config.paper.taker_fee_bps,
                "PAPER execution: simulated fills against real prices"
            );
            let paper = Arc::new(PaperExecution::new(
                config.paper.start_equity,
                market_data.clone(),
                config.paper.slippage_bps,
                config.paper.taker_fee_bps,
            ));
            paper_handle = Some(paper.clone());
            paper
        }
        Mode::Live => {
            let key = config.load_wallet_key()?; // never logged
            let address = config.bot.account_address.clone().ok_or_else(|| {
                anyhow::anyhow!("LIVE mode requires `account_address` in the config")
            })?;
            info!(%address, "LIVE execution: signing with agent wallet (key read from env, not logged)");
            Arc::new(HyperliquidExecution::new(&config.bot.api_url, &key, &address).await?)
        }
    };

    let strategy = Box::new(RangeMeanReversion::default());
    let risk = Box::new(HardRiskEngine::new(config.bot.risk.clone()));

    let mut engine = Engine::new(config, market_data, execution, strategy, risk);
    if let Some(paper) = paper_handle {
        engine = engine.with_paper(paper);
    }
    engine.run().await
}

/// Startup banner + a clear mode statement.
fn banner(config: &AppConfig) {
    info!("====================================");
    info!(" Hyperbot — Hyperliquid trading bot");
    info!("====================================");
    info!(mode = ?config.bot.mode, api_url = %config.bot.api_url, "starting up");
    info!(
        max_risk_per_trade_pct = %config.bot.risk.max_risk_per_trade_pct,
        daily_loss_limit_pct = %config.bot.risk.daily_loss_limit_pct,
        max_drawdown_pct = %config.bot.risk.max_drawdown_pct,
        max_leverage = %config.bot.risk.max_leverage,
        "risk parameters loaded"
    );
    match config.bot.mode {
        Mode::Paper => {
            info!("PAPER mode: real prices, simulated execution. No real funds at risk.")
        }
        Mode::Live => warn!("LIVE mode: REAL FUNDS AT RISK."),
    }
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
