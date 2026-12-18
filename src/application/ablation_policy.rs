use std::collections::{BTreeMap, BTreeSet};

use crate::application::v5_s01_guards::{
    evaluate_s01_entry_veto, submit_s01_entry, try_trigger_cpe_1hz, HeatHalfclipState,
};
use crate::application::v5_s01_sensors::apply_entry_fill_sensors;
use crate::application::{
    ablation_cycle_flush::*, ablation_fifo::*, ablation_flight_recorder::*, ablation_hooks::*,
    ablation_ledger::*, ablation_metrics::*, ablation_pruning::*,
    ablation_shield_veto::EntryVetoOutcome, ablation_telemetry::*, ablation_trade_traj::*,
};
use crate::domain::arms::{ArmPolicy, SymbolMask, TpPlacementMode};
use crate::domain::cycle_flush::CycleFlushEvent;
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_signals::{SignalEngine, SymbolMicroState};
use crate::domain::signals::ablation_types::*;
use crate::domain::types::BPS_PER_UNIT;
use {ExitReason::*, OrderIntent::*};

pub type BboMap = BTreeMap<String, (i64, i64)>;
pub type SpecMap = BTreeMap<String, InstrumentSpecE8>;
pub type Ts = (i64, i64);
pub(crate) type FillMkt<'a> = (&'a SpecMap, &'a BboMap, &'a SpecRegistry, &'a SignalEngine);
type Bbo = Option<(i64, i64)>;
type SpecOpt<'a> = Option<&'a InstrumentSpecE8>;
type Res<T> = Result<T, DomainError>;
static EMPTY_SYMS: BTreeSet<String> = BTreeSet::new();

pub(crate) struct ArmRuntime {
    pub(crate) policy: &'static dyn ArmPolicy,
    pub(crate) active_mask: SymbolMask,
    pub(crate) extra6_mask: SymbolMask,
    pub(crate) heat: HeatHalfclipState,
    pub(crate) ledger: PortfolioLedger,
    pub(crate) fifo: FifoDualClockEngine,
    pub(crate) mae: RingQuantileBuffer,
    pub(crate) hold: RingQuantileBuffer,
    pub(crate) markouts: MarkoutTracker,
    pub(crate) green_tp: BTreeMap<String, (u64, f64)>,
    pub(crate) taker_sent: BTreeSet<String>,
    pub(crate) forensics: ForensicTracker,
    pub(crate) pruning: PruningTracker,
    pub(crate) cycle_flush: Option<CycleFlushController>,
    pub(crate) last_ts_ns: i64,
}

impl ArmRuntime {
    pub(crate) fn new(policy: &'static dyn ArmPolicy, tier: CapitalTier, rtt_ms: f64) -> Self {
        let mut ledger = PortfolioLedger::new(policy.spec().id, tier);
        if policy.uses_treasury_option_a_plus() {
            ledger.enable_treasury(None);
        }
        ledger.set_fifo_cap_e8(policy.fifo_cap_e8());
        Self {
            policy,
            active_mask: SymbolMask::EMPTY,
            extra6_mask: SymbolMask::EMPTY,
            heat: HeatHalfclipState::default(),
            ledger,
            fifo: FifoDualClockEngine::new(rtt_ms),
            mae: RingQuantileBuffer::new(),
            hold: RingQuantileBuffer::new(),
            markouts: MarkoutTracker::new(),
            green_tp: BTreeMap::new(),
            taker_sent: BTreeSet::new(),
            forensics: ForensicTracker::default(),
            pruning: PruningTracker::default(),
            cycle_flush: policy.cycle_flush_variant().map(CycleFlushController::new),
            last_ts_ns: 0,
        }
    }

    pub(crate) fn note_ts(&mut self, ts_ns: i64) {
        self.last_ts_ns = self.last_ts_ns.max(ts_ns);
    }
    pub(crate) fn is_flushing(&self, sym: &str) -> bool {
        let cf = self.cycle_flush.as_ref();
        cf.is_some_and(|c| c.is_flushing_symbol(sym))
    }

    fn build_bundle(&mut self, rec: &LedgerClose) -> ClosedTradeBundle {
        self.mae.push(rec.mae_bps);
        self.hold.push(rec.hold_secs);
        let (pr, rq) = (&mut self.pruning, &rec.record);
        let rule = pr.resolve_close_rule(&rq.symbol, rec.reason);
        let tr = self.ledger.treasury_snapshot();
        let mut b = self.forensics.finalize_close(rec, tr, rule);
        let l = &self.ledger;
        (b.vault_locked_e8, b.effective_clip_e8) = (l.vault_locked_e8(), l.effective_clip_e8());
        b.compound_e8 = l.w_op_e8().saturating_sub(l.initial_wallet_e8).max(0);
        b
    }

    pub(crate) fn on_closed(
        &mut self,
        s: &str,
        r: LedgerClose,
        ts: Ts,
        out: &mut Vec<ClosedTradeBundle>,
    ) {
        out.push(self.build_bundle(&r));
        if !self.ledger.positions.contains_key(s) {
            self.green_tp.remove(s);
            self.taker_sent.remove(s);
            on_closed_hardened(self.policy, &mut self.fifo, s, ts);
        }
    }

    pub(crate) fn check_isolated_liquidation(
        &mut self,
        s: &str,
        px: i64,
        ts_ns: i64,
    ) -> Res<Option<LedgerClose>> {
        let prev = self.ledger.realized_net_e8()?;
        let res = self.ledger.check_isolated_liquidation(s, px, ts_ns)?;
        let ex = res.as_ref().map(|r| (s, r.reason, true));
        on_ledger_fill(self.cycle_flush.as_mut(), &self.ledger, prev, ex)?;
        Ok(res)
    }

    pub(crate) fn fills(
        &mut self,
        fs: &[FillReport],
        mkt: FillMkt<'_>,
        (ex_ns, next_open_id): (i64, &mut u64),
        out: &mut Vec<ClosedTradeBundle>,
    ) -> Res<()> {
        let (spm, books, sreg, sig_eng) = mkt;
        for f in fs {
            let (s, t, ts) = (&f.symbol, f.fill_recv_ns, (f.fill_recv_ns, ex_ns));
            let (f_bbo, prev) = (books.get(s).copied(), self.ledger.realized_net_e8()?);
            let st_s = sig_eng.symbol_state(s);
            let f_sg = st_s.map_or(15.0, |st| st.sigma_60s_bps());
            match f.intent {
                Entry => {
                    let (sd, px, q, tk) = (f.side, f.price_e8, f.qty_e8, f.is_taker);
                    let first = !self.ledger.positions.contains_key(s);
                    *next_open_id = next_open_id.saturating_add(u64::from(first));
                    let oid = [0, *next_open_id][usize::from(first)];
                    self.ledger.apply_entry_fill(s, sd, px, q, tk, t)?;
                    on_ledger_fill(self.cycle_flush.as_mut(), &self.ledger, prev, None)?;
                    let (pr, l, ts_s) = (&mut self.pruning, &self.ledger, &mut self.taker_sent);
                    pr.on_entry_fill(s, first, l, ts_s);
                    self.forensics.on_entry_fill(s, t, first, oid);
                    if let Some(p) = self.ledger.positions.get_mut(s) {
                        let st = sig_eng.symbol_state(s);
                        apply_entry_fill_sensors(p, first, sd, q, f.queue_wait_ms, st, t);
                        update_pos_traj_on_fill(p, self.forensics.target_notional_e8(s), t);
                    }
                    if let Some(f_si) = sreg.index_of(s) {
                        self.markouts.push(f_si, t, sd, px);
                    }
                    if !self.is_flushing(s) {
                        if let (Some(sp), Some(p)) = (spm.get(s), self.ledger.positions.get(s)) {
                            let rt = (&mut self.fifo, &mut self.green_tp, &mut self.forensics);
                            place_entry_tp(self.policy, p, q, rt, (f_sg, f_bbo, Some(sp), ts));
                        }
                    }
                }
                Exit { reason: r, .. } => {
                    let (px, q, tk) = (f.price_e8, f.qty_e8, f.is_taker);
                    let res = self.ledger.apply_exit_fill(s, px, q, tk, t, r)?;
                    let ex_i = Some((s.as_str(), r, tk));
                    let fl = on_ledger_fill(self.cycle_flush.as_mut(), &self.ledger, prev, ex_i)?;
                    if fl && tk && self.ledger.positions.contains_key(s) {
                        self.taker_sent.remove(s);
                    }
                    let sync = !self.pruning.is_evicting(s) && !self.is_flushing(s);
                    if let Some(rec) = res {
                        self.on_closed(s, rec, ts, out);
                    } else if let Some(p) = self.ledger.positions.get(s).filter(|_| sync) {
                        let rt = (&mut self.fifo, &mut self.green_tp, &mut self.forensics);
                        let cx = (f_sg, f_bbo, spm.get(s), ts);
                        sync_unified_tp_after_partial_exit(self.policy, p, rt, cx);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn apply_funding_tick(
        &mut self,
        (sym, rate, mark_px): (&str, f64, i64),
        ts: Ts,
        (sg, mkt): (f64, (Bbo, SpecOpt<'_>)),
    ) -> Res<Option<(i128, i128)>> {
        let prev_fc = self.ledger.positions.get(sym).map(|p| p.funding_cost_e8);
        let prev_rn = self.ledger.realized_net_e8()?;
        self.ledger.apply_funding_settlement(sym, rate, mark_px)?;
        on_ledger_fill(self.cycle_flush.as_mut(), &self.ledger, prev_rn, None)?;
        let Some(p) = self.ledger.positions.get(sym) else {
            return Ok(None);
        };
        self.forensics.on_funding_cut(sym);
        let (fc, pf) = (p.funding_cost_e8, prev_fc.unwrap_or(0));
        let fl = !self.pruning.is_evicting(sym) && !self.is_flushing(sym);
        if self.policy.funding_indexed_tp() && fl {
            let rt = (&mut self.fifo, &mut self.green_tp, &mut self.forensics);
            requote_tp_for_funding(self.policy, p, rt, (sg, mkt.0, mkt.1, ts));
        }
        Ok(Some((fc.saturating_sub(pf), fc)))
    }

    pub(crate) fn manage(&mut self, sym: &str, px: i64, ts: Ts, sg: f64, mkt: (Bbo, SpecOpt<'_>)) {
        let (fl, evc) = (self.is_flushing(sym), self.pruning.is_evicting(sym));
        let ((bbo, sp), Some(p)) = (mkt, self.ledger.positions.get_mut(sym)) else {
            return;
        };
        let ep = p.entry_px_e8;
        let ret = p.side.sign_f64() * ((px - ep) as f64 / ep as f64) * BPS_PER_UNIT;
        if ret.is_finite() {
            (p.sprt.mfe_bps, p.sprt.mae_bps) = (p.sprt.mfe_bps.max(ret), p.sprt.mae_bps.min(ret));
            self.forensics.on_price_ret(sym, ret);
        }
        if self.taker_sent.contains(sym) {
            return;
        }
        let (psd, q, ets, csd) = (p.side, p.qty_e8, p.entry_ts_ns, opp(p.side));
        if let Some(et) = p.escape_started_ns {
            let rsn = p.escape_reason.unwrap_or(SprtAbort);
            let rt = (&mut self.fifo, &mut self.taker_sent);
            manage_escape_step(self.policy, rt, sym, (psd, px, q, et), rsn, (mkt, ts));
            return;
        }
        let (age, pol) = (ts.0.saturating_sub(ets), self.policy);
        let trig = pol.evaluate_active_exit(&mut p.sprt, ret, sg, age, ts.0);
        if trig.is_none() && !evc && !fl && !self.fifo.has_exit_activity(sym) {
            if let (Some(sp), Some(pos)) = (sp, self.ledger.positions.get(sym)) {
                let uni = self.policy.tp_placement_mode() == Some(TpPlacementMode::UnifiedReplace);
                let ex = uni.then(|| self.green_tp.get(sym).map(|x| x.1)).flatten();
                let rt = (&mut self.fifo, &mut self.green_tp, &mut self.forensics);
                tp_set(self.policy, pos, (q, ex), rt, (sg, bbo, Some(sp), ts));
            }
        }
        if let Some(rsn) = trig {
            if let Some(pos) = self.ledger.positions.get_mut(sym) {
                (pos.escape_started_ns, pos.escape_reason) = (Some(ts.0), Some(rsn));
            }
            cancel_ex(self.policy, &mut self.fifo, sym, ts);
            let epx = lim_exit_px(psd, px, None, bbo, sp);
            let _ = put_order(&mut self.fifo, sym, (csd, epx, q), Some((rsn, 2)), ts);
        }
    }
    pub(crate) fn close_eof_all(&mut self, books: &BboMap, ts: i64) -> Res<Vec<ClosedTradeBundle>> {
        let recs = self.ledger.close_all_eof_mtm(books, ts)?;
        Ok(recs.iter().map(|r| self.build_bundle(r)).collect())
    }
    pub(crate) fn run_cycle_flush(
        &mut self,
        ts: Ts,
        books: &BboMap,
        specs: &SpecMap,
    ) -> Res<Option<CycleFlushEvent>> {
        let (cf_opt, l) = (self.cycle_flush.as_mut(), &mut self.ledger);
        let rt = (&mut self.fifo, &mut self.taker_sent, &mut self.green_tp);
        cf_opt.map_or(Ok(None), |cf| cf.step(l, rt, ts, books, specs))
    }
    pub(crate) fn run_pruning(
        &mut self,
        ts: Ts,
        (books, specs): (&BboMap, &SpecMap),
        sr: &SpecRegistry,
    ) -> Res<Vec<PruneEvent>> {
        if !self.policy.uses_surgical_pruning_v13() {
            return Ok(Vec::new());
        }
        let cf_ref = self.cycle_flush.as_ref();
        let fl = cf_ref.map_or(&EMPTY_SYMS, |c| &c.flush_targets);
        let (ff, gt, ts_s) = (&mut self.fifo, &mut self.green_tp, &mut self.taker_sent);
        let rt = (ff, gt, ts_s, &mut self.forensics, &mut self.pruning);
        run_arm_pruning(self.policy, &self.ledger, rt, (sr, fl), (ts, books, specs))
    }
    pub(crate) fn cancel_stale_entries(&mut self, sym: &str, bbo: Bbo, ts: Ts) {
        cancel_stale_entries_if_needed(&mut self.fifo, sym, bbo, ts);
    }
    pub(crate) fn maybe_abort_resting_queue(
        &mut self,
        s: &str,
        st: Option<&SymbolMicroState>,
        ts: Ts,
    ) -> Option<(QueueAbortReason, u64)> {
        abort_resting_queue_if_needed(self.policy, &mut self.fifo, &mut self.ledger, s, st, ts)
    }
    pub(crate) fn snapshot(&self, books: &BboMap, z: Option<usize>) -> Res<ArmMetricsSnapshot> {
        let (lt, re) = (self.last_ts_ns, self.fifo.resting_entry_count());
        let cf = match self.cycle_flush.as_ref() {
            Some(c) => Some(c.telemetry(&self.ledger, books, lt)?),
            None => None,
        };
        let qs = (&self.mae, &self.hold, &self.markouts);
        build_arm_snap_cf(&self.ledger, re, qs, (books, z), cf)
    }
    pub(crate) fn update_heat(&mut self, books: &BboMap) {
        if self.policy.uses_heat_halfclip() {
            self.heat.refresh(&self.ledger, books);
        }
    }
    pub(crate) fn maybe_trigger_cpe_1hz(
        &mut self,
        sym: &str,
        si: usize,
        mark_px_e8: i64,
        ts: Ts,
        ring: &[FlightSample1s; FLIGHT_RING_SECS],
    ) -> bool {
        let _ = si;
        try_trigger_cpe_1hz(self, sym, mark_px_e8, ts, ring)
    }
    pub(crate) fn try_entry_signal(
        &mut self,
        si: usize,
        s: &EntrySignal,
        sp: &InstrumentSpecE8,
        ts: Ts,
        gates: (f64, bool, bool),
        mkt: (&SpecRegistry, &BboMap),
    ) -> Option<EntryVetoOutcome> {
        let (pol, sym, (sb, storm_on, dir_drift)) = (self.policy, &s.symbol, gates);
        let prune = pol.uses_surgical_pruning_v13();
        if !self.active_mask.contains(si)
            || self.ledger.positions.contains_key(sym)
            || self.fifo.has_entry_activity(sym)
            || (prune && self.fifo.has_exit_activity(sym))
        {
            return None;
        }
        let ((open, ol, os), (pl, ps, pm)) = (self.ledger.slot_counts(), entry_exp(&self.fifo));
        let (nl, ns) = (ol + pl, os + ps);
        let cool = prune && self.pruning.is_in_emergency_cooldown(si, ts.0);
        let flags = (cool, storm_on && pol.uses_storm_shield_a24(), dir_drift, si);
        if let Some(out) = evaluate_s01_entry_veto(self, s, (nl, ns), flags, mkt.0) {
            return out;
        }
        submit_s01_entry(self, s, sp, (ts, sb, mkt.1), (pm, nl, ns, open));
        None
    }
}
