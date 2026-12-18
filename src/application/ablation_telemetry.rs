use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::application::{
    ablation_fifo::*,
    ablation_ledger::*,
    ablation_policy::*,
    ablation_trade_traj::TradeTrajectory5,
    v5_s01_sensors::{EntryMicroSnap, QueueFillRealism},
};
use crate::domain::arms::{ArmPolicy, TpPlacementMode};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_exits::SprtTracker;
use crate::domain::signals::{ablation_signals::SignalEngine, ablation_types::*};
use crate::domain::types::{Side, BPS_PER_UNIT};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenPosition {
    pub symbol: String,
    pub side: Side,
    pub qty_e8: i64,
    pub entry_px_e8: i64,
    pub margin_e8: i128,
    pub entry_ts_ns: i64,
    pub entry_fees_e8: i128,
    pub funding_cost_e8: i128,
    pub accumulated_realized_net_e8: i128,
    pub sprt: SprtTracker,
    pub escape_started_ns: Option<i64>,
    pub escape_reason: Option<ExitReason>,
    #[serde(default)]
    pub partial_exit: PartialExitAccum,
    #[serde(default)]
    pub traj: TradeTrajectory5,
    #[serde(default)]
    pub entry_snap: EntryMicroSnap,
    #[serde(default)]
    pub queue_realism: QueueFillRealism,
}

impl OpenPosition {
    #[must_use]
    pub fn new(s: &str, d: Side, px: i64, q: i64, margin: i128, fee: i128, t: i64) -> Self {
        Self {
            symbol: s.to_owned(),
            side: d,
            qty_e8: q,
            entry_px_e8: px,
            margin_e8: margin,
            entry_ts_ns: t,
            entry_fees_e8: fee,
            funding_cost_e8: 0,
            accumulated_realized_net_e8: 0,
            sprt: SprtTracker::new(),
            escape_started_ns: None,
            escape_reason: None,
            partial_exit: PartialExitAccum::default(),
            traj: TradeTrajectory5::default(),
            entry_snap: EntryMicroSnap::default(),
            queue_realism: QueueFillRealism::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenPositionView {
    pub arm: ArmId,
    pub tier: CapitalTier,
    pub symbol: String,
    pub side: Side,
    pub qty_e8: i64,
    pub entry_px_e8: i64,
    pub mark_px_e8: i64,
    pub tp_px_e8: Option<i128>,
    pub sl_px_e8: Option<i128>,
    pub liq_px_e8: i64,
    pub upnl_e8: i128,
    pub hold_secs: f64,
    pub entry_ts_ns: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ClosedTradeRecord {
    pub ts_ns: i64,
    pub arm: ArmId,
    pub tier: CapitalTier,
    pub symbol: String,
    pub side: Side,
    pub qty_e8: i64,
    pub entry_px_e8: i64,
    pub exit_px_e8: i64,
    #[serde(default)]
    pub last_exit_px_e8: i128,
    pub gross_e8: i128,
    pub fees_e8: i128,
    pub funding_e8: i128,
    pub net_e8: i128,
    pub net_bps: f64,
    pub hold_secs: f64,
    pub exit_reason: ExitReason,
    pub wallet_after_e8: i128,
    pub drift_e8: i128,
    #[serde(default)]
    pub reached_non_stub_ts_ns: Option<i64>,
    #[serde(default)]
    pub fr_at_30m_bps: Option<i32>,
    #[serde(default)]
    pub upnl_at_30m_bps: Option<i32>,
    #[serde(default)]
    pub first_be_touch_ts_ns: Option<i64>,
    #[serde(default)]
    pub open_slots_same_side_at_entry: u16,
    #[serde(default)]
    pub sec_to_mae_200_bp: Option<u32>,
    #[serde(default)]
    pub sec_to_mae_500_bp: Option<u32>,
    #[serde(default)]
    pub sec_to_mae_945_bp: Option<u32>,
    #[serde(default)]
    pub sec_to_mae_1500_bp: Option<u32>,
    #[serde(default)]
    pub best_recovery_after_500bp_bps: Option<i32>,
    #[serde(flatten, default)]
    pub entry_snap: EntryMicroSnap,
    #[serde(flatten, default)]
    pub queue_realism: QueueFillRealism,
}

impl ClosedTradeRecord {
    /// Canonical price of the final exit tranche for markout/post-close tracking (never blended VWAP).
    #[must_use]
    pub fn markout_ref_px_e8(&self) -> i64 {
        if self.last_exit_px_e8 > 0 {
            self.last_exit_px_e8.min(i128::from(i64::MAX)) as i64
        } else {
            self.exit_px_e8
        }
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartialExitAccum {
    pub closed_qty_e8: i64,
    pub exit_notional_sum: i128,
    pub gross_e8: i128,
    pub fees_e8: i128,
    #[serde(default)]
    pub entry_fees_e8: i128,
    #[serde(default)]
    pub exit_fees_e8: i128,
    pub funding_e8: i128,
}

fn ov() -> DomainError {
    DomainError::ArithmeticOverflow("telemetry")
}
fn c_add(a: i128, b: i128) -> Result<i128, DomainError> {
    a.checked_add(b).ok_or_else(ov)
}
fn c_mul(a: i64, b: i64) -> Result<i128, DomainError> {
    i128::from(a).checked_mul(i128::from(b)).ok_or_else(ov)
}

impl PartialExitAccum {
    pub fn record_partial(&mut self, xpx: i64, q: i64, v: [i128; 4]) -> Result<(), DomainError> {
        self.closed_qty_e8 = self.closed_qty_e8.checked_add(q).ok_or_else(ov)?;
        self.exit_notional_sum = c_add(self.exit_notional_sum, c_mul(xpx, q)?)?;
        self.gross_e8 = c_add(self.gross_e8, v[0])?;
        self.entry_fees_e8 = c_add(self.entry_fees_e8, v[1])?;
        self.exit_fees_e8 = c_add(self.exit_fees_e8, v[2])?;
        self.fees_e8 = c_add(self.fees_e8, c_add(v[1], v[2])?)?;
        self.funding_e8 = c_add(self.funding_e8, v[3])?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LedgerClose {
    pub net_pnl_e8: i128,
    pub mae_bps: f64,
    pub mfe_bps: f64,
    pub fee_in_e8: i128,
    pub fee_out_e8: i128,
    pub hold_secs: f64,
    pub reason: ExitReason,
    pub record: ClosedTradeRecord,
}

pub fn build_ledger_close(
    m: (ArmId, CapitalTier, i128, i128),
    p: &OpenPosition,
    leg: (i64, i128, i128, i128),
    end: (f64, i64, ExitReason),
) -> Result<LedgerClose, DomainError> {
    let ((arm, tier, wallet_after_e8, drift_e8), (xpx, gross, fee, net)) = (m, leg);
    let ((worst_mae, ts_ns, reason), acc) = (end, p.partial_exit);
    let qty_e8 = acc.closed_qty_e8.checked_add(p.qty_e8).ok_or_else(ov)?;
    let nsum = c_add(acc.exit_notional_sum, c_mul(xpx, p.qty_e8)?)?;
    let vwap = (nsum / i128::from(qty_e8.max(1))).clamp(1, i128::from(i64::MAX)) as i64;
    let exit_px_e8 = [vwap, xpx][usize::from(acc.closed_qty_e8 == 0)];
    let gross_e8 = c_add(acc.gross_e8, gross)?;
    let fee_in_e8 = c_add(acc.entry_fees_e8, p.entry_fees_e8)?;
    let fee_out_e8 = c_add(acc.exit_fees_e8, fee)?;
    let fees_e8 = c_add(fee_in_e8, fee_out_e8)?;
    let funding_e8 = c_add(acc.funding_e8, p.funding_cost_e8)?;
    let net_e8 = c_add(p.accumulated_realized_net_e8, net)?;
    let enot = InstrumentSpecE8::notional_e8(p.entry_px_e8, qty_e8);
    let net_bps = (enot > 0).then(|| (net_e8 as f64 / enot as f64) * BPS_PER_UNIT);
    let net_bps = net_bps.filter(|v| v.is_finite()).unwrap_or(0.0);
    let hold_secs = (ts_ns.saturating_sub(p.entry_ts_ns).max(0) as f64) * 1e-9;
    let xret = if p.entry_px_e8 > 0 {
        p.side.sign_f64()
            * ((xpx as f64 - p.entry_px_e8 as f64) / (p.entry_px_e8 as f64))
            * BPS_PER_UNIT
    } else {
        0.0
    };
    let best = [0.0, p.sprt.mfe_bps][usize::from(p.sprt.mfe_bps.is_finite())];
    let mfe_bps = [best, best.max(xret)][usize::from(xret.is_finite())].max(0.0);
    let mae_bps = [0.0, (-worst_mae).max(0.0)][usize::from(worst_mae.is_finite())];
    Ok(LedgerClose {
        net_pnl_e8: net_e8,
        mae_bps,
        mfe_bps,
        fee_in_e8,
        fee_out_e8,
        hold_secs,
        reason,
        record: ClosedTradeRecord {
            ts_ns,
            arm,
            tier,
            symbol: p.symbol.clone(),
            side: p.side,
            qty_e8,
            entry_px_e8: p.entry_px_e8,
            exit_px_e8,
            last_exit_px_e8: i128::from(xpx),
            gross_e8,
            fees_e8,
            funding_e8,
            net_e8,
            net_bps,
            hold_secs,
            exit_reason: reason,
            wallet_after_e8,
            drift_e8,
            reached_non_stub_ts_ns: p.traj.reached_non_stub_ts_ns(),
            fr_at_30m_bps: p.traj.fr_at_30m_bps(),
            upnl_at_30m_bps: p.traj.upnl_at_30m_bps(),
            first_be_touch_ts_ns: p.traj.first_be_touch_ts_ns(),
            open_slots_same_side_at_entry: p.traj.open_slots_same_side_at_entry(),
            sec_to_mae_200_bp: p.traj.sec_to_mae_200_bp(),
            sec_to_mae_500_bp: p.traj.sec_to_mae_500_bp(),
            sec_to_mae_945_bp: p.traj.sec_to_mae_945_bp(),
            sec_to_mae_1500_bp: p.traj.sec_to_mae_1500_bp(),
            best_recovery_after_500bp_bps: p.traj.best_recovery_after_500bp_bps(),
            entry_snap: p.entry_snap,
            queue_realism: p.queue_realism,
        },
    })
}

#[must_use]
pub fn calc_liq_px_e8(side: Side, entry_px_e8: i64) -> i64 {
    let m = 1.0 + side.sign_f64() * (LIQUIDATION_ADVERSE_BPS / BPS_PER_UNIT);
    let raw = (entry_px_e8 as f64) * m;
    raw.round().clamp(1.0, i64::MAX as f64) as i64
}

fn bps_px_e8(p: &OpenPosition, bps: f64, sp: Option<&InstrumentSpecE8>, up: bool) -> i128 {
    let raw =
        ((p.entry_px_e8 as f64) * (1.0 + p.side.sign_f64() * bps / BPS_PER_UNIT)).round() as i64;
    i128::from(sp.map_or(raw, |s| s.quantize_price(raw, up)).max(1))
}

fn is_tp(i: OrderIntent) -> bool {
    matches!(i, OrderIntent::Exit { reason: r, .. } if r == ExitReason::TakeProfitSv)
}

fn tp_px_e8(
    p: &OpenPosition,
    f: &FifoDualClockEngine,
    tp_bps_opt: Option<f64>,
    sp: Option<&InstrumentSpecE8>,
) -> Option<i128> {
    let tp_bps = tp_bps_opt?;
    let r_px = f
        .resting_orders()
        .find(|o| o.symbol == p.symbol && is_tp(o.intent));
    let i_px = f.in_flight().iter().find_map(|c| match &c.action {
        WireAction::Place(r) if r.symbol == p.symbol && is_tp(r.intent) => Some(r.price_e8),
        _ => None,
    });
    let px = r_px.map(|o| o.price_e8).or(i_px).map(i128::from);
    px.or_else(|| Some(bps_px_e8(p, tp_bps, sp, p.side == Side::Long)))
}

pub fn build_open_positions(
    l: &PortfolioLedger,
    f: &FifoDualClockEngine,
    gtp: &BTreeMap<String, (u64, f64)>,
    policy: &dyn ArmPolicy,
    env: (&BboMap, &SpecMap, &SignalEngine, i64),
) -> Result<Vec<OpenPositionView>, DomainError> {
    let (books, specs, sig_eng, now_ns) = env;
    let mut out = Vec::with_capacity(l.positions.len());
    let unified = policy.tp_placement_mode() == Some(TpPlacementMode::UnifiedReplace);
    for p in l.positions.values() {
        let (mark_px_e8, upnl_e8) = l.position_mtm_e8(p, books)?;
        let sp = specs.get(&p.symbol);
        let st = sig_eng.symbol_state(&p.symbol);
        let sigma = st.map_or(15.0, |s| s.sigma_60s_bps());
        let existing_tp = unified.then(|| gtp.get(&p.symbol).map(|x| x.1)).flatten();
        let tp_bps_opt = policy.resolve_tp_bps(sigma, existing_tp);
        let sl_px_e8 = policy
            .telemetry_sl_bps(&p.sprt, sigma)
            .map(|r| bps_px_e8(p, r, sp, p.side != Side::Long));
        out.push(OpenPositionView {
            arm: l.arm,
            tier: l.tier,
            symbol: p.symbol.clone(),
            side: p.side,
            qty_e8: p.qty_e8,
            entry_px_e8: p.entry_px_e8,
            mark_px_e8,
            tp_px_e8: tp_px_e8(p, f, tp_bps_opt, sp),
            sl_px_e8,
            liq_px_e8: calc_liq_px_e8(p.side, p.entry_px_e8),
            upnl_e8,
            hold_secs: (now_ns.saturating_sub(p.entry_ts_ns).max(0) as f64) * 1e-9,
            entry_ts_ns: p.entry_ts_ns,
        });
    }
    Ok(out)
}

pub use crate::application::ablation_io::*;
