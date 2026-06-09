# Hyperbot

[![CI](https://github.com/PetrJanousek/hyperbot/actions/workflows/ci.yml/badge.svg)](https://github.com/PetrJanousek/hyperbot/actions/workflows/ci.yml)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg)](#license)
[![Rust](https://img.shields.io/badge/rust-2021-orange.svg)](https://www.rust-lang.org/)

A small, **production-shaped** automated trading bot for [Hyperliquid](https://hyperliquid.xyz),
written in async Rust. It runs a long-biased **range mean-reversion** strategy on
BTC and ETH perpetuals, behind a hard risk engine with a kill-switch.

The point of this project is not the strategy — it's the **architecture**. Hyperbot
is built the way a real trading system should be: the decision logic, the risk
limits, and the exchange are decoupled behind async traits, so the *exact same
code path* runs in paper mode (real prices, simulated fills) and live mode (real
funds). Money is `Decimal` end to end — never `f64`.

> **Safety first.** The default mode is **PAPER**: it trades against real
> Hyperliquid market data but simulates execution, so no real funds are ever at
> risk. LIVE mode refuses to start without an explicit `--i-understand-live-risk`
> flag.

---

## Why this exists / what it demonstrates

This is a portfolio project. If you're reviewing it as an engineer, here's what
it's meant to show:

- **Clean architecture under real constraints.** A 5-crate Cargo workspace with a
  dependency-light *contract* crate at the center. Every seam (data, strategy,
  risk, execution) is an async trait; concrete implementations are swapped by
  config, not by `#[cfg]` or forks.
- **Correctness where it matters.** All prices, sizes, and PnL are
  [`rust_decimal::Decimal`]. Floating-point rounding has no place near money, and
  the type system enforces that.
- **Risk as a first-class, isolated component.** Position sizing, a leverage cap,
  a daily-loss halt, and a drawdown kill-switch live in one crate that is the sole
  authority on "how big" and "may I trade at all" — and it's the most heavily
  unit-tested part of the codebase.
- **Testability by design.** The strategy is a pure function of
  `(params, market context, holding timer)`; the risk engine's time-dependent
  logic is injectable. ~40 unit/integration tests run with no network.

---

## Architecture

The architecture's one core idea: **market data is separate from execution.**
Paper and live modes share the *same* real price feed and differ only in their
`Execution` implementation. That's what makes "paper trade against real prices" a
type-enforced capability rather than a flag.

```
                          ┌──────────────────────────────────────┐
                          │              hyperbot-app             │
                          │   orchestration loop (every N secs)   │
                          │                                       │
                          │  account → guards → stops → strategy  │
                          │           → risk → execution          │
                          └───────────────────────────────────────┘
                              │          │          │         │
              ┌───────────────┘          │          │         └───────────────┐
              │ implements               │ uses     │ uses                     │ implements
              ▼                          ▼          ▼                          ▼
    ┌───────────────────┐   ┌───────────────────────────┐   ┌───────────────────────────┐
    │  MarketData       │   │       hyperbot-strategy    │   │        hyperbot-risk       │
    │  (real feed)      │   │   RangeMeanReversion       │   │       HardRiskEngine       │
    │                   │   │   SMA/Bollinger/RSI/ADX    │   │  sizing · leverage cap ·   │
    │                   │   │   regime filter + stops    │   │  daily halt · kill-switch  │
    └─────────┬─────────┘   └─────────────┬──────────────┘   └──────────────┬─────────────┘
              │                           │ Signal                          │ RiskDecision
              │                           ▼                                 ▼
              │                  ┌──────────────────────────────────────────────────┐
              │                  │                  hyperbot-core                    │
              │                  │   the shared CONTRACT — no business logic:        │
              │                  │   • domain types (Order, Position, Ticker, …)     │
              │                  │   • async traits: MarketData / Strategy /         │
              │                  │     RiskEngine / Execution                        │
              │                  │   • Signal, RiskDecision, config, Decimal re-export│
              │                  └──────────────────────────────────────────────────┘
              │                           ▲                          ▲
              │                           │ implements               │
              ▼                           │                          │
    ┌───────────────────────────────────────────────┐   ┌───────────────────────────────┐
    │              Execution backends                │   │     hyperbot-connector        │
    │  ┌─────────────────┐   ┌────────────────────┐  │   │  Hyperliquid adapter over the │
    │  │ PaperExecution  │   │ HyperliquidExecution│ │◄──┤  official rust SDK: real      │
    │  │ (app crate):    │   │ (connector crate):  │  │   │  MarketData feed + live       │
    │  │ simulated fills │   │ signs w/ agent wallet│ │   │  signed Execution             │
    │  │ vs. real prices │   │                     │  │   │                               │
    │  └─────────────────┘   └────────────────────┘  │   └───────────────────────────────┘
    └────────────────────────────────────────────────┘
```

### Crates

| Crate | Role | Notes |
|-------|------|-------|
| **`core`** | The contract: domain types + the four async traits everything implements against. | Deliberately dependency-light. No business logic — just the shared vocabulary. |
| **`strategy`** | `RangeMeanReversion` — the trading logic. | Regime filter (ADX + SMA slope), Bollinger entries, RSI confirmation, ATR/swing-low stops. All indicators hand-rolled on `Decimal`. |
| **`risk`** | `HardRiskEngine` — the sole authority on sizing and hard limits. | Sizes from stop distance, caps leverage, halts on daily loss, kills on drawdown. Heavily tested. |
| **`connector`** | Hyperliquid integration. | Real `MarketData` feed (both modes) + live signed `Execution`. Thin adapter over the official SDK. |
| **`app`** | The binary: config, the paper simulator, and the orchestration loop. | Wires one concrete impl of each trait together based on `Mode`. |

---

## The trading loop

Every `poll_interval_secs`, the engine runs one tick:

1. **Fetch account state** (equity, balance, open positions) and update the
   high-water mark.
2. **Portfolio guards** — check the kill-switch and daily-loss halt *before*
   anything else. A tripped kill-switch flattens everything and locks the bot.
3. **Protective stops** — if a recorded stop has been breached by the real mid,
   force a reduce-only exit.
4. **Strategy** — build the market context (snapshots, candle history, positions)
   and ask the strategy for per-symbol signals.
5. **Risk** — every signal is sized and vetted by the risk engine. The strategy
   *never* sizes a position; it only proposes a direction and a stop.
6. **Execute** — approved orders go to whichever `Execution` backend the mode
   selected. New entries also record their protective stop.

A transient error in a tick (e.g. a network blip) is logged and the loop
continues to the next tick — it never crashes the bot.

## The strategy, briefly

Long-biased range mean-reversion on ~1h candles:

- **Regime filter first.** Only trade when the market is *ranging*, not trending —
  fading a trend is the ruin path. A high **ADX** *or* a steep normalised **SMA
  slope** means "stand aside."
- **Mean + bands.** `SMA(20)` is the mean; Bollinger bands at `mean ± 2σ`.
- **Entry.** Go long when price pokes the lower band and `RSI ≤ 35` confirms
  oversold. (Symmetric shorts exist behind a flag, off by default.)
- **Stop.** Mandatory protective stop at the safer of an ATR-based level and the
  recent swing low. The risk engine sizes the trade from the entry→stop distance.
- **Exit.** On mean reversion (take-profit), a regime break against the position,
  or a max holding time.

Every indicator (SMA, stddev, ATR, RSI, ADX — all Wilder-smoothed) is implemented
from scratch on `Decimal` in `strategy/src/lib.rs`, and unit-tested.

## Risk engine

`HardRiskEngine` is the only thing that decides position size or whether a trade
may happen at all:

- **Sizing:** `size = (equity × max_risk_per_trade_pct) / stop_distance`.
- **Leverage cap:** clamps size down to keep notional ≤ `equity × max_leverage`
  (default 1×) — never rejects for leverage, just trades smaller.
- **Daily-loss halt:** at −4% from the day's opening equity, blocks *new* entries
  (exits still allowed). Resets on a new UTC day.
- **Drawdown kill-switch:** at −20% from the all-time high-water mark, flattens
  everything and **latches** — it stays tripped through a recovery until a human
  resets it.

Exits and reduce-only orders are always permitted, even while halted or
kill-switched, because they reduce risk.

---

## Quick start

```bash
# Build everything
cargo build --release

# Run the test suite (no network required)
cargo test --workspace

# Run in PAPER mode against real Hyperliquid prices (safe — no real funds)
cp app/config.example.toml config.toml
cargo run --release -- --config config.toml
# or just `cargo run --release` — with no config it defaults to PAPER.
```

You'll see a per-tick status line: current prices, equity, drawdown, the guard
state, open positions, and any action taken.

### Configuration

Copy `app/config.example.toml` and edit. The defaults are sensible and safe:

```toml
mode = "paper"                         # "paper" | "live"
api_url = "https://api.hyperliquid.xyz"
poll_interval_secs = 15
candle_interval = "1h"
candle_lookback = 100

[paper]
start_equity = "1000"                  # simulated USDC
slippage_bps = "5"
taker_fee_bps = "4.5"

[risk]
max_risk_per_trade_pct = "0.02"        # 2% of bankroll per trade
daily_loss_limit_pct   = "0.04"        # -4% halts new entries
max_drawdown_pct       = "0.20"        # -20% trips the kill-switch
max_leverage           = "1"           # 1x
allowed_symbols        = ["Btc", "Eth"]
```

Decimal values are quoted strings so they parse **exactly** — no `f64` anywhere.

### Going live (optional, real funds)

LIVE mode is gated behind an explicit flag and never logs or stores your key:

```bash
export HYPERBOT_WALLET_KEY="0x..."     # agent wallet private key, read at runtime
cargo run --release -- --mode live --i-understand-live-risk
```

The private key is read from the env var named in your config, used to sign, and
**never** written to disk or logs. Without `--i-understand-live-risk`, LIVE mode
refuses to start.

---

## Project layout

```
hyperbot/
├── core/        # the contract: domain types + async traits (no logic)
├── strategy/    # RangeMeanReversion + hand-rolled indicators
├── risk/        # HardRiskEngine: sizing + hard limits + kill-switch
├── connector/   # Hyperliquid adapter (real feed + live execution)
└── app/         # binary: config, paper simulator, orchestration loop
```

## Tech

Rust 2021 · `tokio` (async) · `async-trait` · `rust_decimal` · `serde`/`toml` ·
`tracing` · `clap` · the official `hyperliquid_rust_sdk`.

## Status & scope

This is a focused demonstration project, not a turnkey money printer. Known scope
boundaries, called out honestly:

- The **paper simulator** fills at the current mid plus configured slippage; it
  does not model order-book depth or partial fills.
- **Protective stops** are enforced by the running loop. In live trading you'd
  additionally rest a real trigger order on the exchange so the position is
  protected even if the process is down — this is marked as a `TODO(live)` in the
  engine.
- The strategy and its defaults are illustrative. **Nothing here is financial
  advice**, and past/simulated performance implies nothing about the future.

---

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

[`rust_decimal::Decimal`]: https://docs.rs/rust_decimal
