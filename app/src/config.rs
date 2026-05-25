//! App-level configuration: a thin wrapper around [`BotConfig`] that adds the
//! fields only the binary needs (paper-trading parameters, candle interval,
//! shutdown behaviour). Loadable from a TOML file.
//!
//! Secrets are NEVER stored here. The wallet private key is referenced by the
//! name of the environment variable holding it (`BotConfig::wallet_env_var`)
//! and read at runtime via [`AppConfig::load_wallet_key`], never serialized.

use std::path::Path;

use hyperbot_core::{BotConfig, Error, Interval, Result};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

/// Candle interval as it appears in the config file (so we don't have to make
/// the core `Interval` enum carry a `Default` / serde string mapping the app
/// happens to want). Maps to [`Interval`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CandleInterval {
    #[serde(rename = "1m")]
    M1,
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "15m")]
    M15,
    #[default]
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "4h")]
    H4,
    #[serde(rename = "1d")]
    D1,
}

impl From<CandleInterval> for Interval {
    fn from(c: CandleInterval) -> Self {
        match c {
            CandleInterval::M1 => Interval::M1,
            CandleInterval::M5 => Interval::M5,
            CandleInterval::M15 => Interval::M15,
            CandleInterval::H1 => Interval::H1,
            CandleInterval::H4 => Interval::H4,
            CandleInterval::D1 => Interval::D1,
        }
    }
}

/// Paper-simulator tuning. Only consulted in [`Mode::Paper`](hyperbot_core::Mode::Paper).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PaperConfig {
    /// Starting account equity (USDC) the simulator opens with.
    pub start_equity: Decimal,
    /// One-sided slippage applied to the mid on the aggressing side, in basis
    /// points. `5` = 0.05%.
    pub slippage_bps: Decimal,
    /// Taker fee charged per fill, in basis points. Hyperliquid taker ≈ 4.5bps.
    pub taker_fee_bps: Decimal,
}

impl Default for PaperConfig {
    fn default() -> Self {
        PaperConfig {
            start_equity: dec!(1000),
            slippage_bps: dec!(5),
            taker_fee_bps: dec!(4.5),
        }
    }
}

/// The full configuration the binary loads. Wraps [`BotConfig`] (the shared
/// contract) and adds app-only fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    /// The core bot config (mode, api_url, poll interval, risk params, …).
    #[serde(flatten)]
    pub bot: BotConfig,
    /// Paper-simulator parameters.
    pub paper: PaperConfig,
    /// Candle interval the strategy runs on.
    pub candle_interval: CandleInterval,
    /// How many candles of history to fetch per symbol each tick.
    pub candle_lookback: usize,
    /// In LIVE mode, flatten all positions on Ctrl-C shutdown. Default `false`:
    /// leave positions but log them clearly. Has no effect in paper mode beyond
    /// the shutdown summary.
    pub flatten_on_shutdown: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        AppConfig {
            bot: BotConfig::default(),
            paper: PaperConfig::default(),
            candle_interval: CandleInterval::H1,
            candle_lookback: 100,
            flatten_on_shutdown: false,
        }
    }
}

impl AppConfig {
    /// Load configuration from a TOML file at `path`.
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let text = std::fs::read_to_string(path).map_err(|e| {
            Error::Config(format!(
                "could not read config file {}: {e}",
                path.display()
            ))
        })?;
        toml::from_str(&text)
            .map_err(|e| Error::Config(format!("invalid config {}: {e}", path.display())))
    }

    /// The candle interval as a core [`Interval`].
    pub fn interval(&self) -> Interval {
        self.candle_interval.into()
    }

    /// Read the wallet private key from the environment variable named by
    /// `bot.wallet_env_var`. Only needed in LIVE mode. The key is NEVER logged
    /// or stored; this just surfaces it to the connector at construction time.
    pub fn load_wallet_key(&self) -> Result<String> {
        let var = &self.bot.wallet_env_var;
        match std::env::var(var) {
            Ok(v) if !v.trim().is_empty() => Ok(v),
            Ok(_) => Err(Error::Config(format!(
                "wallet env var {var} is set but empty"
            ))),
            Err(_) => Err(Error::Config(format!(
                "LIVE mode needs the wallet private key in env var {var}, but it is not set"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hyperbot_core::Mode;

    #[test]
    fn defaults_are_paper_and_safe() {
        let c = AppConfig::default();
        assert_eq!(c.bot.mode, Mode::Paper);
        assert_eq!(c.paper.start_equity, dec!(1000));
        assert_eq!(c.paper.taker_fee_bps, dec!(4.5));
        assert_eq!(c.interval(), Interval::H1);
    }

    #[test]
    fn parses_a_minimal_toml() {
        let toml = r#"
mode = "paper"
api_url = "https://api.hyperliquid.xyz"
poll_interval_secs = 8
candle_interval = "1h"
candle_lookback = 100

[paper]
start_equity = "2500"
slippage_bps = "5"
taker_fee_bps = "4.5"

[risk]
max_risk_per_trade_pct = "0.02"
"#;
        let c: AppConfig = toml::from_str(toml).unwrap();
        assert_eq!(c.bot.mode, Mode::Paper);
        assert_eq!(c.bot.poll_interval_secs, 8);
        assert_eq!(c.paper.start_equity, dec!(2500));
        assert_eq!(c.bot.risk.max_risk_per_trade_pct, dec!(0.02));
    }
}
