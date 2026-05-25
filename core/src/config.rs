//! Configuration types, loadable from TOML/env.
//!
//! These derive [`Deserialize`] so the app can load them from a config file or
//! environment. Secrets (private keys) are referenced **by name**, not stored
//! here — the actual key material is read from the environment at runtime and
//! never serialized.

use rust_decimal::Decimal;
use rust_decimal_macros::dec;
use serde::{Deserialize, Serialize};

use crate::domain::Symbol;

/// Run mode. Both modes consume the **same real**
/// [`MarketData`](crate::traits::MarketData); they differ only in which
/// [`Execution`](crate::traits::Execution) backend is wired in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    /// Real prices, **simulated** execution. The default — never trade real
    /// funds unless explicitly configured.
    #[default]
    Paper,
    /// Real prices, **live** execution against Hyperliquid.
    Live,
}

/// Hard risk parameters. Defaults encode the bot's mandated rules; a config
/// file may tighten them but the [`RiskEngine`](crate::traits::RiskEngine)
/// should treat these as ceilings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RiskParams {
    /// Maximum fraction of bankroll risked on a single trade (stop distance
    /// basis). Mandate: `<= 0.02` (2%).
    pub max_risk_per_trade_pct: Decimal,
    /// Daily realized+unrealized loss that halts *new* entries. Mandate:
    /// `0.04` (-4% -> halt).
    pub daily_loss_limit_pct: Decimal,
    /// Drawdown from the high-water mark that trips the kill-switch (flatten +
    /// lock). Mandate: `0.20` (-20%).
    pub max_drawdown_pct: Decimal,
    /// Maximum leverage allowed on any position. Mandate: `1` (1x).
    pub max_leverage: Decimal,
    /// Symbols the bot may trade. Mandate: BTC and ETH only.
    pub allowed_symbols: Vec<Symbol>,
}

impl Default for RiskParams {
    fn default() -> Self {
        RiskParams {
            max_risk_per_trade_pct: dec!(0.02),
            daily_loss_limit_pct: dec!(0.04),
            max_drawdown_pct: dec!(0.20),
            max_leverage: dec!(1),
            allowed_symbols: Symbol::ALL.to_vec(),
        }
    }
}

/// Top-level bot configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct BotConfig {
    /// Paper vs. live.
    pub mode: Mode,
    /// Name of the environment variable holding the agent wallet private key.
    /// The key itself is read at runtime and never stored/serialized here.
    pub wallet_env_var: String,
    /// Optional on-chain account address (public) the agent wallet acts for.
    pub account_address: Option<String>,
    /// Hyperliquid API base URL (mainnet vs. testnet) referenced by the
    /// connector. Kept as a string so the connector owns URL parsing.
    pub api_url: String,
    /// How often to poll market data and run a strategy tick.
    pub poll_interval_secs: u64,
    /// Risk parameters.
    pub risk: RiskParams,
}

impl Default for BotConfig {
    fn default() -> Self {
        BotConfig {
            mode: Mode::Paper,
            wallet_env_var: "HYPERBOT_AGENT_KEY".to_string(),
            account_address: None,
            api_url: "https://api.hyperliquid.xyz".to_string(),
            poll_interval_secs: 15,
            risk: RiskParams::default(),
        }
    }
}
