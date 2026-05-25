//! Hyperliquid connector.
//!
//! This crate provides the **real** [`MarketData`](hyperbot_core::MarketData)
//! feed (shared by paper and live modes) and the **live**
//! [`Execution`](hyperbot_core::Execution) backend that signs with the agent
//! wallet.
//!
//! It is a thin adapter over the official [`hyperliquid_rust_sdk`] crate
//! (v0.6.0, which uses `ethers` 2.0 under the hood). The job here is purely
//! translation: map the bot's [`hyperbot_core`] domain types to/from the SDK's
//! request/response types, parse Hyperliquid's string-encoded numbers into
//! [`Decimal`] precisely (never `f64`), and round sizes/prices to each asset's
//! `szDecimals`/tick before submitting.
//!
//! ## Funding rate
//!
//! The published 0.6.0 SDK exposes `spot_meta_and_asset_contexts` but **not**
//! the perpetuals `metaAndAssetCtxs` endpoint we need for the current funding
//! rate. We therefore POST that info request directly (see
//! [`fetch_perp_ctx`]) and deserialize it ourselves.
//!
//! ## Market orders
//!
//! Hyperliquid has no true "market" order primitive. The SDK's `market_open` /
//! `market_close` helpers submit an **IOC limit at an aggressive,
//! slippage-padded price** (default 5% slippage past the current mid). We use
//! those helpers for our [`OrderType::Market`] orders and for `flatten`, so the
//! slippage cap and `szDecimals` rounding come straight from the SDK. Limit
//! orders go through `order` as a GTC limit.

use std::str::FromStr;

use async_trait::async_trait;
use chrono::{DateTime, TimeZone, Utc};
use ethers::signers::LocalWallet;
use ethers::types::H160;
use hyperbot_core::{
    AccountState, Candle, Execution, Fill, Interval, MarketData, Order, OrderResult, OrderType,
    Position, Side, Symbol, Ticker,
};
use hyperbot_core::{Error, Result};
use hyperliquid_rust_sdk::{
    BaseUrl, ClientCancelRequest, ClientLimit, ClientOrder, ClientOrderRequest, ExchangeClient,
    ExchangeDataStatus, ExchangeResponseStatus, InfoClient, MarketCloseParams, MarketOrderParams,
};
use rust_decimal::Decimal;
use serde::Deserialize;

// ---------------------------------------------------------------------------
// shared helpers
// ---------------------------------------------------------------------------

/// Map an api_url string to the SDK's [`BaseUrl`] enum.
///
/// The SDK only accepts the closed enum, so we recognise the canonical URLs and
/// default to mainnet otherwise.
fn base_url_from_api_url(api_url: &str) -> BaseUrl {
    match api_url.trim_end_matches('/') {
        "https://api.hyperliquid-testnet.xyz" => BaseUrl::Testnet,
        "http://localhost:3001" => BaseUrl::Localhost,
        _ => BaseUrl::Mainnet,
    }
}

/// Parse one of Hyperliquid's string-encoded decimals into a [`Decimal`].
fn parse_decimal(s: &str, field: &str) -> Result<Decimal> {
    Decimal::from_str(s)
        .map_err(|e| Error::Deserialize(format!("failed to parse {field} {s:?} as Decimal: {e}")))
}

/// Convert a millisecond unix timestamp into a UTC datetime.
fn ms_to_utc(ms: u64) -> Result<DateTime<Utc>> {
    Utc.timestamp_millis_opt(ms as i64)
        .single()
        .ok_or_else(|| Error::Deserialize(format!("invalid millisecond timestamp {ms}")))
}

/// Map a network error from the SDK / reqwest into [`Error::Network`].
fn net_err(ctx: &str, e: impl std::fmt::Display) -> Error {
    Error::Network(format!("{ctx}: {e}"))
}

// ---------------------------------------------------------------------------
// MarketData
// ---------------------------------------------------------------------------

/// Real Hyperliquid market-data feed. Shared by paper and live modes.
///
/// Constructed from an api_url; no private key is required because every info
/// endpoint used here is public.
pub struct HyperliquidMarketData {
    info: InfoClient,
    api_url: String,
    http: reqwest::Client,
}

impl std::fmt::Debug for HyperliquidMarketData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HyperliquidMarketData")
            .field("api_url", &self.api_url)
            .finish_non_exhaustive()
    }
}

impl HyperliquidMarketData {
    /// Build a market-data feed against `api_url`
    /// (e.g. `https://api.hyperliquid.xyz`).
    pub async fn new(api_url: impl Into<String>) -> Result<Self> {
        let api_url = api_url.into();
        let base_url = base_url_from_api_url(&api_url);
        let info = InfoClient::new(None, Some(base_url))
            .await
            .map_err(|e| net_err("InfoClient::new", e))?;
        Ok(Self {
            info,
            api_url,
            http: reqwest::Client::new(),
        })
    }

    /// Fetch the perpetual asset context for `symbol` from the `metaAndAssetCtxs`
    /// info endpoint (funding, mark/mid price, impact bid/ask, prev-day price).
    ///
    /// The 0.6.0 SDK does not expose this perps endpoint, so we POST it directly
    /// and deserialize with our own structs.
    async fn fetch_perp_ctx(&self, symbol: Symbol) -> Result<PerpCtx> {
        let url = format!("{}/info", self.api_url.trim_end_matches('/'));
        let resp = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "type": "metaAndAssetCtxs" }))
            .send()
            .await
            .map_err(|e| net_err("metaAndAssetCtxs request", e))?;

        if !resp.status().is_success() {
            return Err(net_err(
                "metaAndAssetCtxs",
                format!("HTTP {}", resp.status()),
            ));
        }

        let (meta, ctxs): (MetaUniverse, Vec<PerpCtx>) = resp
            .json()
            .await
            .map_err(|e| Error::Deserialize(format!("metaAndAssetCtxs body: {e}")))?;

        let coin = symbol.as_venue_str();
        let idx = meta
            .universe
            .iter()
            .position(|a| a.name == coin)
            .ok_or_else(|| Error::NotFound(format!("symbol {coin} not in perp universe")))?;

        ctxs.into_iter().nth(idx).ok_or_else(|| {
            Error::Deserialize(format!(
                "asset-ctx array shorter than universe (no ctx at index {idx})"
            ))
        })
    }
}

#[async_trait]
impl MarketData for HyperliquidMarketData {
    async fn fetch_candles(
        &self,
        symbol: Symbol,
        interval: Interval,
        limit: usize,
    ) -> Result<Vec<Candle>> {
        if limit == 0 {
            return Ok(Vec::new());
        }

        // Hyperliquid's candle snapshot is windowed by [start, end] in ms.
        // Compute a start far enough back to cover `limit` candles, then keep
        // the most recent `limit`.
        let now_ms = Utc::now().timestamp_millis().max(0) as u64;
        let interval_ms = interval_millis(interval);
        // Pad generously (2x + a buffer) so partial/missing candles don't leave
        // us short of `limit`.
        let span_ms = interval_ms.saturating_mul(limit as u64 * 2 + 5);
        let start_ms = now_ms.saturating_sub(span_ms);

        let raw = self
            .info
            .candles_snapshot(
                symbol.as_venue_str().to_string(),
                interval.as_venue_str().to_string(),
                start_ms,
                now_ms,
            )
            .await
            .map_err(|e| net_err("candles_snapshot", e))?;

        let mut candles = Vec::with_capacity(raw.len());
        for c in &raw {
            candles.push(Candle {
                symbol,
                interval,
                open_time: ms_to_utc(c.time_open)?,
                open: parse_decimal(&c.open, "candle.open")?,
                high: parse_decimal(&c.high, "candle.high")?,
                low: parse_decimal(&c.low, "candle.low")?,
                close: parse_decimal(&c.close, "candle.close")?,
                volume: parse_decimal(&c.vlm, "candle.vlm")?,
            });
        }

        // Oldest-first, keep the most recent `limit`.
        candles.sort_by_key(|c| c.open_time);
        if candles.len() > limit {
            let cut = candles.len() - limit;
            candles.drain(0..cut);
        }
        Ok(candles)
    }

    async fn fetch_ticker(&self, symbol: Symbol) -> Result<Ticker> {
        let ctx = self.fetch_perp_ctx(symbol).await?;
        let ts = Utc::now();

        // Mid: prefer the ctx mid, fall back to all_mids, then to mark price.
        let mid = match &ctx.mid_px {
            Some(m) => parse_decimal(m, "ctx.midPx")?,
            None => {
                let mids = self
                    .info
                    .all_mids()
                    .await
                    .map_err(|e| net_err("all_mids", e))?;
                match mids.get(symbol.as_venue_str()) {
                    Some(m) => parse_decimal(m, "all_mids")?,
                    None => parse_decimal(&ctx.mark_px, "ctx.markPx")?,
                }
            }
        };

        // Bid/ask from impact prices [bid, ask] when present; otherwise fall
        // back to the mid for both (HL doesn't always populate impactPxs).
        let (bid, ask) = match ctx.impact_pxs.as_ref() {
            Some(pxs) if pxs.len() >= 2 => (
                parse_decimal(&pxs[0], "ctx.impactPxs[0]")?,
                parse_decimal(&pxs[1], "ctx.impactPxs[1]")?,
            ),
            _ => (mid, mid),
        };

        let funding_rate = parse_decimal(&ctx.funding, "ctx.funding")?;

        Ok(Ticker {
            symbol,
            bid,
            ask,
            mid,
            funding_rate,
            ts,
        })
    }
}

/// Number of milliseconds in one candle interval.
fn interval_millis(interval: Interval) -> u64 {
    const MIN: u64 = 60_000;
    match interval {
        Interval::M1 => MIN,
        Interval::M5 => 5 * MIN,
        Interval::M15 => 15 * MIN,
        Interval::H1 => 60 * MIN,
        Interval::H4 => 4 * 60 * MIN,
        Interval::D1 => 24 * 60 * MIN,
    }
}

// --- structs for the raw metaAndAssetCtxs POST -----------------------------

#[derive(Debug, Deserialize)]
struct MetaUniverse {
    universe: Vec<UniverseAsset>,
}

#[derive(Debug, Deserialize)]
struct UniverseAsset {
    name: String,
}

/// One entry from the perps asset-context array (parallel to `universe`).
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct PerpCtx {
    funding: String,
    mark_px: String,
    #[serde(default)]
    mid_px: Option<String>,
    #[serde(default)]
    impact_pxs: Option<Vec<String>>,
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// Live Hyperliquid execution backend. Signs with the supplied wallet key.
///
/// Constructed from an api_url, a wallet private key (hex, with or without the
/// `0x` prefix), and the account address. The app reads the key from whatever
/// env var the config names and passes it here.
pub struct HyperliquidExecution {
    exchange: ExchangeClient,
    info: InfoClient,
    address: H160,
}

impl std::fmt::Debug for HyperliquidExecution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Never print the wallet key. Address is public, so it's fine.
        f.debug_struct("HyperliquidExecution")
            .field("address", &self.address)
            .finish_non_exhaustive()
    }
}

impl HyperliquidExecution {
    /// Build a live execution backend.
    ///
    /// * `api_url` — venue base URL (mainnet `https://api.hyperliquid.xyz`).
    /// * `private_key` — wallet/agent private key as a hex string.
    /// * `address` — the account (master) address orders/state are read for, as
    ///   a hex string (`0x...`).
    pub async fn new(
        api_url: impl AsRef<str>,
        private_key: impl AsRef<str>,
        address: impl AsRef<str>,
    ) -> Result<Self> {
        let base_url = base_url_from_api_url(api_url.as_ref());

        let wallet = LocalWallet::from_str(private_key.as_ref().trim_start_matches("0x"))
            .map_err(|e| Error::Auth(format!("invalid wallet private key: {e}")))?;

        let address = H160::from_str(address.as_ref().trim_start_matches("0x"))
            .map_err(|e| Error::Config(format!("invalid account address: {e}")))?;

        let exchange = ExchangeClient::new(None, wallet, Some(base_url), None, None)
            .await
            .map_err(|e| net_err("ExchangeClient::new", e))?;
        let info = InfoClient::new(None, Some(base_url))
            .await
            .map_err(|e| net_err("InfoClient::new", e))?;

        Ok(Self {
            exchange,
            info,
            address,
        })
    }

    /// Convert a Decimal to the `f64` the SDK order API consumes. The SDK
    /// re-stringifies and rounds to the asset's `szDecimals`/tick internally,
    /// so this lossy hop is the SDK's own contract, not ours.
    fn dec_to_f64(d: Decimal, field: &str) -> Result<f64> {
        use rust_decimal::prelude::ToPrimitive;
        d.to_f64()
            .ok_or_else(|| Error::Other(format!("could not represent {field} ({d}) as f64")))
    }
}

#[async_trait]
impl Execution for HyperliquidExecution {
    async fn place_order(&self, order: Order) -> Result<OrderResult> {
        let coin = order.symbol.as_venue_str();
        let is_buy = matches!(order.side, Side::Long);
        let sz = Self::dec_to_f64(order.size, "order.size")?;

        let status = match order.order_type {
            OrderType::Market => {
                // IOC limit at a slippage-padded price; reduce_only handled by
                // a separate path (see `flatten`). For an explicit reduce-only
                // market we still go through `market_open` semantics but set the
                // flag via a hand-built order below.
                if order.reduce_only {
                    let req = ClientOrderRequest {
                        asset: coin.to_string(),
                        is_buy,
                        reduce_only: true,
                        // Aggressive price: market_open computes one from
                        // slippage, but for a reduce-only market we pin an
                        // extreme limit so the IOC sweeps. Use 0 / huge so the
                        // SDK still rounds to tick.
                        limit_px: aggressive_px(is_buy),
                        sz,
                        cloid: None,
                        order_type: ClientOrder::Limit(ClientLimit {
                            tif: "Ioc".to_string(),
                        }),
                    };
                    self.exchange
                        .order(req, None)
                        .await
                        .map_err(|e| net_err("order(reduce-only market)", e))?
                } else {
                    let params = MarketOrderParams {
                        asset: coin,
                        is_buy,
                        sz,
                        px: None,
                        slippage: None, // SDK default 5%
                        cloid: None,
                        wallet: None,
                    };
                    self.exchange
                        .market_open(params)
                        .await
                        .map_err(|e| net_err("market_open", e))?
                }
            }
            OrderType::Limit { price } => {
                let req = ClientOrderRequest {
                    asset: coin.to_string(),
                    is_buy,
                    reduce_only: order.reduce_only,
                    limit_px: Self::dec_to_f64(price, "order.price")?,
                    sz,
                    cloid: None,
                    order_type: ClientOrder::Limit(ClientLimit {
                        tif: "Gtc".to_string(),
                    }),
                };
                self.exchange
                    .order(req, None)
                    .await
                    .map_err(|e| net_err("order(limit)", e))?
            }
        };

        order_result_from_status(status, order.symbol, order.side, order.client_id)
    }

    async fn cancel_order(&self, order_id: &str) -> Result<()> {
        // Our order ids are the venue oid as a decimal string. We don't carry
        // the coin alongside, so try cancelling against each tradable symbol;
        // the matching one succeeds.
        let oid: u64 = order_id
            .parse()
            .map_err(|_| Error::NotFound(format!("order id {order_id:?} is not a numeric oid")))?;

        let mut last_err: Option<String> = None;
        for symbol in Symbol::ALL {
            let req = ClientCancelRequest {
                asset: symbol.as_venue_str().to_string(),
                oid,
            };
            match self.exchange.cancel(req, None).await {
                Ok(ExchangeResponseStatus::Ok(_)) => return Ok(()),
                Ok(ExchangeResponseStatus::Err(e)) => last_err = Some(e),
                Err(e) => last_err = Some(e.to_string()),
            }
        }
        Err(Error::VenueRejected(format!(
            "cancel oid {oid} rejected: {}",
            last_err.unwrap_or_else(|| "unknown".into())
        )))
    }

    async fn flatten(&self, symbol: Symbol) -> Result<Option<OrderResult>> {
        // Determine current position; if flat, nothing to do.
        let state = self.fetch_account_state().await?;
        let Some(pos) = state.position(symbol) else {
            return Ok(None);
        };
        if pos.size.is_zero() {
            return Ok(None);
        }

        // Reduce-only IOC closing the full size, via the SDK helper (it looks
        // up the live position, picks the correct closing side, and rounds).
        let params = MarketCloseParams {
            asset: symbol.as_venue_str(),
            sz: None, // close entire position
            px: None,
            slippage: None,
            cloid: None,
            wallet: None,
        };
        let status = self
            .exchange
            .market_close(params)
            .await
            .map_err(|e| net_err("market_close", e))?;

        // The closing order's side is the opposite of the position side.
        let closing_side = pos.side.opposite();
        order_result_from_status(status, symbol, closing_side, None).map(Some)
    }

    async fn fetch_account_state(&self) -> Result<AccountState> {
        let state = self
            .info
            .user_state(self.address)
            .await
            .map_err(|e| net_err("user_state", e))?;

        let equity = parse_decimal(&state.margin_summary.account_value, "accountValue")?;
        let available_balance = parse_decimal(&state.withdrawable, "withdrawable")?;

        let mut positions = Vec::with_capacity(state.asset_positions.len());
        for ap in &state.asset_positions {
            let p = &ap.position;
            let symbol = match Symbol::from_str(&p.coin) {
                Ok(s) => s,
                // Ignore positions in markets the bot doesn't model (it only
                // trades BTC/ETH); they shouldn't exist, but be defensive.
                Err(_) => continue,
            };

            let szi = parse_decimal(&p.szi, "position.szi")?;
            if szi.is_zero() {
                continue;
            }
            // szi sign carries direction; size is always positive in the domain.
            let side = if szi.is_sign_negative() {
                Side::Short
            } else {
                Side::Long
            };
            let size = szi.abs();

            let entry_price = match &p.entry_px {
                Some(px) => parse_decimal(px, "position.entryPx")?,
                None => Decimal::ZERO,
            };
            let unrealized_pnl = parse_decimal(&p.unrealized_pnl, "position.unrealizedPnl")?;
            let leverage = Decimal::from(p.leverage.value);

            positions.push(Position {
                symbol,
                side,
                size,
                entry_price,
                unrealized_pnl,
                leverage,
            });
        }

        Ok(AccountState {
            equity,
            available_balance,
            positions,
        })
    }
}

/// An extreme limit price for a reduce-only IOC "market" sweep: very high to
/// buy, near-zero to sell. The SDK rounds this to the asset tick; the IOC
/// nature means it fills at the book, not at this number.
fn aggressive_px(is_buy: bool) -> f64 {
    if is_buy {
        // Large but finite; HL rejects absurd values, so cap reasonably high.
        50_000_000.0
    } else {
        // Smallest representable positive tick-ish price.
        0.000_001
    }
}

/// Translate an [`ExchangeResponseStatus`] into a core [`OrderResult`], mapping
/// venue-side rejections to [`Error::VenueRejected`].
fn order_result_from_status(
    status: ExchangeResponseStatus,
    symbol: Symbol,
    side: Side,
    client_id: Option<String>,
) -> Result<OrderResult> {
    let ts = Utc::now();
    let resp = match status {
        ExchangeResponseStatus::Ok(resp) => resp,
        ExchangeResponseStatus::Err(e) => return Err(Error::VenueRejected(e)),
    };

    let data = resp
        .data
        .ok_or_else(|| Error::Deserialize("exchange response had no data".into()))?;

    let mut order_id = String::new();
    let mut filled_size = Decimal::ZERO;
    let mut notional = Decimal::ZERO; // sum(size*price) for VWAP
    let mut fills: Vec<Fill> = Vec::new();

    for st in data.statuses {
        match st {
            ExchangeDataStatus::Filled(f) => {
                order_id = f.oid.to_string();
                let size = parse_decimal(&f.total_sz, "filled.totalSz")?;
                let price = parse_decimal(&f.avg_px, "filled.avgPx")?;
                filled_size += size;
                notional += size * price;
                fills.push(Fill {
                    size,
                    price,
                    // The exchange ack does not break out a per-fill fee; fee is
                    // reconciled separately via user fills. Report zero here.
                    fee: Decimal::ZERO,
                    ts,
                });
            }
            ExchangeDataStatus::Resting(r) => {
                // A resting (unfilled) order: record its id, no fill yet.
                order_id = r.oid.to_string();
            }
            ExchangeDataStatus::Error(e) => return Err(Error::VenueRejected(e)),
            ExchangeDataStatus::Success
            | ExchangeDataStatus::WaitingForFill
            | ExchangeDataStatus::WaitingForTrigger => {}
        }
    }

    let avg_price = if filled_size.is_zero() {
        Decimal::ZERO
    } else {
        notional / filled_size
    };

    Ok(OrderResult {
        order_id,
        client_id,
        symbol,
        side,
        filled_size,
        avg_price,
        fee: Decimal::ZERO,
        fills,
        ts,
    })
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    const MAINNET: &str = "https://api.hyperliquid.xyz";

    #[test]
    fn parse_decimal_ok() {
        assert_eq!(
            parse_decimal("123.45", "x").unwrap(),
            Decimal::new(12345, 2)
        );
        assert!(parse_decimal("not-a-number", "x").is_err());
    }

    #[test]
    fn base_url_mapping() {
        assert!(matches!(base_url_from_api_url(MAINNET), BaseUrl::Mainnet));
        assert!(matches!(
            base_url_from_api_url("https://api.hyperliquid-testnet.xyz"),
            BaseUrl::Testnet
        ));
        // Unknown URLs default to mainnet.
        assert!(matches!(
            base_url_from_api_url("https://example.com"),
            BaseUrl::Mainnet
        ));
    }

    #[test]
    fn interval_millis_values() {
        assert_eq!(interval_millis(Interval::M1), 60_000);
        assert_eq!(interval_millis(Interval::H1), 3_600_000);
        assert_eq!(interval_millis(Interval::D1), 86_400_000);
    }

    /// Live test against the PUBLIC Hyperliquid info API. Ignored by default so
    /// CI stays offline; run with:
    ///   cargo test -p hyperbot-connector --  --ignored --nocapture live_btc
    #[tokio::test]
    #[ignore = "hits the live Hyperliquid public API"]
    async fn live_btc_candles_and_ticker() {
        let md = HyperliquidMarketData::new(MAINNET)
            .await
            .expect("construct market data");

        let candles = md
            .fetch_candles(Symbol::Btc, Interval::H1, 5)
            .await
            .expect("fetch candles");
        assert!(!candles.is_empty(), "expected at least one BTC candle");
        // Oldest-first ordering.
        for w in candles.windows(2) {
            assert!(w[0].open_time <= w[1].open_time, "candles not oldest-first");
        }
        assert!(candles.len() <= 5);
        let last = candles.last().unwrap();
        println!(
            "BTC last 1h candle @ {}: O={} H={} L={} C={} V={}",
            last.open_time, last.open, last.high, last.low, last.close, last.volume
        );

        let ticker = md.fetch_ticker(Symbol::Btc).await.expect("fetch ticker");
        assert!(ticker.mid > Decimal::ZERO, "BTC mid should be positive");
        assert!(ticker.bid <= ticker.ask, "bid must not exceed ask");
        println!(
            "BTC ticker: bid={} ask={} mid={} funding={} ts={}",
            ticker.bid, ticker.ask, ticker.mid, ticker.funding_rate, ticker.ts
        );
    }
}
