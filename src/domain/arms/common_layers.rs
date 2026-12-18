use crate::domain::arms::EntryVeto;
use crate::domain::signals::ablation_signals::{
    BASE_3F_THRESHOLD, HAWKES_CRIT_ETA, MAX_SPREAD_BPS, MIN_SIGMA_60S_BPS,
};
use crate::domain::signals::ablation_types::{
    EntrySignal, QueueAbortReason, VetoLayer, MAX_LONG_SLOTS, MAX_SHORT_SLOTS, MAX_TOTAL_SLOTS,
};
use crate::domain::types::Side;

pub const K_PERSIST_NS: i64 = 2_000_000_000;
pub const ESCAPE_MAKER_TIMEOUT_NS: i64 = 1_500_000_000;
pub const V13_MAX_SAME_SIDE_SLOTS: usize = 5;
pub const V13_MAX_DIR_IMBALANCE: isize = 4;
pub const V13_IMBALANCE_BASE_SCORE: f64 = 0.48;
pub const V13_IMBALANCE_STEP_SLOPE: f64 = 0.20;

/// Returns `true` when a resting entry order has persisted at least `K_PERSIST_NS`.
#[must_use]
pub const fn can_amend_resting_order(placed_ns: i64, now_ns: i64) -> bool {
    now_ns.saturating_sub(placed_ns) >= K_PERSIST_NS
}

/// V1.3 C01-fixed directional imbalance guard with parameterized same-side cap & `|N_L - N_S| <= 4`,
/// plus convex score threshold anchored at `0.48` starting from `side_imbalance >= 3`.
/// Returns `Some(true)` for score-imbalance penalty, `Some(false)` for hard loose cap, `None` if allowed.
#[must_use]
pub fn is_imbalance_veto_v13_with_cap(
    score_abs: f64,
    side_imbalance: isize,
    same_side_count: usize,
    max_same_side: usize,
) -> Option<bool> {
    if same_side_count >= max_same_side || side_imbalance.saturating_add(1) > V13_MAX_DIR_IMBALANCE
    {
        return Some(false);
    }
    let d_s = (side_imbalance - 2).max(0);
    if d_s > 0 {
        let req = V13_IMBALANCE_BASE_SCORE * (1.0 + V13_IMBALANCE_STEP_SLOPE * (d_s as f64));
        if !score_abs.is_finite() || score_abs < req {
            return Some(true);
        }
    }
    None
}

/// V1.3 C01-fixed directional imbalance guard with default `V13_MAX_SAME_SIDE_SLOTS` (`5`).
#[must_use]
pub fn is_imbalance_veto_v13(
    score_abs: f64,
    side_imbalance: isize,
    same_side_count: usize,
) -> Option<bool> {
    is_imbalance_veto_v13_with_cap(
        score_abs,
        side_imbalance,
        same_side_count,
        V13_MAX_SAME_SIDE_SLOTS,
    )
}

/// Convex portfolio imbalance penalty when adding to the dominant side (`|ic| >= 3`).
#[must_use]
pub fn is_imbalance_penalty_veto(sig: &EntrySignal, n_long: usize, n_short: usize) -> bool {
    let is_l = sig.side == Side::Long;
    let (same, cap) = [(n_short, MAX_SHORT_SLOTS), (n_long, MAX_LONG_SLOTS)][usize::from(is_l)];
    let ic = (n_long as isize) - (n_short as isize);
    let ia = ic + [-1, 1][usize::from(is_l)];
    let req = BASE_3F_THRESHOLD * (1.0 + 0.25 * ((ic.abs() - 2) as f64));
    let ok = ia.abs() > ic.abs() && ic.abs() >= 3 && n_long + n_short < MAX_TOTAL_SLOTS;
    ok && same < cap && (!sig.score_3f.is_finite() || sig.score_3f.abs() < req)
}

/// Slot-capacity guard without anti-loss filters (baseline/test policies).
pub fn check_slot_cap_only(
    side: Side,
    n_long: usize,
    n_short: usize,
    busy: bool,
) -> Result<(), EntryVeto> {
    let is_l = side == Side::Long;
    if busy
        || n_long + n_short >= MAX_TOTAL_SLOTS
        || (is_l && n_long >= MAX_LONG_SLOTS)
        || (!is_l && n_short >= MAX_SHORT_SLOTS)
    {
        return Err(EntryVeto {
            layer: VetoLayer::SlotCap,
            is_imbalance_penalty: false,
        });
    }
    Ok(())
}

/// Evaluates the 5 anti-loss entry layers in strict V1.2 precedence order.
pub fn check_anti_loss_layers(
    e: &EntrySignal,
    nl: usize,
    ns: usize,
    busy: bool,
) -> Result<(), EntryVeto> {
    use VetoLayer::*;
    let s = e.side.sign_f64();
    let (u, bt, et, de, rs) = (e.u_bps, e.binance_tfi_5s, e.eta_t, e.deta_dt, e.r_signed);
    let (sp, sg, ub, tb) = (e.spread_bps, e.sigma_60s_bps, e.u_btc_10s_bps, e.tfi_btc_5s);
    let cap = [ns >= MAX_SHORT_SLOTS, nl >= MAX_LONG_SLOTS][usize::from(s > 0.0)];
    let imb = is_imbalance_penalty_veto(e, nl, ns);
    let ok = |xs: &[f64]| xs.iter().all(|x| x.is_finite());
    let v1 = !ok(&[u, bt]) || s * u < -2.5 || s * bt < -0.25;
    let v2 = !ok(&[et, de, rs]) || (et >= HAWKES_CRIT_ETA && de > 0.0 && s * rs <= 0.0);
    let v4 = !ok(&[sp, sg]) || sp < 0.0 || sp > MAX_SPREAD_BPS || sg < MIN_SIGMA_60S_BPS;
    let v5 = !ok(&[ub, tb]) || s * ub < -10.0 || s * tb < -0.70;
    let v6 = busy || nl + ns >= MAX_TOTAL_SLOTS || cap || imb;
    [Oracle, Hawkes, Friction, BtcGuard, SlotCap]
        .into_iter()
        .zip([v1, v2, v4, v5, v6])
        .find_map(|(l, v)| v.then_some(l))
        .map_or(Ok(()), |layer| {
            Err(EntryVeto {
                layer,
                is_imbalance_penalty: layer == SlotCap && imb,
            })
        })
}

/// Standard anti-loss queue abort rule for resting entry orders.
#[must_use]
pub fn should_abort_resting_queue(
    side: Side,
    q_ahead_e8: i64,
    q_init_e8: i64,
    ofi_l1: f64,
    u_bps: f64,
    binance_tfi_5s: f64,
) -> Option<QueueAbortReason> {
    if !u_bps.is_finite() || !binance_tfi_5s.is_finite() {
        return Some(QueueAbortReason::OracleToxic);
    }
    let s = side.sign_f64();
    if s * u_bps < -2.5 || s * binance_tfi_5s < -0.25 {
        return Some(QueueAbortReason::OracleToxic);
    }
    let safe_ofi = if ofi_l1.is_finite() { ofi_l1 } else { 0.0 };
    if q_init_e8 > 0 {
        let ratio = (q_ahead_e8.max(0) as f64) / (q_init_e8 as f64);
        if ratio.is_finite() && ratio < 0.25 && (s * safe_ofi < -0.35 || s * u_bps < -1.5) {
            return Some(QueueAbortReason::AdverseQueueDepletion);
        }
    }
    None
}
