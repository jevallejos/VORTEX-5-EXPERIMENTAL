use serde::{Deserialize, Serialize};

use crate::domain::arms::m2_steroids_core::M2SteroidsConfig;
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto, SymbolMask};
use crate::domain::signals::ablation_types::{ArmId, EntrySignal, ExitReason, QueueAbortReason};
use crate::domain::types::Side;

const SPRT_ABORT_BOUND: f64 = -2.20;
const SPRT_UPPER_CAP: f64 = 2.20;
pub const TAU_MAX_NS: i64 = 180_000_000_000;

const TRAIL_FLOOR_BPS: f64 = 4.5;
const ADVERSE_HOLD_NS: i64 = 500_000_000;

/// Active MFE/MAE and optional sequential probability ratio tracker for `ArmPolicy`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SprtTracker {
    pub lambda_t: f64,
    pub last_ret_bps: f64,
    pub mfe_bps: f64,
    pub mae_bps: f64,
    pub adverse_streak: u32,
    pub adverse_start_ns: Option<i64>,
}

impl SprtTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn sl_dyn_bps(sigma_60s_bps: f64) -> f64 {
        if sigma_60s_bps.is_finite() {
            (2.5 * sigma_60s_bps).clamp(18.0, 45.0)
        } else {
            18.0
        }
    }

    #[must_use]
    pub fn trail_stop_bps(mfe_bps: f64) -> Option<f64> {
        if mfe_bps.is_finite() && mfe_bps > TRAIL_FLOOR_BPS {
            let gap = 2.0 + 0.5 * (mfe_bps - TRAIL_FLOOR_BPS).sqrt();
            let stop = TRAIL_FLOOR_BPS.max(mfe_bps - gap);
            if stop.is_finite() {
                return Some(stop);
            }
        }
        None
    }

    pub fn evaluate(
        &mut self,
        current_ret_bps: f64,
        sigma_60s_bps: f64,
        held_ns: i64,
        now_ns: i64,
    ) -> Option<ExitReason> {
        if !current_ret_bps.is_finite() {
            return None;
        }
        self.mfe_bps = self.mfe_bps.max(current_ret_bps);
        self.mae_bps = self.mae_bps.min(current_ret_bps);
        let delta_ret = current_ret_bps - self.last_ret_bps;
        self.last_ret_bps = current_ret_bps;
        let sigma_k = if sigma_60s_bps.is_finite() {
            sigma_60s_bps.clamp(10.0, 45.0)
        } else {
            15.0
        };
        let next_lambda = self.lambda_t + (2.2 / sigma_k) * delta_ret;
        if next_lambda.is_finite() {
            self.lambda_t = next_lambda.min(SPRT_UPPER_CAP);
        }
        if held_ns >= TAU_MAX_NS {
            return Some(ExitReason::Timeout180s);
        }
        let trail = Self::trail_stop_bps(self.mfe_bps);
        if let Some(ts) = trail {
            if current_ret_bps <= ts {
                return Some(ExitReason::TrailingMfe);
            }
        }
        let sl = Self::sl_dyn_bps(sigma_60s_bps);
        if current_ret_bps <= -1.25 * sl {
            return Some(ExitReason::DynamicStop);
        }
        if current_ret_bps <= -sl {
            self.adverse_streak = self.adverse_streak.saturating_add(1);
            let start = *self.adverse_start_ns.get_or_insert(now_ns);
            if self.adverse_streak >= 2 || now_ns.saturating_sub(start) >= ADVERSE_HOLD_NS {
                return Some(ExitReason::DynamicStop);
            }
        } else {
            self.adverse_streak = 0;
            self.adverse_start_ns = None;
        }
        if trail.is_none() && self.lambda_t <= SPRT_ABORT_BOUND {
            return Some(ExitReason::SprtAbort);
        }
        None
    }
}

/// V1.3.1 / V4 reference 12-pair arm (`M3_REF`): M2 Green Opt core + C01 fix + 3 V1.3 hooks + Option A+ + surgical pruning.
pub struct M3RefPolicy;

pub static M3_POLICY: M3RefPolicy = M3RefPolicy;

const M3_CFG: M2SteroidsConfig = M2SteroidsConfig::standard_12(ArmId::M3Ref, "M3_REF");

impl ArmPolicy for M3RefPolicy {
    fn spec(&self) -> ArmSpec {
        ArmSpec {
            symbol_mask: SymbolMask::all_standard_12(),
            ..M3_CFG.spec()
        }
    }

    fn check_entry(
        &self,
        sig: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        M3_CFG.check_entry(sig, n_long, n_short, busy)
    }

    fn should_abort_queue(
        &self,
        side: Side,
        q_ahead_e8: i64,
        q_init_e8: i64,
        ofi_l1: f64,
        u_bps: f64,
        bin_tfi_5s: f64,
    ) -> Option<QueueAbortReason> {
        M3_CFG.should_abort_queue(side, q_ahead_e8, q_init_e8, ofi_l1, u_bps, bin_tfi_5s)
    }

    fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64> {
        M3_CFG.resolve_tp_bps(sigma_60s_bps, existing_tp_bps)
    }

    fn evaluate_active_exit(
        &self,
        _sprt: &mut SprtTracker,
        _ret_bps: f64,
        _sigma_60s_bps: f64,
        _held_ns: i64,
        _now_ns: i64,
    ) -> Option<ExitReason> {
        None
    }

    fn telemetry_sl_bps(&self, _sprt: &SprtTracker, _sigma_60s_bps: f64) -> Option<f64> {
        None
    }

    fn funding_indexed_tp(&self) -> bool {
        true
    }

    fn cancel_resting_entry_on_close(&self) -> bool {
        true
    }

    fn min_entry_clip_ratio(&self) -> f64 {
        M3_CFG.min_entry_clip_ratio
    }

    fn uses_treasury_option_a_plus(&self) -> bool {
        M3_CFG.uses_treasury
    }

    fn uses_surgical_pruning_v13(&self) -> bool {
        M3_CFG.uses_pruning
    }
}
