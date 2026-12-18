use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};

pub use crate::application::ablation_forensics::SymbolArmBreakdown;
use crate::application::{
    ablation_forensics::SpecRegistry, ablation_hooks::ClosedTradeBundle,
    ablation_io::write_json_pretty_atomic, ablation_market_1m::OpenSnap15mRecord,
    ablation_metrics::*, ablation_policy::*, ablation_telemetry::*,
    ablation_vault::AblationVaultHub, ablation_vault_types::*,
};
use crate::domain::arms::{
    universes::{build_mask_for_list, EXTRA_6},
    ArmPolicy,
};
use crate::domain::cycle_flush::CycleFlushTelemetry;
use crate::domain::error::DomainError;
use crate::domain::signals::{ablation_signals::SignalEngine, ablation_types::*};
use crate::domain::treasury::TreasurySnapshot;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TierFillRatioCurve {
    pub tier: CapitalTier,
    pub trades: u64,
    pub mean_fill_ratio: f64,
    pub p10_fill_ratio: f64,
    pub p50_fill_ratio: f64,
    pub p90_fill_ratio: f64,
    pub stub_fills_lt_15pct: u64,
    pub full_fills_ge_99pct: u64,
}

impl TierFillRatioCurve {
    pub fn from_acc(tier: CapitalTier, a: &FillRatioAccum) -> Self {
        Self {
            tier,
            trades: a.trades,
            mean_fill_ratio: a.mean(),
            p10_fill_ratio: a.quantiles.quantile(0.10),
            p50_fill_ratio: a.quantiles.quantile(0.50),
            p90_fill_ratio: a.quantiles.quantile(0.90),
            stub_fills_lt_15pct: a.stub_fills_lt_15pct,
            full_fills_ge_99pct: a.full_fills_ge_99pct,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaultTreasuryTierSummary {
    pub tier: CapitalTier,
    pub sinking_fund_e8: i128,
    pub vault_pending_e8: i128,
    pub vault_locked_e8: i128,
    pub compound_e8: i128,
    pub deficit_e8: i128,
    pub effective_clip_e8: i128,
    pub treasury_phase: String,
    pub sweeps_count: u64,
    pub prunes_anti_stub: u64,
    pub prunes_breakeven_decay: u64,
    pub prunes_emergency: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_flush: Option<CycleFlushTelemetry>,
}

impl VaultTreasuryTierSummary {
    pub fn from_snap(
        s: &ArmMetricsSnapshot,
        tr: Option<TreasurySnapshot>,
        prunes: [u64; 3],
    ) -> Self {
        let t = tr.as_ref();
        let (vl, comp, clip, phase, sweeps) =
            extract_tier_vault_fields(s.tier, t, s.cycle_flush.as_ref());
        Self {
            tier: s.tier,
            sinking_fund_e8: t.map_or(0, |x| x.sinking_fund_e8),
            vault_pending_e8: t.map_or(0, |x| x.vault_pending_e8),
            vault_locked_e8: vl,
            compound_e8: comp,
            deficit_e8: t.map_or(0, |x| x.deficit_e8),
            effective_clip_e8: clip,
            treasury_phase: phase,
            sweeps_count: sweeps,
            prunes_anti_stub: prunes[0],
            prunes_breakeven_decay: prunes[1],
            prunes_emergency: prunes[2],
            cycle_flush: s.cycle_flush.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VaultArmSummary {
    pub run_id: String,
    pub arm: ArmId,
    pub vault_dir: String,
    pub max_abs_drift_e8: i128,
    pub trades_closed: u64,
    pub realized_net_e8: i128,
    pub fees_e8: i128,
    pub funding_e8: i128,
    #[serde(default)]
    pub vol_cap_vetoes: u64,
    #[serde(default)]
    pub storm_shield_vetoes: u64,
    pub tiers: Vec<ArmMetricsSnapshot>,
    #[serde(default)]
    pub treasury_tiers: Vec<VaultTreasuryTierSummary>,
    pub fill_ratio_curve: Vec<TierFillRatioCurve>,
    pub by_symbol: Vec<SymbolArmBreakdown>,
}

pub(crate) fn collect_treasury_snaps(
    arms: &[ArmRuntime],
) -> BTreeMap<(ArmId, CapitalTier), TreasurySnapshot> {
    arms.iter()
        .filter_map(|a| {
            a.ledger
                .treasury_snapshot()
                .map(|s| ((a.ledger.arm, a.ledger.tier), s))
        })
        .collect()
}

pub(crate) fn build_arm_summary(
    meta: (String, ArmId, &'static str),
    sp: &[ArmMetricsSnapshot],
    tier_fills: &BTreeMap<CapitalTier, FillRatioAccum>,
    by_sym: &BTreeMap<String, SymbolTradeAccum>,
    tr_snaps: &BTreeMap<(ArmId, CapitalTier), TreasurySnapshot>,
    tier_prunes: &BTreeMap<CapitalTier, [u64; 3]>,
) -> VaultArmSummary {
    let (run_id, arm, dname, def) = (meta.0, meta.1, meta.2, FillRatioAccum::default());
    let ts: Vec<_> = sp.iter().filter(|p| p.arm == arm).cloned().collect();
    let (fc, get) = (TierFillRatioCurve::from_acc, |t| {
        tier_fills.get(&t).unwrap_or(&def)
    });
    let fill_ratio_curve = if ts.is_empty() {
        tier_fills.iter().map(|(&t, st)| fc(t, st)).collect()
    } else {
        ts.iter().map(|s| fc(s.tier, get(s.tier))).collect()
    };
    let treasury_tiers = ts
        .iter()
        .map(|s| {
            let pr = tier_prunes.get(&s.tier).copied().unwrap_or([0; 3]);
            VaultTreasuryTierSummary::from_snap(s, tr_snaps.get(&(arm, s.tier)).copied(), pr)
        })
        .collect();
    let by_symbol = by_sym
        .iter()
        .map(|(s, a)| SymbolArmBreakdown {
            symbol: s.clone(),
            trades: a.trades,
            wins: a.wins,
            losses: a.losses,
            gross_e8: a.gross_e8,
            fees_e8: a.fees_e8,
            funding_e8: a.funding_e8,
            net_e8: a.net_e8,
            stub_fills: a.stub_fills,
            mean_fill_ratio: a.mean_fill_ratio(),
        })
        .collect();
    VaultArmSummary {
        run_id,
        arm,
        vault_dir: dname.to_string(),
        max_abs_drift_e8: ts.iter().map(|t| t.max_abs_drift_e8).max().unwrap_or(0),
        trades_closed: ts.iter().map(|t| t.trades_closed).sum(),
        realized_net_e8: ts.iter().map(|t| t.realized_net_e8).sum(),
        fees_e8: ts.iter().map(|t| t.fees_e8).sum(),
        funding_e8: ts.iter().map(|t| t.funding_e8).sum(),
        vol_cap_vetoes: ts.iter().map(|t| t.veto_breakdown.vol_cap).sum(),
        storm_shield_vetoes: ts.iter().map(|t| t.veto_breakdown.storm_shield).sum(),
        tiers: ts,
        treasury_tiers,
        fill_ratio_curve,
        by_symbol,
    }
}

pub(crate) fn build_pulse_from_arms(
    arms: &[ArmRuntime],
    books: &BboMap,
    specs: &SpecMap,
    sig_eng: &SignalEngine,
    r_ev: (i64, u64),
) -> Result<AblationPulse, DomainError> {
    let mut snapshots = Vec::with_capacity(arms.len());
    let mut open_positions = Vec::new();
    for a in arms {
        snapshots.push(a.snapshot(books, None)?);
        let env = (books, specs, sig_eng, r_ev.0);
        let op = build_open_positions(&a.ledger, &a.fifo, &a.green_tp, a.policy, env)?;
        open_positions.extend(op);
    }
    Ok(AblationPulse {
        ts_ns: r_ev.0,
        events_processed: r_ev.1,
        snapshots,
        open_positions,
    })
}

pub(crate) fn build_open_snaps_15m(
    arms: &[ArmRuntime],
    policies: &[&'static dyn ArmPolicy],
    books: &BboMap,
    pulse_seq: u64,
    ts_ns: i64,
) -> Result<Vec<OpenSnap15mRecord>, DomainError> {
    let n_tiers = (arms.len() / policies.len().max(1)).max(1);
    let mut out: Vec<_> = policies
        .iter()
        .map(|p| OpenSnap15mRecord {
            pulse_seq,
            ts_ns,
            arm: p.spec().id,
            positions: Vec::new(),
        })
        .collect();
    for (idx, a) in arms.iter().enumerate() {
        let Some(rec) = out.get_mut(idx / n_tiers) else {
            continue;
        };
        let w_op = a.ledger.w_op_e8();
        for p in a.ledger.positions.values() {
            let mtm = a.ledger.position_mtm_e8(p, books)?;
            let tid = a.forensics.open_trade_id(&p.symbol);
            let ctx = (ts_ns, a.forensics.target_notional_e8(&p.symbol), w_op);
            rec.positions
                .push(build_open_snap_pos(a.ledger.tier, tid, p, mtm, ctx));
        }
    }
    Ok(out)
}

pub(crate) fn build_liq_event(
    tid: u64,
    bundle: &ClosedTradeBundle,
    liq_mark_px: Option<i64>,
) -> VaultEventRecord {
    let (r, f) = (&bundle.record, &bundle.forensics);
    let m = InstrumentSpecE8::notional_e8(r.entry_px_e8, r.qty_e8) / LEVERAGE_X;
    let clamp = |v: i128| v.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
    VaultEventRecord::Liquidation {
        ts_ns: f.close_ts_ns,
        arm: r.arm,
        tier: r.tier,
        symbol: r.symbol.clone(),
        side: r.side,
        qty_e8: r.qty_e8,
        entry_px_e8: r.entry_px_e8,
        mark_px_e8: liq_mark_px.unwrap_or(r.exit_px_e8),
        margin_lost_e8: clamp(m),
        net_e8: clamp(r.net_e8),
        trade_id: tid,
    }
}

pub(crate) fn sweep_arm_and_log(
    vaults: Option<&mut AblationVaultHub>,
    arm: &mut ArmRuntime,
    arm_idx: usize,
    books: &BboMap,
    ts_ns: i64,
) -> Result<(), DomainError> {
    if let (Some(sw), Some(v)) = (arm.ledger.try_sweep_vault(books, ts_ns)?, vaults) {
        v.on_vault_sweep(arm_idx, arm.ledger.tier, &sw)?;
    }
    Ok(())
}

pub(crate) use crate::application::ablation_vault_sensors::dispatch_entry_signal;

pub(crate) fn sync_spec_masks(
    ev: &LiveEvent,
    specs: &SpecMap,
    reg: &mut SpecRegistry,
    arms: &mut [ArmRuntime],
    vaults: Option<&mut AblationVaultHub>,
    policies: &[&'static dyn ArmPolicy],
) {
    if let LiveEvent::Spec { symbol, .. } = ev {
        if let Some(sp) = specs.get(symbol) {
            reg.register(sp);
            for a in arms {
                a.active_mask = build_mask_for_list(reg.specs(), a.policy.allowed_symbols());
                a.extra6_mask = build_mask_for_list(reg.specs(), &EXTRA_6);
            }
            if let Some(v) = vaults {
                v.sync_masks(reg.specs(), reg.symbols(), policies);
            }
        }
    }
}

pub(crate) fn write_latest_state(
    root_dir: &Path,
    run_id: String,
    (pulse_seq, ts_ns): (u64, i64),
    (events_processed, global_max_abs_drift_e8): (u64, i128),
    s: &[ArmMetricsSnapshot],
    o: &[OpenPositionView],
) -> Result<(), DomainError> {
    let (snapshots, open_positions) = (s.to_vec(), o.to_vec());
    let st = VaultLatestState {
        run_id,
        pulse_seq,
        ts_ns,
        events_processed,
        global_max_abs_drift_e8,
        snapshots,
        open_positions,
    };
    write_json_pretty_atomic(&root_dir.join("latest_state.json"), &st)
}
