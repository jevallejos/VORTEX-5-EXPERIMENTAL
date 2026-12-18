use serde::{Deserialize, Serialize};

use crate::application::ablation_flight_recorder::FlightBlackboxRecord;
use crate::application::ablation_market_1m::SlotVetoInfo;
use crate::application::ablation_post_close::{HitFirst, PostCloseSlot};
use crate::application::ablation_pruning::{PruneEvent, PruneRule};
use crate::application::ablation_shield_veto::ShieldVetoRecord;
use crate::domain::cycle_flush::{CycleFlushEvent, CycleFlushVariant};
use crate::domain::signals::ablation_types::{ArmId, CapitalTier, EntrySignal, QueueAbortReason};
use crate::domain::treasury::TreasurySweepEvent;
use crate::domain::types::Side;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event_type", rename_all = "snake_case")]
pub enum VaultEventRecord {
    QueueAbort {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: String,
        reason: QueueAbortReason,
        cancelled_orders: u64,
    },
    Liquidation {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: String,
        side: Side,
        qty_e8: i64,
        entry_px_e8: i64,
        mark_px_e8: i64,
        margin_lost_e8: i64,
        net_e8: i64,
        trade_id: u64,
    },
    FundingSettlement {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: String,
        funding_rate: f64,
        mark_price_e8: i64,
        funding_cost_e8: i64,
        cumulative_position_funding_e8: i64,
    },
    MarkoutUpdate {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        trade_id: u64,
        symbol: String,
        side: Side,
        ref_ts_ns: i64,
        ref_px_e8: i64,
        markout_1s_bps: Option<f64>,
        markout_5s_bps: Option<f64>,
        markout_15s_bps: Option<f64>,
        markout_60s_bps: Option<f64>,
        completed: bool,
    },
    PostCloseUpdate {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        trade_id: u64,
        symbol: String,
        side: Side,
        ref_ts_ns: i64,
        ref_px_e8: i64,
        post_mfe_bps: f64,
        post_mae_bps: f64,
        mo_15s_bps: Option<f64>,
        mo_30s_bps: Option<f64>,
        mo_60s_bps: Option<f64>,
        mo_180s_bps: Option<f64>,
        mo_300s_bps: Option<f64>,
        hit_maker_p8: Option<HitFirst>,
        hit_p8_ts_ms: Option<u64>,
        hit_corr_m5_p15: Option<HitFirst>,
        hit_corr_m8_p15: Option<HitFirst>,
        completed: bool,
    },
    FeederStatus {
        ts_ns: i64,
        arm: ArmId,
        status: String,
        detail: String,
        #[serde(default)]
        engine_rss_kib: u64,
        #[serde(default)]
        feeder_rss_kib: u64,
    },
    VaultSweep {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        amount_e8: i128,
        op_wallet_after_e8: i128,
        vault_pending_after_e8: i128,
        vault_locked_after_e8: i128,
        phase_after: String,
    },
    PruneAction {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: String,
        side: Side,
        rule: PruneRule,
        action: String,
        cost_e8: i128,
        fill_ratio: f64,
        age_secs: f64,
        mae_bps: f64,
        dist_liq_pct: f64,
        sinking_fund_e8: i128,
    },
    CycleFlush {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        variant: CycleFlushVariant,
        cycle_num: u64,
        cycle_elapsed_secs: f64,
        g_cycle_e8: i128,
        #[serde(default)]
        cycle_op_gain_e8: i128,
        actual_red_cost_e8: i128,
        net_post_e8: i128,
        #[serde(default)]
        liq_debt_e8: i128,
        #[serde(default)]
        debt_paid_e8: i128,
        vault_transfer_e8: i128,
        capital_retained_e8: i128,
        op_wallet_after_e8: i128,
        vault_locked_after_e8: i128,
        reds_closed: usize,
        #[serde(default)]
        babies_spared: usize,
        taker_fills: u64,
        theta_pct: f64,
        ratio_pct: f64,
        drift_e8: i128,
    },
    SlotVetoSignal {
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: String,
        side: Side,
        veto_kind: String,
        mid_e8: i64,
        sigma_60s_bps: f64,
        score_3f: f64,
        open_slots: usize,
        open_same_side: usize,
    },
    #[serde(rename = "flight_blackbox_60s")]
    FlightBlackbox60s(FlightBlackboxRecord),
    #[serde(rename = "shield_veto_signal")]
    ShieldVetoSignal(ShieldVetoRecord),
}

impl VaultEventRecord {
    pub(crate) fn from_post_close(
        arm: ArmId,
        symbol: String,
        ts_ns: i64,
        s: &PostCloseSlot,
        completed: bool,
    ) -> Self {
        Self::PostCloseUpdate {
            ts_ns,
            arm,
            tier: CapitalTier::from_usd(u64::from(s.tier_usd)),
            trade_id: s.trade_id,
            symbol,
            side: s.side(),
            ref_ts_ns: s.close_ts_ns,
            ref_px_e8: s.ref_px_e8,
            post_mfe_bps: s.post_mfe_bps,
            post_mae_bps: s.post_mae_bps,
            mo_15s_bps: s.mo_opt(0),
            mo_30s_bps: s.mo_opt(1),
            mo_60s_bps: s.mo_opt(2),
            mo_180s_bps: s.mo_opt(3),
            mo_300s_bps: s.mo_opt(4),
            hit_maker_p8: s.hit_opt(0),
            hit_p8_ts_ms: s.p8_ts_ms_opt(),
            hit_corr_m5_p15: s.hit_opt(2),
            hit_corr_m8_p15: s.hit_opt(4),
            completed,
        }
    }
    #[must_use]
    pub fn queue_abort(
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: &str,
        reason: QueueAbortReason,
        cancelled_orders: u64,
    ) -> Self {
        Self::QueueAbort {
            ts_ns,
            arm,
            tier,
            symbol: symbol.to_owned(),
            reason,
            cancelled_orders,
        }
    }
    #[must_use]
    pub fn funding(
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        symbol: &str,
        settlement: (f64, i64, i128, i128),
    ) -> Self {
        let clamp = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        Self::FundingSettlement {
            ts_ns,
            arm,
            tier,
            symbol: symbol.to_owned(),
            funding_rate: [0.0, settlement.0][usize::from(settlement.0.is_finite())],
            mark_price_e8: settlement.1,
            funding_cost_e8: clamp(settlement.2),
            cumulative_position_funding_e8: clamp(settlement.3),
        }
    }
    #[must_use]
    pub fn feeder(ts_ns: i64, arm: ArmId, status: &str, detail: &str) -> Self {
        Self::feeder_rss(ts_ns, arm, status, detail, 0, 0)
    }
    #[must_use]
    pub fn feeder_rss(
        ts_ns: i64,
        arm: ArmId,
        status: &str,
        detail: &str,
        engine_rss_kib: u64,
        feeder_rss_kib: u64,
    ) -> Self {
        Self::FeederStatus {
            ts_ns,
            arm,
            status: status.to_owned(),
            detail: detail.to_owned(),
            engine_rss_kib,
            feeder_rss_kib,
        }
    }
    pub fn from_sweep(arm: ArmId, tier: CapitalTier, ev: &TreasurySweepEvent) -> Self {
        Self::VaultSweep {
            ts_ns: ev.ts_ns,
            arm,
            tier,
            amount_e8: ev.amount_e8,
            op_wallet_after_e8: ev.op_wallet_after_e8,
            vault_pending_after_e8: ev.vault_pending_after_e8,
            vault_locked_after_e8: ev.vault_locked_after_e8,
            phase_after: ev.phase_after.as_str().to_string(),
        }
    }
    pub fn from_prune(arm: ArmId, tier: CapitalTier, ev: &PruneEvent) -> Self {
        Self::PruneAction {
            ts_ns: ev.ts_ns,
            arm,
            tier,
            symbol: ev.symbol.clone(),
            side: ev.side,
            rule: ev.rule,
            action: ev.action.to_string(),
            cost_e8: ev.cost_e8,
            fill_ratio: ev.fill_ratio,
            age_secs: ev.age_secs,
            mae_bps: ev.mae_bps,
            dist_liq_pct: ev.dist_liq_pct,
            sinking_fund_e8: ev.sinking_fund_e8,
        }
    }
    pub fn from_cycle_flush(arm: ArmId, tier: CapitalTier, ev: &CycleFlushEvent) -> Self {
        Self::CycleFlush {
            ts_ns: ev.ts_ns,
            arm,
            tier,
            variant: ev.variant,
            cycle_num: ev.cycle_num,
            cycle_elapsed_secs: ev.cycle_elapsed_secs,
            g_cycle_e8: ev.g_cycle_e8,
            cycle_op_gain_e8: ev.cycle_op_gain_e8,
            actual_red_cost_e8: ev.actual_red_cost_e8,
            net_post_e8: ev.net_post_e8,
            liq_debt_e8: ev.liq_debt_e8,
            debt_paid_e8: ev.debt_paid_e8,
            vault_transfer_e8: ev.vault_transfer_e8,
            capital_retained_e8: ev.capital_retained_e8,
            op_wallet_after_e8: ev.op_wallet_after_e8,
            vault_locked_after_e8: ev.vault_locked_after_e8,
            reds_closed: ev.reds_closed,
            babies_spared: ev.babies_spared,
            taker_fills: ev.taker_fills,
            theta_pct: ev.theta_pct,
            ratio_pct: ev.ratio_pct,
            drift_e8: ev.drift_e8,
        }
    }
    #[must_use]
    pub fn slot_veto(
        ts_ns: i64,
        arm: ArmId,
        tier: CapitalTier,
        sig: &EntrySignal,
        info: SlotVetoInfo,
    ) -> Self {
        Self::SlotVetoSignal {
            ts_ns,
            arm,
            tier,
            symbol: sig.symbol.clone(),
            side: sig.side,
            veto_kind: info.veto_kind.to_string(),
            mid_e8: info.mid_e8,
            sigma_60s_bps: info.sigma_60s_bps,
            score_3f: info.score_3f,
            open_slots: info.open_slots,
            open_same_side: info.open_same_side,
        }
    }
}
