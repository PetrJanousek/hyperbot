//! Risk-engine output: the verdict on a strategy signal.

use serde::{Deserialize, Serialize};

use crate::domain::Order;

/// The decision a [`RiskEngine`](crate::traits::RiskEngine) returns when it
/// evaluates a [`Signal`](crate::signal::Signal).
///
/// The variants form an escalating severity ladder:
///
/// * [`Approve`](RiskDecision::Approve) — the signal becomes a concrete, sized
///   [`Order`] (stop distance + bankroll determined the size).
/// * [`Reject`](RiskDecision::Reject) — this *specific* signal is not allowed
///   right now (e.g. it would breach the 2%/trade budget, wrong symbol, would
///   exceed 1x leverage). Other signals may still proceed.
/// * [`Halt`](RiskDecision::Halt) — stop opening *new* entries (e.g. daily
///   -4% loss limit hit). Existing positions and their stops stay live; exits
///   are still permitted. Resets next trading day.
/// * [`KillSwitch`](RiskDecision::KillSwitch) — the -20%-from-high-water-mark
///   tripwire: flatten everything and lock the bot until a human re-enables it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RiskDecision {
    /// Signal approved and turned into a concrete, sized order.
    Approve {
        /// The fully-specified order to send to execution. Size and (for exits)
        /// `reduce_only` have been set by the risk engine.
        order: Order,
    },
    /// This signal is rejected; carry on with others. Non-fatal.
    Reject {
        /// Why it was rejected, for logs/audit.
        reason: String,
    },
    /// Halt new entries (daily loss limit). Exits/stops still allowed.
    Halt {
        /// Why entries are halted.
        reason: String,
    },
    /// Hard kill: flatten all and lock until manual re-enable (drawdown limit).
    KillSwitch {
        /// Why the kill-switch tripped.
        reason: String,
    },
}

impl RiskDecision {
    /// Extract the approved order, if this is an [`RiskDecision::Approve`].
    pub fn approved_order(&self) -> Option<&Order> {
        match self {
            RiskDecision::Approve { order } => Some(order),
            _ => None,
        }
    }

    /// `true` if this decision should stop the bot from any further new entries
    /// (either a daily halt or the kill-switch).
    pub fn blocks_new_entries(&self) -> bool {
        matches!(
            self,
            RiskDecision::Halt { .. } | RiskDecision::KillSwitch { .. }
        )
    }
}
