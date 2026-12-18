use std::collections::{BTreeMap, BTreeSet};

use crate::application::ablation_fifo::{FifoDualClockEngine, WireAction};
use crate::application::ablation_hooks::{cancel_ex, lim_exit_px, opp, put_order};
use crate::application::ablation_ledger::PortfolioLedger;
use crate::application::ablation_policy::{BboMap, SpecMap, Ts};
use crate::domain::cycle_flush::*;
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_exits::ESCAPE_MAKER_TIMEOUT_NS;
use crate::domain::signals::ablation_types::*;
use crate::domain::types::Side;
use ExitReason::{CycleFlushV1, CycleFlushV2, IsolatedLiquidation};

pub type RedEntry = (String, Side, i64);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RedBookSummary {
    pub total_reds: usize,
    pub babies_spared: usize,
    pub mature_reds: Vec<RedEntry>,
    pub l_mat_e8: i128,
}

pub(crate) struct CycleFlushController {
    pub state: CycleFlushState,
    pub flush_in_progress: bool,
    pub flush_targets: BTreeSet<String>,
    pub flush_exit_cashflow_e8: i128,
    pub flush_taker_fills: u64,
    pub flush_reds_targeted: usize,
    pub flush_babies_spared: usize,
    pub flush_trigger_theta_pct: f64,
    pub flush_trigger_ratio_pct: f64,
}

type Fifo = FifoDualClockEngine;
type Gtp = BTreeMap<String, (u64, f64)>;
pub(crate) type FlushRt<'a> = (&'a mut Fifo, &'a mut BTreeSet<String>, &'a mut Gtp);
pub(crate) type MktEnv<'a> = ((Option<(i64, i64)>, Option<&'a InstrumentSpecE8>), Ts);

fn cancel_sym_all(fifo: &mut Fifo, gtp: &mut Gtp, sym: &str, ts: Ts) {
    let _ = fifo.cancel_all_for_symbol(sym, true, ts.0, ts.1);
    let _ = fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
    gtp.remove(sym);
}

pub(crate) fn submit_taker_close(
    fifo: &mut Fifo,
    ts_set: &mut BTreeSet<String>,
    sym: &str,
    ord: (Side, i64, ExitReason),
    ts: Ts,
) {
    ts_set.insert(sym.to_owned());
    let (symbol, (side, qty_e8, reason), tranche_idx) = (sym.to_owned(), ord, 2);
    let act = WireAction::TakerClose {
        symbol,
        side,
        qty_e8,
        reason,
        tranche_idx,
    };
    let _ = fifo.submit(act, ts.0, ts.1);
}

impl CycleFlushController {
    #[must_use]
    pub fn new(variant: CycleFlushVariant) -> Self {
        Self {
            state: CycleFlushState::new(variant),
            flush_in_progress: false,
            flush_targets: BTreeSet::new(),
            flush_exit_cashflow_e8: 0,
            flush_taker_fills: 0,
            flush_reds_targeted: 0,
            flush_babies_spared: 0,
            flush_trigger_theta_pct: 0.0,
            flush_trigger_ratio_pct: 0.0,
        }
    }

    #[must_use]
    pub fn is_flushing_symbol(&self, sym: &str) -> bool {
        self.flush_targets.contains(sym)
    }

    pub fn on_non_flush_close(&mut self, sym: &str) {
        self.flush_targets.remove(sym);
    }

    pub fn record_flush_fill(&mut self, sym: &str, pos_still_open: bool) {
        self.flush_taker_fills = self.flush_taker_fills.saturating_add(1);
        if !pos_still_open {
            self.flush_targets.remove(sym);
        }
    }

    pub fn collect_reds(
        l: &PortfolioLedger,
        books: &BboMap,
        now_ns: i64,
    ) -> Result<RedBookSummary, DomainError> {
        let mut rb = RedBookSummary::default();
        for p in l.positions.values() {
            let (_, u) = l.position_mtm_e8(p, books)?;
            if u < 0 {
                rb.total_reds += 1;
                let age_ns = now_ns.saturating_sub(p.entry_ts_ns).max(0);
                let enot = InstrumentSpecE8::notional_e8(p.entry_px_e8, p.qty_e8);
                if is_protected_baby_red(age_ns, u, enot) {
                    rb.babies_spared += 1;
                } else {
                    rb.mature_reds.push((p.symbol.clone(), p.side, p.qty_e8));
                    rb.l_mat_e8 = rb.l_mat_e8.saturating_add(-u);
                }
            }
        }
        Ok(rb)
    }

    pub fn step(
        &mut self,
        ledger: &mut PortfolioLedger,
        mut rt: FlushRt<'_>,
        ts: Ts,
        books: &BboMap,
        _specs: &SpecMap,
    ) -> Result<Option<CycleFlushEvent>, DomainError> {
        if self.flush_in_progress {
            return self.step_executing(ledger, &mut rt, ts);
        }
        let rb = Self::collect_reds(ledger, books, ts.0)?;
        let act = self.state.evaluate(
            ts.0,
            ledger.w_op_e8(),
            rb.total_reds,
            rb.mature_reds.len(),
            rb.l_mat_e8,
            false,
        );
        if act == CycleEvalAction::StartTakerExec {
            return self.begin_flush(ledger, &mut rt, ts, rb);
        }
        Ok(None)
    }

    fn step_executing(
        &mut self,
        ledger: &mut PortfolioLedger,
        rt: &mut FlushRt<'_>,
        ts: Ts,
    ) -> Result<Option<CycleFlushEvent>, DomainError> {
        self.flush_targets
            .retain(|s| ledger.positions.contains_key(s));
        if self.flush_targets.is_empty() {
            return self.finish_cycle_settlement(ledger, ts.0).map(Some);
        }
        let targets: Vec<String> = self.flush_targets.iter().cloned().collect();
        let rsn = self.state.variant.exit_reason();
        for sym in &targets {
            if let Some(p) = ledger.positions.get(sym) {
                if !rt.0.has_exit_activity(sym) && !rt.1.contains(sym) {
                    cancel_sym_all(rt.0, rt.2, sym, ts);
                    submit_taker_close(rt.0, rt.1, sym, (opp(p.side), p.qty_e8, rsn), ts);
                }
            }
        }
        Ok(None)
    }

    fn begin_flush(
        &mut self,
        ledger: &mut PortfolioLedger,
        rt: &mut FlushRt<'_>,
        ts: Ts,
        rb: RedBookSummary,
    ) -> Result<Option<CycleFlushEvent>, DomainError> {
        let tm = self.state.telemetry(
            ts.0,
            ledger.w_op_e8(),
            ledger.vault_locked_e8(),
            rb.mature_reds.len(),
            rb.babies_spared,
            rb.l_mat_e8,
        );
        self.flush_trigger_theta_pct = tm.theta_pct;
        self.flush_trigger_ratio_pct = ratio_pct_f64(rb.l_mat_e8, self.state.cycle_op_gain_e8);
        self.flush_reds_targeted = rb.mature_reds.len();
        self.flush_babies_spared = rb.babies_spared;
        self.flush_exit_cashflow_e8 = 0;
        self.flush_taker_fills = 0;
        if rb.mature_reds.is_empty() {
            self.flush_targets.clear();
            return self.finish_cycle_settlement(ledger, ts.0).map(Some);
        }
        self.flush_in_progress = true;
        self.flush_targets = rb.mature_reds.iter().map(|(s, _, _)| s.clone()).collect();
        let rsn = self.state.variant.exit_reason();
        for (sym, side, qty) in rb.mature_reds {
            cancel_sym_all(rt.0, rt.2, &sym, ts);
            submit_taker_close(rt.0, rt.1, &sym, (opp(side), qty, rsn), ts);
        }
        Ok(None)
    }

    pub fn finish_cycle_settlement(
        &mut self,
        ledger: &mut PortfolioLedger,
        ts_ns: i64,
    ) -> Result<CycleFlushEvent, DomainError> {
        let (g_before, st0) = (
            self.state.cycle_op_gain_e8,
            self.state.cycle_start_ts_ns.unwrap_or(ts_ns),
        );
        let cset = self.state.settle_and_complete_capped(
            ts_ns,
            ledger.initial_wallet_e8,
            ledger.wallet_e8,
            self.flush_exit_cashflow_e8,
            ledger.cycle_meta.w_cap_e8,
        );
        ledger.apply_cycle_vault_transfer(cset.vault_transfer_e8)?;
        let drift_e8 = ledger.drift_e8()?;
        let cycle_elapsed_secs = (ts_ns.saturating_sub(st0).max(0) as f64) / (NS_PER_SEC as f64);
        let st = self.state;
        let ev = CycleFlushEvent {
            ts_ns,
            variant: st.variant,
            cycle_num: st.cycles_completed,
            cycle_elapsed_secs,
            g_cycle_e8: g_before,
            cycle_op_gain_e8: g_before,
            actual_red_cost_e8: cset.actual_red_cost_e8,
            net_post_e8: cset.net_post_e8,
            liq_debt_e8: cset.liq_debt_after_e8,
            debt_paid_e8: cset.debt_paid_e8,
            vault_transfer_e8: cset.vault_transfer_e8,
            capital_retained_e8: cset.capital_retained_e8,
            op_wallet_after_e8: ledger.wallet_e8,
            vault_locked_after_e8: ledger.vault_locked_e8(),
            reds_closed: self.flush_reds_targeted,
            babies_spared: self.flush_babies_spared,
            taker_fills: self.flush_taker_fills,
            theta_pct: self.flush_trigger_theta_pct,
            ratio_pct: self.flush_trigger_ratio_pct,
            drift_e8,
        };
        *self = Self::new(st.variant);
        self.state = st;
        Ok(ev)
    }

    pub fn telemetry(
        &self,
        ledger: &PortfolioLedger,
        books: &BboMap,
        ts_ns: i64,
    ) -> Result<CycleFlushTelemetry, DomainError> {
        let ts = [self.state.last_eval_ts_ns.unwrap_or(0), ts_ns][usize::from(ts_ns > 0)];
        let rb = Self::collect_reds(ledger, books, ts)?;
        let (w, v) = (ledger.w_op_e8(), ledger.vault_locked_e8());
        Ok(self.state.telemetry_with_cap(
            ts,
            (w, v, ledger.cycle_meta.w_cap_e8),
            (rb.mature_reds.len(), rb.babies_spared, rb.l_mat_e8),
        ))
    }
}

pub(crate) fn on_ledger_fill(
    cf: Option<&mut CycleFlushController>,
    l: &PortfolioLedger,
    prev: i128,
    ex: Option<(&str, ExitReason, bool)>,
) -> Result<bool, DomainError> {
    let fl = ex.is_some_and(|(_, r, _)| matches!(r, CycleFlushV1 | CycleFlushV2));
    let Some(c) = cf else {
        return Ok(fl);
    };
    let is_liq = ex.is_some_and(|(_, r, _)| r == IsolatedLiquidation);
    let delta = l.realized_net_e8()? - prev;
    if fl {
        c.flush_exit_cashflow_e8 = c.flush_exit_cashflow_e8.saturating_add(delta);
    } else if is_liq {
        c.state.on_liquidation_loss(delta);
    } else {
        // Entry/funding/TP/prune/CpeCombo1Hz cashflows flow into cycle_op_gain (G_c), never D_liq.
        c.state.on_operational_delta(delta);
    }
    if let Some((s, _, _)) = ex {
        let open = l.positions.contains_key(s);
        if fl {
            c.record_flush_fill(s, open);
        } else if !open {
            c.on_non_flush_close(s);
        }
    }
    Ok(fl)
}

pub(crate) fn manage_escape_step(
    pol: &dyn crate::domain::arms::ArmPolicy,
    rt: (&mut Fifo, &mut BTreeSet<String>),
    sym: &str,
    pm: (Side, i64, i64, i64),
    rsn: ExitReason,
    env: MktEnv<'_>,
) {
    let ((psd, px, q, et), (mkt, ts)) = (pm, env);
    let csd = opp(psd);
    if ts.0.saturating_sub(et) >= ESCAPE_MAKER_TIMEOUT_NS && !rt.1.contains(sym) {
        cancel_ex(pol, rt.0, sym, ts);
        submit_taker_close(rt.0, rt.1, sym, (csd, q, rsn), ts);
    } else if !rt.0.has_exit_activity(sym) && !rt.1.contains(sym) {
        let epx = lim_exit_px(psd, px, None, mkt.0, mkt.1);
        let _ = put_order(rt.0, sym, (csd, epx, q), Some((rsn, 2)), ts);
    }
}
