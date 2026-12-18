use serde::{Deserialize, Serialize};

pub use crate::domain::cycle_flush_types::*;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CycleFlushState {
    pub variant: CycleFlushVariant,
    pub phase: CyclePhase,
    pub cycle_start_ts_ns: Option<i64>,
    pub last_eval_ts_ns: Option<i64>,
    pub cycle_op_gain_e8: i128,
    pub liq_debt_e8: i128,
    pub cumulative_debt_paid_e8: i128,
    pub cycles_completed: u64,
    pub limbo_ns: i128,
}

impl CycleFlushState {
    /// Initializes a fresh cycle-flush state machine in `Locked24h`.
    #[must_use]
    pub const fn new(variant: CycleFlushVariant) -> Self {
        Self {
            variant,
            phase: CyclePhase::Locked24h,
            cycle_start_ts_ns: None,
            last_eval_ts_ns: None,
            cycle_op_gain_e8: 0,
            liq_debt_e8: 0,
            cumulative_debt_paid_e8: 0,
            cycles_completed: 0,
            limbo_ns: 0,
        }
    }

    /// Lazily anchors `cycle_start_ts_ns` and `last_eval_ts_ns` on first event timestamp.
    pub fn ensure_started(&mut self, ts_ns: i64) {
        if self.cycle_start_ts_ns.is_none() {
            self.cycle_start_ts_ns = Some(ts_ns);
        }
        if self.last_eval_ts_ns.is_none() {
            self.last_eval_ts_ns = Some(ts_ns);
        }
    }

    /// Returns active threshold `theta` in bps for `elapsed_ns`, or `None` while locked.
    #[must_use]
    pub const fn active_theta_bps(&self, elapsed_ns: i64) -> Option<i64> {
        match self.variant {
            CycleFlushVariant::V1 => theta_v1_bps(elapsed_ns),
            CycleFlushVariant::V2 => theta_v2_bps(elapsed_ns),
        }
    }

    /// Accumulates operational realized gain/loss for the active cycle.
    pub fn on_operational_delta(&mut self, delta_e8: i128) {
        self.cycle_op_gain_e8 = self.cycle_op_gain_e8.saturating_add(delta_e8);
    }

    /// Records an isolated liquidation loss into persistent cycle debt.
    pub fn on_liquidation_loss(&mut self, net_delta_e8: i128) {
        self.liq_debt_e8 = self
            .liq_debt_e8
            .saturating_add(net_delta_e8.saturating_neg().max(0));
    }

    /// Evaluates cycle phase transitions (`Locked24h -> Watching`) and taker flush triggers.
    pub fn evaluate(
        &mut self,
        ts_ns: i64,
        w_op_e8: i128,
        total_reds: usize,
        mature_reds_count: usize,
        l_mat_e8: i128,
        flush_in_progress: bool,
    ) -> CycleEvalAction {
        self.ensure_started(ts_ns);
        let prev_eval = self.last_eval_ts_ns;
        let start_ts = self.cycle_start_ts_ns.unwrap_or(ts_ns);
        let elapsed_ns = ts_ns.saturating_sub(start_ts).max(0);
        if !flush_in_progress {
            self.accumulate_limbo(start_ts, prev_eval, ts_ns, l_mat_e8);
        }
        self.last_eval_ts_ns = Some(prev_eval.map_or(ts_ns, |pe| ts_ns.max(pe)));
        if flush_in_progress {
            return CycleEvalAction::None;
        }
        if elapsed_ns < LOCKED_24H_NS {
            self.phase = CyclePhase::Locked24h;
            return CycleEvalAction::None;
        }
        self.phase = CyclePhase::Watching;
        if total_reds > 0 && mature_reds_count == 0 {
            return CycleEvalAction::None;
        }
        if let Some(tb) = self.active_theta_bps(elapsed_ns) {
            if self.cycle_op_gain_e8 >= g_min_e8(self.variant, w_op_e8)
                && ratio_within_theta_bps(l_mat_e8, self.cycle_op_gain_e8, tb)
            {
                return CycleEvalAction::StartTakerExec;
            }
        }
        CycleEvalAction::None
    }

    /// Settles cycle cashflows with optional operational cap, updates debt ledgers, and advances cycle.
    pub fn settle_and_complete_capped(
        &mut self,
        ts_ns: i64,
        w0_e8: i128,
        op_after_flush_e8: i128,
        flush_realized_net_e8: i128,
        w_cap_e8: Option<i128>,
    ) -> CycleSettlement {
        let cset = compute_cycle_settlement_capped(
            w0_e8,
            op_after_flush_e8,
            self.cycle_op_gain_e8,
            flush_realized_net_e8,
            self.liq_debt_e8,
            w_cap_e8,
        );
        self.liq_debt_e8 = cset.liq_debt_after_e8;
        self.cumulative_debt_paid_e8 = self
            .cumulative_debt_paid_e8
            .saturating_add(cset.debt_paid_e8);
        self.complete_cycle(ts_ns);
        cset
    }

    /// Settles cycle cashflows, updates debt ledgers, and advances into the next cycle.
    pub fn settle_and_complete(
        &mut self,
        ts_ns: i64,
        w0_e8: i128,
        op_after_flush_e8: i128,
        flush_realized_net_e8: i128,
    ) -> CycleSettlement {
        self.settle_and_complete_capped(
            ts_ns,
            w0_e8,
            op_after_flush_e8,
            flush_realized_net_e8,
            None,
        )
    }

    /// Resets per-cycle state on completion, increments `cycles_completed`, preserves `limbo_ns` and debt.
    pub fn complete_cycle(&mut self, ts_ns: i64) {
        self.cycle_start_ts_ns = Some(ts_ns);
        self.last_eval_ts_ns = Some(ts_ns);
        self.phase = CyclePhase::Locked24h;
        self.cycle_op_gain_e8 = 0;
        self.cycles_completed = self.cycles_completed.saturating_add(1);
    }

    /// Builds a read-only cycle-flush telemetry snapshot with optional operational cap.
    #[must_use]
    pub fn telemetry_with_cap(
        &self,
        ts_ns: i64,
        (w_op_e8, vault_locked_e8, w_cap_e8): (i128, i128, Option<i128>),
        (mature_reds, babies_spared, l_mat_e8): (usize, usize, i128),
    ) -> CycleFlushTelemetry {
        let cycle_start_ts_ns = self.cycle_start_ts_ns.unwrap_or(ts_ns);
        let elapsed_ns = ts_ns.saturating_sub(cycle_start_ts_ns).max(0);
        let theta_bps = self.active_theta_bps(elapsed_ns);
        CycleFlushTelemetry {
            variant: self.variant,
            cycle_state: self.phase.as_str().to_owned(),
            cycle_start_ts_ns,
            cycle_elapsed_secs: (elapsed_ns as f64) / (NS_PER_SEC as f64),
            cycle_elapsed_h: (elapsed_ns as f64) / (NS_PER_HOUR as f64),
            cycle_op_gain_e8: self.cycle_op_gain_e8,
            liq_debt_e8: self.liq_debt_e8,
            debt_paid_e8: self.cumulative_debt_paid_e8,
            g_min_e8: g_min_e8(self.variant, w_op_e8),
            red_positions_count: mature_reds,
            babies_spared,
            red_close_cost_e8: l_mat_e8,
            ratio_bps: ratio_bps_ceil(l_mat_e8, self.cycle_op_gain_e8),
            ratio_pct: ratio_pct_f64(l_mat_e8, self.cycle_op_gain_e8),
            theta_bps,
            theta_pct: theta_bps.map_or(0.0, |tb| (tb as f64) / 100.0),
            cycles_completed: self.cycles_completed,
            limbo_secs: (self.limbo_ns as f64) / (NS_PER_SEC as f64),
            limbo_hours: (self.limbo_ns as f64) / (NS_PER_HOUR as f64),
            vault_locked_e8,
            w_op_e8,
            w_cap_e8,
        }
    }

    /// Builds a read-only cycle-flush telemetry snapshot for the supplied cycle metrics.
    #[must_use]
    pub fn telemetry(
        &self,
        ts_ns: i64,
        w_op_e8: i128,
        vault_locked_e8: i128,
        mature_reds: usize,
        babies_spared: usize,
        l_mat_e8: i128,
    ) -> CycleFlushTelemetry {
        self.telemetry_with_cap(
            ts_ns,
            (w_op_e8, vault_locked_e8, None),
            (mature_reds, babies_spared, l_mat_e8),
        )
    }

    fn accumulate_limbo(&mut self, start_ts: i64, prev: Option<i64>, ts_ns: i64, l_mat_e8: i128) {
        if l_mat_e8 <= 0 || ratio_within_theta_bps(l_mat_e8, self.cycle_op_gain_e8, THETA_CAP_BPS) {
            return;
        }
        let cap_ts = match self.variant {
            CycleFlushVariant::V1 => start_ts.saturating_add(56 * NS_PER_HOUR),
            CycleFlushVariant::V2 => start_ts.saturating_add(49 * NS_PER_HOUR),
        };
        if let Some(pe) = prev {
            if ts_ns >= cap_ts {
                let dt = ts_ns.saturating_sub(pe.max(cap_ts)).max(0);
                self.limbo_ns = self.limbo_ns.saturating_add(i128::from(dt));
            }
        }
    }
}
