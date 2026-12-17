use crate::domain::arms::m2_steroids_core::{M2SteroidsConfig, HYPER1200_CAP_WOP_SCALED};
use crate::domain::arms::m3_sprt_bounded::SprtTracker;
use crate::domain::arms::universes::STANDARD_12;
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto};
use crate::domain::cycle_flush::CycleFlushVariant;
use crate::domain::signals::ablation_types::{ArmId, EntrySignal, ExitReason, QueueAbortReason};
use crate::domain::types::Side;

macro_rules! define_m3_cycle_arm {
    ($doc:literal, $ty:ident, $stat:ident, $cfg:ident, $arm:ident, $name:literal, $var:ident) => {
        #[doc = $doc]
        pub struct $ty;
        pub static $stat: $ty = $ty;
        const $cfg: M2SteroidsConfig = M2SteroidsConfig::standard_12_cycle(ArmId::$arm, $name);
        impl ArmPolicy for $ty {
            fn spec(&self) -> ArmSpec {
                $cfg.spec()
            }
            fn allowed_symbols(&self) -> &'static [&'static str] {
                &STANDARD_12
            }
            fn check_entry(
                &self,
                s: &EntrySignal,
                nl: usize,
                ns: usize,
                busy: bool,
            ) -> Result<(), EntryVeto> {
                $cfg.check_entry(s, nl, ns, busy)
            }
            fn should_abort_queue(
                &self,
                side: Side,
                qa: i64,
                qi: i64,
                ofi: f64,
                u: f64,
                bt: f64,
            ) -> Option<QueueAbortReason> {
                $cfg.should_abort_queue(side, qa, qi, ofi, u, bt)
            }
            fn resolve_tp_bps(&self, sig: f64, ex: Option<f64>) -> Option<f64> {
                $cfg.resolve_tp_bps(sig, ex)
            }
            fn evaluate_active_exit(
                &self,
                _: &mut SprtTracker,
                _: f64,
                _: f64,
                _: i64,
                _: i64,
            ) -> Option<ExitReason> {
                None
            }
            fn telemetry_sl_bps(&self, _: &SprtTracker, _: f64) -> Option<f64> {
                None
            }
            fn funding_indexed_tp(&self) -> bool {
                true
            }
            fn cancel_resting_entry_on_close(&self) -> bool {
                true
            }
            fn min_entry_clip_ratio(&self) -> f64 {
                $cfg.min_entry_clip_ratio
            }
            fn uses_treasury_option_a_plus(&self) -> bool {
                $cfg.uses_treasury
            }
            fn uses_surgical_pruning_v13(&self) -> bool {
                $cfg.uses_pruning
            }
            /// Returns the cycle-flush physics variant governing portfolio settlement.
            fn cycle_flush_variant(&self) -> Option<CycleFlushVariant> {
                Some(CycleFlushVariant::$var)
            }
            fn max_entry_sigma_60s_bps(&self) -> Option<f64> {
                $cfg.max_entry_sigma_60s_bps
            }
            fn stub_hyper_cap_wop_scaled(&self) -> Option<i128> {
                Some(HYPER1200_CAP_WOP_SCALED)
            }
        }
    };
}

define_m3_cycle_arm!(
    "M3 Standard-12 Cycle-Flush V1 (24h lock + 1500 bps plateau + 100 bps/h to 3500 bps).",
    M3CycleV1Policy,
    M3_V1_POLICY,
    M3_V1_CFG,
    M3CycleV1,
    "M3_CYCLE_V1",
    V1
);
define_m3_cycle_arm!(
    "M3 Standard-12 Cycle-Flush V2 (24h lock + 1000 bps start + 100 bps/h to 3500 bps).",
    M3CycleV2Policy,
    M3_V2_POLICY,
    M3_V2_CFG,
    M3CycleV2,
    "M3_CYCLE_V2",
    V2
);
