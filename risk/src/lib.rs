//! Risk engine: position sizing and enforcement of the hard risk rules.
//!
//! [`HardRiskEngine`] is the SOLE authority on position sizing and the hard
//! limits for the bot. It implements [`RiskEngine`](hyperbot_core::RiskEngine)
//! against the `hyperbot_core` contract:
//!
//! * **Position sizing** from stop distance and `max_risk_per_trade_pct`.
//! * **1x leverage cap** (clamps size down rather than rejecting).
//! * **BTC/ETH allow-list** (whatever `allowed_symbols` says).
//! * **Daily -4% loss halt** (blocks new entries; exits still allowed).
//! * **-20% drawdown kill-switch** with high-water-mark tracking and a
//!   manual-reset lock.
//!
//! ## All-clear sentinel
//!
//! [`RiskDecision`] has no explicit "Ok" variant. When
//! [`check_guards`](RiskEngine::check_guards) finds no tripwire breached it
//! returns [`RiskDecision::Reject`] with the exact reason string
//! [`GUARDS_CLEAR`] (`"guards: clear"`). Callers MUST treat that specific
//! string as "all clear, proceed" — it is NOT a real rejection. Any other
//! `Reject`/`Halt`/`KillSwitch` from `check_guards` is meaningful.

use async_trait::async_trait;
use chrono::{DateTime, NaiveDate, Utc};
use hyperbot_core::{
    AccountState, Order, Result, RiskDecision, RiskEngine, RiskParams, Side, Signal, Symbol, Ticker,
};
use rust_decimal::Decimal;

/// The all-clear sentinel returned by [`HardRiskEngine::check_guards`] when no
/// guard is tripped. Callers should treat a [`RiskDecision::Reject`] carrying
/// exactly this reason as "proceed", not as a real rejection.
pub const GUARDS_CLEAR: &str = "guards: clear";

/// Notional floor (in quote currency, USDC): orders whose notional value is
/// below this are rejected as dust rather than emitted.
fn min_notional() -> Decimal {
    // One whole unit of quote currency. Anything smaller is not worth sending.
    Decimal::ONE
}

/// Tripwire state tracked across calls. Separated out so the time-dependent
/// logic can be unit-tested with controlled timestamps.
#[derive(Debug, Clone, Default)]
struct GuardState {
    /// Whether tracking has been initialized (first call seeds the anchors).
    initialized: bool,
    /// Highest equity ever observed (ratchets up; never down).
    high_water_mark: Decimal,
    /// Equity at the start of the current UTC trading day.
    daily_anchor: Decimal,
    /// The UTC date `daily_anchor` was set for.
    anchor_date: Option<NaiveDate>,
    /// `true` once the kill-switch has tripped; stays set until manual reset.
    locked: bool,
}

/// Hard-rule risk engine. Holds tripwire state (high-water mark, daily anchor,
/// locked flag) between ticks.
#[derive(Debug, Default)]
pub struct HardRiskEngine {
    params: RiskParams,
    guards: GuardState,
}

impl HardRiskEngine {
    /// Construct with the given risk parameters.
    pub fn new(params: RiskParams) -> Self {
        HardRiskEngine {
            params,
            guards: GuardState::default(),
        }
    }

    /// The configured risk parameters.
    pub fn params(&self) -> &RiskParams {
        &self.params
    }

    /// Whether the kill-switch is currently latched.
    pub fn is_locked(&self) -> bool {
        self.guards.locked
    }

    fn symbol_allowed(&self, symbol: Symbol) -> bool {
        self.params.allowed_symbols.contains(&symbol)
    }

    /// Size an `Enter` and turn it into a concrete order, or reject it.
    ///
    /// All math is on [`Decimal`]; no `f64` ever touches money.
    fn evaluate_enter(
        &self,
        side: Side,
        stop_price: Decimal,
        account_state: &AccountState,
        ticker: &Ticker,
    ) -> RiskDecision {
        let symbol = ticker.symbol;

        // 1. Symbol allow-list.
        if !self.symbol_allowed(symbol) {
            return RiskDecision::Reject {
                reason: format!("symbol {symbol} not in allow-list"),
            };
        }

        let mid = ticker.mid;
        if mid <= Decimal::ZERO {
            return RiskDecision::Reject {
                reason: format!("non-positive mid price {mid}"),
            };
        }

        // 2. Stop must be on the protective side of the current price.
        //    Long: a stop sits below entry (you exit on a drop).
        //    Short: a stop sits above entry (you exit on a rise).
        let stop_ok = match side {
            Side::Long => stop_price < mid,
            Side::Short => stop_price > mid,
        };
        if !stop_ok {
            return RiskDecision::Reject {
                reason: format!("stop {stop_price} on wrong side of mid {mid} for {side} entry"),
            };
        }

        let equity = account_state.equity;
        if equity <= Decimal::ZERO {
            return RiskDecision::Reject {
                reason: format!("non-positive equity {equity}"),
            };
        }

        // 3. Position sizing from stop distance.
        //    risk_amount = equity * max_risk_per_trade_pct
        //    stop_distance = |mid - stop_price|
        //    size = risk_amount / stop_distance
        let risk_amount = equity * self.params.max_risk_per_trade_pct;
        let stop_distance = (mid - stop_price).abs();
        if stop_distance <= Decimal::ZERO {
            return RiskDecision::Reject {
                reason: "stop distance ~0".into(),
            };
        }
        let mut size = risk_amount / stop_distance;
        if size <= Decimal::ZERO {
            return RiskDecision::Reject {
                reason: "computed size <= 0".into(),
            };
        }

        // 4. Leverage cap: clamp size down so notional <= equity * max_leverage.
        //    (Do NOT reject for breaching leverage — just trade smaller.)
        //    max_notional = equity * max_leverage; if size*mid exceeds it,
        //    size := max_notional / mid.
        let max_notional = equity * self.params.max_leverage;
        if size * mid > max_notional {
            size = max_notional / mid;
        }

        // 5. Dust guard: reject if size or notional rounds away to ~nothing.
        let final_notional = size * mid;
        if size <= Decimal::ZERO || final_notional < min_notional() {
            return RiskDecision::Reject {
                reason: format!(
                    "order too small after sizing (size {size}, notional {final_notional})"
                ),
            };
        }

        let order = Order::market(symbol, side, size);
        RiskDecision::Approve { order }
    }

    /// Turn an `Exit` into a reduce-only closing order, or reject if flat.
    fn evaluate_exit(&self, account_state: &AccountState, ticker: &Ticker) -> RiskDecision {
        let symbol = ticker.symbol;
        match account_state.position(symbol) {
            Some(pos) if pos.size > Decimal::ZERO => {
                // Close by trading the opposite side, reduce-only, sized to the
                // full position. Exits reduce risk, so they are always allowed
                // (even while halted / kill-switched).
                let order = Order::market(symbol, pos.side.opposite(), pos.size).reduce_only(true);
                RiskDecision::Approve { order }
            }
            _ => RiskDecision::Reject {
                reason: "already flat".into(),
            },
        }
    }

    /// The real, time-injectable guard logic. The trait method calls this with
    /// `Utc::now()`; tests call it directly with controlled timestamps.
    fn check_guards_at(&mut self, now: DateTime<Utc>, equity: Decimal) -> RiskDecision {
        let today = now.date_naive();
        let g = &mut self.guards;

        // Initialize anchors on first observation.
        if !g.initialized {
            g.initialized = true;
            g.high_water_mark = equity;
            g.daily_anchor = equity;
            g.anchor_date = Some(today);
        }

        // New UTC day -> reset the daily anchor to current equity.
        if g.anchor_date != Some(today) {
            g.daily_anchor = equity;
            g.anchor_date = Some(today);
        }

        // High-water mark ratchets up only.
        if equity > g.high_water_mark {
            g.high_water_mark = equity;
        }

        // Already latched: stay tripped until a human resets.
        if g.locked {
            return RiskDecision::KillSwitch {
                reason: "kill-switch latched; awaiting manual reset".into(),
            };
        }

        // Kill-switch: drawdown from the peak (highest severity, checked first).
        let kill_floor = g.high_water_mark * (Decimal::ONE - self.params.max_drawdown_pct);
        if equity <= kill_floor {
            g.locked = true;
            return RiskDecision::KillSwitch {
                reason: format!(
                    "drawdown kill-switch: equity {equity} <= floor {kill_floor} ({}% from HWM {})",
                    self.params.max_drawdown_pct * Decimal::ONE_HUNDRED,
                    g.high_water_mark
                ),
            };
        }

        // Daily halt: loss from today's anchor.
        let halt_floor = g.daily_anchor * (Decimal::ONE - self.params.daily_loss_limit_pct);
        if equity <= halt_floor {
            return RiskDecision::Halt {
                reason: format!(
                    "daily loss halt: equity {equity} <= floor {halt_floor} ({}% from anchor {})",
                    self.params.daily_loss_limit_pct * Decimal::ONE_HUNDRED,
                    g.daily_anchor
                ),
            };
        }

        // No tripwire breached -> all-clear sentinel.
        RiskDecision::Reject {
            reason: GUARDS_CLEAR.into(),
        }
    }
}

#[async_trait]
impl RiskEngine for HardRiskEngine {
    async fn evaluate(
        &mut self,
        signal: &Signal,
        account_state: &AccountState,
        ticker: &Ticker,
    ) -> Result<RiskDecision> {
        let decision = match signal {
            Signal::Hold => RiskDecision::Reject {
                reason: "hold".into(),
            },
            Signal::Enter {
                side, stop_price, ..
            } => self.evaluate_enter(*side, *stop_price, account_state, ticker),
            Signal::Exit { .. } => self.evaluate_exit(account_state, ticker),
        };
        Ok(decision)
    }

    async fn check_guards(&mut self, account_state: &AccountState) -> Result<RiskDecision> {
        Ok(self.check_guards_at(Utc::now(), account_state.equity))
    }

    fn reset_kill_switch(&mut self) {
        self.guards.locked = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use hyperbot_core::{Position, Side, Symbol};
    use rust_decimal_macros::dec;

    fn engine() -> HardRiskEngine {
        HardRiskEngine::new(RiskParams::default())
    }

    fn ticker(symbol: Symbol, mid: Decimal) -> Ticker {
        Ticker {
            symbol,
            bid: mid,
            ask: mid,
            mid,
            funding_rate: Decimal::ZERO,
            ts: Utc::now(),
        }
    }

    fn account(equity: Decimal, positions: Vec<Position>) -> AccountState {
        AccountState {
            equity,
            available_balance: equity,
            positions,
        }
    }

    fn position(symbol: Symbol, side: Side, size: Decimal, entry: Decimal) -> Position {
        Position {
            symbol,
            side,
            size,
            entry_price: entry,
            unrealized_pnl: Decimal::ZERO,
            leverage: Decimal::ONE,
        }
    }

    fn approved(d: &RiskDecision) -> &Order {
        match d {
            RiskDecision::Approve { order } => order,
            other => panic!("expected Approve, got {other:?}"),
        }
    }

    fn is_clear(d: &RiskDecision) -> bool {
        matches!(d, RiskDecision::Reject { reason } if reason == GUARDS_CLEAR)
    }

    fn now_on(y: i32, m: u32, d: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, 12, 0, 0).unwrap()
    }

    // --- Sizing math --------------------------------------------------------

    #[tokio::test]
    async fn sizing_basic_long() {
        // equity 1000, 2% risk, mid 100, stop 95 -> risk 20, dist 5, size 4,
        // notional 400 <= 1000 (1x) ok.
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Long,
            stop_price: dec!(95),
            reason: "test".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        let order = approved(&d);
        assert_eq!(order.size, dec!(4));
        assert_eq!(order.side, Side::Long);
        assert_eq!(order.symbol, Symbol::Btc);
        assert!(!order.reduce_only);
        assert_eq!(order.size * tk.mid, dec!(400));
        assert!(order.size * tk.mid <= acct.equity * e.params().max_leverage);
    }

    #[tokio::test]
    async fn sizing_basic_short() {
        // Short: stop above mid. equity 1000, mid 100, stop 105 -> dist 5, size 4.
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Eth, dec!(100));
        let sig = Signal::Enter {
            side: Side::Short,
            stop_price: dec!(105),
            reason: "test".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        let order = approved(&d);
        assert_eq!(order.size, dec!(4));
        assert_eq!(order.side, Side::Short);
    }

    // --- Leverage clamp -----------------------------------------------------

    #[tokio::test]
    async fn leverage_clamp_to_1x() {
        // Tight stop: mid 100, stop 99.5 -> dist 0.5, risk 20, raw size 40,
        // raw notional 4000 > equity 1000. Must clamp to notional == 1000,
        // i.e. size 10. Not rejected.
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Long,
            stop_price: dec!(99.5),
            reason: "tight".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        let order = approved(&d);
        assert_eq!(order.size, dec!(10));
        assert_eq!(order.size * tk.mid, dec!(1000)); // exactly 1x
    }

    // --- Stop on wrong side -------------------------------------------------

    #[tokio::test]
    async fn long_stop_above_price_rejected() {
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Long,
            stop_price: dec!(105), // above mid -> wrong for a long
            reason: "bad".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        assert!(matches!(d, RiskDecision::Reject { .. }), "got {d:?}");
    }

    #[tokio::test]
    async fn short_stop_below_price_rejected() {
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Short,
            stop_price: dec!(95), // below mid -> wrong for a short
            reason: "bad".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        assert!(matches!(d, RiskDecision::Reject { .. }), "got {d:?}");
    }

    // --- Symbol allow-list --------------------------------------------------

    #[tokio::test]
    async fn symbol_not_allowed_rejected() {
        // Restrict allow-list to ETH only; a BTC entry must be rejected.
        let params = RiskParams {
            allowed_symbols: vec![Symbol::Eth],
            ..RiskParams::default()
        };
        let mut e = HardRiskEngine::new(params);
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Long,
            stop_price: dec!(95),
            reason: "nope".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        assert!(matches!(d, RiskDecision::Reject { .. }), "got {d:?}");
    }

    // --- Hold ---------------------------------------------------------------

    #[tokio::test]
    async fn hold_is_rejected_noop() {
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let d = e.evaluate(&Signal::Hold, &acct, &tk).await.unwrap();
        match d {
            RiskDecision::Reject { reason } => assert_eq!(reason, "hold"),
            other => panic!("expected Reject hold, got {other:?}"),
        }
    }

    // --- Exits --------------------------------------------------------------

    #[tokio::test]
    async fn exit_builds_opposite_reduce_only_sized_to_position() {
        let mut e = engine();
        let pos = position(Symbol::Btc, Side::Long, dec!(3), dec!(100));
        let acct = account(dec!(1000), vec![pos]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Exit {
            reason: "close".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        let order = approved(&d);
        assert_eq!(order.side, Side::Short); // opposite of the long
        assert_eq!(order.size, dec!(3)); // full position size
        assert!(order.reduce_only);
        assert_eq!(order.symbol, Symbol::Btc);
    }

    #[tokio::test]
    async fn exit_short_position_builds_long_reduce_only() {
        let mut e = engine();
        let pos = position(Symbol::Eth, Side::Short, dec!(2), dec!(50));
        let acct = account(dec!(1000), vec![pos]);
        let tk = ticker(Symbol::Eth, dec!(50));
        let sig = Signal::Exit {
            reason: "close".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        let order = approved(&d);
        assert_eq!(order.side, Side::Long);
        assert_eq!(order.size, dec!(2));
        assert!(order.reduce_only);
    }

    #[tokio::test]
    async fn exit_while_flat_rejected() {
        let mut e = engine();
        let acct = account(dec!(1000), vec![]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Exit {
            reason: "close".into(),
        };
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        match d {
            RiskDecision::Reject { reason } => assert_eq!(reason, "already flat"),
            other => panic!("expected Reject already flat, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn exit_allowed_while_kill_switch_latched() {
        // Latch the kill-switch, then confirm an exit still produces a closing
        // order (exits reduce risk and must always be permitted).
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        e.check_guards_at(day, dec!(1000));
        let killed = e.check_guards_at(day, dec!(800));
        assert!(matches!(killed, RiskDecision::KillSwitch { .. }));
        assert!(e.is_locked());

        let pos = position(Symbol::Btc, Side::Long, dec!(3), dec!(100));
        let acct = account(dec!(800), vec![pos]);
        let tk = ticker(Symbol::Btc, dec!(100));
        let d = e
            .evaluate(
                &Signal::Exit {
                    reason: "flat".into(),
                },
                &acct,
                &tk,
            )
            .await
            .unwrap();
        let order = approved(&d);
        assert_eq!(order.side, Side::Short);
        assert!(order.reduce_only);
        assert_eq!(order.size, dec!(3));
    }

    // --- Daily halt ---------------------------------------------------------

    #[tokio::test]
    async fn daily_halt_at_exactly_minus_4pct() {
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        // Anchor at 1000.
        let d0 = e.check_guards_at(day, dec!(1000));
        assert!(is_clear(&d0), "got {d0:?}");
        // -3.9% (961) -> still clear.
        let d1 = e.check_guards_at(day, dec!(961));
        assert!(is_clear(&d1), "got {d1:?}");
        // exactly -4% (960) -> halt.
        let d2 = e.check_guards_at(day, dec!(960));
        assert!(matches!(d2, RiskDecision::Halt { .. }), "got {d2:?}");
    }

    #[tokio::test]
    async fn daily_halt_resets_on_new_utc_day() {
        let mut e = engine();
        let day1 = now_on(2026, 5, 25);
        e.check_guards_at(day1, dec!(1000));
        let halted = e.check_guards_at(day1, dec!(960));
        assert!(matches!(halted, RiskDecision::Halt { .. }));
        // New day: anchor resets to the new equity 960; 960 is clear relative
        // to its own fresh anchor (and 960 > kill floor 800 from HWM 1000).
        let day2 = now_on(2026, 5, 26);
        let cleared = e.check_guards_at(day2, dec!(960));
        assert!(is_clear(&cleared), "got {cleared:?}");
    }

    // --- Kill-switch --------------------------------------------------------

    #[tokio::test]
    async fn kill_switch_at_minus_20pct_from_hwm() {
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        e.check_guards_at(day, dec!(1000)); // HWM 1000, floor 800
                                            // 801 > 800 -> not a kill-switch (it IS below the daily halt floor of
                                            // 960, but we only assert it is not the kill-switch here).
        let d_just_above = e.check_guards_at(day, dec!(801));
        assert!(
            !matches!(d_just_above, RiskDecision::KillSwitch { .. }),
            "got {d_just_above:?}"
        );
        // exactly -20% (800) -> kill-switch.
        let killed = e.check_guards_at(day, dec!(800));
        assert!(
            matches!(killed, RiskDecision::KillSwitch { .. }),
            "got {killed:?}"
        );
        assert!(e.is_locked());
    }

    #[tokio::test]
    async fn kill_switch_stays_locked_even_after_recovery() {
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        e.check_guards_at(day, dec!(1000));
        let killed = e.check_guards_at(day, dec!(800));
        assert!(matches!(killed, RiskDecision::KillSwitch { .. }));
        // Equity fully recovers above HWM — must STILL be latched.
        let still = e.check_guards_at(day, dec!(1500));
        assert!(
            matches!(still, RiskDecision::KillSwitch { .. }),
            "got {still:?}"
        );
        assert!(e.is_locked());
        // Manual reset clears it; then clear equity reads as clear.
        e.reset_kill_switch();
        assert!(!e.is_locked());
        let after = e.check_guards_at(day, dec!(1500));
        assert!(is_clear(&after), "got {after:?}");
    }

    // --- HWM ratchet --------------------------------------------------------

    #[tokio::test]
    async fn drawdown_measured_from_peak_not_start() {
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        e.check_guards_at(day, dec!(1000)); // HWM 1000
        e.check_guards_at(day, dec!(2000)); // HWM ratchets to 2000
                                            // 1600 = -20% from peak 2000 -> kill-switch, even though it is +60%
                                            // from the 1000 start. Proves drawdown is measured from the peak.
        let killed = e.check_guards_at(day, dec!(1600));
        assert!(
            matches!(killed, RiskDecision::KillSwitch { .. }),
            "got {killed:?}"
        );
    }

    #[tokio::test]
    async fn hwm_ratchets_up_only() {
        let mut e = engine();
        let day = now_on(2026, 5, 25);
        e.check_guards_at(day, dec!(1000));
        e.check_guards_at(day, dec!(1200)); // HWM -> 1200
        e.check_guards_at(day, dec!(1100)); // dip; HWM stays 1200, no kill (floor 960)
                                            // 960 is -20% from 1200 (floor 960) -> kill-switch.
        let killed = e.check_guards_at(day, dec!(960));
        assert!(
            matches!(killed, RiskDecision::KillSwitch { .. }),
            "got {killed:?}"
        );
    }

    // --- Dust guard ---------------------------------------------------------

    #[tokio::test]
    async fn dust_order_rejected_but_small_order_allowed() {
        let mut e = engine();
        let tk = ticker(Symbol::Btc, dec!(100));
        let sig = Signal::Enter {
            side: Side::Long,
            stop_price: dec!(95), // dist 5
            reason: "tiny".into(),
        };
        // equity 10 -> risk 0.2, size 0.04, notional 4 >= min 1 -> approved.
        let acct = account(dec!(10), vec![]);
        let d = e.evaluate(&sig, &acct, &tk).await.unwrap();
        assert!(matches!(d, RiskDecision::Approve { .. }), "got {d:?}");
        // equity 1 -> risk 0.02, size 0.004, notional 0.4 < min 1 -> rejected.
        let acct2 = account(dec!(1), vec![]);
        let d2 = e.evaluate(&sig, &acct2, &tk).await.unwrap();
        assert!(matches!(d2, RiskDecision::Reject { .. }), "got {d2:?}");
    }
}
