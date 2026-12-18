use std::collections::BTreeMap;
use std::path::Path;

pub use crate::application::ablation_metrics::{
    AblationPulse, AblationSummary, DifferentialMetrics, RingQuantileBuffer,
};
pub use crate::application::ablation_telemetry::{ClosedTradeRecord, OpenPositionView};
use crate::application::{
    ablation_flight_recorder::FlightRecorder, ablation_forensics::SpecRegistry, ablation_hooks::*,
    ablation_metrics::*, ablation_policy::*, ablation_storm_shield::StormShieldTracker,
    ablation_vault::AblationVaultHub, ablation_vault_summary::*, v5_s01_guards::DirDrift6hTracker,
    v5_s01_sensors::read_engine_rss_kib,
};
use crate::domain::arms::{active_arm_registry, universes::ORACLE_SYMBOL, ArmPolicy};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_signals::SignalEngine;
use crate::domain::signals::ablation_types::{CapitalTier, LiveEvent};

pub const M_CUM_V5: usize = 6;

pub struct AblationRunner {
    rtt_ms: f64,
    pulse_ns: i64,
    next_pulse_ns: Option<i64>,
    last_recv_ns: i64,
    last_bybit_clk: Option<Ts>,
    events_total: u64,
    counts: [u64; 5],
    pub(super) specs: SpecMap,
    pub(super) spec_reg: SpecRegistry,
    pub(super) books: BboMap,
    bin_spread_bps: BTreeMap<String, f64>,
    pub(super) sig_eng: SignalEngine,
    pub(super) storm_shield: StormShieldTracker,
    pub(super) flight_recorder: FlightRecorder,
    pub(super) dir_drift: DirDrift6hTracker,
    pub(super) policies: Vec<&'static dyn ArmPolicy>,
    pub(super) tiers: Vec<CapitalTier>,
    pub(super) arms: Vec<ArmRuntime>,
    pub(super) next_open_tid: Vec<u64>,
    pulse_seq: u64,
    pub(super) vaults: Option<AblationVaultHub>,
}

impl AblationRunner {
    #[must_use]
    pub fn new(rtt_ms: f64, pulse_secs: u64) -> Self {
        Self::with_tiers(rtt_ms, pulse_secs, &CapitalTier::ALL)
    }

    #[must_use]
    pub fn with_tiers(rtt_ms: f64, pulse_secs: u64, tiers: &[CapitalTier]) -> Self {
        Self::with_policies_and_tiers(rtt_ms, pulse_secs, active_arm_registry().to_vec(), tiers)
    }

    #[must_use]
    pub fn with_policies_and_tiers(
        rtt_ms: f64,
        pulse_secs: u64,
        policies: Vec<&'static dyn ArmPolicy>,
        tiers: &[CapitalTier],
    ) -> Self {
        let rtt = [0.0, rtt_ms.clamp(0.0, 60_000.0)][usize::from(rtt_ms.is_finite())];
        let tier_list = [tiers, &CapitalTier::ALL[..]][usize::from(tiers.is_empty())].to_vec();
        let mut arms = Vec::with_capacity(policies.len() * tier_list.len());
        for &p in &policies {
            for &t in &tier_list {
                arms.push(ArmRuntime::new(p, t, rtt));
            }
        }
        let (next_pulse_ns, last_recv_ns, last_bybit_clk, events_total, pulse_seq) =
            (None, 0, None, 0, 0);
        let (counts, specs, spec_reg, books, bin_spread_bps) = (
            [0; 5],
            BTreeMap::new(),
            SpecRegistry::default(),
            BTreeMap::new(),
            BTreeMap::new(),
        );
        Self {
            rtt_ms: rtt,
            pulse_ns: (pulse_secs as i64).saturating_mul(1_000_000_000),
            next_pulse_ns,
            last_recv_ns,
            last_bybit_clk,
            events_total,
            counts,
            specs,
            spec_reg,
            books,
            bin_spread_bps,
            sig_eng: SignalEngine::new(),
            storm_shield: StormShieldTracker::new(),
            flight_recorder: FlightRecorder::new(),
            dir_drift: DirDrift6hTracker::new(),
            next_open_tid: vec![0; policies.len()],
            policies,
            tiers: tier_list,
            arms,
            pulse_seq,
            vaults: None,
        }
    }

    pub fn enable_vaults(&mut self, vault_dir: &Path) -> Result<(), DomainError> {
        self.enable_vaults_with_options(vault_dir, false)
    }

    pub fn enable_vaults_with_options(
        &mut self,
        vault_dir: &Path,
        post_close_telemetry: bool,
    ) -> Result<(), DomainError> {
        let mut hub =
            AblationVaultHub::create_with_options(vault_dir, &self.policies, post_close_telemetry)?;
        if !self.spec_reg.specs().is_empty() {
            let (sp, sy) = (self.spec_reg.specs(), self.spec_reg.symbols());
            hub.sync_masks(sp, sy, &self.policies);
        }
        self.vaults = Some(hub);
        Ok(())
    }

    #[must_use]
    pub fn has_post_close_telemetry(&self) -> bool {
        self.vaults
            .as_ref()
            .is_some_and(AblationVaultHub::has_post_close_telemetry)
    }

    #[must_use]
    pub fn storm_shield(&self) -> &StormShieldTracker {
        &self.storm_shield
    }

    pub fn record_feeder_status(&mut self, ts: i64, st: &str, dt: &str) -> Result<(), DomainError> {
        self.record_feeder_status_rss(ts, st, dt, 0)
    }

    pub fn record_feeder_status_rss(
        &mut self,
        ts: i64,
        st: &str,
        dt: &str,
        feeder_rss_kib: u64,
    ) -> Result<(), DomainError> {
        self.last_recv_ns = self.last_recv_ns.max(ts);
        let eng_rss = read_engine_rss_kib();
        self.vaults.as_mut().map_or(Ok(()), |v| {
            v.on_feeder_status_rss(ts, st, dt, eng_rss, feeder_rss_kib)
        })
    }

    pub fn process_event(&mut self, ev: &LiveEvent) -> Result<Option<AblationPulse>, DomainError> {
        self.process_event_with(ev, &mut |_| Ok(()))
    }

    pub fn process_event_with<F>(
        &mut self,
        ev: &LiveEvent,
        on_trade: &mut F,
    ) -> Result<Option<AblationPulse>, DomainError>
    where
        F: FnMut(&ClosedTradeRecord) -> Result<(), DomainError>,
    {
        if let LiveEvent::FeederStatus {
            recv_ns: r,
            status: st,
            detail: dt,
            feeder_rss_kib: rss,
            ..
        } = ev
        {
            return self
                .record_feeder_status_rss(*r, st, dt, *rss)
                .map(|()| None);
        }
        self.events_total += 1;
        let r = ev.recv_ns();
        self.last_recv_ns = self.last_recv_ns.max(r);
        if let Some(v) = self.vaults.as_mut() {
            v.observe_event_ts(r);
        }
        let mut ex = self.last_bybit_clk.map_or(ev.exch_ns(), |(lr, le)| {
            le.saturating_add(r.saturating_sub(lr).max(0))
        });
        if !matches!(
            ev,
            LiveEvent::Spec { .. } | LiveEvent::OracleBbo { .. } | LiveEvent::OracleTrade { .. }
        ) {
            ex = ev.exch_ns();
            self.last_bybit_clk = Some((r, ex));
        }
        let (c, sp, bk) = (&mut self.counts, &mut self.specs, &mut self.books);
        ingest_runner_event(ev, c, sp, bk, &mut self.bin_spread_bps);
        let (sr, ar, va) = (&mut self.spec_reg, &mut self.arms, self.vaults.as_mut());
        sync_spec_masks(ev, sp, sr, ar, va, &self.policies);
        let sig_opt = self.sig_eng.on_event(ev);
        self.feed_vault_sensors(ev, r);
        let si_opt = (ev.symbol() != ORACLE_SYMBOL)
            .then(|| self.spec_reg.index_of(ev.symbol()))
            .flatten();
        if let Some(si) = si_opt {
            self.observe_storm_shield(ev, si, r);
            self.step_arms(ev, si, (r, ex), on_trade)?;
        }
        let storm_on = si_opt.is_some_and(|si| self.storm_shield.is_active(si));
        let medians = si_opt.map_or((0.0, 0.0), |si| self.storm_shield.current_medians(si));
        let ctx = (
            self.tiers.len().max(1),
            storm_on,
            medians,
            &self.dir_drift,
            &self.spec_reg,
            &self.books,
        );
        dispatch_entry_signal(
            &mut self.arms,
            (sig_opt, si_opt),
            (&self.specs, &self.bin_spread_bps),
            (r, ex),
            self.vaults.as_mut(),
            ctx,
        )?;
        if self.pulse_ns > 0 && r > 0 {
            let tgt = *self
                .next_pulse_ns
                .get_or_insert_with(|| r.saturating_add(self.pulse_ns));
            if r >= tgt {
                return self.emit_pulse(r).map(Some);
            }
        }
        Ok(None)
    }

    fn emit_pulse(&mut self, r: i64) -> Result<AblationPulse, DomainError> {
        self.storm_shield.flush_closed_before(r);
        self.dir_drift.flush_closed_before(r);
        self.next_pulse_ns = Some(r.saturating_add(self.pulse_ns));
        let n_tiers = self.tiers.len().max(1);
        for (idx, a) in self.arms.iter_mut().enumerate() {
            a.note_ts(r);
            sweep_arm_and_log(self.vaults.as_mut(), a, idx / n_tiers, &self.books, r)?;
        }
        let (a, b, s, se) = (&self.arms, &self.books, &self.specs, &self.sig_eng);
        let p = build_pulse_from_arms(a, b, s, se, (r, self.events_total))?;
        self.pulse_seq = self.pulse_seq.saturating_add(1);
        let tr = collect_treasury_snaps(&self.arms);
        let snaps_15m = if self.vaults.is_some() && self.pulse_seq.is_multiple_of(15) {
            Some(build_open_snaps_15m(
                &self.arms,
                &self.policies,
                &self.books,
                self.pulse_seq,
                r,
            )?)
        } else {
            None
        };
        if let Some(v) = self.vaults.as_mut() {
            v.on_pulse(
                self.pulse_seq,
                &p,
                &self.sig_eng,
                &self.bin_spread_bps,
                &tr,
                snaps_15m.as_deref(),
            )?;
        }
        Ok(p)
    }

    pub fn finish(self, malformed_lines: u64) -> Result<AblationSummary, DomainError> {
        self.finish_with(malformed_lines, &mut |_| Ok(()))
    }

    pub fn finish_with<F>(
        mut self,
        malformed_lines: u64,
        on_trade: &mut F,
    ) -> Result<AblationSummary, DomainError>
    where
        F: FnMut(&ClosedTradeRecord) -> Result<(), DomainError>,
    {
        let mut portfolios = Vec::with_capacity(self.arms.len());
        let mut g_drift = 0i128;
        let n_tiers = self.tiers.len().max(1);
        for (idx, arm) in self.arms.iter_mut().enumerate() {
            let arm_idx = idx / n_tiers;
            let z = arm.ledger.positions.len();
            let eof_c = arm.close_eof_all(&self.books, self.last_recv_ns)?;
            Self::log_closed(
                &mut self.vaults,
                &self.spec_reg,
                arm_idx,
                &eof_c,
                None,
                on_trade,
            )?;
            let lt = self.last_recv_ns;
            sweep_arm_and_log(self.vaults.as_mut(), arm, arm_idx, &self.books, lt)?;
            arm.note_ts(lt);
            let snap = arm.snapshot(&self.books, Some(z))?;
            g_drift = g_drift.max(snap.max_abs_drift_e8);
            portfolios.push(snap);
        }
        let c = (
            self.events_total,
            self.specs.len(),
            self.counts,
            malformed_lines,
        );
        let summary = build_ablation_summary(self.rtt_ms, M_CUM_V5, c, g_drift, portfolios);
        let tr_snaps = collect_treasury_snaps(&self.arms);
        if let Some(v) = self.vaults.take() {
            v.finish(&summary, self.last_recv_ns, &tr_snaps)?;
        }
        Ok(summary)
    }
}
