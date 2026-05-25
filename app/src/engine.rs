//! The orchestration loop: wires market data, strategy, risk, and execution
//! together and runs `{tick -> guards -> stops -> strategy -> risk ->
//! execution}` every `poll_interval_secs`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use hyperbot_core::{
    AccountState, Decimal, Execution, Interval, MarketData, MarketSnapshot, Mode, RiskDecision,
    RiskEngine, Side, Signal, Strategy, StrategyContext, Symbol, Ticker,
};
use hyperbot_risk::GUARDS_CLEAR;
use tracing::{debug, error, info, warn};

use crate::config::AppConfig;
use crate::paper::PaperExecution;

/// In-memory engine state carried across ticks.
struct EngineState {
    /// Set when the daily-loss halt trips: blocks NEW entries (exits still run).
    halted_today: bool,
    /// Protective stops recorded when an Enter is approved: symbol ->
    /// (stop_price, position side). In LIVE you'd rest a real trigger order on
    /// the exchange instead (see the TODO in the stop-check).
    active_stops: HashMap<Symbol, (Decimal, Side)>,
    /// High-water mark of equity, for the per-tick drawdown readout.
    high_water_mark: Decimal,
}

/// The wired-up engine.
pub struct Engine {
    config: AppConfig,
    market_data: Arc<dyn MarketData>,
    execution: Arc<dyn Execution>,
    strategy: Box<dyn Strategy>,
    risk: Box<dyn RiskEngine>,
    state: EngineState,
    /// Typed handle to the paper simulator, when in paper mode, so the shutdown
    /// summary can report realized PnL / fees (not visible through `dyn
    /// Execution`). `None` in live mode.
    paper: Option<Arc<PaperExecution>>,
}

impl Engine {
    /// Build an engine from already-constructed components. The binary's `run`
    /// builds the concrete market-data / execution / strategy / risk and hands
    /// them in; tests can do the same with stubs.
    pub fn new(
        config: AppConfig,
        market_data: Arc<dyn MarketData>,
        execution: Arc<dyn Execution>,
        strategy: Box<dyn Strategy>,
        risk: Box<dyn RiskEngine>,
    ) -> Self {
        Engine {
            config,
            market_data,
            execution,
            strategy,
            risk,
            state: EngineState {
                halted_today: false,
                active_stops: HashMap::new(),
                high_water_mark: Decimal::ZERO,
            },
            paper: None,
        }
    }

    /// Attach the typed paper-simulator handle for a richer shutdown summary.
    pub fn with_paper(mut self, paper: Arc<PaperExecution>) -> Self {
        self.paper = Some(paper);
        self
    }

    /// Run the loop until Ctrl-C. Logs a final PnL summary on shutdown.
    pub async fn run(&mut self) -> anyhow::Result<()> {
        let interval = Duration::from_secs(self.config.bot.poll_interval_secs.max(1));
        info!(
            poll_interval_secs = self.config.bot.poll_interval_secs,
            candle_interval = ?self.config.interval(),
            "engine starting; press Ctrl-C to stop"
        );

        let mut tick: u64 = 0;
        loop {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {
                    info!("Ctrl-C received; shutting down");
                    break;
                }
                _ = tokio::time::sleep(if tick == 0 { Duration::ZERO } else { interval }) => {
                    tick += 1;
                    if let Err(e) = self.tick(tick).await {
                        // A transient tick error (e.g. network blip) must not
                        // crash the bot; log and continue to the next tick.
                        warn!(tick, error = %e, "tick failed; continuing");
                    }
                }
            }
        }

        self.shutdown().await
    }

    /// One full tick.
    async fn tick(&mut self, tick: u64) -> anyhow::Result<()> {
        // a. Account state.
        let account = self.execution.fetch_account_state().await?;
        if account.equity > self.state.high_water_mark {
            self.state.high_water_mark = account.equity;
        }

        // b. Portfolio guards (kill-switch / daily halt / clear).
        let guard = self.risk.check_guards(&account).await?;
        let guard_label = self.handle_guard(&guard, &account).await?;
        if self.risk_locked(&guard) {
            // Kill-switch latched: idle heartbeat only, no trading.
            self.status_log(tick, &account, &guard_label, "killed: idle (locked)", None);
            return Ok(());
        }

        // c. Protective stop check (paper-mode protective stop).
        self.check_stops(&account).await?;

        // Refresh account after any stop-driven flatten so the strategy and
        // status reflect reality.
        let account = self.execution.fetch_account_state().await?;

        // d. Build context and run the strategy.
        let (ctx, tickers) = self.build_context(&account).await?;
        let signals = self.strategy.on_tick(&ctx).await?;

        // e. Act on signals.
        let mut actions: Vec<String> = Vec::new();
        for sym_sig in &signals {
            let symbol = sym_sig.symbol;
            let Some(ticker) = tickers.get(&symbol) else {
                continue;
            };
            let action = self
                .act_on_signal(symbol, &sym_sig.signal, &account, ticker)
                .await?;
            if let Some(a) = action {
                actions.push(a);
            }
        }

        // f. Status log.
        let action_summary = if actions.is_empty() {
            "no action (hold)".to_string()
        } else {
            actions.join("; ")
        };
        self.status_log(
            tick,
            &account,
            &guard_label,
            &action_summary,
            Some(&tickers),
        );
        Ok(())
    }

    /// Handle the guard decision: kill-switch flattens everything and locks;
    /// halt sets the daily flag; clear resets it. Returns a human-readable label.
    async fn handle_guard(
        &mut self,
        guard: &RiskDecision,
        _account: &AccountState,
    ) -> anyhow::Result<String> {
        match guard {
            RiskDecision::KillSwitch { reason } => {
                error!(reason = %reason, "KILL-SWITCH TRIPPED — flattening all positions and locking");
                for symbol in Symbol::ALL {
                    match self.execution.flatten(symbol).await {
                        Ok(Some(r)) => {
                            error!(symbol = %symbol, size = %r.filled_size, "kill-switch flatten")
                        }
                        Ok(None) => {}
                        Err(e) => {
                            error!(symbol = %symbol, error = %e, "kill-switch flatten failed")
                        }
                    }
                }
                self.state.active_stops.clear();
                Ok(format!("KILL-SWITCH ({reason})"))
            }
            RiskDecision::Halt { reason } => {
                if !self.state.halted_today {
                    warn!(reason = %reason, "daily loss halt — blocking NEW entries (exits still allowed)");
                }
                self.state.halted_today = true;
                Ok(format!("HALT ({reason})"))
            }
            RiskDecision::Reject { reason } if reason == GUARDS_CLEAR => {
                self.state.halted_today = false;
                Ok("clear".to_string())
            }
            other => Ok(format!("{other:?}")),
        }
    }

    /// `true` if the kill-switch is latched (engine locked).
    fn risk_locked(&self, guard: &RiskDecision) -> bool {
        matches!(guard, RiskDecision::KillSwitch { .. })
    }

    /// Protective stop check: if a recorded stop has been breached by the
    /// current real mid, force an exit (flatten) and drop the stop.
    ///
    /// In PAPER mode this is the protective stop. TODO(live): in LIVE mode the
    /// stop should be a resting trigger order placed on the exchange when the
    /// entry fills, so the position is protected even while this process is
    /// down. Here we only enforce it while the loop is running.
    async fn check_stops(&mut self, account: &AccountState) -> anyhow::Result<()> {
        let stops: Vec<(Symbol, Decimal, Side)> = self
            .state
            .active_stops
            .iter()
            .map(|(s, (p, side))| (*s, *p, *side))
            .collect();

        for (symbol, stop_price, side) in stops {
            // Only meaningful if we actually still hold the position.
            let Some(pos) = account.position(symbol) else {
                self.state.active_stops.remove(&symbol);
                continue;
            };
            let ticker = self.market_data.fetch_ticker(symbol).await?;
            let mid = ticker.mid;
            let breached = match side {
                Side::Long => mid <= stop_price,
                Side::Short => mid >= stop_price,
            };
            if breached {
                warn!(
                    symbol = %symbol,
                    mid = %mid,
                    stop = %stop_price,
                    side = %pos.side,
                    "STOP HIT — forcing protective exit"
                );
                match self.execution.flatten(symbol).await {
                    Ok(Some(r)) => info!(
                        symbol = %symbol,
                        size = %r.filled_size,
                        avg_price = %r.avg_price,
                        "stop exit filled"
                    ),
                    Ok(None) => {}
                    Err(e) => error!(symbol = %symbol, error = %e, "stop exit failed"),
                }
                self.state.active_stops.remove(&symbol);
            }
        }
        Ok(())
    }

    /// Build the strategy context for all symbols, returning it alongside the
    /// per-symbol tickers (which the risk engine also needs).
    async fn build_context(
        &self,
        account: &AccountState,
    ) -> anyhow::Result<(StrategyContext, HashMap<Symbol, Ticker>)> {
        let interval: Interval = self.config.interval();
        let limit = self.config.candle_lookback;

        let mut ctx = StrategyContext::default();
        let mut tickers = HashMap::new();

        for symbol in Symbol::ALL {
            let candles = self
                .market_data
                .fetch_candles(symbol, interval, limit)
                .await?;
            let ticker = self.market_data.fetch_ticker(symbol).await?;

            let snapshot = MarketSnapshot {
                ticker: ticker.clone(),
                last_candle: candles.last().cloned(),
            };
            ctx.snapshots.insert(symbol, snapshot);
            ctx.candles.insert(symbol, candles);
            if let Some(pos) = account.position(symbol) {
                ctx.positions.insert(symbol, pos.clone());
            }
            tickers.insert(symbol, ticker);
        }

        Ok((ctx, tickers))
    }

    /// Evaluate one signal through risk and execute the result. Returns a short
    /// description of what happened, if anything actionable occurred.
    async fn act_on_signal(
        &mut self,
        symbol: Symbol,
        signal: &Signal,
        account: &AccountState,
        ticker: &Ticker,
    ) -> anyhow::Result<Option<String>> {
        let is_enter = matches!(signal, Signal::Enter { .. });

        // Block new entries while halted or locked; exits always pass through.
        if is_enter && self.state.halted_today {
            debug!(symbol = %symbol, "skip entry: daily halt active");
            return Ok(Some(format!("{symbol}: entry skipped (halted)")));
        }

        let decision = self.risk.evaluate(signal, account, ticker).await?;
        match decision {
            RiskDecision::Approve { order } => {
                let stop_for_enter = entry_stop(signal);
                let order_side = order.side;
                let order_size = order.size;
                let reduce_only = order.reduce_only;
                let result = self.execution.place_order(order).await?;

                if is_enter {
                    if let Some((stop, side)) = stop_for_enter {
                        self.state.active_stops.insert(symbol, (stop, side));
                    }
                    info!(
                        symbol = %symbol,
                        side = %order_side,
                        size = %result.filled_size,
                        avg_price = %result.avg_price,
                        fee = %result.fee,
                        "ENTER filled"
                    );
                    Ok(Some(format!(
                        "{symbol}: ENTER {order_side} {} @ {}",
                        result.filled_size, result.avg_price
                    )))
                } else {
                    // Exit / reduce.
                    self.state.active_stops.remove(&symbol);
                    info!(
                        symbol = %symbol,
                        side = %order_side,
                        size = %result.filled_size,
                        avg_price = %result.avg_price,
                        reduce_only,
                        "EXIT filled"
                    );
                    let _ = order_size;
                    Ok(Some(format!(
                        "{symbol}: EXIT {} @ {}",
                        result.filled_size, result.avg_price
                    )))
                }
            }
            RiskDecision::Reject { reason } => {
                debug!(symbol = %symbol, %reason, "signal rejected by risk");
                Ok(None)
            }
            RiskDecision::Halt { reason } => {
                warn!(symbol = %symbol, %reason, "risk halted on signal eval");
                self.state.halted_today = true;
                Ok(Some(format!("{symbol}: halt ({reason})")))
            }
            RiskDecision::KillSwitch { reason } => {
                error!(symbol = %symbol, %reason, "risk kill-switch on signal eval");
                Ok(Some(format!("{symbol}: kill-switch ({reason})")))
            }
        }
    }

    /// Emit the per-tick human-readable status line.
    fn status_log(
        &self,
        tick: u64,
        account: &AccountState,
        guard: &str,
        action: &str,
        tickers: Option<&HashMap<Symbol, Ticker>>,
    ) {
        let hwm = self.state.high_water_mark;
        let drawdown_pct = if hwm > Decimal::ZERO {
            ((hwm - account.equity) / hwm * Decimal::ONE_HUNDRED)
                .round_dp(2)
                .max(Decimal::ZERO)
        } else {
            Decimal::ZERO
        };

        let positions = if account.positions.is_empty() {
            "flat".to_string()
        } else {
            account
                .positions
                .iter()
                .map(|p| {
                    format!(
                        "{} {} {}@{} uPnL={}",
                        p.symbol,
                        p.side,
                        p.size,
                        p.entry_price,
                        p.unrealized_pnl.round_dp(2)
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        };

        let prices = match tickers {
            Some(t) => Symbol::ALL
                .iter()
                .filter_map(|s| t.get(s).map(|tk| format!("{}={}", s, tk.mid)))
                .collect::<Vec<_>>()
                .join(" "),
            None => "n/a".to_string(),
        };

        info!(
            tick,
            prices = %prices,
            equity = %account.equity.round_dp(2),
            available = %account.available_balance.round_dp(2),
            drawdown_pct = %drawdown_pct,
            guard,
            positions = %positions,
            action,
            "TICK"
        );
    }

    /// Final shutdown: log equity + PnL summary; optionally flatten in LIVE.
    async fn shutdown(&mut self) -> anyhow::Result<()> {
        if self.config.bot.mode == Mode::Live && self.config.flatten_on_shutdown {
            warn!("flatten_on_shutdown set — flattening all positions");
            for symbol in Symbol::ALL {
                if let Ok(Some(r)) = self.execution.flatten(symbol).await {
                    info!(symbol = %symbol, size = %r.filled_size, "shutdown flatten");
                }
            }
        }

        match self.execution.fetch_account_state().await {
            Ok(account) => {
                let positions = if account.positions.is_empty() {
                    "flat".to_string()
                } else {
                    account
                        .positions
                        .iter()
                        .map(|p| {
                            format!(
                                "{} {} {} uPnL={}",
                                p.symbol,
                                p.side,
                                p.size,
                                p.unrealized_pnl.round_dp(2)
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                };
                info!(
                    final_equity = %account.equity.round_dp(2),
                    open_positions = %positions,
                    "shutdown summary"
                );
                if let Some(paper) = &self.paper {
                    let (realized, fees, cash) = paper.pnl_summary().await;
                    let net = account.equity - self.config.paper.start_equity;
                    info!(
                        start_equity = %self.config.paper.start_equity,
                        final_equity = %account.equity.round_dp(2),
                        net_pnl = %net.round_dp(2),
                        realized_pnl = %realized.round_dp(2),
                        fees_paid = %fees.round_dp(2),
                        cash = %cash.round_dp(2),
                        "paper PnL summary"
                    );
                }
                if self.config.bot.mode == Mode::Live && !account.positions.is_empty() {
                    warn!("LIVE: positions left open on shutdown (flatten_on_shutdown=false)");
                }
            }
            Err(e) => warn!(error = %e, "could not fetch final account state"),
        }
        Ok(())
    }
}

#[cfg(test)]
impl Engine {
    /// Test-only: record a protective stop for `symbol`, as the live path does
    /// when an `Enter` is approved.
    pub(crate) fn record_stop_for_test(&mut self, symbol: Symbol, stop_price: Decimal, side: Side) {
        self.state.active_stops.insert(symbol, (stop_price, side));
    }

    /// Test-only: run the protective stop check against the given account.
    pub(crate) async fn run_stop_check_for_test(
        &mut self,
        account: &AccountState,
    ) -> anyhow::Result<()> {
        self.check_stops(account).await
    }
}

/// Extract the (stop_price, side) to record from an `Enter` signal, if it is one.
fn entry_stop(signal: &Signal) -> Option<(Decimal, Side)> {
    match signal {
        Signal::Enter {
            side, stop_price, ..
        } => Some((*stop_price, *side)),
        _ => None,
    }
}
