use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::application::ablation_flight_recorder::{FlightSample1s, FLIGHT_RING_SECS};
use vortex_alfa::application::ablation_ledger::PortfolioLedger;
use vortex_alfa::application::ablation_runner::{
    AblationRunner, AblationSummary, ClosedTradeRecord,
};
use vortex_alfa::application::ablation_vault_types::VaultSummaryAll;
use vortex_alfa::application::v5_s01_guards::{
    compute_side_upnl_e8, eval_cpe_combo_1hz, DirDrift6hTracker, HeatHalfclipState,
};
use vortex_alfa::domain::arms::universes::{EXTRA_6, ORACLE_SYMBOL, STANDARD_12, UNIVERSE_18};
use vortex_alfa::domain::arms::v5_s01_variants::{
    EXP_00_CTRL_POLICY, EXP_01_SAME_SIDE_SLOTS, EXP_01_SLOTS_12_POLICY, EXP_01_TOTAL_SLOTS,
    EXP_02_E6_CAP4_POLICY, EXP_02_EXTRA6_CAP, EXP_03_FIFOCAP_1K_POLICY, EXP_03_FIFO_CAP_E8,
    EXP_04_CPE_1HZ_POLICY, EXP_05_DIR_DRIFT_POLICY, EXP_06_HEAT_HALFCLIP_POLICY,
};
use vortex_alfa::domain::arms::{active_arm_registry, policy_for, ArmPolicy};
use vortex_alfa::domain::cycle_flush::{
    compute_cycle_settlement_capped, CycleFlushState, CycleFlushVariant,
};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, InstrumentSpecE8, LiveEvent, VetoLayer, CLIP_DEN,
    CLIP_NUM,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type TestResult = Result<(), Box<dyn Error>>;
const SEC_NS: i64 = 1_000_000_000;
const MIN_NS: i64 = 60 * SEC_NS;
const BASE_TS: i64 = 1_760_000_000 * SEC_NS;
const PX0: i64 = 100 * E8;
const E8: i64 = SCALE_E8 as i64;
const SPREAD_E8: i64 = 2_000_000;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vortex_v5_arms_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn spec_ev(sym: &str, ts: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        tick_size_e8: 1_000_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * E8,
        funding_interval_mins: 480,
    }
}

fn book_ev(sym: &str, ts: i64, bid: i64, bq: i64, aq: i64) -> LiveEvent {
    let ask = bid + SPREAD_E8;
    let mut bids = Vec::with_capacity(5);
    let mut asks = Vec::with_capacity(5);
    for lvl in 0..5i64 {
        bids.push([bid - lvl * 1_000_000, bq]);
        asks.push([ask + lvl * 1_000_000, aq]);
    }
    let bid_l5_e8 = bids.iter().fold(0i128, |a, [p, q]| {
        a + i128::from(*p) * i128::from(*q) / SCALE_E8
    });
    let ask_l5_e8 = asks.iter().fold(0i128, |a, [p, q]| {
        a + i128::from(*p) * i128::from(*q) / SCALE_E8
    });
    LiveEvent::BookL2 {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        bids,
        asks,
        bid_l5_e8,
        ask_l5_e8,
    }
}

fn trade_ev(sym: &str, ts: i64, side: Side, price_e8: i64, qty_e8: i64) -> LiveEvent {
    LiveEvent::Trade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        side,
        price_e8,
        qty_e8,
    }
}

fn obbo_ev(sym: &str, ts: i64, bid_e8: i64) -> LiveEvent {
    LiveEvent::OracleBbo {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        bid_e8,
        ask_e8: bid_e8 + SPREAD_E8,
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
    }
}

fn otrade_ev(sym: &str, ts: i64, side: Side, qty_e8: i64) -> LiveEvent {
    LiveEvent::OracleTrade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        side,
        price_e8: PX0,
        qty_e8,
    }
}

fn sig(side: Side, score_abs: f64, sigma: f64) -> EntrySignal {
    let s = side.sign_f64();
    EntrySignal {
        symbol: "SOLUSDT".to_owned(),
        side,
        score_3f: s * score_abs,
        ofi_l1: s * 0.85,
        tfi_5s: s * 0.85,
        l2_geom: s * 0.85,
        u_bps: s * 4.0,
        binance_tfi_5s: s * 0.50,
        eta_t: 0.15,
        deta_dt: 0.0,
        r_signed: s * 1.0,
        spread_bps: 2.0,
        sigma_60s_bps: sigma,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: PX0,
        ask_e8: PX0 + SPREAD_E8,
        bid_qty_e8: 2 * E8,
        ask_qty_e8: 2 * E8,
    }
}

fn init_runner_universe(r: &mut AblationRunner, ts: &mut i64) -> TestResult {
    r.process_event(&spec_ev(ORACLE_SYMBOL, *ts))?;
    for sym in UNIVERSE_18 {
        r.process_event(&spec_ev(sym, *ts))?;
    }
    *ts += SEC_NS;
    r.process_event(&obbo_ev(ORACLE_SYMBOL, *ts, PX0))?;
    r.process_event(&book_ev(ORACLE_SYMBOL, *ts, PX0, 5 * E8, 5 * E8))?;
    r.process_event(&otrade_ev(ORACLE_SYMBOL, *ts, Side::Long, E8))?;
    r.process_event(&otrade_ev(ORACLE_SYMBOL, *ts, Side::Short, E8))?;
    Ok(())
}

fn drive_open_fill(
    r: &mut AblationRunner,
    sym: &str,
    side: Side,
    base_px: i64,
    ts: &mut i64,
) -> TestResult {
    let shift = if side == Side::Long {
        6_000_000
    } else {
        -6_000_000
    };
    let (bq, aq) = if side == Side::Long {
        (8 * E8, 100_000)
    } else {
        (100_000, 8 * E8)
    };
    let pre_px = base_px
        + if side == Side::Long {
            -4_000_000
        } else {
            4_000_000
        };
    r.process_event(&book_ev(sym, *ts, base_px, 100_000, 100_000))?;
    *ts += 2 * SEC_NS;
    r.process_event(&book_ev(sym, *ts, pre_px, 100_000, 100_000))?;
    *ts += 2 * SEC_NS;
    r.process_event(&obbo_ev(sym, *ts, base_px + shift))?;
    r.process_event(&otrade_ev(sym, *ts, side, 20 * E8))?;
    r.process_event(&book_ev(sym, *ts, base_px, bq, aq))?;
    r.process_event(&trade_ev(sym, *ts, side, base_px, 20 * E8))?;
    *ts += 20_000_000;
    let fill_side = if side == Side::Long {
        Side::Short
    } else {
        Side::Long
    };
    let fill_px = if side == Side::Long {
        base_px
    } else {
        base_px + SPREAD_E8
    };
    r.process_event(&trade_ev(sym, *ts, fill_side, fill_px, 200 * E8))?;
    Ok(())
}

fn snap_for(
    s: &AblationSummary,
    arm: ArmId,
    tier: CapitalTier,
) -> Option<&vortex_alfa::domain::signals::ablation_types::ArmMetricsSnapshot> {
    s.portfolios.iter().find(|p| p.arm == arm && p.tier == tier)
}

#[test]
fn test_exp_00_ctrl_f3_parity() -> TestResult {
    let reg = active_arm_registry();
    assert_eq!(reg.len(), 7);
    let expected = [
        ArmId::Exp00Ctrl,
        ArmId::Exp01Slots12,
        ArmId::Exp02E6Cap4,
        ArmId::Exp03Fifocap1k,
        ArmId::Exp04Cpe1hz,
        ArmId::Exp05DirDrift,
        ArmId::Exp06HeatHalfclip,
    ];
    for (p, id) in reg.iter().zip(expected) {
        assert_eq!(p.spec().id, id);
        assert_eq!(p.vault_dir_name(), id.as_str());
        assert_eq!(policy_for(id).spec().id, id);
    }
    let p: &dyn ArmPolicy = &EXP_00_CTRL_POLICY;
    assert_eq!(p.allowed_symbols().len(), 18);
    assert_eq!(p.allowed_symbols(), &UNIVERSE_18[..]);
    assert!(!p.allowed_symbols().contains(&ORACLE_SYMBOL));
    assert_eq!(p.cycle_flush_variant(), Some(CycleFlushVariant::V1));
    assert!(!p.uses_treasury_option_a_plus());
    assert!(p.uses_surgical_pruning_v13());
    assert_eq!(p.stub_hyper_cap_wop_scaled(), Some(120_000));
    assert_eq!(p.max_entry_sigma_60s_bps(), Some(120.0));
    assert!(p.uses_storm_shield_a24());
    assert_eq!(p.max_total_slots(), 10);
    assert_eq!(p.max_same_side_slots(), 5);
    assert_eq!(p.max_extra6_slots(), None);
    assert_eq!(p.fifo_cap_e8(), None);
    assert!(!p.uses_cpe_combo_1hz() && !p.uses_dir_drift_6h() && !p.uses_heat_halfclip());
    assert!(p
        .check_entry(&sig(Side::Long, 0.85, 25.0), 4, 5, false)
        .is_ok());
    assert!(
        matches!(p.check_entry(&sig(Side::Long, 0.85, 25.0), 5, 5, false), Err(v) if v.layer == VetoLayer::SlotCap)
    );
    assert!(
        matches!(p.check_entry(&sig(Side::Long, 0.85, 25.0), 4, 0, false), Err(v) if v.layer == VetoLayer::SlotCap)
    );
    Ok(())
}

#[test]
fn test_exp_01_slots_12_and_imbalance_guard() -> TestResult {
    let p: &dyn ArmPolicy = &EXP_01_SLOTS_12_POLICY;
    assert_eq!(p.max_total_slots(), EXP_01_TOTAL_SLOTS);
    assert_eq!(p.max_same_side_slots(), EXP_01_SAME_SIDE_SLOTS);
    assert!(
        matches!(p.check_entry(&sig(Side::Long, 0.90, 25.0), 4, 0, false), Err(v) if v.layer == VetoLayer::SlotCap)
    );
    assert!(p
        .check_entry(&sig(Side::Long, 0.90, 25.0), 5, 2, false)
        .is_ok());
    assert!(
        matches!(p.check_entry(&sig(Side::Long, 0.90, 25.0), 6, 2, false), Err(v) if v.layer == VetoLayer::SlotCap)
    );
    assert!(
        matches!(p.check_entry(&sig(Side::Short, 0.90, 25.0), 6, 6, false), Err(v) if v.layer == VetoLayer::SlotCap)
    );

    let mut runner = AblationRunner::with_tiers(0.0, 600, &[CapitalTier::tier2000()]);
    let mut ts = BASE_TS;
    init_runner_universe(&mut runner, &mut ts)?;
    for (idx, sym) in UNIVERSE_18.iter().enumerate().take(13) {
        let side = if idx % 2 == 0 {
            Side::Long
        } else {
            Side::Short
        };
        drive_open_fill(&mut runner, sym, side, PX0, &mut ts)?;
    }
    let s = runner.finish(0)?;
    let ctrl = snap_for(&s, ArmId::Exp00Ctrl, CapitalTier::tier2000()).ok_or("missing ctrl")?;
    let exp1 = snap_for(&s, ArmId::Exp01Slots12, CapitalTier::tier2000()).ok_or("missing exp1")?;
    assert_eq!(ctrl.trades_closed, 10);
    assert_eq!(exp1.trades_closed, 12);
    assert!(exp1.veto_breakdown.slot_cap >= 1);
    Ok(())
}

#[test]
fn test_exp_02_e6_cap4_drain_only_and_std12_allowed() -> TestResult {
    assert_eq!(
        EXP_02_E6_CAP4_POLICY.max_extra6_slots(),
        Some(EXP_02_EXTRA6_CAP)
    );
    let mut runner = AblationRunner::with_tiers(0.0, 600, &[CapitalTier::tier2000()]);
    let mut ts = BASE_TS;
    init_runner_universe(&mut runner, &mut ts)?;
    for (idx, sym) in EXTRA_6.iter().take(5).enumerate() {
        let side = if idx % 2 == 0 {
            Side::Long
        } else {
            Side::Short
        };
        drive_open_fill(&mut runner, sym, side, PX0, &mut ts)?;
    }
    for (idx, sym) in STANDARD_12.iter().take(6).enumerate() {
        let side = if idx % 2 == 0 {
            Side::Short
        } else {
            Side::Long
        };
        drive_open_fill(&mut runner, sym, side, PX0, &mut ts)?;
    }
    let mut closed = Vec::<ClosedTradeRecord>::new();
    let s = runner.finish_with(0, &mut |r| {
        if r.arm == ArmId::Exp02E6Cap4 {
            closed.push(r.clone());
        }
        Ok(())
    })?;
    let exp2 = snap_for(&s, ArmId::Exp02E6Cap4, CapitalTier::tier2000()).ok_or("missing exp2")?;
    let e6_cnt = closed
        .iter()
        .filter(|r| EXTRA_6.contains(&r.symbol.as_str()))
        .count();
    let std_cnt = closed
        .iter()
        .filter(|r| STANDARD_12.contains(&r.symbol.as_str()))
        .count();
    assert_eq!(e6_cnt, 4);
    assert_eq!(std_cnt, 6);
    assert_eq!(exp2.trades_closed, 10);
    assert!(exp2.veto_breakdown.slot_cap >= 1);
    Ok(())
}

#[test]
fn test_exp_03_fifocap_1k_clip_cap_and_100pct_surplus_sweep() -> TestResult {
    assert_eq!(
        EXP_03_FIFOCAP_1K_POLICY.fifo_cap_e8(),
        Some(EXP_03_FIFO_CAP_E8)
    );
    let cap_clip = EXP_03_FIFO_CAP_E8 * CLIP_NUM / CLIP_DEN;
    assert_eq!(cap_clip, 32_812_500_000);
    for (tier, factor) in [(CapitalTier::tier100(), 1i128), (CapitalTier::tier200(), 2)] {
        let mut l = PortfolioLedger::new(ArmId::Exp03Fifocap1k, tier);
        l.set_fifo_cap_e8(Some(EXP_03_FIFO_CAP_E8));
        assert_eq!(l.effective_clip_e8(), tier.target_clip_e8());
        assert_eq!(
            l.effective_clip_e8(),
            100 * SCALE_E8 * factor * CLIP_NUM / CLIP_DEN
        );
    }
    let mut l2k = PortfolioLedger::new(ArmId::Exp03Fifocap1k, CapitalTier::tier2000());
    l2k.set_fifo_cap_e8(Some(EXP_03_FIFO_CAP_E8));
    assert_eq!(l2k.effective_clip_e8(), cap_clip);

    let mut l1k = PortfolioLedger::new(ArmId::Exp03Fifocap1k, CapitalTier::tier1000());
    l1k.set_fifo_cap_e8(Some(EXP_03_FIFO_CAP_E8));
    let gain = 300 * SCALE_E8;
    let w_op_after = l1k.initial_wallet_e8 + gain;
    l1k.wallet_e8 = w_op_after;
    l1k.cumulative_gross_pnl_e8 = gain;
    let mut cf = CycleFlushState::new(CycleFlushVariant::V1);
    cf.on_operational_delta(gain);
    let settle = cf.settle_and_complete_capped(
        BASE_TS,
        l1k.initial_wallet_e8,
        w_op_after,
        0,
        Some(EXP_03_FIFO_CAP_E8),
    );
    assert_eq!(settle.vault_transfer_e8, gain);
    assert_eq!(settle.capital_retained_e8, 0);
    l1k.apply_cycle_vault_transfer(settle.vault_transfer_e8)?;
    assert_eq!(l1k.wallet_e8, 1_000 * SCALE_E8);
    assert_eq!(l1k.vault_locked_e8(), gain);
    assert_eq!(l1k.effective_clip_e8(), cap_clip);
    assert_eq!(l1k.drift_e8()?, 0);

    let mut l2k_cyc = PortfolioLedger::new(ArmId::Exp03Fifocap1k, CapitalTier::tier2000());
    l2k_cyc.set_fifo_cap_e8(Some(EXP_03_FIFO_CAP_E8));
    let op2 = l2k_cyc.initial_wallet_e8 + gain;
    let c2 = compute_cycle_settlement_capped(
        l2k_cyc.initial_wallet_e8,
        op2,
        gain,
        0,
        0,
        Some(EXP_03_FIFO_CAP_E8),
    );
    assert_eq!(c2.vault_transfer_e8, gain);
    l2k_cyc.wallet_e8 = op2;
    l2k_cyc.cumulative_gross_pnl_e8 = gain;
    l2k_cyc.apply_cycle_vault_transfer(c2.vault_transfer_e8)?;
    assert_eq!(l2k_cyc.wallet_e8, 2_000 * SCALE_E8);
    assert_eq!(l2k_cyc.drift_e8()?, 0);
    Ok(())
}

#[test]
fn test_exp_04_cpe_1hz_causal_guards_multi_tier_and_gc_routing() -> TestResult {
    assert!(EXP_04_CPE_1HZ_POLICY.uses_cpe_combo_1hz());
    let now_sec = 1_760_000_200i64;
    let mk_ring = |n: usize,
                   sec0: i64,
                   bid: i64,
                   ask: i64,
                   bv: i64,
                   sv: i64|
     -> [FlightSample1s; FLIGHT_RING_SECS] {
        let mut r = [FlightSample1s::default(); FLIGHT_RING_SECS];
        for (i, slot) in r.iter_mut().take(n).enumerate() {
            slot.sec_epoch = sec0 + (i as i64);
            slot.bid_l1_e8 = [bid * E8, 100 * E8][usize::from(i == 0)];
            slot.ask_l1_e8 = [ask * E8, 100 * E8][usize::from(i == 0)];
            slot.buy_vol_1s_e8 = bv * E8;
            slot.sell_vol_1s_e8 = sv * E8;
        }
        r
    };
    let short_hit = mk_ring(10, now_sec - 9, 90, 35, 65, 35);
    assert!(eval_cpe_combo_1hz(
        &short_hit,
        Side::Short,
        now_sec * SEC_NS
    ));
    let long_hit = mk_ring(10, now_sec - 9, 35, 90, 35, 65);
    assert!(eval_cpe_combo_1hz(&long_hit, Side::Long, now_sec * SEC_NS));
    let too_few = mk_ring(9, now_sec - 8, 90, 35, 65, 35);
    assert!(!eval_cpe_combo_1hz(&too_few, Side::Short, now_sec * SEC_NS));
    let zero_vol = mk_ring(10, now_sec - 9, 35, 35, 0, 0);
    assert!(!eval_cpe_combo_1hz(
        &zero_vol,
        Side::Short,
        now_sec * SEC_NS
    ));
    let ask_fail = mk_ring(10, now_sec - 9, 90, 36, 90, 10);
    assert!(!eval_cpe_combo_1hz(
        &ask_fail,
        Side::Short,
        now_sec * SEC_NS
    ));
    let mut future_poison = mk_ring(10, now_sec - 9, 90, 90, 10, 90);
    future_poison[11] = FlightSample1s {
        sec_epoch: now_sec + 1,
        bid_l1_e8: 1,
        ask_l1_e8: 1,
        buy_vol_1s_e8: 999 * E8,
        sell_vol_1s_e8: 0,
        ..FlightSample1s::default()
    };
    assert!(!eval_cpe_combo_1hz(
        &future_poison,
        Side::Short,
        now_sec * SEC_NS
    ));

    let mut runner = AblationRunner::new(0.0, 600);
    let mut ts = BASE_TS;
    init_runner_universe(&mut runner, &mut ts)?;
    let sym = UNIVERSE_18[0];
    drive_open_fill(&mut runner, sym, Side::Short, PX0, &mut ts)?;
    let mut cpe_trades = Vec::<ClosedTradeRecord>::new();
    let mild_adverse = PX0 + (PX0 * 900) / 10_000;
    for sec in 0..12 {
        ts += SEC_NS;
        runner.process_event_with(
            &book_ev(
                sym,
                ts,
                mild_adverse,
                50 * E8,
                if sec == 0 { 100 * E8 } else { 10 * E8 },
            ),
            &mut |r| {
                cpe_trades.push(r.clone());
                Ok(())
            },
        )?;
        runner.process_event_with(
            &trade_ev(sym, ts, Side::Long, mild_adverse, 10 * E8),
            &mut |r| {
                cpe_trades.push(r.clone());
                Ok(())
            },
        )?;
    }
    assert_eq!(
        cpe_trades
            .iter()
            .filter(|t| t.arm == ArmId::Exp04Cpe1hz && t.exit_reason == ExitReason::CpeCombo1Hz)
            .count(),
        0
    );
    let severe_adverse = PX0 + (PX0 * 960) / 10_000;
    for _ in 0..3 {
        ts += SEC_NS;
        runner.process_event_with(
            &book_ev(sym, ts, severe_adverse, 50 * E8, 10 * E8),
            &mut |r| {
                cpe_trades.push(r.clone());
                Ok(())
            },
        )?;
        runner.process_event_with(
            &trade_ev(sym, ts, Side::Long, severe_adverse, 10 * E8),
            &mut |r| {
                cpe_trades.push(r.clone());
                Ok(())
            },
        )?;
    }
    let s = runner.finish_with(0, &mut |r| {
        cpe_trades.push(r.clone());
        Ok(())
    })?;
    let cpe_t100 = cpe_trades.iter().any(|t| {
        t.arm == ArmId::Exp04Cpe1hz
            && t.tier == CapitalTier::tier100()
            && t.exit_reason == ExitReason::CpeCombo1Hz
    });
    let cpe_t2k = cpe_trades.iter().any(|t| {
        t.arm == ArmId::Exp04Cpe1hz
            && t.tier == CapitalTier::tier2000()
            && t.exit_reason == ExitReason::CpeCombo1Hz
    });
    assert!(
        cpe_t100 && cpe_t2k,
        "CPE must fire independently across Tier100 and Tier2000"
    );
    assert!(!cpe_trades
        .iter()
        .any(|t| t.arm == ArmId::Exp00Ctrl && t.exit_reason == ExitReason::CpeCombo1Hz));
    assert_eq!(s.global_max_abs_drift_e8, 0);
    let cf_t100 = snap_for(&s, ArmId::Exp04Cpe1hz, CapitalTier::tier100())
        .and_then(|x| x.cycle_flush.as_ref())
        .ok_or("missing exp4 cf")?;
    assert_eq!(cf_t100.liq_debt_e8, 0);
    assert!(cf_t100.cycle_op_gain_e8 < 0);
    Ok(())
}

#[test]
fn test_exp_05_dir_drift_6h_warmup_hysteresis_and_no_lookahead() -> TestResult {
    assert!(EXP_05_DIR_DRIFT_POLICY.uses_dir_drift_6h());
    let mut dd = DirDrift6hTracker::new();
    for m in 1..180i64 {
        dd.push_closed_minute(0, m, 115 * SCALE_E8);
        assert!(!dd.is_side_vetoed(0, Side::Long) && !dd.is_side_vetoed(0, Side::Short));
    }
    dd = DirDrift6hTracker::new();
    for m in 1..=179i64 {
        dd.push_closed_minute(0, m, 100 * SCALE_E8);
    }
    dd.push_closed_minute(0, 180, 106 * SCALE_E8);
    assert!(dd.is_side_vetoed(0, Side::Short) && !dd.is_side_vetoed(0, Side::Long));
    dd.push_closed_minute(0, 181, 10_450_000_000);
    assert!(dd.is_side_vetoed(0, Side::Short));
    dd.push_closed_minute(0, 182, 103 * SCALE_E8);
    assert!(!dd.is_side_vetoed(0, Side::Short));

    for m in 1..=179i64 {
        dd.push_closed_minute(1, m, 100 * SCALE_E8);
    }
    dd.push_closed_minute(1, 180, 94 * SCALE_E8);
    assert!(dd.is_side_vetoed(1, Side::Long) && !dd.is_side_vetoed(1, Side::Short));
    dd.push_closed_minute(1, 181, 9_550_000_000);
    assert!(dd.is_side_vetoed(1, Side::Long));
    dd.push_closed_minute(1, 182, 97 * SCALE_E8);
    assert!(!dd.is_side_vetoed(1, Side::Long));

    for m in 1..=179i64 {
        dd.observe_book(2, BASE_TS + m * MIN_NS, 100 * SCALE_E8);
    }
    dd.observe_book(2, BASE_TS + 180 * MIN_NS, 100 * SCALE_E8);
    dd.observe_book(2, BASE_TS + 180 * MIN_NS + 5 * SEC_NS, 110 * SCALE_E8);
    assert!(
        !dd.is_side_vetoed(2, Side::Short),
        "intra-minute spike must not leak"
    );
    dd.observe_book(2, BASE_TS + 181 * MIN_NS, 100 * SCALE_E8);
    assert!(dd.is_side_vetoed(2, Side::Short));
    Ok(())
}

#[test]
fn test_exp_06_heat_halfclip_hysteresis_and_min_notional() -> TestResult {
    assert!(EXP_06_HEAT_HALFCLIP_POLICY.uses_heat_halfclip());
    let mut h = HeatHalfclipState::default();
    let w_op = 1_000 * SCALE_E8;
    let base = w_op * CLIP_NUM / CLIP_DEN;
    assert!(!h.update_side(Side::Long, -5_999_999_999, w_op));
    assert_eq!(h.scale_clip_e8(Side::Long, base), base);
    assert!(h.update_side(Side::Long, -6_000_000_000, w_op));
    assert_eq!(h.scale_clip_e8(Side::Long, base), base / 2);
    assert!(!h.is_active(Side::Short));
    assert_eq!(h.scale_clip_e8(Side::Short, base), base);
    assert!(h.update_side(Side::Long, -4_500_000_000, w_op));
    assert!(h.update_side(Side::Long, -3_000_000_001, w_op));
    assert!(!h.update_side(Side::Long, -3_000_000_000, w_op));
    assert_eq!(h.scale_clip_e8(Side::Long, base), base);

    let mut l = PortfolioLedger::new(ArmId::Exp06HeatHalfclip, CapitalTier::tier100());
    l.apply_entry_fill("SOLUSDT", Side::Long, PX0, 3 * E8, false, BASE_TS)?;
    let mut books = BTreeMap::new();
    books.insert("SOLUSDT".to_owned(), (9_750_000_000, 9_752_000_000));
    let (lu, su) = compute_side_upnl_e8(&l, &books);
    assert!(lu < -600 * l.w_op_e8() / 10_000 && su == 0);
    h.refresh(&l, &books);
    assert!(h.is_active(Side::Long) && !h.is_active(Side::Short));
    let spec = InstrumentSpecE8 {
        symbol: "SOLUSDT".into(),
        tick_size_e8: 1_000_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * SCALE_E8,
        funding_interval_mins: 480,
    };
    assert!(spec.meets_min_notional(PX0, 16_000_000) && !spec.meets_min_notional(PX0, 4_000_000));
    Ok(())
}

#[test]
fn test_full_ablation_runner_7_arms_x_4_tiers_28_portfolios_e2e() -> TestResult {
    let guard = TempDirGuard::new("e2e_28p")?;
    let mut runner = AblationRunner::with_tiers(2.0, 60, &CapitalTier::ALL);
    runner.enable_vaults_with_options(&guard.path, false)?;
    let mut ts = BASE_TS;
    init_runner_universe(&mut runner, &mut ts)?;
    drive_open_fill(&mut runner, UNIVERSE_18[0], Side::Long, PX0, &mut ts)?;
    ts += 65 * SEC_NS;
    let pulse = runner.process_event(&book_ev(
        UNIVERSE_18[0],
        ts,
        PX0 + 1_000_000,
        5 * E8,
        5 * E8,
    ))?;
    assert!(pulse.is_some());
    let summary = runner.finish(0)?;
    assert_eq!(summary.m_cum_v5, 6);
    assert_eq!(summary.global_max_abs_drift_e8, 0);
    assert_eq!(summary.portfolios.len(), 28);
    assert_eq!(summary.exp01_slots12_minus_ctrl.len(), 4);
    assert_eq!(summary.exp02_e6cap4_minus_ctrl.len(), 4);
    assert_eq!(summary.exp03_fifocap1k_minus_ctrl.len(), 4);
    assert_eq!(summary.exp04_cpe1hz_minus_ctrl.len(), 4);
    assert_eq!(summary.exp05_dirdrift_minus_ctrl.len(), 4);
    assert_eq!(summary.exp06_heat_minus_ctrl.len(), 4);
    for id in [
        ArmId::Exp00Ctrl,
        ArmId::Exp01Slots12,
        ArmId::Exp02E6Cap4,
        ArmId::Exp03Fifocap1k,
        ArmId::Exp04Cpe1hz,
        ArmId::Exp05DirDrift,
        ArmId::Exp06HeatHalfclip,
    ] {
        assert!(guard.path.join(id.as_str()).join("summary.json").is_file());
    }
    let all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(guard.path.join("summary_all.json"))?)?;
    assert_eq!(all.summary.m_cum_v5, 6);
    assert_eq!(all.global_max_abs_drift_e8, 0);
    assert_eq!(all.arm_vaults.len(), 7);
    Ok(())
}
