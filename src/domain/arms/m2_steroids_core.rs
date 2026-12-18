use crate::domain::arms::common_layers::{is_imbalance_veto_v13_with_cap, V13_MAX_SAME_SIDE_SLOTS};
use crate::domain::arms::{ArmSpec, EntryVeto, ExitMode, SymbolMask, TpPlacementMode};
use crate::domain::signals::ablation_signals::{
    HAWKES_CRIT_ETA, MAX_SPREAD_BPS, MIN_SIGMA_60S_BPS,
};
use crate::domain::signals::ablation_types::{
    ArmId, EntrySignal, QueueAbortReason, VetoLayer, MAX_TOTAL_SLOTS,
};
use crate::domain::types::Side;

pub const GREEN_OPT_MIN_SCORE_3F: f64 = 0.48;
pub const GREEN_OPT_MIN_U_BPS: f64 = 1.0;
pub const GREEN_OPT_MIN_BIN_TFI: f64 = 0.10;
pub const GREEN_OPT_TP_MIN_BPS: f64 = 10.0;
pub const GREEN_OPT_TP_MAX_BPS: f64 = 16.0;
pub const V13_MIN_ENTRY_CLIP_RATIO: f64 = 0.50;
pub const CYCLE_MAX_ENTRY_SIGMA_60S_BPS: f64 = 120.0;
/// Techo Hyper1200 Nivel 0 AntiStub: 12.00 bps de W_op (escala 1e8 = 100_000_000).
pub const HYPER1200_CAP_WOP_SCALED: i128 = 120_000;

/// Strict-positive oracle and score filter shared by V1.3/V4 entry policies.
pub fn green_opt_entry_passes(
    side: Side,
    score_3f: f64,
    u_bps: f64,
    bin_tfi_5s: f64,
) -> Result<(), VetoLayer> {
    let s = side.sign_f64();
    if !u_bps.is_finite()
        || !bin_tfi_5s.is_finite()
        || s * u_bps < GREEN_OPT_MIN_U_BPS
        || s * bin_tfi_5s < GREEN_OPT_MIN_BIN_TFI
    {
        return Err(VetoLayer::Oracle);
    }
    if !score_3f.is_finite() || score_3f.abs() < GREEN_OPT_MIN_SCORE_3F {
        return Err(VetoLayer::Friction);
    }
    Ok(())
}

/// 5x stricter L1 queue abort rule for resting entry orders.
#[must_use]
pub fn should_abort_green_opt_queue(
    side: Side,
    q_ahead_e8: i128,
    q_init_e8: i128,
    ofi_l1: f64,
    u_bps: f64,
    bin_tfi_5s: f64,
) -> Option<QueueAbortReason> {
    if !u_bps.is_finite() || !bin_tfi_5s.is_finite() {
        return Some(QueueAbortReason::OracleToxic);
    }
    let s = side.sign_f64();
    if s * u_bps < -0.5 || s * bin_tfi_5s < -0.10 {
        return Some(QueueAbortReason::OracleToxic);
    }
    let safe_ofi = if ofi_l1.is_finite() { ofi_l1 } else { 0.0 };
    if q_init_e8 > 0 {
        let ratio = (q_ahead_e8.max(0) as f64) / (q_init_e8 as f64);
        if ratio.is_finite() && ratio < 0.40 && (s * safe_ofi < -0.15 || s * u_bps < 0.0) {
            return Some(QueueAbortReason::AdverseQueueDepletion);
        }
    }
    None
}

/// Volatility-scaled single take-profit in bps clamped to `[10.0, 16.0]`.
#[must_use]
pub fn green_opt_tp_bps(sigma_60s_bps: f64) -> f64 {
    if sigma_60s_bps.is_finite() {
        (0.60 * sigma_60s_bps).clamp(GREEN_OPT_TP_MIN_BPS, GREEN_OPT_TP_MAX_BPS)
    } else {
        GREEN_OPT_TP_MIN_BPS
    }
}

/// Reusable V1.3 "M2 on Steroids" configuration shared across M3 (`12p`) and future M1/M4 arms.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct M2SteroidsConfig {
    pub id: ArmId,
    pub name: &'static str,
    pub symbol_mask: SymbolMask,
    pub min_score_3f: f64,
    pub min_u_bps: f64,
    pub min_bin_tfi: f64,
    pub tp_min_bps: f64,
    pub tp_max_bps: f64,
    pub min_entry_clip_ratio: f64,
    pub uses_treasury: bool,
    pub uses_pruning: bool,
    pub max_entry_sigma_60s_bps: Option<f64>,
    pub max_total_slots: usize,
    pub max_same_side_slots: usize,
}

impl M2SteroidsConfig {
    /// Canonical constructor parameterized by arm identity and base symbol mask.
    #[must_use]
    pub const fn for_arm(id: ArmId, name: &'static str, symbol_mask: SymbolMask) -> Self {
        Self {
            id,
            name,
            symbol_mask,
            min_score_3f: GREEN_OPT_MIN_SCORE_3F,
            min_u_bps: GREEN_OPT_MIN_U_BPS,
            min_bin_tfi: GREEN_OPT_MIN_BIN_TFI,
            tp_min_bps: GREEN_OPT_TP_MIN_BPS,
            tp_max_bps: GREEN_OPT_TP_MAX_BPS,
            min_entry_clip_ratio: V13_MIN_ENTRY_CLIP_RATIO,
            uses_treasury: true,
            uses_pruning: true,
            max_entry_sigma_60s_bps: None,
            max_total_slots: MAX_TOTAL_SLOTS,
            max_same_side_slots: V13_MAX_SAME_SIDE_SLOTS,
        }
    }

    /// Overrides total and per-side slot caps while preserving `|N_L - N_S| <= 4` in `check_entry`.
    #[must_use]
    pub const fn with_slot_caps(self, max_total_slots: usize, max_same_side_slots: usize) -> Self {
        Self {
            max_total_slots,
            max_same_side_slots,
            ..self
        }
    }

    /// Standard 12-pair V4 Ref profile (green-opt base + C01/hooks/treasury/pruning).
    #[must_use]
    pub const fn standard_12(id: ArmId, name: &'static str) -> Self {
        Self::for_arm(id, name, SymbolMask::all_standard_12())
    }

    /// HiVol 12-pair V1.3 profile sharing the exact `M2SteroidsConfig` kernel without duplication.
    #[must_use]
    pub const fn hivol_12(id: ArmId, name: &'static str) -> Self {
        Self::for_arm(id, name, SymbolMask::all_standard_12())
    }

    /// 18-pair V1.3 profile (`STANDARD_12 + EXTRA_6`) sharing the exact `M2SteroidsConfig` kernel.
    #[must_use]
    pub const fn universe_18(id: ArmId, name: &'static str) -> Self {
        Self::for_arm(id, name, SymbolMask::from_count(18))
    }

    /// Standard 12-pair V4 Cycle-Flush profile (`uses_treasury: false`, `uses_pruning: true` for L0/L1).
    #[must_use]
    pub const fn standard_12_cycle(id: ArmId, name: &'static str) -> Self {
        Self {
            uses_treasury: false,
            max_entry_sigma_60s_bps: Some(CYCLE_MAX_ENTRY_SIGMA_60S_BPS),
            ..Self::standard_12(id, name)
        }
    }

    /// HiVol 12-pair V4 Cycle-Flush profile (`uses_treasury: false`, `uses_pruning: true` for L0/L1).
    #[must_use]
    pub const fn hivol_12_cycle(id: ArmId, name: &'static str) -> Self {
        Self {
            uses_treasury: false,
            max_entry_sigma_60s_bps: Some(CYCLE_MAX_ENTRY_SIGMA_60S_BPS),
            ..Self::hivol_12(id, name)
        }
    }

    /// 18-pair V4 Cycle-Flush profile (`uses_treasury: false`, `uses_pruning: true` for L0/L1).
    #[must_use]
    pub const fn universe_18_cycle(id: ArmId, name: &'static str) -> Self {
        Self {
            uses_treasury: false,
            max_entry_sigma_60s_bps: Some(CYCLE_MAX_ENTRY_SIGMA_60S_BPS),
            ..Self::universe_18(id, name)
        }
    }

    #[must_use]
    pub const fn spec(&self) -> ArmSpec {
        ArmSpec {
            id: self.id,
            name: self.name,
            symbol_mask: self.symbol_mask,
            exit_mode: ExitMode::PassiveTp(TpPlacementMode::UnifiedReplace),
            uses_anti_loss_entry: true,
            uses_green_opt: true,
            uses_sprt_exit: false,
        }
    }

    /// Evaluates V1.3 Anti-LOSS + strict-positive oracle + C01-corrected imbalance & loose cap.
    pub fn check_entry(
        &self,
        e: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        let s = e.side.sign_f64();
        let fin = |xs: &[f64]| xs.iter().all(|x| x.is_finite());
        let veto = |layer, is_imbalance_penalty| {
            Err(EntryVeto {
                layer,
                is_imbalance_penalty,
            })
        };
        if !fin(&[e.u_bps, e.binance_tfi_5s])
            || s * e.u_bps < self.min_u_bps
            || s * e.binance_tfi_5s < self.min_bin_tfi
        {
            return veto(VetoLayer::Oracle, false);
        }
        if !fin(&[e.eta_t, e.deta_dt, e.r_signed])
            || (e.eta_t >= HAWKES_CRIT_ETA && e.deta_dt > 0.0 && s * e.r_signed <= 0.0)
        {
            return veto(VetoLayer::Hawkes, false);
        }
        if let Some(max_sig) = self.max_entry_sigma_60s_bps {
            if !e.sigma_60s_bps.is_finite() || e.sigma_60s_bps > max_sig {
                return veto(VetoLayer::VolCap, false);
            }
        }
        if !fin(&[e.spread_bps, e.sigma_60s_bps, e.score_3f])
            || e.spread_bps < 0.0
            || e.spread_bps > MAX_SPREAD_BPS
            || e.sigma_60s_bps < MIN_SIGMA_60S_BPS
            || e.score_3f.abs() < self.min_score_3f
        {
            return veto(VetoLayer::Friction, false);
        }
        if !fin(&[e.u_btc_10s_bps, e.tfi_btc_5s])
            || s * e.u_btc_10s_bps < -10.0
            || s * e.tfi_btc_5s < -0.70
        {
            return veto(VetoLayer::BtcGuard, false);
        }
        if busy || n_long + n_short >= self.max_total_slots {
            return veto(VetoLayer::SlotCap, false);
        }
        let (same_side, opp_side) = if e.side == Side::Long {
            (n_long, n_short)
        } else {
            (n_short, n_long)
        };
        let side_imbalance = (same_side as isize) - (opp_side as isize);
        if let Some(is_pen) = is_imbalance_veto_v13_with_cap(
            e.score_3f.abs(),
            side_imbalance,
            same_side,
            self.max_same_side_slots,
        ) {
            return veto(VetoLayer::SlotCap, is_pen);
        }
        Ok(())
    }

    #[must_use]
    pub fn should_abort_queue(
        &self,
        side: Side,
        q_ahead_e8: i64,
        q_init_e8: i64,
        ofi_l1: f64,
        u_bps: f64,
        bin_tfi_5s: f64,
    ) -> Option<QueueAbortReason> {
        should_abort_green_opt_queue(
            side,
            i128::from(q_ahead_e8),
            i128::from(q_init_e8),
            ofi_l1,
            u_bps,
            bin_tfi_5s,
        )
    }

    #[must_use]
    pub fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64> {
        Some(existing_tp_bps.unwrap_or_else(|| {
            if sigma_60s_bps.is_finite() {
                (0.60 * sigma_60s_bps).clamp(self.tp_min_bps, self.tp_max_bps)
            } else {
                self.tp_min_bps
            }
        }))
    }
}
