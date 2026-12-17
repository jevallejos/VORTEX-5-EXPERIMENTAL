use crate::domain::arms::m2_steroids_core::{M2SteroidsConfig, HYPER1200_CAP_WOP_SCALED};
use crate::domain::arms::m3_sprt_bounded::SprtTracker;
use crate::domain::arms::universes::{HIVOL_12, UNIVERSE_18};
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto};
use crate::domain::cycle_flush::CycleFlushVariant;
use crate::domain::signals::ablation_types::{ArmId, EntrySignal, ExitReason, QueueAbortReason};
use crate::domain::types::Side;

macro_rules! define_fortress_v3_arm {
    ($doc:literal, $ty:ident, $stat:ident, $cfg:ident, $ctor:ident, $arm:ident, $name:literal, $syms:expr) => {
        #[doc = $doc]
        pub struct $ty;
        pub static $stat: $ty = $ty;
        const $cfg: M2SteroidsConfig = M2SteroidsConfig::$ctor(ArmId::$arm, $name);
        impl ArmPolicy for $ty {
            fn spec(&self) -> ArmSpec {
                $cfg.spec()
            }
            fn allowed_symbols(&self) -> &'static [&'static str] {
                &$syms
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
            fn cycle_flush_variant(&self) -> Option<CycleFlushVariant> {
                Some(CycleFlushVariant::V1)
            }
            fn max_entry_sigma_60s_bps(&self) -> Option<f64> {
                $cfg.max_entry_sigma_60s_bps
            }
            fn stub_hyper_cap_wop_scaled(&self) -> Option<i128> {
                Some(HYPER1200_CAP_WOP_SCALED)
            }
            /// Enables the causal drain-only A2.4 storm shield gate (72/40 bps).
            fn uses_storm_shield_a24(&self) -> bool {
                true
            }
        }
    };
}

define_fortress_v3_arm!(
    "M1 HiVol Fortress V3: Cycle-Flush V1 + Hyper1200 + A2.4 Storm Shield (72/40) + NET_50_50.",
    M1FortressV3Policy,
    M1_FORTRESS_V3_POLICY,
    M1_FORTRESS_V3_CFG,
    hivol_12_cycle,
    M1FortressV3,
    "M1_FORTRESS_V3",
    HIVOL_12
);
define_fortress_v3_arm!(
    "M4 Universe-18 Fortress V3: Cycle-Flush V1 + Hyper1200 + A2.4 Storm Shield (72/40) + NET_50_50.",
    M4FortressV3Policy,
    M4_FORTRESS_V3_POLICY,
    M4_FORTRESS_V3_CFG,
    universe_18_cycle,
    M4FortressV3,
    "M4_FORTRESS_V3",
    UNIVERSE_18
);
