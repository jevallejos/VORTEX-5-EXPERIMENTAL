use crate::domain::arms::m2_steroids_core::M2SteroidsConfig;
use crate::domain::arms::m3_sprt_bounded::SprtTracker;
use crate::domain::arms::universes::UNIVERSE_18;
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto};
use crate::domain::signals::ablation_types::{ArmId, EntrySignal, ExitReason, QueueAbortReason};
use crate::domain::types::Side;

/// V1.3.1 / V4 reference 18-pair arm (`M4_REF`): shared `M2SteroidsConfig` + Option A+ + pruning on `UNIVERSE_18`.
pub struct M4RefPolicy;

pub static M4_POLICY: M4RefPolicy = M4RefPolicy;

const M4_CFG: M2SteroidsConfig = M2SteroidsConfig::universe_18(ArmId::M4Ref, "M4_REF");

impl ArmPolicy for M4RefPolicy {
    fn spec(&self) -> ArmSpec {
        M4_CFG.spec()
    }

    fn allowed_symbols(&self) -> &'static [&'static str] {
        &UNIVERSE_18
    }

    fn check_entry(
        &self,
        sig: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        M4_CFG.check_entry(sig, n_long, n_short, busy)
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
        M4_CFG.should_abort_queue(side, q_ahead_e8, q_init_e8, ofi_l1, u_bps, bin_tfi_5s)
    }

    fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64> {
        M4_CFG.resolve_tp_bps(sigma_60s_bps, existing_tp_bps)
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
        M4_CFG.min_entry_clip_ratio
    }

    fn uses_treasury_option_a_plus(&self) -> bool {
        M4_CFG.uses_treasury
    }

    fn uses_surgical_pruning_v13(&self) -> bool {
        M4_CFG.uses_pruning
    }
}
