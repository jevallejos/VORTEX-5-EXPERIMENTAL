use serde::{Deserialize, Serialize};

use crate::domain::cycle_flush::CycleFlushVariant;
use crate::domain::signals::ablation_types::{
    ArmId, EntrySignal, ExitReason, QueueAbortReason, VetoLayer, MAX_TOTAL_SLOTS,
};
use crate::domain::types::Side;

pub mod common_layers;
pub mod m2_steroids_core;
pub mod sprt_tracker;
pub mod universes;
pub mod v5_s01_variants;

/// O(1) bitmask over operable universe indices (`sym_idx < 64`).
/// Defaults to `ALL_12` for V1.2 parity while supporting up to 64 pairs (e.g. M4 18 pairs).
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SymbolMask(u64);

impl SymbolMask {
    pub const MAX_SYMBOLS: usize = 64;
    pub const EMPTY: Self = Self(0);
    pub const ALL_12: Self = Self((1u64 << 12) - 1);

    #[must_use]
    pub const fn all_standard_12() -> Self {
        Self::ALL_12
    }

    /// Builds a contiguous mask for the first `count` symbols (`0..count`), clamped at 64.
    #[must_use]
    pub const fn from_count(count: usize) -> Self {
        if count == 0 {
            Self(0)
        } else if count >= Self::MAX_SYMBOLS {
            Self(u64::MAX)
        } else {
            Self((1u64 << count) - 1)
        }
    }

    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Sets `sym_idx` if `< 64`; out-of-range indices are safely ignored.
    #[must_use]
    pub const fn with_index(self, sym_idx: usize) -> Self {
        if sym_idx < Self::MAX_SYMBOLS {
            Self(self.0 | (1u64 << sym_idx))
        } else {
            self
        }
    }

    /// Returns `true` iff `sym_idx < 64` and its bit is enabled.
    #[must_use]
    pub const fn contains(self, sym_idx: usize) -> bool {
        sym_idx < Self::MAX_SYMBOLS && ((self.0 >> sym_idx) & 1) != 0
    }

    #[must_use]
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

impl Default for SymbolMask {
    fn default() -> Self {
        Self::ALL_12
    }
}

/// Structured entry veto including whether convex imbalance penalty triggered `SlotCap`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct EntryVeto {
    pub layer: VetoLayer,
    pub is_imbalance_penalty: bool,
}

/// Take-profit maker order lifecycle for passive-TP arms.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TpPlacementMode {
    PerFill,
    UnifiedReplace,
}

/// Exit architecture for a registered experimental arm.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExitMode {
    PassiveTp(TpPlacementMode),
    ActiveSprtEscape,
}

/// Static declarative descriptor for an isolated arm module.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ArmSpec {
    pub id: ArmId,
    pub name: &'static str,
    pub symbol_mask: SymbolMask,
    pub exit_mode: ExitMode,
    pub uses_anti_loss_entry: bool,
    pub uses_green_opt: bool,
    pub uses_sprt_exit: bool,
}

/// Polymorphic domain contract isolating each arm's entry, queue-abort, TP, and exit policy.
pub trait ArmPolicy: Send + Sync {
    fn spec(&self) -> ArmSpec;

    fn allowed_symbols(&self) -> &'static [&'static str] {
        &universes::STANDARD_12
    }

    fn symbol_mask(&self) -> SymbolMask {
        self.spec().symbol_mask
    }

    fn tp_placement_mode(&self) -> Option<TpPlacementMode> {
        match self.spec().exit_mode {
            ExitMode::PassiveTp(mode) => Some(mode),
            ExitMode::ActiveSprtEscape => None,
        }
    }

    fn uses_queue_abort(&self) -> bool {
        self.spec().uses_anti_loss_entry
    }

    fn check_entry(
        &self,
        sig: &EntrySignal,
        n_long: usize,
        n_short: usize,
        busy: bool,
    ) -> Result<(), EntryVeto>;

    fn should_abort_queue(
        &self,
        side: Side,
        q_ahead_e8: i64,
        q_init_e8: i64,
        ofi_l1: f64,
        u_bps: f64,
        bin_tfi_5s: f64,
    ) -> Option<QueueAbortReason>;

    fn resolve_tp_bps(&self, sigma_60s_bps: f64, existing_tp_bps: Option<f64>) -> Option<f64>;

    fn evaluate_active_exit(
        &self,
        sprt: &mut sprt_tracker::SprtTracker,
        ret_bps: f64,
        sigma_60s_bps: f64,
        held_ns: i64,
        now_ns: i64,
    ) -> Option<ExitReason>;

    fn telemetry_sl_bps(&self, sprt: &sprt_tracker::SprtTracker, sigma_60s_bps: f64)
        -> Option<f64>;

    fn funding_indexed_tp(&self) -> bool {
        false
    }

    fn cancel_resting_entry_on_close(&self) -> bool {
        false
    }

    fn min_entry_clip_ratio(&self) -> f64 {
        0.0
    }

    fn uses_treasury_option_a_plus(&self) -> bool {
        false
    }

    fn uses_surgical_pruning_v13(&self) -> bool {
        false
    }

    fn cycle_flush_variant(&self) -> Option<CycleFlushVariant> {
        None
    }

    fn max_entry_sigma_60s_bps(&self) -> Option<f64> {
        None
    }

    fn stub_hyper_cap_wop_scaled(&self) -> Option<i128> {
        None
    }

    fn uses_storm_shield_a24(&self) -> bool {
        false
    }

    fn uses_emergency_pruning_2a_2b(&self) -> bool {
        self.uses_surgical_pruning_v13() && self.cycle_flush_variant().is_none()
    }

    fn max_total_slots(&self) -> usize {
        MAX_TOTAL_SLOTS
    }

    fn max_same_side_slots(&self) -> usize {
        common_layers::V13_MAX_SAME_SIDE_SLOTS
    }

    fn max_extra6_slots(&self) -> Option<usize> {
        None
    }

    fn fifo_cap_e8(&self) -> Option<i128> {
        None
    }

    fn uses_cpe_combo_1hz(&self) -> bool {
        false
    }

    fn uses_dir_drift_6h(&self) -> bool {
        false
    }

    fn uses_heat_halfclip(&self) -> bool {
        false
    }

    fn vault_dir_name(&self) -> &'static str {
        self.spec().id.as_str()
    }
}

/// Registered active arms evaluated by `AblationRunner` (7 Sprint #01 arms in canonical EXP_00..EXP_06 order).
pub const ACTIVE_ARMS: [&'static dyn ArmPolicy; 7] = [
    &v5_s01_variants::EXP_00_CTRL_POLICY,
    &v5_s01_variants::EXP_01_SLOTS_12_POLICY,
    &v5_s01_variants::EXP_02_E6_CAP4_POLICY,
    &v5_s01_variants::EXP_03_FIFOCAP_1K_POLICY,
    &v5_s01_variants::EXP_04_CPE_1HZ_POLICY,
    &v5_s01_variants::EXP_05_DIR_DRIFT_POLICY,
    &v5_s01_variants::EXP_06_HEAT_HALFCLIP_POLICY,
];

#[must_use]
pub fn active_arm_registry() -> &'static [&'static dyn ArmPolicy] {
    &ACTIVE_ARMS
}

#[must_use]
pub fn policy_for(arm: ArmId) -> &'static dyn ArmPolicy {
    match arm {
        ArmId::Exp00Ctrl => &v5_s01_variants::EXP_00_CTRL_POLICY,
        ArmId::Exp01Slots12 => &v5_s01_variants::EXP_01_SLOTS_12_POLICY,
        ArmId::Exp02E6Cap4 => &v5_s01_variants::EXP_02_E6_CAP4_POLICY,
        ArmId::Exp03Fifocap1k => &v5_s01_variants::EXP_03_FIFOCAP_1K_POLICY,
        ArmId::Exp04Cpe1hz => &v5_s01_variants::EXP_04_CPE_1HZ_POLICY,
        ArmId::Exp05DirDrift => &v5_s01_variants::EXP_05_DIR_DRIFT_POLICY,
        ArmId::Exp06HeatHalfclip => &v5_s01_variants::EXP_06_HEAT_HALFCLIP_POLICY,
    }
}
