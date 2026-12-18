use crate::application::{
    ablation_fifo::OrderIntent,
    ablation_forensics::SpecRegistry,
    ablation_hooks::*,
    ablation_policy::*,
    ablation_runner::AblationRunner,
    ablation_telemetry::ClosedTradeRecord,
    ablation_trade_traj::{update_pos_traj_on_book, update_pos_traj_on_mark},
    ablation_vault::AblationVaultHub,
    ablation_vault_summary::sweep_arm_and_log,
};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_types::LiveEvent;

impl AblationRunner {
    pub(super) fn feed_vault_sensors(&mut self, ev: &LiveEvent, r: i64) {
        let sym = ev.symbol();
        let Some(si) = self.spec_reg.index_of(sym) else {
            return;
        };
        let st = self.sig_eng.symbol_state(sym);
        let (sg, rho) = st.map_or((0.0, 0.0), |s| (s.sigma_60s_bps(), s.hawkes_rho_at(r)));
        match ev {
            LiveEvent::BookL2 {
                bids,
                asks,
                bid_l5_e8,
                ask_l5_e8,
                ..
            } => {
                if let (Some(&[bp, bq]), Some(&[ap, aq])) = (bids.first(), asks.first()) {
                    if bp > 0 && ap >= bp {
                        let mid128 = (i128::from(bp) + i128::from(ap)) / 2;
                        self.dir_drift.observe_book(si, r, mid128);
                    }
                    self.flight_recorder
                        .on_book_l2(si, r, (bp, bq), (ap, aq), sg, rho);
                    if let Some(v) = self.vaults.as_mut() {
                        let l5 = (*bid_l5_e8, *ask_l5_e8);
                        v.on_book_l2_sensor_l5(si, r, (bp, bq), (ap, aq), l5, sg, rho);
                    }
                }
            }
            LiveEvent::Trade {
                side,
                price_e8,
                qty_e8,
                ..
            } => {
                self.dir_drift.flush_symbol_before(si, r);
                self.flight_recorder
                    .on_trade(si, r, *side, (*price_e8, *qty_e8), (sg, rho));
                if let Some(v) = self.vaults.as_mut() {
                    v.on_trade_sensor(si, r, *side, (*price_e8, *qty_e8), (sg, rho));
                }
            }
            LiveEvent::FundingTick {
                funding_rate,
                mark_price_e8,
                index_price_e8,
                ..
            } => {
                self.dir_drift.flush_symbol_before(si, r);
                self.flight_recorder.on_funding_tick(si, r, *mark_price_e8);
                if let Some(v) = self.vaults.as_mut() {
                    v.on_funding_sensor(si, r, *funding_rate, *mark_price_e8, *index_price_e8);
                }
            }
            _ => self.dir_drift.flush_symbol_before(si, r),
        }
    }

    pub(super) fn observe_storm_shield(&mut self, ev: &LiveEvent, si: usize, ts_ns: i64) {
        if matches!(ev, LiveEvent::BookL2 { .. } | LiveEvent::Trade { .. }) {
            if let Some(st) = self.sig_eng.symbol_state(ev.symbol()) {
                self.storm_shield
                    .observe_tick(si, ts_ns, st.sigma_60s_bps());
            }
        } else {
            self.storm_shield.flush_symbol_before(si, ts_ns);
        }
    }

    pub(super) fn log_closed<F: FnMut(&ClosedTradeRecord) -> Result<(), DomainError>>(
        v_opt: &mut Option<AblationVaultHub>,
        sr: &SpecRegistry,
        arm_idx: usize,
        closed: &[ClosedTradeBundle],
        lpx_sym: Option<(&str, i64)>,
        on_trade: &mut F,
    ) -> Result<(), DomainError> {
        for b in closed {
            on_trade(&b.record)?;
            if let Some(v) = v_opt.as_mut() {
                let b_lpx = lpx_sym.and_then(|(s, p)| (b.record.symbol == s).then_some(p));
                v.on_trade_closed(arm_idx, sr.index_of(&b.record.symbol), b, b_lpx)?;
            }
        }
        Ok(())
    }

    pub(super) fn step_arms<F>(
        &mut self,
        ev: &LiveEvent,
        si: usize,
        ts: Ts,
        on_trade: &mut F,
    ) -> Result<(), DomainError>
    where
        F: FnMut(&ClosedTradeRecord) -> Result<(), DomainError>,
    {
        let sym = ev.symbol();
        let bbo = self.books.get(sym).copied();
        let mid = bbo.map(|(b, a)| ((i128::from(b) + i128::from(a)) >> 1) as i64);
        if let (LiveEvent::BookL2 { .. }, Some(m), Some(v)) = (ev, mid, self.vaults.as_mut()) {
            v.on_book_mid(si, m, ts.0)?;
        }
        let (st, sp) = (self.sig_eng.symbol_state(sym), self.specs.get(sym));
        let sg = st.map_or(15.0, |s| s.sigma_60s_bps());
        let mut qa_logged = vec![false; self.policies.len()];
        let n_tiers = self.tiers.len().max(1);
        for (idx, arm) in self.arms.iter_mut().enumerate() {
            arm.note_ts(ts.0);
            if !arm.active_mask.contains(si) {
                continue;
            }
            let arm_idx = idx / n_tiers;
            let (mut fills, mut lpx, mut tpx) = (Vec::new(), None, mid);
            match ev {
                LiveEvent::BookL2 { bids, asks, .. } => {
                    if let Some(m) = mid {
                        arm.markouts.update(si, m, ts.0);
                        lpx = Some(m);
                    }
                    fills = arm.fifo.on_book(sym, ts.0, ts.1, bids, asks);
                }
                LiveEvent::Trade {
                    side: sd,
                    price_e8: px,
                    qty_e8: q,
                    ..
                } => {
                    fills = arm.fifo.on_trade(sym, ts.0, ts.1, *sd, *px, *q);
                    tpx = tpx.or(Some(*px));
                }
                LiveEvent::FundingTick {
                    funding_rate: fr,
                    mark_price_e8: mp,
                    is_settlement: is,
                    ..
                } => {
                    if *is {
                        if let Some((c, cm)) =
                            arm.apply_funding_tick((sym, *fr, *mp), ts, (sg, (bbo, sp)))?
                        {
                            if let Some(v) = self.vaults.as_mut() {
                                let fs = (*fr, *mp, c, cm);
                                v.on_funding_settlement(arm_idx, arm.ledger.tier, sym, fs, ts.0)?;
                            }
                        }
                    }
                    lpx = (*mp > 0).then_some(*mp);
                }
                _ => {}
            }
            let mut closed: Vec<ClosedTradeBundle> = Vec::new();
            if matches!(ev, LiveEvent::BookL2 { .. }) {
                if let Some(p) = arm.ledger.positions.get_mut(sym) {
                    update_pos_traj_on_book(p, arm.forensics.target_notional_e8(sym), bbo, ts.0);
                }
            } else if let Some(p) = arm.ledger.positions.get_mut(sym) {
                for f in &fills {
                    if matches!(f.intent, OrderIntent::Exit { .. }) {
                        update_pos_traj_on_mark(p, f.price_e8, f.fill_recv_ns);
                    }
                }
            }
            let fmkt = (&self.specs, &self.books, &self.spec_reg, &self.sig_eng);
            arm.fills(
                &fills,
                fmkt,
                (ts.1, &mut self.next_open_tid[arm_idx]),
                &mut closed,
            )?;
            if let Some(lp) = lpx {
                if let Some(p) = arm.ledger.positions.get_mut(sym) {
                    if !matches!(ev, LiveEvent::BookL2 { .. }) {
                        update_pos_traj_on_mark(p, lp, ts.0);
                    }
                    if let Some(v) = self.vaults.as_mut() {
                        v.on_near_liq_check(arm_idx, arm.ledger.tier, si, p, lp, ts.0)?;
                        v.on_fast_dd_500bp_check(arm_idx, arm.ledger.tier, si, p, lp, ts.0)?;
                    }
                }
                if let Some(rec) = arm.check_isolated_liquidation(sym, lp, ts.0)? {
                    arm.on_closed(sym, rec, ts, &mut closed);
                    if arm.policy.cycle_flush_variant().is_some() {
                        arm.pruning.arm_emergency_cooldown(si, ts.0);
                    }
                } else if arm.policy.uses_cpe_combo_1hz() {
                    if let Some(ring) = self.flight_recorder.ring_slice(si) {
                        arm.maybe_trigger_cpe_1hz(sym, si, lp, ts, ring);
                    }
                }
            }
            let lp_f = lpx.map(|p| (sym, p));
            Self::log_closed(
                &mut self.vaults,
                &self.spec_reg,
                arm_idx,
                &closed,
                lp_f,
                on_trade,
            )?;
            if !closed.is_empty() {
                sweep_arm_and_log(self.vaults.as_mut(), arm, arm_idx, &self.books, ts.0)?;
            }
            if let Some(px) = tpx.filter(|&p| p > 0) {
                arm.manage(sym, px, ts, sg, (bbo, sp));
            }
            if matches!(
                ev,
                LiveEvent::BookL2 { .. } | LiveEvent::Trade { .. } | LiveEvent::FundingTick { .. }
            ) {
                if let Some(cf_ev) = arm.run_cycle_flush(ts, &self.books, &self.specs)? {
                    if let Some(v) = self.vaults.as_mut() {
                        v.on_cycle_flush(arm_idx, arm.ledger.tier, &cf_ev)?;
                    }
                }
                for pe in arm.run_pruning(ts, (&self.books, &self.specs), &self.spec_reg)? {
                    if let Some(v) = self.vaults.as_mut() {
                        v.on_prune_action(arm_idx, arm.ledger.tier, &pe)?;
                    }
                }
            }
            arm.cancel_stale_entries(sym, bbo, ts);
            if let Some((rsn, n)) = arm.maybe_abort_resting_queue(sym, st, ts) {
                if n > 0 && !qa_logged[arm_idx] {
                    qa_logged[arm_idx] = true;
                    if let Some(v) = self.vaults.as_mut() {
                        v.on_queue_abort(arm_idx, arm.ledger.tier, sym, rsn, n, ts.0)?;
                    }
                }
            }
        }
        Ok(())
    }
}
