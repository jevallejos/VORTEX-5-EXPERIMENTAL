use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::application::ablation_ledger::PortfolioLedger;
use crate::application::ablation_telemetry::OpenPosition;
use crate::domain::arms::SymbolMask;
use crate::domain::signals::ablation_types::{
    ExitReason, InstrumentSpecE8, LIQUIDATION_ADVERSE_BPS,
};
use crate::domain::types::{Side, BPS_PER_UNIT};

pub const STUB_FILL_RATIO_MAX: f64 = 0.15;
pub const STUB_MIN_AGE_NS: i64 = 1_800_000_000_000;
pub const STUB_MAKER_EVICT_TIMEOUT_NS: i64 = 60_000_000_000;
pub const BREAKEVEN_MIN_AGE_NS: i64 = 28_800_000_000_000;
pub const BREAKEVEN_MIN_MAE_BPS: f64 = 120.0;
pub const BREAKEVEN_TP_BPS: f64 = 4.0;
pub const EMERGENCY_COOLDOWN_NS: i64 = 900_000_000_000;
pub const EMERGENCY_SYMBOL_COOLDOWN_NS: i64 = 1_800_000_000_000;
pub const EMERGENCY_MAX_DIST_LIQ_PCT: f64 = 10.0;
pub const EMERGENCY_MIN_MAE_BPS: f64 = 600.0;
pub const EMERGENCY_MIN_AGE_NS: i64 = 86_400_000_000_000;
pub const HYPER_WOP_CAP_DENOM: i128 = 100_000_000;

/// Surgical pruning rule applied to an open or closed position in V1.3.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PruneRule {
    #[default]
    None,
    AntiStub,
    BreakevenDecay,
    Emergency,
}

impl PruneRule {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "None",
            Self::AntiStub => "AntiStub",
            Self::BreakevenDecay => "BreakevenDecay",
            Self::Emergency => "Emergency",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PositionPruneState {
    pub stub_evict_start_ns: Option<i64>,
    pub breakeven_decay_active: bool,
    pub emergency_sent: bool,
}

/// Per-portfolio pruning tracker with fixed-size event-time emergency cooldown per symbol.
#[derive(Clone, Debug)]
pub struct PruningTracker {
    pub positions: BTreeMap<String, PositionPruneState>,
    pub last_emergency_prune_ns: Option<i64>,
    pub emergency_cooldown_until_ns: [i64; SymbolMask::MAX_SYMBOLS],
}

impl Default for PruningTracker {
    fn default() -> Self {
        Self {
            positions: BTreeMap::new(),
            last_emergency_prune_ns: None,
            emergency_cooldown_until_ns: [0; SymbolMask::MAX_SYMBOLS],
        }
    }
}

impl PruningTracker {
    #[must_use]
    pub fn is_evicting(&self, sym: &str) -> bool {
        self.positions
            .get(sym)
            .is_some_and(|s| s.stub_evict_start_ns.is_some() || s.emergency_sent)
    }

    #[must_use]
    pub fn is_emergency_sent(&self, sym: &str) -> bool {
        self.positions.get(sym).is_some_and(|s| s.emergency_sent)
    }

    pub fn clear_stub_evict(&mut self, sym: &str) {
        if let Some(st) = self.positions.get_mut(sym) {
            st.stub_evict_start_ns = None;
        }
    }

    pub(crate) fn on_entry_fill(
        &mut self,
        sym: &str,
        first: bool,
        ledger: &PortfolioLedger,
        taker_sent: &mut BTreeSet<String>,
    ) {
        if first {
            self.remove(sym);
            taker_sent.remove(sym);
        } else if ledger.positions.get(sym).is_some_and(|p| {
            pos_total_fill_ratio(p, ledger.effective_clip_e8()) >= STUB_FILL_RATIO_MAX
        }) {
            self.clear_stub_evict(sym);
        }
    }

    pub fn arm_emergency_cooldown(&mut self, sym_idx: usize, ts_ns: i64) {
        if sym_idx < SymbolMask::MAX_SYMBOLS {
            let until = ts_ns.saturating_add(EMERGENCY_SYMBOL_COOLDOWN_NS);
            self.emergency_cooldown_until_ns[sym_idx] =
                self.emergency_cooldown_until_ns[sym_idx].max(until);
        }
    }

    #[must_use]
    pub fn is_in_emergency_cooldown(&self, sym_idx: usize, ts_ns: i64) -> bool {
        if sym_idx >= SymbolMask::MAX_SYMBOLS {
            return false;
        }
        let until = self.emergency_cooldown_until_ns[sym_idx];
        until > 0 && ts_ns < until
    }

    pub fn remove(&mut self, sym: &str) -> PositionPruneState {
        self.positions.remove(sym).unwrap_or_default()
    }

    pub fn resolve_close_rule(&mut self, sym: &str, reason: ExitReason) -> PruneRule {
        let st = self.remove(sym);
        match reason {
            ExitReason::PruneAntiStub => PruneRule::AntiStub,
            ExitReason::PruneEmergency => PruneRule::Emergency,
            ExitReason::TakeProfitSv if st.breakeven_decay_active => PruneRule::BreakevenDecay,
            _ => PruneRule::None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PruneEvent {
    pub ts_ns: i64,
    pub symbol: String,
    pub side: Side,
    pub rule: PruneRule,
    pub action: &'static str,
    pub cost_e8: i128,
    pub fill_ratio: f64,
    pub age_secs: f64,
    pub mae_bps: f64,
    pub dist_liq_pct: f64,
    pub sinking_fund_e8: i128,
}

#[must_use]
pub(crate) fn total_entry_qty_e8(p: &OpenPosition) -> i64 {
    p.qty_e8.saturating_add(p.partial_exit.closed_qty_e8.max(0))
}

#[must_use]
pub(crate) fn pos_fill_ratio(filled_not: i128, target_clip_e8: i128) -> f64 {
    if target_clip_e8 > 0 {
        (filled_not as f64 / target_clip_e8 as f64).clamp(0.0, 1.0)
    } else {
        1.0
    }
}

#[must_use]
pub(crate) fn pos_total_fill_ratio(p: &OpenPosition, target_clip_e8: i128) -> f64 {
    let total_not = InstrumentSpecE8::notional_e8(p.entry_px_e8, total_entry_qty_e8(p));
    pos_fill_ratio(total_not, target_clip_e8)
}

#[must_use]
pub(crate) fn calc_pos_risk(p: &OpenPosition, mark_px: i64) -> (f64, f64, f64) {
    let raw = (p.entry_px_e8 > 0)
        .then(|| {
            p.side.sign_f64()
                * ((mark_px as f64 - p.entry_px_e8 as f64) / p.entry_px_e8 as f64)
                * BPS_PER_UNIT
        })
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    let worst = if p.sprt.mae_bps.is_finite() {
        p.sprt.mae_bps.min(raw)
    } else {
        raw
    };
    (
        raw,
        (-worst).max(0.0),
        ((raw - LIQUIDATION_ADVERSE_BPS) / 100.0).max(0.0),
    )
}

pub(crate) fn mk_ev(
    ts_ns: i64,
    sym: String,
    side: Side,
    rule: PruneRule,
    action: &'static str,
    vals: (i128, f64, f64, f64, f64, i128),
) -> PruneEvent {
    PruneEvent {
        ts_ns,
        symbol: sym,
        side,
        rule,
        action,
        cost_e8: vals.0,
        fill_ratio: vals.1,
        age_secs: vals.2,
        mae_bps: vals.3,
        dist_liq_pct: vals.4,
        sinking_fund_e8: vals.5,
    }
}

/// Calcula costo maximo admisible (i128 E8) para podar un micro-stub Nivel 0:
/// max(floor(15 * max(0, avg_win_e8) / 100), floor(wop_scaled * max(0, w_op_e8) / 100_000_000))
#[inline]
#[must_use]
pub fn compute_max_stub_cost_e8(
    avg_win_e8: i128,
    w_op_e8: i128,
    hyper_wop_scaled: Option<i128>,
) -> i128 {
    let base_cap = avg_win_e8.max(0).saturating_mul(15) / 100;
    match hyper_wop_scaled {
        Some(wop_scaled) if wop_scaled > 0 => {
            let hyper_cap = w_op_e8.max(0).saturating_mul(wop_scaled) / HYPER_WOP_CAP_DENOM;
            base_cap.max(hyper_cap)
        }
        _ => base_cap,
    }
}
