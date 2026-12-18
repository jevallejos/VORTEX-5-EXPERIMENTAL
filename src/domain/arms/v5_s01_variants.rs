use crate::domain::arms::common_layers::V13_MAX_SAME_SIDE_SLOTS;
use crate::domain::arms::m2_steroids_core::{M2SteroidsConfig, HYPER1200_CAP_WOP_SCALED};
use crate::domain::arms::sprt_tracker::SprtTracker;
use crate::domain::arms::universes::UNIVERSE_18;
use crate::domain::arms::{ArmPolicy, ArmSpec, EntryVeto};
use crate::domain::cycle_flush::CycleFlushVariant;
use crate::domain::signals::ablation_types::{
    ArmId, EntrySignal, ExitReason, QueueAbortReason, MAX_TOTAL_SLOTS,
};
use crate::domain::types::{Side, SCALE_E8};

pub const EXP_01_TOTAL_SLOTS: usize = 12;
pub const EXP_01_SAME_SIDE_SLOTS: usize = 6;
pub const EXP_02_EXTRA6_CAP: usize = 4;
pub const EXP_03_FIFO_CAP_E8: i128 = 1_000 * SCALE_E8;

macro_rules! define_s01_arm {
    (
        $struct_name:ident,
        $static_name:ident,
        $arm_id:expr,
        $arm_name:expr,
        $slots_tot:expr,
        $slots_side:expr,
        $extra6_cap:expr,
        $fifo_cap:expr,
        $cpe_1hz:expr,
        $dir_drift:expr,
        $heat_halfclip:expr
    ) => {
        #[derive(Copy, Clone, Debug, Default)]
        pub struct $struct_name;

        impl $struct_name {
            const CFG: M2SteroidsConfig = M2SteroidsConfig::universe_18_cycle($arm_id, $arm_name)
                .with_slot_caps($slots_tot, $slots_side);
        }

        impl ArmPolicy for $struct_name {
            fn spec(&self) -> ArmSpec {
                Self::CFG.spec()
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
                Self::CFG.check_entry(sig, n_long, n_short, busy)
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
                Self::CFG.should_abort_queue(side, q_ahead_e8, q_init_e8, ofi_l1, u_bps, bin_tfi_5s)
            }
            fn resolve_tp_bps(
                &self,
                sigma_60s_bps: f64,
                existing_tp_bps: Option<f64>,
            ) -> Option<f64> {
                Self::CFG.resolve_tp_bps(sigma_60s_bps, existing_tp_bps)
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
                Self::CFG.min_entry_clip_ratio
            }
            fn uses_treasury_option_a_plus(&self) -> bool {
                Self::CFG.uses_treasury
            }
            fn uses_surgical_pruning_v13(&self) -> bool {
                Self::CFG.uses_pruning
            }
            fn cycle_flush_variant(&self) -> Option<CycleFlushVariant> {
                Some(CycleFlushVariant::V1)
            }
            fn max_entry_sigma_60s_bps(&self) -> Option<f64> {
                Self::CFG.max_entry_sigma_60s_bps
            }
            fn stub_hyper_cap_wop_scaled(&self) -> Option<i128> {
                Some(HYPER1200_CAP_WOP_SCALED)
            }
            fn uses_storm_shield_a24(&self) -> bool {
                true
            }
            fn max_total_slots(&self) -> usize {
                Self::CFG.max_total_slots
            }
            fn max_same_side_slots(&self) -> usize {
                Self::CFG.max_same_side_slots
            }
            fn max_extra6_slots(&self) -> Option<usize> {
                $extra6_cap
            }
            fn fifo_cap_e8(&self) -> Option<i128> {
                $fifo_cap
            }
            fn uses_cpe_combo_1hz(&self) -> bool {
                $cpe_1hz
            }
            fn uses_dir_drift_6h(&self) -> bool {
                $dir_drift
            }
            fn uses_heat_halfclip(&self) -> bool {
                $heat_halfclip
            }
        }

        pub static $static_name: $struct_name = $struct_name;
    };
}

define_s01_arm!(
    Exp00Ctrl,
    EXP_00_CTRL_POLICY,
    ArmId::Exp00Ctrl,
    "EXP_00_CTRL",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    None,
    None,
    false,
    false,
    false
);
define_s01_arm!(
    Exp01Slots12,
    EXP_01_SLOTS_12_POLICY,
    ArmId::Exp01Slots12,
    "EXP_01_SLOTS_12",
    EXP_01_TOTAL_SLOTS,
    EXP_01_SAME_SIDE_SLOTS,
    None,
    None,
    false,
    false,
    false
);
define_s01_arm!(
    Exp02E6Cap4,
    EXP_02_E6_CAP4_POLICY,
    ArmId::Exp02E6Cap4,
    "EXP_02_E6_CAP4",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    Some(EXP_02_EXTRA6_CAP),
    None,
    false,
    false,
    false
);
define_s01_arm!(
    Exp03Fifocap1k,
    EXP_03_FIFOCAP_1K_POLICY,
    ArmId::Exp03Fifocap1k,
    "EXP_03_FIFOCAP_1K",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    None,
    Some(EXP_03_FIFO_CAP_E8),
    false,
    false,
    false
);
define_s01_arm!(
    Exp04Cpe1hz,
    EXP_04_CPE_1HZ_POLICY,
    ArmId::Exp04Cpe1hz,
    "EXP_04_CPE_1HZ",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    None,
    None,
    true,
    false,
    false
);
define_s01_arm!(
    Exp05DirDrift,
    EXP_05_DIR_DRIFT_POLICY,
    ArmId::Exp05DirDrift,
    "EXP_05_DIR_DRIFT",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    None,
    None,
    false,
    true,
    false
);
define_s01_arm!(
    Exp06HeatHalfclip,
    EXP_06_HEAT_HALFCLIP_POLICY,
    ArmId::Exp06HeatHalfclip,
    "EXP_06_HEAT_HALFCLIP",
    MAX_TOTAL_SLOTS,
    V13_MAX_SAME_SIDE_SLOTS,
    None,
    None,
    false,
    false,
    true
);
