//! Paper-execution simulator.
//!
//! [`PaperExecution`] implements [`Execution`] against **real** prices pulled
//! from an injected [`MarketData`] feed, while tracking a synthetic account in
//! memory. It is the paper-mode counterpart to the live Hyperliquid backend and
//! satisfies the exact same contract, so the orchestrator is identical in both
//! modes.
//!
//! ## Fill model (assumptions)
//!
//! * Every order is treated as a **taker market order**. We fetch the current
//!   [`Ticker`] for the symbol and fill the whole size at the **mid adjusted by
//!   slippage** on the aggressing side: a buy lifts the mid up by
//!   `slippage_bps`, a sell pushes it down. Default slippage is 5 bps.
//! * A **taker fee** (default 4.5 bps — Hyperliquid's taker tier) is charged on
//!   the notional of every fill and debited from cash.
//! * Realized PnL is booked whenever a fill **reduces** an existing position.
//!
//! ## Account accounting
//!
//! Cash is the realized balance (start equity ± realized PnL − fees ±
//! open/close cash flows handled implicitly through PnL). Equity is
//! `cash + Σ unrealized PnL` of open positions marked at the current real mid.
//! Because the mandate is 1x leverage, margin used == open notional and
//! `available_balance = cash − margin_used` (floored at zero).
//!
//! All money/size math is [`Decimal`]; no `f64` ever touches the books.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::Utc;
use hyperbot_core::{
    AccountState, Decimal, Error, Execution, Fill, MarketData, Order, OrderResult, OrderType,
    Position, Result, Side, Symbol,
};
use rust_decimal::prelude::Signed;
use rust_decimal_macros::dec;
use tokio::sync::Mutex;
use tracing::debug;

/// One basis point as a fraction (`0.0001`).
fn bps(n: Decimal) -> Decimal {
    n / dec!(10000)
}

/// An open position in the simulator's books. `size` is signed: positive =
/// long, negative = short. Kept signed internally so add/reduce/flip math is a
/// single code path; converted to the domain's unsigned `size` + `side` on the
/// way out.
#[derive(Debug, Clone)]
struct SimPosition {
    /// Signed size in base units (+ long, − short).
    signed_size: Decimal,
    /// Average entry price of the currently open size.
    entry_price: Decimal,
}

impl SimPosition {
    fn side(&self) -> Side {
        if self.signed_size.is_sign_negative() {
            Side::Short
        } else {
            Side::Long
        }
    }
}

/// Mutable simulator books behind a single lock.
#[derive(Debug)]
struct Books {
    /// Realized cash balance (USDC).
    cash: Decimal,
    /// Open positions keyed by symbol (entries with zero size are removed).
    positions: HashMap<Symbol, SimPosition>,
    /// Lifetime realized PnL (USDC), gross of fees. For the shutdown summary.
    realized_pnl: Decimal,
    /// Total fees paid (USDC).
    fees_paid: Decimal,
    /// Monotonic order-id counter.
    next_order_id: u64,
}

/// Paper execution backend: simulated fills against a real price feed.
pub struct PaperExecution {
    market_data: Arc<dyn MarketData>,
    slippage: Decimal,
    taker_fee: Decimal,
    books: Mutex<Books>,
}

impl std::fmt::Debug for PaperExecution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PaperExecution")
            .field("slippage", &self.slippage)
            .field("taker_fee", &self.taker_fee)
            .finish_non_exhaustive()
    }
}

impl PaperExecution {
    /// Construct a simulator starting with `start_equity` cash, filling against
    /// the supplied real `market_data`. Slippage and taker fee are supplied in
    /// **basis points**.
    pub fn new(
        start_equity: Decimal,
        market_data: Arc<dyn MarketData>,
        slippage_bps: Decimal,
        taker_fee_bps: Decimal,
    ) -> Self {
        PaperExecution {
            market_data,
            slippage: bps(slippage_bps),
            taker_fee: bps(taker_fee_bps),
            books: Mutex::new(Books {
                cash: start_equity,
                positions: HashMap::new(),
                realized_pnl: Decimal::ZERO,
                fees_paid: Decimal::ZERO,
                next_order_id: 1,
            }),
        }
    }

    /// Compute the slippage-adjusted fill price for an aggressing order side.
    fn fill_price(&self, mid: Decimal, side: Side) -> Decimal {
        match side {
            // A buy lifts the offer: pay up.
            Side::Long => mid * (Decimal::ONE + self.slippage),
            // A sell hits the bid: receive less.
            Side::Short => mid * (Decimal::ONE - self.slippage),
        }
    }

    /// Mark-to-market unrealized PnL for a signed position at `mark`.
    fn unrealized(signed_size: Decimal, entry: Decimal, mark: Decimal) -> Decimal {
        // (mark - entry) * signed_size works for both directions because size
        // carries the sign.
        (mark - entry) * signed_size
    }

    /// Core fill logic against the books. Returns (filled_size, fill_price, fee).
    /// `desired_signed_delta` is the signed change the order requests
    /// (+ for a buy, − for a sell). Applies reduce-only capping, updates the
    /// position, books realized PnL on reductions, and debits the fee.
    ///
    /// Returns an error only for genuinely rejected orders (e.g. reduce-only
    /// while flat).
    fn apply_fill(
        books: &mut Books,
        symbol: Symbol,
        desired_signed_delta: Decimal,
        fill_price: Decimal,
        reduce_only: bool,
        taker_fee: Decimal,
    ) -> Result<(Decimal, Decimal)> {
        let existing = books.positions.get(symbol_key(symbol)).cloned();

        // Determine the actual signed delta after reduce-only capping.
        let signed_delta = if reduce_only {
            match &existing {
                None => {
                    return Err(Error::VenueRejected(
                        "reduce-only order rejected: position is flat".into(),
                    ));
                }
                Some(pos) => {
                    // Must be opposite the position and may not exceed its size,
                    // and may never flip.
                    if pos.signed_size.is_sign_positive() && desired_signed_delta >= Decimal::ZERO {
                        return Err(Error::VenueRejected(
                            "reduce-only order would increase a long".into(),
                        ));
                    }
                    if pos.signed_size.is_sign_negative() && desired_signed_delta <= Decimal::ZERO {
                        return Err(Error::VenueRejected(
                            "reduce-only order would increase a short".into(),
                        ));
                    }
                    // Cap magnitude to the open size (no flip).
                    let max_reduce = pos.signed_size.abs();
                    let mag = desired_signed_delta.abs().min(max_reduce);
                    // Sign is opposite the position.
                    -pos.signed_size.signum() * mag
                }
            }
        } else {
            desired_signed_delta
        };

        if signed_delta.is_zero() {
            return Err(Error::VenueRejected("order fills zero size".into()));
        }

        let abs_filled = signed_delta.abs();
        let fee = abs_filled * fill_price * taker_fee;
        books.cash -= fee;
        books.fees_paid += fee;

        match existing {
            None => {
                // Opening a fresh position.
                books.positions.insert(
                    symbol,
                    SimPosition {
                        signed_size: signed_delta,
                        entry_price: fill_price,
                    },
                );
            }
            Some(mut pos) => {
                let same_dir = (pos.signed_size.is_sign_positive()
                    == signed_delta.is_sign_positive())
                    || pos.signed_size.is_zero();

                if same_dir {
                    // Adding to the position: weighted-average the entry.
                    let old_notional = pos.entry_price * pos.signed_size.abs();
                    let add_notional = fill_price * abs_filled;
                    let new_size = pos.signed_size + signed_delta;
                    pos.entry_price = (old_notional + add_notional) / new_size.abs();
                    pos.signed_size = new_size;
                    books.positions.insert(symbol, pos);
                } else {
                    // Opposing: reduce, possibly close, possibly flip.
                    let closing = pos.signed_size.abs().min(abs_filled);
                    // Realized PnL on the closed portion. For a long position
                    // (signed_size > 0) we sell to reduce; PnL = (exit-entry)*qty.
                    // For a short, PnL = (entry-exit)*qty. The sign of
                    // pos.signed_size gives the right direction:
                    let pnl = (fill_price - pos.entry_price) * pos.signed_size.signum() * closing;
                    books.cash += pnl;
                    books.realized_pnl += pnl;

                    let remaining = pos.signed_size.abs() - abs_filled;
                    if remaining > Decimal::ZERO {
                        // Partial reduction: same side, entry unchanged.
                        pos.signed_size = pos.signed_size.signum() * remaining;
                        books.positions.insert(symbol, pos);
                    } else if remaining.is_zero() {
                        // Fully closed.
                        books.positions.remove(symbol_key(symbol));
                    } else {
                        // Flip: closed the old side entirely, open the remainder
                        // on the new side at the fill price.
                        let flip_size = abs_filled - pos.signed_size.abs();
                        let new_signed = signed_delta.signum() * flip_size;
                        books.positions.insert(
                            symbol,
                            SimPosition {
                                signed_size: new_signed,
                                entry_price: fill_price,
                            },
                        );
                    }
                }
            }
        }

        Ok((abs_filled, fee))
    }

    fn next_id(books: &mut Books) -> String {
        let id = books.next_order_id;
        books.next_order_id += 1;
        format!("paper-{id}")
    }
}

/// Helper so `HashMap::get`/`remove` take a `&Symbol` ergonomically.
fn symbol_key(symbol: Symbol) -> &'static Symbol {
    match symbol {
        Symbol::Btc => &Symbol::Btc,
        Symbol::Eth => &Symbol::Eth,
    }
}

#[async_trait]
impl Execution for PaperExecution {
    async fn place_order(&self, order: Order) -> Result<OrderResult> {
        // Only market orders are simulated in v1. A limit order is filled as if
        // marketable (taker) — we still price from the live mid; the limit price
        // is informational here.
        if let OrderType::Limit { .. } = order.order_type {
            debug!(
                symbol = %order.symbol,
                "paper: limit order treated as marketable taker fill in v1"
            );
        }

        let ticker = self.market_data.fetch_ticker(order.symbol).await?;
        if ticker.mid <= Decimal::ZERO {
            return Err(Error::Other(format!(
                "paper: non-positive mid {} for {}",
                ticker.mid, order.symbol
            )));
        }
        let fill_price = self.fill_price(ticker.mid, order.side);
        let desired_signed_delta = order.side.sign() * order.size;

        let mut books = self.books.lock().await;
        let (filled_size, fee) = Self::apply_fill(
            &mut books,
            order.symbol,
            desired_signed_delta,
            fill_price,
            order.reduce_only,
            self.taker_fee,
        )?;
        let order_id = Self::next_id(&mut books);
        drop(books);

        let ts = Utc::now();
        let fill = Fill {
            size: filled_size,
            price: fill_price,
            fee,
            ts,
        };
        Ok(OrderResult {
            order_id,
            client_id: order.client_id,
            symbol: order.symbol,
            side: order.side,
            filled_size,
            avg_price: fill_price,
            fee,
            fills: vec![fill],
            ts,
        })
    }

    async fn cancel_order(&self, _order_id: &str) -> Result<()> {
        // No resting orders in v1 — everything fills immediately.
        Ok(())
    }

    async fn flatten(&self, symbol: Symbol) -> Result<Option<OrderResult>> {
        // Read current position size/side under the lock, then place a
        // reduce-only closing order for the full size.
        let (close_side, close_size) = {
            let books = self.books.lock().await;
            match books.positions.get(symbol_key(symbol)) {
                Some(pos) if !pos.signed_size.is_zero() => {
                    (pos.side().opposite(), pos.signed_size.abs())
                }
                _ => return Ok(None),
            }
        };

        let order = Order::market(symbol, close_side, close_size).reduce_only(true);
        let result = self.place_order(order).await?;
        Ok(Some(result))
    }

    async fn fetch_account_state(&self) -> Result<AccountState> {
        // Snapshot the books, then mark each open position at the current real
        // mid to compute unrealized PnL and equity.
        let (cash, sim_positions): (Decimal, Vec<(Symbol, SimPosition)>) = {
            let books = self.books.lock().await;
            (
                books.cash,
                books
                    .positions
                    .iter()
                    .map(|(s, p)| (*s, p.clone()))
                    .collect(),
            )
        };

        let mut positions = Vec::with_capacity(sim_positions.len());
        let mut total_unrealized = Decimal::ZERO;
        let mut margin_used = Decimal::ZERO;

        for (symbol, pos) in sim_positions {
            let ticker = self.market_data.fetch_ticker(symbol).await?;
            let mark = ticker.mid;
            let upnl = Self::unrealized(pos.signed_size, pos.entry_price, mark);
            total_unrealized += upnl;
            // 1x mandate: margin used == current notional at the mark.
            margin_used += pos.signed_size.abs() * mark;
            positions.push(Position {
                symbol,
                side: pos.side(),
                size: pos.signed_size.abs(),
                entry_price: pos.entry_price,
                unrealized_pnl: upnl,
                leverage: Decimal::ONE,
            });
        }

        let equity = cash + total_unrealized;
        let available_balance = (cash - margin_used).max(Decimal::ZERO);

        Ok(AccountState {
            equity,
            available_balance,
            positions,
        })
    }
}

impl PaperExecution {
    /// Realized PnL and fees booked so far — for the shutdown summary. Returns
    /// `(realized_pnl, fees_paid, cash)`.
    pub async fn pnl_summary(&self) -> (Decimal, Decimal, Decimal) {
        let books = self.books.lock().await;
        (books.realized_pnl, books.fees_paid, books.cash)
    }
}
