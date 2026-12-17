//! Pure SSOT re-exports from `crate::domain::arms` for backward-compatible imports.

pub use crate::domain::arms::common_layers::{
    can_amend_resting_order, should_abort_resting_queue, ESCAPE_MAKER_TIMEOUT_NS, K_PERSIST_NS,
};
pub use crate::domain::arms::m2_steroids_core::{
    green_opt_entry_passes, green_opt_tp_bps, should_abort_green_opt_queue, GREEN_OPT_MIN_BIN_TFI,
    GREEN_OPT_MIN_SCORE_3F, GREEN_OPT_MIN_U_BPS, GREEN_OPT_TP_MAX_BPS, GREEN_OPT_TP_MIN_BPS,
};
pub use crate::domain::arms::m3_sprt_bounded::{SprtTracker, TAU_MAX_NS};
