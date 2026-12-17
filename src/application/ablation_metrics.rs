use std::collections::{BTreeMap, VecDeque};

use serde::{Deserialize, Serialize};

use crate::application::ablation_ledger::PortfolioLedger;
use crate::application::ablation_telemetry::OpenPositionView;
pub use crate::application::ablation_vault_accums::{FillRatioAccum, SymbolTradeAccum};
use crate::domain::cycle_flush::CycleFlushTelemetry;
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_types::{
    ArmId, ArmMetricsSnapshot, CapitalTier, CLIP_DEN, CLIP_NUM,
};
use crate::domain::treasury::TreasurySnapshot;
use crate::domain::types::{Side, BPS_PER_UNIT, SCALE_E8};

const RING_CAP: usize = 4096;
const MARKOUT_CAP: usize = 2048;
const MK_HORIZONS_NS: [i64; 3] = [1_000_000_000, 5_000_000_000, 15_000_000_000];

/// Bounded O(1)-RAM quantile ring buffer for MAE and hold-time telemetry.
#[derive(Clone, Debug, Default)]
pub struct RingQuantileBuffer(VecDeque<f64>);

impl RingQuantileBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self(VecDeque::new())
    }

    pub fn push(&mut self, v: f64) {
        if v.is_finite() {
            if self.0.len() >= RING_CAP {
                self.0.pop_front();
            }
            self.0.push_back(v);
        }
    }

    #[must_use]
    pub fn quantile(&self, q: f64) -> f64 {
        if self.0.is_empty() || !q.is_finite() {
            return 0.0;
        }
        let mut sorted: Vec<f64> = self.0.iter().copied().collect();
        sorted.sort_by(f64::total_cmp);
        let idx = q.clamp(0.0, 1.0) * ((sorted.len() - 1) as f64);
        let lo = idx.floor() as usize;
        let hi = (idx.ceil() as usize).min(sorted.len() - 1);
        sorted[lo] + (idx - (lo as f64)) * (sorted[hi] - sorted[lo])
    }
}

/// Bounded streaming markout tracker for 1s / 5s / 15s post-fill horizons.
#[derive(Clone, Debug, Default)]
pub struct MarkoutTracker {
    queue: VecDeque<(usize, i64, Side, i64, u8)>,
    stats: [(u64, f64); 3],
}

impl MarkoutTracker {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, sym_idx: usize, fill_ts_ns: i64, side: Side, fill_px_e8: i64) {
        if self.queue.len() >= MARKOUT_CAP {
            self.queue.pop_front();
        }
        self.queue
            .push_back((sym_idx, fill_ts_ns, side, fill_px_e8, 0));
    }

    pub fn update(&mut self, sym_idx: usize, mid_e8: i64, now_ns: i64) {
        if mid_e8 <= 0 {
            return;
        }
        for (idx, ts, side, px, mask) in &mut self.queue {
            if *idx != sym_idx || *mask == 7 || *px <= 0 {
                continue;
            }
            let mk = side.sign_f64() * ((mid_e8 - *px) as f64 / (*px as f64)) * BPS_PER_UNIT;
            if mk.is_finite() {
                for (h, &win) in MK_HORIZONS_NS.iter().enumerate() {
                    if now_ns.saturating_sub(*ts) >= win && (*mask & (1 << h)) == 0 {
                        *mask |= 1 << h;
                        let st = &mut self.stats[h];
                        st.0 += 1;
                        st.1 += (mk - st.1) / (st.0 as f64);
                    }
                }
            }
        }
        while self
            .queue
            .front()
            .is_some_and(|x| x.4 == 7 || now_ns.saturating_sub(x.1) > 60_000_000_000)
        {
            self.queue.pop_front();
        }
    }

    #[must_use]
    pub fn mean_bps(&self, idx: usize) -> f64 {
        [0.0, self.stats[idx.min(2)].1][usize::from(idx < 3 && self.stats[idx].0 > 0)]
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DifferentialMetrics {
    pub net_usd_diff: f64,
    pub equity_mtm_usd_diff: f64,
    pub mae_p95_diff_bps: f64,
    pub mae_p99_diff_bps: f64,
    pub liquidations_diff: i64,
    pub win_rate_diff: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AblationPulse {
    pub ts_ns: i64,
    pub events_processed: u64,
    pub snapshots: Vec<ArmMetricsSnapshot>,
    #[serde(default)]
    pub open_positions: Vec<OpenPositionView>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AblationSummary {
    pub classification: String,
    pub m_cum_ref: usize,
    pub rtt_ms: f64,
    pub events_total: u64,
    pub specs_loaded: usize,
    pub bybit_book_events: u64,
    pub bybit_trade_events: u64,
    pub bybit_funding_events: u64,
    pub binance_bbo_events: u64,
    pub binance_trade_events: u64,
    pub malformed_lines: u64,
    pub global_max_abs_drift_e8: i128,
    pub portfolios: Vec<ArmMetricsSnapshot>,
    #[serde(default)]
    pub m1_v1_minus_m1_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m1_v2_minus_m1_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m1_fortress_v3_minus_m1_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m1_fortress_v3_minus_m1_v1: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m3_v1_minus_m3_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m3_v2_minus_m3_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m4_v1_minus_m4_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m4_v2_minus_m4_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m4_fortress_v3_minus_m4_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m4_fortress_v3_minus_m4_v1: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m1_ref_minus_m3_ref: Vec<(CapitalTier, DifferentialMetrics)>,
    #[serde(default)]
    pub m4_ref_minus_m3_ref: Vec<(CapitalTier, DifferentialMetrics)>,
}

pub fn build_arm_snapshot(
    l: &PortfolioLedger,
    resting_entries: usize,
    mae: &RingQuantileBuffer,
    hold: &RingQuantileBuffer,
    mk: &MarkoutTracker,
    books: &BTreeMap<String, (i64, i64)>,
    zombies_override: Option<usize>,
) -> Result<ArmMetricsSnapshot, DomainError> {
    let upnl = l.compute_unrealized_mtm_e8(books)?;
    let ov = || DomainError::ArithmeticOverflow("snapshot_mtm");
    let tw = l.total_wallet_e8()?;
    let eq = tw.checked_add(upnl).ok_or_else(ov)?;
    let net = tw.checked_sub(l.initial_wallet_e8).ok_or_else(ov)?;
    let (tot, nl, ns) = l.slot_counts();
    let (e8, usd) = (SCALE_E8 as f64, |s: i128, n: u64, e8: f64| {
        [0.0, (s as f64) / (n.max(1) as f64 * e8)][usize::from(n > 0)]
    });
    let wr =
        [0.0, (l.wins as f64) / (l.trades_closed.max(1) as f64)][usize::from(l.trades_closed > 0)];
    Ok(ArmMetricsSnapshot {
        arm: l.arm,
        tier: l.tier,
        wallet_e8: l.wallet_e8,
        equity_mtm_e8: eq,
        unrealized_pnl_e8: upnl,
        realized_net_e8: net,
        fees_e8: l.cumulative_fees_e8,
        funding_e8: l.cumulative_funding_e8,
        max_abs_drift_e8: l.max_abs_drift_e8,
        trades_closed: l.trades_closed,
        wins: l.wins,
        losses: l.losses,
        win_rate: wr,
        avg_win_usd: usd(l.sum_wins_e8, l.wins, e8),
        avg_loss_usd: usd(l.sum_losses_e8, l.losses, e8),
        active_slots: tot,
        active_longs: nl,
        active_shorts: ns,
        resting_entries,
        zombies_open: zombies_override.unwrap_or(tot),
        liquidations_count: l.liquidations_count,
        queue_aborts_count: l.queue_aborts_count,
        tranche_collapse_count: l.tranche_collapse_count,
        skipped_min_notional_count: l.skipped_min_notional_count,
        mae_p95_bps: mae.quantile(0.95),
        mae_p99_bps: mae.quantile(0.99),
        hold_median_secs: hold.quantile(0.50),
        hold_p95_secs: hold.quantile(0.95),
        markout_1s_bps: mk.mean_bps(0),
        markout_5s_bps: mk.mean_bps(1),
        markout_15s_bps: mk.mean_bps(2),
        veto_breakdown: l.veto_breakdown,
        cycle_flush: None,
    })
}

pub(crate) fn build_arm_snap_cf(
    l: &PortfolioLedger,
    re: usize,
    qs: (&RingQuantileBuffer, &RingQuantileBuffer, &MarkoutTracker),
    bz: (&BTreeMap<String, (i64, i64)>, Option<usize>),
    cf: Option<CycleFlushTelemetry>,
) -> Result<ArmMetricsSnapshot, DomainError> {
    let mut s = build_arm_snapshot(l, re, qs.0, qs.1, qs.2, bz.0, bz.1)?;
    s.cycle_flush = cf;
    Ok(s)
}

pub(crate) fn extract_tier_vault_fields(
    t: CapitalTier,
    tr: Option<&TreasurySnapshot>,
    cf: Option<&CycleFlushTelemetry>,
) -> (i128, i128, i128, String, u64) {
    if let Some(x) = tr {
        return (
            x.vault_locked_e8,
            x.compound_e8,
            x.effective_clip_e8,
            x.phase.as_str().into(),
            x.sweeps_count,
        );
    }
    let Some(c) = cf else {
        return (0, 0, t.target_clip_e8(), "None".into(), 0);
    };
    let comp = c.w_op_e8.saturating_sub(t.initial_wallet_e8()).max(0);
    let clip = c.w_op_e8.saturating_mul(CLIP_NUM) / CLIP_DEN;
    (
        c.vault_locked_e8,
        comp,
        clip,
        c.cycle_state.clone(),
        c.cycles_completed,
    )
}

#[must_use]
pub fn diff_pair(
    snaps: &[ArmMetricsSnapshot],
    arm_a: ArmId,
    arm_b: ArmId,
) -> Vec<(CapitalTier, DifferentialMetrics)> {
    let mut tiers = Vec::new();
    for s in snaps {
        if !tiers.contains(&s.tier) {
            tiers.push(s.tier);
        }
    }
    let s8 = SCALE_E8 as f64;
    let mut out = Vec::with_capacity(tiers.len());
    for t in tiers {
        let find = |id| snaps.iter().find(|s| s.arm == id && s.tier == t);
        if let (Some(a), Some(b)) = (find(arm_a), find(arm_b)) {
            let d = DifferentialMetrics {
                net_usd_diff: ((a.realized_net_e8 - b.realized_net_e8) as f64) / s8,
                equity_mtm_usd_diff: ((a.equity_mtm_e8 - b.equity_mtm_e8) as f64) / s8,
                mae_p95_diff_bps: a.mae_p95_bps - b.mae_p95_bps,
                mae_p99_diff_bps: a.mae_p99_bps - b.mae_p99_bps,
                liquidations_diff: (a.liquidations_count as i64) - (b.liquidations_count as i64),
                win_rate_diff: a.win_rate - b.win_rate,
            };
            out.push((t, d));
        }
    }
    out
}

/// Builds the terminal [`AblationSummary`] with cross-arm differential metrics.
/// `counters` is `(events_total, specs_loaded, counts, malformed_lines)`.
#[must_use]
pub fn build_ablation_summary(
    rtt_ms: f64,
    m_cum_ref: usize,
    counters: (u64, usize, [u64; 5], u64),
    global_max_abs_drift_e8: i128,
    portfolios: Vec<ArmMetricsSnapshot>,
) -> AblationSummary {
    let (events_total, specs_loaded, counts, malformed_lines) = counters;
    let df = |a, b| diff_pair(&portfolios, a, b);
    AblationSummary {
        classification: "DIAGNOSTIC_ABLATION_ONLY".to_string(),
        m_cum_ref,
        rtt_ms,
        events_total,
        specs_loaded,
        bybit_book_events: counts[0],
        bybit_trade_events: counts[1],
        bybit_funding_events: counts[2],
        binance_bbo_events: counts[3],
        binance_trade_events: counts[4],
        malformed_lines,
        global_max_abs_drift_e8,
        m1_v1_minus_m1_ref: df(ArmId::M1CycleV1, ArmId::M1Ref),
        m1_v2_minus_m1_ref: df(ArmId::M1CycleV2, ArmId::M1Ref),
        m1_fortress_v3_minus_m1_ref: df(ArmId::M1FortressV3, ArmId::M1Ref),
        m1_fortress_v3_minus_m1_v1: df(ArmId::M1FortressV3, ArmId::M1CycleV1),
        m3_v1_minus_m3_ref: df(ArmId::M3CycleV1, ArmId::M3Ref),
        m3_v2_minus_m3_ref: df(ArmId::M3CycleV2, ArmId::M3Ref),
        m4_v1_minus_m4_ref: df(ArmId::M4CycleV1, ArmId::M4Ref),
        m4_v2_minus_m4_ref: df(ArmId::M4CycleV2, ArmId::M4Ref),
        m4_fortress_v3_minus_m4_ref: df(ArmId::M4FortressV3, ArmId::M4Ref),
        m4_fortress_v3_minus_m4_v1: df(ArmId::M4FortressV3, ArmId::M4CycleV1),
        m1_ref_minus_m3_ref: df(ArmId::M1Ref, ArmId::M3Ref),
        m4_ref_minus_m3_ref: df(ArmId::M4Ref, ArmId::M3Ref),
        portfolios,
    }
}
