use serde::{Deserialize, Serialize};

use crate::domain::signals::ablation_types::ExitReason;

pub const NS_PER_SEC: i64 = 1_000_000_000;
pub const NS_PER_MIN: i64 = 60 * NS_PER_SEC;
pub const NS_PER_HOUR: i64 = 3_600 * NS_PER_SEC;
pub const LOCKED_24H_NS: i64 = 24 * NS_PER_HOUR;
pub const THETA_CAP_BPS: i64 = 3_500;
pub const THETA_V1_PLATEAU_BPS: i64 = 1_500;
pub const THETA_V2_START_BPS: i64 = 1_000;
pub const BABY_IMMUNITY_MAX_AGE_NS: i64 = 30 * NS_PER_MIN;
pub const BABY_IMMUNITY_MIN_UPNL_BPS: f64 = -250.0;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CycleFlushVariant {
    V1,
    V2,
}

impl CycleFlushVariant {
    /// Canonical string identifier for telemetry and serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "V1",
            Self::V2 => "V2",
        }
    }

    /// Maps each cycle-flush variant to its corresponding domain `ExitReason`.
    #[must_use]
    pub const fn exit_reason(self) -> ExitReason {
        match self {
            Self::V1 => ExitReason::CycleFlushV1,
            Self::V2 => ExitReason::CycleFlushV2,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum CyclePhase {
    #[default]
    #[serde(rename = "LOCKED_24H")]
    Locked24h,
    #[serde(rename = "WATCHING")]
    Watching,
}

impl CyclePhase {
    /// Canonical state name matching JSON serde serialization.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Locked24h => "LOCKED_24H",
            Self::Watching => "WATCHING",
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleLedgerMeta {
    pub vault_locked_e8: i128,
    pub compound_e8: i128,
    #[serde(default)]
    pub w_op_e8: Option<i128>,
    #[serde(default)]
    pub w_cap_e8: Option<i128>,
}

impl CycleLedgerMeta {
    #[must_use]
    pub const fn for_w0(w0_e8: i128) -> Self {
        Self {
            vault_locked_e8: 0,
            compound_e8: 0,
            w_op_e8: Some(w0_e8),
            w_cap_e8: None,
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleSettlement {
    pub g_cycle_e8: i128,
    pub actual_red_cost_e8: i128,
    pub net_post_e8: i128,
    pub debt_paid_e8: i128,
    pub liq_debt_after_e8: i128,
    pub vault_transfer_e8: i128,
    pub capital_retained_e8: i128,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CycleFlushTelemetry {
    pub variant: CycleFlushVariant,
    pub cycle_state: String,
    pub cycle_start_ts_ns: i64,
    pub cycle_elapsed_secs: f64,
    pub cycle_elapsed_h: f64,
    pub cycle_op_gain_e8: i128,
    #[serde(default)]
    pub liq_debt_e8: i128,
    #[serde(default)]
    pub debt_paid_e8: i128,
    pub g_min_e8: i128,
    pub red_positions_count: usize,
    #[serde(default)]
    pub babies_spared: usize,
    pub red_close_cost_e8: i128,
    pub ratio_bps: Option<i64>,
    pub ratio_pct: f64,
    pub theta_bps: Option<i64>,
    pub theta_pct: f64,
    pub cycles_completed: u64,
    pub limbo_secs: f64,
    pub limbo_hours: f64,
    pub vault_locked_e8: i128,
    pub w_op_e8: i128,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w_cap_e8: Option<i128>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CycleFlushEvent {
    pub ts_ns: i64,
    pub variant: CycleFlushVariant,
    pub cycle_num: u64,
    pub cycle_elapsed_secs: f64,
    pub g_cycle_e8: i128,
    #[serde(default)]
    pub cycle_op_gain_e8: i128,
    pub actual_red_cost_e8: i128,
    pub net_post_e8: i128,
    #[serde(default)]
    pub liq_debt_e8: i128,
    #[serde(default)]
    pub debt_paid_e8: i128,
    pub vault_transfer_e8: i128,
    pub capital_retained_e8: i128,
    pub op_wallet_after_e8: i128,
    pub vault_locked_after_e8: i128,
    pub reds_closed: usize,
    #[serde(default)]
    pub babies_spared: usize,
    pub taker_fills: u64,
    pub theta_pct: f64,
    pub ratio_pct: f64,
    pub drift_e8: i128,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum CycleEvalAction {
    None,
    StartTakerExec,
}

/// Minimum operational cycle gain `G_min = floor(W_op / 100)` (`100` bps for V1/V2).
#[must_use]
pub const fn g_min_e8(_variant: CycleFlushVariant, w_op_e8: i128) -> i128 {
    if w_op_e8 <= 0 {
        i128::MAX
    } else {
        w_op_e8 / 100
    }
}

/// Returns `true` when an unrealized losing position is younger than 30 min and milder than `-250` bps.
#[must_use]
pub fn is_protected_baby_red(age_ns: i64, upnl_e8: i128, entry_notional_e8: i128) -> bool {
    if upnl_e8 >= 0 || !(0..BABY_IMMUNITY_MAX_AGE_NS).contains(&age_ns) || entry_notional_e8 <= 0 {
        return false;
    }
    let upnl_bps = (upnl_e8 as f64 / entry_notional_e8 as f64) * 10_000.0;
    upnl_bps.is_finite() && upnl_bps > BABY_IMMUNITY_MIN_UPNL_BPS
}

/// Exact ceiling ratio `ceil(L * 10_000 / G)` in bps; `None` if `G <= 0`, `Some(0)` if `L <= 0`.
#[must_use]
pub fn ratio_bps_ceil(red_close_cost_e8: i128, g_cycle_e8: i128) -> Option<i64> {
    if g_cycle_e8 <= 0 {
        return None;
    }
    if red_close_cost_e8 <= 0 {
        return Some(0);
    }
    if let Some(num) = red_close_cost_e8
        .checked_mul(10_000)
        .and_then(|v| v.checked_add(g_cycle_e8 - 1))
    {
        return Some((num / g_cycle_e8).min(i128::from(i64::MAX)) as i64);
    }
    let raw = (((red_close_cost_e8 as f64) / (g_cycle_e8 as f64)) * 10_000.0).ceil();
    Some(if !raw.is_finite() || raw >= (i64::MAX as f64) {
        i64::MAX
    } else {
        (raw as i64).max(0)
    })
}

/// Finite display percentage `(L / G) * 100.0` clamped to `[0.0, 9999.99]`.
#[must_use]
pub fn ratio_pct_f64(red_close_cost_e8: i128, g_cycle_e8: i128) -> f64 {
    if g_cycle_e8 <= 0 || red_close_cost_e8 <= 0 {
        return 0.0;
    }
    let pct = ((red_close_cost_e8 as f64) / (g_cycle_e8 as f64)) * 100.0;
    if pct.is_finite() {
        pct.clamp(0.0, 9999.99)
    } else {
        9999.99
    }
}

const fn theta_hourly_schedule_bps(
    elapsed_ns: i64,
    start_bps: i64,
    ramp_start_h: i64,
) -> Option<i64> {
    if elapsed_ns < LOCKED_24H_NS {
        return None;
    }
    let extra_h = (elapsed_ns / NS_PER_HOUR) - ramp_start_h;
    let delta = if extra_h > 0 {
        100_i64.saturating_mul(extra_h)
    } else {
        0
    };
    let val = start_bps.saturating_add(delta);
    Some(if val > THETA_CAP_BPS {
        THETA_CAP_BPS
    } else {
        val
    })
}

/// V1 loss-tolerance schedule: locked `<24h`, `1500` bps `[24h, 36h)`, `+100` bps/h to `3500` at `56h`.
#[must_use]
pub const fn theta_v1_bps(elapsed_ns: i64) -> Option<i64> {
    theta_hourly_schedule_bps(elapsed_ns, THETA_V1_PLATEAU_BPS, 36)
}

/// V2 loss-tolerance schedule: locked `<24h`, `1000 + 100 * floor(h - 24)` bps capped at `3500` at `49h`.
#[must_use]
pub const fn theta_v2_bps(elapsed_ns: i64) -> Option<i64> {
    theta_hourly_schedule_bps(elapsed_ns, THETA_V2_START_BPS, 24)
}

/// Exact inequality `L / G <= theta_bps / 10_000` via cross-multiplication `L * 10_000 <= G * theta_bps`.
#[must_use]
pub fn ratio_within_theta_bps(red_close_cost_e8: i128, g_cycle_e8: i128, theta_bps: i64) -> bool {
    if g_cycle_e8 <= 0 || theta_bps < 0 {
        return false;
    }
    if red_close_cost_e8 <= 0 {
        return true;
    }
    if let (Some(a), Some(b)) = (
        (red_close_cost_e8 as u128).checked_mul(10_000),
        (g_cycle_e8 as u128).checked_mul(theta_bps as u128),
    ) {
        a <= b
    } else {
        (red_close_cost_e8 as f64) * 10_000.0 <= (g_cycle_e8 as f64) * (theta_bps as f64)
    }
}

/// Settles cycle cashflows with debt recovery, HWM `NET_50_50` sweep, and optional operational cap.
#[must_use]
pub fn compute_cycle_settlement_capped(
    w0_e8: i128,
    op_after_flush_e8: i128,
    cycle_op_gain_e8: i128,
    flush_realized_net_e8: i128,
    liq_debt_e8: i128,
    w_cap_e8: Option<i128>,
) -> CycleSettlement {
    let actual_red_cost_e8 = flush_realized_net_e8.saturating_neg().max(0);
    let net_post_e8 = cycle_op_gain_e8.saturating_add(flush_realized_net_e8);
    let surplus_e8 = net_post_e8.max(0);
    let debt_in = liq_debt_e8.max(0);
    let debt_paid_e8 = surplus_e8.min(debt_in);
    let liq_debt_after_e8 = debt_in.saturating_sub(debt_paid_e8);
    let rem_surplus_e8 = surplus_e8.saturating_sub(debt_paid_e8);
    let base_vault_e8 = rem_surplus_e8 / 2;
    let raw_vault_e8 = if let Some(cap) = w_cap_e8.filter(|&c| op_after_flush_e8 > c) {
        let cap_sweep = rem_surplus_e8.min(op_after_flush_e8.saturating_sub(cap));
        base_vault_e8.max(cap_sweep)
    } else {
        base_vault_e8
    };
    let max_sweep_e8 = op_after_flush_e8.saturating_sub(w0_e8).max(0);
    let vault_transfer_e8 = raw_vault_e8.min(max_sweep_e8).max(0);
    let capital_retained_e8 = net_post_e8.saturating_sub(vault_transfer_e8);
    CycleSettlement {
        g_cycle_e8: cycle_op_gain_e8,
        actual_red_cost_e8,
        net_post_e8,
        debt_paid_e8,
        liq_debt_after_e8,
        vault_transfer_e8,
        capital_retained_e8,
    }
}

/// Settles cycle cashflows with debt recovery and strict HWM `NET_50_50` vault sweep.
#[must_use]
pub fn compute_cycle_settlement(
    w0_e8: i128,
    op_after_flush_e8: i128,
    cycle_op_gain_e8: i128,
    flush_realized_net_e8: i128,
    liq_debt_e8: i128,
) -> CycleSettlement {
    compute_cycle_settlement_capped(
        w0_e8,
        op_after_flush_e8,
        cycle_op_gain_e8,
        flush_realized_net_e8,
        liq_debt_e8,
        None,
    )
}
