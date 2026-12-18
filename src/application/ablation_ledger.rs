use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::application::ablation_hooks::{bbo_px, gross_e8, ret_bps};
pub use crate::application::ablation_telemetry::OpenPosition;
use crate::application::ablation_telemetry::{build_ledger_close, LedgerClose};
use crate::domain::cycle_flush::CycleLedgerMeta;
use crate::domain::error::DomainError;
use crate::domain::fees::{leg_fee_e8, FeeSchedule};
use crate::domain::signals::ablation_types::*;
use crate::domain::treasury::{TreasurySnapshot, TreasuryState, TreasurySweepEvent};
use crate::domain::types::{NotionalE8, PriceE8, QtyE8, Side};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PortfolioLedger {
    pub arm: ArmId,
    pub tier: CapitalTier,
    #[serde(skip, default = "FeeSchedule::bybit_vip0")]
    pub fee_schedule: FeeSchedule,
    pub initial_wallet_e8: i128,
    pub wallet_e8: i128,
    pub cumulative_gross_pnl_e8: i128,
    pub cumulative_fees_e8: i128,
    pub cumulative_funding_e8: i128,
    pub max_abs_drift_e8: i128,
    #[serde(default)]
    pub treasury: Option<TreasuryState>,
    #[serde(default)]
    pub cycle_meta: CycleLedgerMeta,
    pub positions: BTreeMap<String, OpenPosition>,
    pub trades_closed: u64,
    pub wins: u64,
    pub losses: u64,
    pub sum_wins_e8: i128,
    pub sum_losses_e8: i128,
    pub liquidations_count: u64,
    pub queue_aborts_count: u64,
    pub tranche_collapse_count: u64,
    pub skipped_min_notional_count: u64,
    pub veto_breakdown: VetoCounts,
}

type Res<T> = Result<T, DomainError>;
type Rec = LedgerClose;
type BookMap = BTreeMap<String, (i64, i64)>;
fn ov(ctx: &'static str) -> DomainError {
    DomainError::ArithmeticOverflow(ctx)
}
fn c_add(a: i128, b: i128, ctx: &'static str) -> Res<i128> {
    a.checked_add(b).ok_or_else(|| ov(ctx))
}
fn c_sub(a: i128, b: i128, ctx: &'static str) -> Res<i128> {
    a.checked_sub(b).ok_or_else(|| ov(ctx))
}

impl PortfolioLedger {
    pub fn new(arm: ArmId, tier: CapitalTier) -> Self {
        let w = tier.initial_wallet_e8();
        Self {
            arm,
            tier,
            fee_schedule: FeeSchedule::bybit_vip0(),
            initial_wallet_e8: w,
            wallet_e8: w,
            cumulative_gross_pnl_e8: 0,
            cumulative_fees_e8: 0,
            cumulative_funding_e8: 0,
            max_abs_drift_e8: 0,
            treasury: None,
            cycle_meta: CycleLedgerMeta::for_w0(w),
            positions: BTreeMap::new(),
            trades_closed: 0,
            wins: 0,
            losses: 0,
            sum_wins_e8: 0,
            sum_losses_e8: 0,
            liquidations_count: 0,
            queue_aborts_count: 0,
            tranche_collapse_count: 0,
            skipped_min_notional_count: 0,
            veto_breakdown: VetoCounts::default(),
        }
    }
    pub fn enable_treasury(&mut self, w_cap_e8: Option<i128>) {
        self.treasury = Some(TreasuryState::for_w0(self.initial_wallet_e8, w_cap_e8));
    }
    pub fn vault_locked_e8(&self) -> i128 {
        self.treasury
            .map_or(self.cycle_meta.vault_locked_e8, |t| t.vault_locked_e8)
    }
    pub fn total_wallet_e8(&self) -> Res<i128> {
        c_add(self.wallet_e8, self.vault_locked_e8(), "tot_w")
    }
    pub fn realized_net_e8(&self) -> Res<i128> {
        let g_f = c_sub(self.cumulative_gross_pnl_e8, self.cumulative_fees_e8, "rn1")?;
        c_sub(g_f, self.cumulative_funding_e8, "rn2")
    }
    pub fn w_op_e8(&self) -> i128 {
        let (cm, w0) = (&self.cycle_meta, self.initial_wallet_e8);
        let w = cm.w_op_e8.unwrap_or(w0.saturating_add(cm.compound_e8));
        self.treasury.map_or(w, |t| t.w_op_e8())
    }
    pub fn set_fifo_cap_e8(&mut self, cap: Option<i128>) {
        self.cycle_meta.w_cap_e8 = cap;
    }
    pub fn effective_clip_e8(&self) -> i128 {
        let w = self.w_op_e8();
        let cap = self.cycle_meta.w_cap_e8.filter(|_| self.treasury.is_none());
        cap.map_or(w, |c| w.min(c)).saturating_mul(CLIP_NUM) / CLIP_DEN
    }
    pub fn apply_cycle_vault_transfer(&mut self, amt: i128) -> Res<()> {
        if amt > 0 {
            self.wallet_e8 = c_sub(self.wallet_e8, amt, "cyc_w")?;
            let cm = &mut self.cycle_meta;
            cm.vault_locked_e8 = c_add(cm.vault_locked_e8, amt, "cyc_vl")?;
        }
        self.cycle_meta.w_op_e8 = Some(self.wallet_e8.max(0));
        self.cycle_meta.compound_e8 = self.wallet_e8.saturating_sub(self.initial_wallet_e8).max(0);
        self.update_max_drift()
    }
    fn tr_pnl(&mut self, d: i128) {
        if let Some(tr) = self.treasury.as_mut() {
            tr.on_realized_pnl(d);
        }
    }
    pub fn treasury_snapshot(&self) -> Option<TreasurySnapshot> {
        self.treasury.map(|t| t.snapshot())
    }
    pub fn drift_e8(&self) -> Res<i128> {
        let exp = c_add(self.initial_wallet_e8, self.realized_net_e8()?, "dexp")?;
        c_sub(self.total_wallet_e8()?, exp, "dsub")
    }
    fn update_max_drift(&mut self) -> Res<()> {
        let mut d = self.drift_e8()?.abs();
        if let Some(tr) = self.treasury {
            d = d.max(tr.assert_invariants(self.wallet_e8, self.realized_net_e8()?));
        }
        self.max_abs_drift_e8 = self.max_abs_drift_e8.max(d);
        Ok(())
    }
    pub fn try_sweep_vault(&mut self, books: &BookMap, ts: i64) -> Res<Option<TreasurySweepEvent>> {
        if self.treasury.is_none() {
            return Ok(None);
        }
        let upnl = self.compute_unrealized_mtm_e8(books)?;
        let (w, tr_opt) = (self.wallet_e8, self.treasury.as_mut());
        let ev = tr_opt.and_then(|tr| tr.try_sweep_vault(w, upnl, ts));
        if let Some(sw) = ev {
            self.wallet_e8 = c_sub(self.wallet_e8, sw.amount_e8, "sweep_w")?;
            self.update_max_drift()?;
        }
        Ok(ev)
    }
    fn calc_fee(&self, px_e8: i64, qty_e8: i64, is_taker: bool) -> Res<i128> {
        let not = NotionalE8::new(InstrumentSpecE8::notional_e8(px_e8, qty_e8))?;
        leg_fee_e8(not, self.fee_schedule.leg_bps(is_taker))
    }
    fn apply_exit_accounting(&mut self, gross: i128, fee: i128, ef: i128, fn_: i128) -> Res<i128> {
        self.wallet_e8 = c_sub(c_add(self.wallet_e8, gross, "close_wg")?, fee, "close_wf")?;
        self.cumulative_gross_pnl_e8 = c_add(self.cumulative_gross_pnl_e8, gross, "close_cg")?;
        self.cumulative_fees_e8 = c_add(self.cumulative_fees_e8, fee, "close_cf")?;
        self.tr_pnl(c_sub(gross, fee, "tr_ex")?);
        self.update_max_drift()?;
        c_sub(c_sub(c_sub(gross, ef, "n1")?, fee, "n2")?, fn_, "n3")
    }
    fn close_position(
        &mut self,
        p: OpenPosition,
        leg: (i64, i128, i128),
        end: (f64, i64, ExitReason),
    ) -> Res<Rec> {
        let ((xpx, gross, fee), (mae, ts, rsn)) = (leg, end);
        let net = self.apply_exit_accounting(gross, fee, p.entry_fees_e8, p.funding_cost_e8)?;
        let total_net = c_add(p.accumulated_realized_net_e8, net, "pos_total_net")?;
        self.trades_closed = self.trades_closed.saturating_add(1);
        let (cnt, sum, lbl) = if total_net > 0 {
            (&mut self.wins, &mut self.sum_wins_e8, "sum_wins")
        } else {
            (&mut self.losses, &mut self.sum_losses_e8, "sum_losses")
        };
        *cnt = cnt.saturating_add(1);
        *sum = c_add(*sum, total_net, lbl)?;
        let meta = (self.arm, self.tier, self.wallet_e8, self.drift_e8()?);
        build_ledger_close(meta, &p, (xpx, gross, fee, net), (mae, ts, rsn))
    }
    pub fn locked_margin_e8(&self) -> i128 {
        self.positions
            .values()
            .fold(0, |a, p| a.saturating_add(p.margin_e8))
    }
    pub fn free_wallet_e8(&self, pending_entry_margin_e8: i128) -> i128 {
        let w = self.wallet_e8.saturating_sub(self.locked_margin_e8());
        w.saturating_sub(pending_entry_margin_e8)
    }
    pub fn slot_counts(&self) -> (usize, usize, usize) {
        let ps = self.positions.values();
        let l = ps.filter(|p| p.side == Side::Long).count();
        (self.positions.len(), l, self.positions.len() - l)
    }
    pub fn apply_entry_fill(
        &mut self,
        s: &str,
        d: Side,
        p: i64,
        q: i64,
        k: bool,
        t: i64,
    ) -> Res<()> {
        let (px, q) = (PriceE8::new(p)?.raw(), QtyE8::new(q)?.raw());
        let fee = self.calc_fee(px, q, k)?;
        let margin = InstrumentSpecE8::notional_e8(px, q) / LEVERAGE_X;
        self.wallet_e8 = c_sub(self.wallet_e8, fee, "entry_w")?;
        self.cumulative_fees_e8 = c_add(self.cumulative_fees_e8, fee, "entry_cf")?;
        self.tr_pnl(-fee);
        if let Some(p) = self.positions.get_mut(s) {
            if p.side != d {
                return Err(DomainError::InvalidStatParam("entry_side_mismatch"));
            }
            let nq = p.qty_e8.checked_add(q).ok_or_else(|| ov("qty"))?;
            let (epx, pq) = (i128::from(p.entry_px_e8), i128::from(p.qty_e8));
            let sum = c_add(epx * pq, i128::from(px) * i128::from(q), "avg_px")?;
            p.entry_px_e8 = (sum / i128::from(nq)).clamp(1, i128::from(i64::MAX)) as i64;
            (p.qty_e8, p.margin_e8) = (nq, c_add(p.margin_e8, margin, "pos_margin")?);
            p.entry_fees_e8 = c_add(p.entry_fees_e8, fee, "pos_entry_fees")?;
        } else {
            let (_, ol, os) = self.slot_counts();
            let mut pos = OpenPosition::new(s, d, px, q, margin, fee, t);
            pos.traj
                .set_same_side([os, ol][usize::from(d == Side::Long)]);
            self.positions.insert(s.to_owned(), pos);
        }
        self.update_max_drift()
    }
    pub fn apply_exit_fill(
        &mut self,
        s: &str,
        xpx: i64,
        cq: i64,
        tk: bool,
        ts: i64,
        rsn: ExitReason,
    ) -> Res<Option<Rec>> {
        let xpx = PriceE8::new(xpx)?.raw();
        let Some(p) = (cq > 0).then(|| self.positions.get(s).cloned()).flatten() else {
            return Ok(None);
        };
        let actual = cq.min(p.qty_e8);
        let gross = gross_e8(p.side, p.entry_px_e8, xpx, actual)?;
        let fee = self.calc_fee(xpx, actual, tk)?;
        let xret = ret_bps(p.side, p.entry_px_e8, xpx);
        let worst = [p.sprt.mae_bps, p.sprt.mae_bps.min(xret)][usize::from(xret.is_finite())];
        if actual == p.qty_e8 {
            self.positions.remove(s);
            let end = (worst, ts, rsn);
            return self.close_position(p, (xpx, gross, fee), end).map(Some);
        }
        let sc = |v: i128| (v * i128::from(actual)) / i128::from(p.qty_e8);
        let (rm, ref_e, rfn) = (sc(p.margin_e8), sc(p.entry_fees_e8), sc(p.funding_cost_e8));
        let fill_net = self.apply_exit_accounting(gross, fee, ref_e, rfn)?;
        if let Some(pos) = self.positions.get_mut(s) {
            (pos.qty_e8, pos.margin_e8) = (pos.qty_e8 - actual, pos.margin_e8 - rm);
            (pos.entry_fees_e8, pos.sprt.mae_bps) = (pos.entry_fees_e8 - ref_e, worst);
            pos.funding_cost_e8 -= rfn;
            pos.accumulated_realized_net_e8 =
                c_add(pos.accumulated_realized_net_e8, fill_net, "pos_acc_net")?;
            let (pe, arr) = (&mut pos.partial_exit, [gross, ref_e, fee, rfn]);
            pe.record_partial(xpx, actual, arr)?;
        }
        Ok(None)
    }
    pub fn apply_funding_settlement(&mut self, s: &str, rate: f64, mark_px: i64) -> Res<()> {
        if !rate.is_finite() {
            return Err(DomainError::NonFiniteValue("funding_rate"));
        }
        let mark_px = PriceE8::new(mark_px)?.raw();
        let Some(p) = self.positions.get_mut(s) else {
            return Ok(());
        };
        let raw =
            p.side.sign_f64() * (InstrumentSpecE8::notional_e8(mark_px, p.qty_e8) as f64) * rate;
        if !raw.is_finite() {
            return Err(DomainError::NonFiniteValue("funding_cost_e8"));
        }
        let cost = raw.round() as i128;
        self.wallet_e8 = c_sub(self.wallet_e8, cost, "fund_w")?;
        self.cumulative_funding_e8 = c_add(self.cumulative_funding_e8, cost, "fund_cum")?;
        p.funding_cost_e8 = c_add(p.funding_cost_e8, cost, "fund_pos")?;
        self.tr_pnl(-cost);
        self.update_max_drift()
    }
    pub fn check_isolated_liquidation(&mut self, s: &str, mpx: i64, ts: i64) -> Res<Option<Rec>> {
        let rb = match self.positions.get(s) {
            Some(p) if mpx > 0 && p.entry_px_e8 > 0 => ret_bps(p.side, p.entry_px_e8, mpx),
            _ => return Ok(None),
        };
        if !rb.is_finite() || rb > LIQUIDATION_ADVERSE_BPS {
            return Ok(None);
        }
        let Some(p) = self.positions.remove(s) else {
            return Ok(None);
        };
        let fee = self.calc_fee(mpx, p.qty_e8, true)?.min(p.margin_e8);
        let gross = c_sub(fee, p.margin_e8, "liq_gross")?;
        self.liquidations_count = self.liquidations_count.saturating_add(1);
        let end = (p.sprt.mae_bps.min(rb), ts, ExitReason::IsolatedLiquidation);
        let res = self.close_position(p, (mpx, gross, fee), end)?;
        if self.treasury.is_none() {
            let cap = self.wallet_e8.saturating_sub(self.initial_wallet_e8).max(0);
            self.cycle_meta.compound_e8 = self.cycle_meta.compound_e8.min(cap);
        }
        Ok(Some(res))
    }
    pub fn close_all_eof_mtm(&mut self, books: &BookMap, ts: i64) -> Res<Vec<Rec>> {
        let syms: Vec<String> = self.positions.keys().cloned().collect();
        let mut recs = Vec::with_capacity(syms.len());
        for sym in syms {
            if let Some(p) = self.positions.get(&sym) {
                let (px, q, eof) = (bbo_px(books, p), p.qty_e8, ExitReason::EndOfStreamMtm);
                recs.extend(self.apply_exit_fill(&sym, px, q, true, ts, eof)?);
            }
        }
        Ok(recs)
    }
    pub fn position_mtm_e8(&self, p: &OpenPosition, books: &BookMap) -> Res<(i64, i128)> {
        let px = bbo_px(books, p);
        let gross = gross_e8(p.side, p.entry_px_e8, px, p.qty_e8)?;
        let fee = self.calc_fee(px, p.qty_e8, true)?;
        Ok((px, c_sub(gross, fee, "upnl_sub")?))
    }
    pub fn compute_unrealized_mtm_e8(&self, books: &BookMap) -> Res<i128> {
        self.positions.values().try_fold(0i128, |a, p| {
            c_add(a, self.position_mtm_e8(p, books)?.1, "upnl_sum")
        })
    }
}
