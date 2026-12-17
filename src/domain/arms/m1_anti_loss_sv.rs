use crate::domain::arms::m2_steroids_core::M2SteroidsConfig;
use crate::domain::arms::m3_sprt_bounded::SprtTracker;
use crate::domain::arms::universes::HIVOL_12;
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto};
use crate::domain::signals::ablation_types::{ArmId, EntrySignal, ExitReason, QueueAbortReason};
use crate::domain::types::Side;

/// V1.3.1 / V4 reference HiVol arm (`M1_REF`): shared `M2SteroidsConfig` + Option A+ + surgical pruning on `HIVOL_12`.
pub struct M1RefPolicy;

pub static M1_POLICY: M1RefPolicy = M1RefPolicy;

const M1_CFG: M2SteroidsConfig = M2SteroidsConfig::hivol_12(ArmId::M1Ref, "M1_REF");

impl ArmPolicy for M1RefPolicy {
    fn spec(&self) -> ArmSpec {
        M1_CFG.spec()
    }

    fn allowed_symbols(&self) -> &'static [&'static str] {
        &HIVOL_12
    }

    fn check_entry(
        &self,
        sig: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        M1_CFG.check_entry(sig, n_long, n_short, busy)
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
        M1_CFG.should_abort_queue(side, q_ahead_e8, q_init_e8, ofi_l1, u_bps, bin_tfi_5s)
    }

    fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64> {
        M1_CFG.resolve_tp_bps(sigma_60s_bps, existing_tp_bps)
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
        M1_CFG.min_entry_clip_ratio
    }

    fn uses_treasury_option_a_plus(&self) -> bool {
        M1_CFG.uses_treasury
    }

    fn uses_surgical_pruning_v13(&self) -> bool {
        M1_CFG.uses_pruning
    }
}
