use std::collections::BTreeSet;
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_ledger::PortfolioLedger;
use vortex_alfa::application::ablation_runner::{AblationRunner, AblationSummary};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultLatestState, VaultRegimeRecord, VaultSummaryAll, VaultTradeRecord,
};
use vortex_alfa::domain::arms::m3_cycle_variants::{M3_V1_POLICY, M3_V2_POLICY};
use vortex_alfa::domain::arms::m4_cycle_variants::M4_V1_POLICY;
use vortex_alfa::domain::arms::universes::{
    all_v13_tradeable_union, EXTRA_6, ORACLE_SYMBOL, STANDARD_12, UNIVERSE_18,
};
use vortex_alfa::domain::arms::{active_arm_registry, policy_for, ArmPolicy, SymbolMask};
use vortex_alfa::domain::cycle_flush::{
    compute_cycle_settlement, is_protected_baby_red, CycleFlushState, CycleFlushVariant, CyclePhase,
};
use vortex_alfa::domain::fees::FeeSchedule;
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, LiveEvent, VetoLayer,
};
use vortex_alfa::domain::stats::t_crit_holm;
use vortex_alfa::domain::types::{Bps, Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;
use vortex_alfa::interfaces::cli_paper_live::DEFAULT_TIERS_CSV;

type TestResult = Result<(), Box<dyn Error>>;

const E8: i64 = SCALE_E8 as i64;
const E8_128: i128 = SCALE_E8;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const MIN: i64 = 60 * SEC;
const HOUR: i64 = 3_600 * SEC;
const HOUR_24: i64 = 24 * HOUR;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let p = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
        fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(cond: bool, msg: &str) -> TestResult {
    if !cond {
        return Err(msg.into());
    }
    Ok(())
}

fn ev_spec(t: i64, sym: &str, tick: i64, step: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        tick_size_e8: tick,
        qty_step_e8: step,
        min_order_qty_e8: step,
        min_notional_e8: 5 * E8,
        funding_interval_mins: 480,
    }
}

fn ev_book(t: i64, sym: &str, bid: i64, ask: i64, bq: i64, aq: i64) -> LiveEvent {
    LiveEvent::BookL2 {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        bids: vec![[bid, bq]],
        asks: vec![[ask, aq]],
    }
}

fn ev_trade(t: i64, sym: &str, side: Side, px: i64, qty: i64) -> LiveEvent {
    LiveEvent::Trade {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        side,
        price_e8: px,
        qty_e8: qty,
    }
}

fn ev_obbo(t: i64, sym: &str, bid: i64, ask: i64) -> LiveEvent {
    LiveEvent::OracleBbo {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        bid_e8: bid,
        ask_e8: ask,
        bid_qty_e8: 100 * E8,
        ask_qty_e8: 100 * E8,
    }
}

fn ev_otrade(t: i64, sym: &str, side: Side, px: i64, qty: i64) -> LiveEvent {
    LiveEvent::OracleTrade {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        side,
        price_e8: px,
        qty_e8: qty,
    }
}

fn seed_24_specs_events(syms: &[&str]) -> Vec<LiveEvent> {
    let mut evs = Vec::with_capacity(syms.len() + 2);
    for (idx, sym) in syms.iter().enumerate() {
        let tk = if *sym == "ZETAUSDT" || *sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        evs.push(ev_spec((idx as i64) + 1, sym, tk, 10_000_000));
    }
    evs.push(ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8));
    evs.push(ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ));
    evs
}

fn build_open_seq(
    t0: i64,
    sym: &str,
    side: Side,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> (Vec<LiveEvent>, i64) {
    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    let jump = px / 1_000;
    let obump = px / 250;
    let (jpx, opx, ebq, eaq, tr_side, tr_px) = match side {
        Side::Long => (px + jump, px + obump, bq1, E8, Side::Short, px),
        Side::Short => (px - jump, px - obump, E8, bq1, Side::Long, px + tick),
    };
    let (bq_j1, aq_j1, bq_j2, aq_j2) = match side {
        Side::Long => (bq0, 4 * bq0, 4 * bq0, bq0),
        Side::Short => (4 * bq0, bq0, bq0, 4 * bq0),
    };
    let seq = vec![
        ev_obbo(t0, sym, px, px + tick),
        ev_book(t0, sym, px, px + tick, bq0, bq0),
        ev_book(t0 + SEC, sym, jpx, jpx + tick, bq_j1, aq_j1),
        ev_book(t0 + 2 * SEC, sym, px, px + tick, bq_j2, aq_j2),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tick),
        ev_obbo(t0 + 5 * SEC + 5 * MS, sym, opx, opx + tick),
        ev_otrade(t0 + 5 * SEC + 10 * MS, sym, side, opx, 500 * E8),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + tick, ebq, eaq),
        ev_trade(t0 + 5 * SEC + 30 * MS, sym, tr_side, tr_px, bq1 + fill_qty),
        ev_obbo(t0 + 5 * SEC + 40 * MS, sym, px, px + tick),
        ev_book(t0 + 5 * SEC + 50 * MS, sym, px, px + tick, bq0, bq0),
    ];
    (seq, t0 + 5 * SEC + 50 * MS)
}

fn open_pos(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    side: Side,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let (seq, t_end) = build_open_seq(t0, sym, side, px, tick, fill_qty);
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t_end)
}

fn build_tp_win_seq(
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> (Vec<LiveEvent>, i64) {
    let (mut seq, mut t) = build_open_seq(t0, sym, Side::Long, px, tick, fill_qty);
    t += 6 * SEC;
    let tp_px = px + (px * 17) / 10_000;
    let bq0 = 1_000 * E8;
    seq.push(ev_book(t, sym, tp_px, tp_px + tick, bq0, bq0));
    seq.push(ev_obbo(t, sym, tp_px, tp_px + tick));
    seq.push(ev_trade(
        t + 10 * MS,
        sym,
        Side::Long,
        tp_px + tick,
        10_000 * E8,
    ));
    seq.push(ev_book(t + 20 * MS, sym, px, px + tick, bq0, bq0));
    seq.push(ev_obbo(t + 20 * MS, sym, px, px + tick));
    t += 120 * SEC;
    seq.push(ev_book(t, sym, px, px + tick, bq0, bq0));
    seq.push(ev_obbo(t, sym, px, px + tick));
    (seq, t + SEC)
}

fn push_long_tp_win(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let (seq, t_end) = build_tp_win_seq(t0, sym, px, tick, fill_qty);
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t_end)
}

fn sample_entry_signal(sigma_60s_bps: f64) -> EntrySignal {
    EntrySignal {
        symbol: "SOLUSDT".into(),
        side: Side::Long,
        score_3f: 0.65,
        ofi_l1: 1.0,
        tfi_5s: 0.0,
        l2_geom: 1.0,
        u_bps: 40.0,
        binance_tfi_5s: 1.0,
        eta_t: 0.1,
        deta_dt: 0.0,
        r_signed: 0.5,
        spread_bps: 1.0,
        sigma_60s_bps,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 100 * E8,
        ask_e8: 100 * E8 + 10_000,
        bid_qty_e8: 1_000 * E8,
        ask_qty_e8: 1_000 * E8,
    }
}

#[test]
fn test_net_50_50_carve_out_exact_e8_with_partial_and_full_debt_repayment() -> TestResult {
    let w0 = 100 * E8_128;
    let g_c = 15 * E8_128;
    let flush_net = -3 * E8_128;

    // Case A: full debt repayment (liq_debt = $6.56, op_after = $105.44)
    let liq_a = 656_000_000_i128;
    let op_a = 10_544_000_000_i128;
    let s_a = compute_cycle_settlement(w0, op_a, g_c, flush_net, liq_a);
    let wallet_after_a = op_a - s_a.vault_transfer_e8;
    check(
        s_a.g_cycle_e8 == g_c
            && s_a.actual_red_cost_e8 == 300_000_000
            && s_a.net_post_e8 == 1_200_000_000
            && s_a.debt_paid_e8 == 656_000_000
            && s_a.liq_debt_after_e8 == 0
            && s_a.vault_transfer_e8 == 272_000_000
            && wallet_after_a == 10_272_000_000
            && s_a.capital_retained_e8 == 928_000_000,
        &format!("Case A settlement mismatch: {s_a:?}, wallet_after={wallet_after_a}"),
    )?;

    let mut st_a = CycleFlushState::new(CycleFlushVariant::V1);
    st_a.on_liquidation_loss(-liq_a);
    st_a.on_operational_delta(g_c);
    let cs_a = st_a.settle_and_complete(HOUR_24, w0, op_a, flush_net);
    check(
        cs_a == s_a
            && st_a.liq_debt_e8 == 0
            && st_a.cumulative_debt_paid_e8 == 656_000_000
            && st_a.cycles_completed == 1
            && st_a.cycle_op_gain_e8 == 0
            && st_a.phase == CyclePhase::Locked24h,
        "Case A CycleFlushState::settle_and_complete mismatch",
    )?;

    let mut led_a = PortfolioLedger::new(ArmId::M3CycleV1, CapitalTier::tier100());
    led_a.fee_schedule = FeeSchedule::custom("Zero", Bps::ZERO, Bps::ZERO, false)?;
    led_a.apply_entry_fill("AVAXUSDT", Side::Long, 100 * E8, 32_800_000, false, SEC)?;
    let _ = led_a.check_isolated_liquidation("AVAXUSDT", 75 * E8, 2 * SEC)?;
    led_a.apply_entry_fill("SOLUSDT", Side::Long, 100 * E8, 10 * E8, false, 3 * SEC)?;
    let _ = led_a.apply_exit_fill(
        "SOLUSDT",
        101 * E8 + 50_000_000,
        10 * E8,
        false,
        4 * SEC,
        ExitReason::TakeProfitSv,
    )?;
    led_a.apply_entry_fill(
        "LINKUSDT",
        Side::Long,
        100 * E8,
        300_000_000,
        false,
        5 * SEC,
    )?;
    let _ = led_a.apply_exit_fill(
        "LINKUSDT",
        99 * E8,
        300_000_000,
        true,
        6 * SEC,
        ExitReason::CycleFlushV1,
    )?;
    check(
        led_a.wallet_e8 == op_a && led_a.drift_e8()? == 0,
        &format!("Case A ledger pre-transfer mismatch: {}", led_a.wallet_e8),
    )?;
    led_a.apply_cycle_vault_transfer(s_a.vault_transfer_e8)?;
    check(
        led_a.drift_e8()? == 0
            && led_a.wallet_e8 == 10_272_000_000
            && led_a.vault_locked_e8() == 272_000_000
            && led_a.w_op_e8() == 10_272_000_000,
        "Case A PortfolioLedger post-transfer invariant failed",
    )?;

    // Case B: partial debt repayment (liq_debt = $15.00, op_after = $97.00)
    let liq_b = 15 * E8_128;
    let op_b = 97 * E8_128;
    let s_b = compute_cycle_settlement(w0, op_b, g_c, flush_net, liq_b);
    let wallet_after_b = op_b - s_b.vault_transfer_e8;
    check(
        s_b.g_cycle_e8 == g_c
            && s_b.actual_red_cost_e8 == 300_000_000
            && s_b.net_post_e8 == 1_200_000_000
            && s_b.debt_paid_e8 == 1_200_000_000
            && s_b.liq_debt_after_e8 == 300_000_000
            && s_b.vault_transfer_e8 == 0
            && wallet_after_b == 9_700_000_000
            && s_b.capital_retained_e8 == 1_200_000_000,
        &format!("Case B settlement mismatch: {s_b:?}, wallet_after={wallet_after_b}"),
    )?;

    let mut st_b = CycleFlushState::new(CycleFlushVariant::V2);
    st_b.on_liquidation_loss(-liq_b);
    st_b.on_operational_delta(g_c);
    let cs_b = st_b.settle_and_complete(HOUR_24, w0, op_b, flush_net);
    check(
        cs_b == s_b
            && st_b.liq_debt_e8 == 300_000_000
            && st_b.cumulative_debt_paid_e8 == 1_200_000_000
            && st_b.cycles_completed == 1,
        "Case B CycleFlushState::settle_and_complete mismatch",
    )?;

    let mut led_b = PortfolioLedger::new(ArmId::M3CycleV2, CapitalTier::tier100());
    led_b.fee_schedule = FeeSchedule::custom("Zero", Bps::ZERO, Bps::ZERO, false)?;
    led_b.apply_entry_fill("AVAXUSDT", Side::Long, 100 * E8, 75_000_000, false, SEC)?;
    let _ = led_b.check_isolated_liquidation("AVAXUSDT", 75 * E8, 2 * SEC)?;
    led_b.apply_entry_fill("SOLUSDT", Side::Long, 100 * E8, 10 * E8, false, 3 * SEC)?;
    let _ = led_b.apply_exit_fill(
        "SOLUSDT",
        101 * E8 + 50_000_000,
        10 * E8,
        false,
        4 * SEC,
        ExitReason::TakeProfitSv,
    )?;
    led_b.apply_entry_fill(
        "LINKUSDT",
        Side::Long,
        100 * E8,
        300_000_000,
        false,
        5 * SEC,
    )?;
    let _ = led_b.apply_exit_fill(
        "LINKUSDT",
        99 * E8,
        300_000_000,
        true,
        6 * SEC,
        ExitReason::CycleFlushV2,
    )?;
    check(
        led_b.wallet_e8 == op_b && led_b.drift_e8()? == 0,
        &format!("Case B ledger pre-transfer mismatch: {}", led_b.wallet_e8),
    )?;
    led_b.apply_cycle_vault_transfer(s_b.vault_transfer_e8)?;
    check(
        led_b.drift_e8()? == 0
            && led_b.wallet_e8 == 9_700_000_000
            && led_b.vault_locked_e8() == 0
            && led_b.w_op_e8() == 9_700_000_000,
        "Case B PortfolioLedger post-transfer invariant failed",
    )?;
    Ok(())
}

#[test]
fn test_carve_out_eliminates_g_le_0_deadlock() -> TestResult {
    let dir = TempDirGuard::new("v41b_deadlock_e2e")?;
    let tier = CapitalTier::tier100();
    let mut run = AblationRunner::with_policies_and_tiers(0.0, 600, vec![&M3_V2_POLICY], &[tier]);
    run.enable_vaults(&dir.0)?;

    for sym in [
        "BTCUSDT", "SOLUSDT", "AVAXUSDT", "LINKUSDT", "NEARUSDT", "ADAUSDT", "DOTUSDT",
    ] {
        let step = if sym == "DOTUSDT" {
            10_000_000
        } else {
            1_000_000
        };
        run.process_event(&ev_spec(1, sym, 100_000, step))?;
    }
    run.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let t_anchor = 10 * SEC;
    let mut t = t_anchor;
    for (sym, side) in [
        ("AVAXUSDT", Side::Long),
        ("LINKUSDT", Side::Long),
        ("NEARUSDT", Side::Long),
        ("ADAUSDT", Side::Short),
        ("DOTUSDT", Side::Short),
    ] {
        t = open_pos(&mut run, t, sym, side, 100 * E8, 100_000, 100 * E8)? + 10 * SEC;
    }

    // Liquidate all 5 positions (~$31.60 loss -> wallet < W_0, G_raw < 0)
    for (sym, crash_px) in [
        ("AVAXUSDT", 79 * E8),
        ("LINKUSDT", 79 * E8),
        ("NEARUSDT", 79 * E8),
        ("ADAUSDT", 121 * E8),
        ("DOTUSDT", 121 * E8),
    ] {
        t += SEC;
        run.process_event(&ev_book(
            t,
            sym,
            crash_px,
            crash_px + 100_000,
            1_000 * E8,
            1_000 * E8,
        ))?;
    }

    // Wait > 30m cooldown, then generate >= $1.00 positive TP wins on SOLUSDT
    t += 35 * MIN;
    for _ in 0..38 {
        t = push_long_tp_win(&mut run, t, "SOLUSDT", 100 * E8, 100_000, 100 * E8)?;
    }

    // Pre-flush pulse at 23h55m verifying non-zero debt and positive cycle_op_gain_e8
    let pre_pulse = run
        .process_event(&ev_book(
            t_anchor + 23 * HOUR + 55 * MIN,
            "SOLUSDT",
            100 * E8,
            100 * E8 + 100_000,
            1_000 * E8,
            1_000 * E8,
        ))?
        .ok_or("expected pre-flush pulse at 23h55m")?;
    let pre_cf = pre_pulse.snapshots[0]
        .cycle_flush
        .as_ref()
        .ok_or("missing pre-flush cycle_flush telemetry")?;
    let initial_debt = pre_cf.liq_debt_e8;
    check(
        pre_cf.cycles_completed == 0
            && pre_cf.cycle_op_gain_e8 >= E8_128
            && initial_debt > 2_500_000_000
            && pre_cf.debt_paid_e8 == 0
            && pre_pulse.snapshots[0].realized_net_e8 < 0,
        &format!("pre-flush state unexpected: {pre_cf:?}"),
    )?;

    // Cross 24h boundary -> triggers CycleFlush despite G_raw < 0!
    run.process_event(&ev_book(
        t_anchor + HOUR_24 + 10 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "deadlock E2E drift must be 0",
    )?;
    let snap = &sum.portfolios[0];
    let fin_cf = snap
        .cycle_flush
        .as_ref()
        .ok_or("missing final cycle_flush telemetry")?;
    check(
        snap.liquidations_count == 5
            && snap.realized_net_e8 < 0
            && snap.wallet_e8 < tier.initial_wallet_e8()
            && fin_cf.cycles_completed == 1
            && fin_cf.debt_paid_e8 > 0
            && fin_cf.liq_debt_e8 == initial_debt - fin_cf.debt_paid_e8,
        &format!("summary mismatch after deadlock carve-out: snap={snap:?}"),
    )?;

    let cf_ev = fs::read_to_string(dir.0.join("M3_CycleV2/events.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("Cycle 1 must trigger CycleFlush without G <= 0 deadlock")?;
    let ev_op_gain = i128::from(
        cf_ev["cycle_op_gain_e8"]
            .as_i64()
            .ok_or("cycle_op_gain_e8")?,
    );
    let ev_debt_paid = i128::from(cf_ev["debt_paid_e8"].as_i64().ok_or("debt_paid_e8")?);
    let ev_liq_debt = i128::from(cf_ev["liq_debt_e8"].as_i64().ok_or("liq_debt_e8")?);
    let ev_vt = i128::from(
        cf_ev["vault_transfer_e8"]
            .as_i64()
            .ok_or("vault_transfer_e8")?,
    );
    let ev_drift = i128::from(cf_ev["drift_e8"].as_i64().ok_or("drift_e8")?);
    check(
        ev_op_gain >= E8_128
            && ev_vt == 0
            && ev_debt_paid == ev_op_gain
            && ev_liq_debt == initial_debt - ev_debt_paid
            && ev_liq_debt == fin_cf.liq_debt_e8
            && ev_drift == 0,
        &format!("CycleFlush event mismatch: {cf_ev}"),
    )?;
    Ok(())
}

#[test]
fn test_baby_immunity_spares_young_healthy_reds_and_cuts_flash_crash() -> TestResult {
    // Unit boundary checks
    let enot = 1_000 * E8_128;
    check(
        is_protected_baby_red(29 * MIN + 59 * SEC, -2_490_000_000, enot),
        "29m59s at -249 bps must be SPARED",
    )?;
    check(
        !is_protected_baby_red(29 * MIN + 59 * SEC, -2_500_000_000, enot),
        "29m59s at -250 bps must be MATURE (flash-crash cut)",
    )?;
    check(
        !is_protected_baby_red(30 * MIN, -E8_128, enot),
        "30m00s at -10 bps must be MATURE (age expired)",
    )?;
    check(
        !is_protected_baby_red(10 * MIN, 0, enot)
            && !is_protected_baby_red(10 * MIN, 100 * E8_128, enot),
        "upnl >= 0 must return false",
    )?;

    let tier = CapitalTier::tier1000();

    // Sub-case A: total_reds > 0 && mature_reds == 0 -> spared at 24h00m, flushes at 24h15m
    let dir_a = TempDirGuard::new("v41b_baby_sub_a")?;
    let mut r_a = AblationRunner::with_policies_and_tiers(0.0, 60, vec![&M3_V1_POLICY], &[tier]);
    r_a.enable_vaults(&dir_a.0)?;
    for sym in ["BTCUSDT", "SOLUSDT", "AVAXUSDT"] {
        r_a.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    r_a.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_a.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let t_anchor_a = 10 * SEC;
    let mut ta = t_anchor_a;
    for _ in 0..32 {
        ta = push_long_tp_win(&mut r_a, ta, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    }
    ta = open_pos(
        &mut r_a,
        t_anchor_a + HOUR_24 - 20 * MIN,
        "AVAXUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    r_a.process_event(&ev_book(
        ta + 5 * SEC,
        "AVAXUSDT",
        99 * E8 + 56_000_000,
        99 * E8 + 57_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let p_24 = r_a
        .process_event(&ev_book(
            t_anchor_a + HOUR_24 + 5 * SEC,
            "AVAXUSDT",
            99 * E8 + 56_000_000,
            99 * E8 + 57_000_000,
            1_000 * E8,
            1_000 * E8,
        ))?
        .ok_or("expected pulse at 24h00m05s")?;
    let cf_24 = p_24.snapshots[0]
        .cycle_flush
        .as_ref()
        .ok_or("missing cycle_flush at 24h")?;
    check(
        cf_24.cycles_completed == 0
            && cf_24.babies_spared == 1
            && cf_24.red_positions_count == 0
            && cf_24.cycle_state == "WATCHING",
        &format!("Sub-case A at 24h expected baby spared & NO flush, got {cf_24:?}"),
    )?;

    // Advance past 30m age -> baby matures at 24h15m and flushes
    r_a.process_event(&ev_book(
        t_anchor_a + HOUR_24 + 15 * MIN,
        "AVAXUSDT",
        99 * E8 + 56_000_000,
        99 * E8 + 57_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    r_a.process_event(&ev_book(
        t_anchor_a + HOUR_24 + 15 * MIN + SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum_a = r_a.finish(0)?;
    check(
        sum_a.global_max_abs_drift_e8 == 0,
        "Sub-case A zero drift failed",
    )?;
    let cf_ev_a = fs::read_to_string(dir_a.0.join("M3_CycleV1/events.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("Sub-case A expected CycleFlush after maturity")?;
    let avax_tr_a: Vec<VaultTradeRecord> =
        fs::read_to_string(dir_a.0.join("M3_CycleV1/trades.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<_>, _>>()?;
    let avax_close_a = avax_tr_a
        .iter()
        .find(|t| t.symbol == "AVAXUSDT")
        .ok_or("missing AVAXUSDT trade")?;
    check(
        cf_ev_a["reds_closed"] == 1
            && cf_ev_a["drift_e8"] == 0
            && avax_close_a.exit_reason == ExitReason::CycleFlushV1,
        &format!("Sub-case A mature flush mismatch: ev={cf_ev_a}, tr={avax_close_a:?}"),
    )?;

    // Sub-case B: total_reds == 0 -> clean sweep
    let dir_b = TempDirGuard::new("v41b_baby_sub_b")?;
    let mut r_b = AblationRunner::with_policies_and_tiers(0.0, 0, vec![&M3_V1_POLICY], &[tier]);
    r_b.enable_vaults(&dir_b.0)?;
    for sym in ["BTCUSDT", "SOLUSDT"] {
        r_b.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    r_b.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_b.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;
    let t_anchor_b = 10 * SEC;
    let mut tb = t_anchor_b;
    for _ in 0..32 {
        tb = push_long_tp_win(&mut r_b, tb, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    }
    r_b.process_event(&ev_book(
        t_anchor_b + HOUR_24 + 5 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum_b = r_b.finish(0)?;
    check(
        sum_b.global_max_abs_drift_e8 == 0,
        "Sub-case B zero drift failed",
    )?;
    let cf_ev_b = fs::read_to_string(dir_b.0.join("M3_CycleV1/events.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("Sub-case B expected clean-sweep CycleFlush")?;
    let g_b = i128::from(cf_ev_b["g_cycle_e8"].as_i64().ok_or("g_cycle_e8")?);
    let vt_b = i128::from(
        cf_ev_b["vault_transfer_e8"]
            .as_i64()
            .ok_or("vault_transfer_e8")?,
    );
    check(
        cf_ev_b["reds_closed"] == 0
            && cf_ev_b["babies_spared"] == 0
            && cf_ev_b["ratio_pct"] == 0.0
            && vt_b == g_b / 2
            && cf_ev_b["drift_e8"] == 0,
        &format!("Sub-case B clean sweep mismatch: {cf_ev_b}"),
    )?;

    // Sub-case C: mixed book (spared baby, flash-crash baby, old red, green)
    let dir_c = TempDirGuard::new("v41b_baby_sub_c")?;
    let mut r_c = AblationRunner::with_policies_and_tiers(0.0, 600, vec![&M3_V1_POLICY], &[tier]);
    r_c.enable_vaults(&dir_c.0)?;
    for sym in [
        "BTCUSDT", "SOLUSDT", "LINKUSDT", "AVAXUSDT", "NEARUSDT", "ADAUSDT",
    ] {
        r_c.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    r_c.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_c.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let t_anchor_c = 10 * SEC;
    let mut tc = t_anchor_c;
    for _ in 0..200 {
        tc = push_long_tp_win(&mut r_c, tc, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    }

    // Old red LINKUSDT (22h00m -> age 2h >= 30m, -25 bps)
    let t_old = open_pos(
        &mut r_c,
        t_anchor_c + 22 * HOUR,
        "LINKUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    r_c.process_event(&ev_book(
        t_old + 2 * SEC,
        "LINKUSDT",
        99 * E8 + 75_000_000,
        99 * E8 + 76_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Spared baby AVAXUSDT (23h40m -> age 20m < 30m, -34 bps -> MTM ~-39.5 bps > -250 bps)
    let t_baby = open_pos(
        &mut r_c,
        t_anchor_c + HOUR_24 - 20 * MIN,
        "AVAXUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    r_c.process_event(&ev_book(
        t_baby + 2 * SEC,
        "AVAXUSDT",
        99 * E8 + 66_000_000,
        99 * E8 + 67_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Green ADAUSDT (Short opened at 23h45m, price drops -9 bps -> MTM green, < 16 bps TP)
    let t_green = open_pos(
        &mut r_c,
        t_anchor_c + HOUR_24 - 15 * MIN,
        "ADAUSDT",
        Side::Short,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    r_c.process_event(&ev_book(
        t_green + 2 * SEC,
        "ADAUSDT",
        99 * E8 + 91_000_000,
        99 * E8 + 92_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Flash-crash baby NEARUSDT (23h50m -> age 10m < 30m, -260 bps <= -250 bps -> CLOSED)
    let t_flash = open_pos(
        &mut r_c,
        t_anchor_c + HOUR_24 - 10 * MIN,
        "NEARUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    r_c.process_event(&ev_book(
        t_flash + 2 * SEC,
        "NEARUSDT",
        97 * E8 + 40_000_000,
        97 * E8 + 41_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Trigger flush at 24h00m05s & settle at 24h00m06s
    r_c.process_event(&ev_book(
        t_anchor_c + HOUR_24 + 5 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    r_c.process_event(&ev_book(
        t_anchor_c + HOUR_24 + 6 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum_c = r_c.finish(0)?;
    check(
        sum_c.global_max_abs_drift_e8 == 0,
        "Sub-case C zero drift failed",
    )?;

    let trs_c: Vec<VaultTradeRecord> = fs::read_to_string(dir_c.0.join("M3_CycleV1/trades.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let find_tr = |sym: &str| -> Result<&VaultTradeRecord, Box<dyn Error>> {
        trs_c
            .iter()
            .rfind(|t| t.symbol == sym)
            .ok_or_else(|| format!("missing trade for {sym}").into())
    };
    check(
        find_tr("LINKUSDT")?.exit_reason == ExitReason::CycleFlushV1
            && find_tr("NEARUSDT")?.exit_reason == ExitReason::CycleFlushV1
            && find_tr("AVAXUSDT")?.exit_reason == ExitReason::EndOfStreamMtm
            && find_tr("ADAUSDT")?.exit_reason == ExitReason::EndOfStreamMtm,
        "Sub-case C exit reasons mismatch",
    )?;
    let cf_ev_c = fs::read_to_string(dir_c.0.join("M3_CycleV1/events.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("Sub-case C missing cycle_flush event")?;
    check(
        cf_ev_c["reds_closed"] == 2 && cf_ev_c["babies_spared"] == 1 && cf_ev_c["drift_e8"] == 0,
        &format!("Sub-case C cycle_flush event mismatch: {cf_ev_c}"),
    )?;
    Ok(())
}

#[test]
fn test_sigma_60s_120_gate_cycle_only_and_ref_frozen() -> TestResult {
    // Unit checks on max_entry_sigma_60s_bps and check_entry boundaries
    for arm in ArmId::ALL {
        let pol = policy_for(arm);
        let is_cycle = !matches!(arm, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref);
        let exp = if is_cycle { Some(120.0) } else { None };
        check(
            pol.max_entry_sigma_60s_bps() == exp,
            &format!("{arm:?} max_entry_sigma_60s_bps mismatch"),
        )?;
        check(
            pol.check_entry(&sample_entry_signal(119.9), 0, 0, false)
                .is_ok()
                && pol
                    .check_entry(&sample_entry_signal(120.0), 0, 0, false)
                    .is_ok(),
            &format!("{arm:?} must accept 119.9 and 120.0 bps"),
        )?;
        let res_high = pol.check_entry(&sample_entry_signal(120.1), 0, 0, false);
        if is_cycle {
            check(
                res_high.is_err_and(|v| v.layer == VetoLayer::VolCap),
                &format!("{arm:?} must veto 120.1 bps with VolCap"),
            )?;
        } else {
            check(
                res_high.is_ok(),
                &format!("Ref arm {arm:?} must NOT veto 120.1 bps"),
            )?;
        }
    }

    // E2E across all 9 arms (UNIUSDT & DOGEUSDT belong to STANDARD_12 n HIVOL_12 n UNIVERSE_18)
    let tier = CapitalTier::tier1000();
    let mut run = AblationRunner::with_tiers(0.0, 1, &[tier]);
    for (idx, sym) in ["BTCUSDT", "UNIUSDT", "DOGEUSDT", "SOLUSDT", "ZETAUSDT"]
        .iter()
        .enumerate()
    {
        let tk = if *sym == "ZETAUSDT" { 10_000 } else { 100_000 };
        run.process_event(&ev_spec((idx as i64) + 1, sym, tk, 10_000_000))?;
    }
    run.process_event(&ev_obbo(10, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        11,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // (a) Open UNIUSDT at benign vol (~49 bps) across all 9 arms
    let mut t = open_pos(
        &mut run,
        20 * SEC,
        "UNIUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    t += 2 * SEC;
    let p1 = run
        .process_event(&ev_book(
            t,
            "UNIUSDT",
            100 * E8,
            100 * E8 + 100_000,
            1_000 * E8,
            1_000 * E8,
        ))?
        .ok_or("expected pulse after UNIUSDT open")?;
    for s in &p1.snapshots {
        check(
            s.active_slots == 1 && s.trades_closed == 0,
            &format!("{:?}: expected 1 open slot after benign UNIUSDT", s.arm),
        )?;
    }

    // (b) Spike 1s volatility on UNIUSDT (+18.0 bps -> ~139.3 bps > 120.0) -> drain-only (stays open!), then spike DOGEUSDT (+16.5 bps -> ~127.7 bps > 120.0)
    t += 70 * SEC;
    run.process_event(&ev_book(
        t,
        "UNIUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_book(
        t + SEC,
        "UNIUSDT",
        100 * E8 + 18_000_000,
        100 * E8 + 18_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    t += 2 * SEC;
    run.process_event(&ev_obbo(t, "DOGEUSDT", 100 * E8, 100 * E8 + 100_000))?;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        100 * E8,
        100 * E8 + 100_000,
        bq0,
        bq0,
    ))?;
    let spike_px = 100 * E8 + 16_500_000;
    let obump = 40_000_000;
    run.process_event(&ev_obbo(
        t + SEC - 5 * MS,
        "DOGEUSDT",
        spike_px + obump,
        spike_px + obump + 100_000,
    ))?;
    run.process_event(&ev_otrade(
        t + SEC - 2 * MS,
        "DOGEUSDT",
        Side::Long,
        spike_px + obump,
        500 * E8,
    ))?;
    run.process_event(&ev_book(
        t + SEC,
        "DOGEUSDT",
        spike_px,
        spike_px + 100_000,
        bq1,
        E8,
    ))?;
    run.process_event(&ev_trade(
        t + SEC + 10 * MS,
        "DOGEUSDT",
        Side::Short,
        spike_px,
        bq1 + 1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(
        t + SEC + 20 * MS,
        "DOGEUSDT",
        100 * E8,
        100 * E8 + 100_000,
    ))?;
    let p2 = run
        .process_event(&ev_book(
            t + 2 * SEC,
            "DOGEUSDT",
            100 * E8,
            100 * E8 + 100_000,
            bq0,
            bq0,
        ))?
        .ok_or("expected pulse after DOGEUSDT spike")?;
    for s in &p2.snapshots {
        let is_cycle = !matches!(s.arm, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref);
        if is_cycle {
            check(
                s.veto_breakdown.vol_cap >= 1 && s.active_slots == 1 && s.trades_closed == 0,
                &format!(
                    "{:?}: expected VolCap veto and drain-only UNIUSDT, got {s:?}",
                    s.arm
                ),
            )?;
        } else {
            check(
                s.veto_breakdown.vol_cap == 0 && s.active_slots == 2 && s.trades_closed == 0,
                &format!(
                    "Ref {:?}: expected DOGEUSDT accepted (2 slots), got {s:?}",
                    s.arm
                ),
            )?;
        }
    }

    // (c) Advance 120s so 60s buckets clear, then jump +15.4 bps in 1s (~119.19 bps <= 120.0) on DOGEUSDT (accepted by 6 Cycle arms)
    // and benign vol on SOLUSDT / ZETAUSDT (accepted by Ref arms).
    t += 120 * SEC;
    run.process_event(&ev_obbo(t, "DOGEUSDT", 100 * E8, 100 * E8 + 100_000))?;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        100 * E8,
        100 * E8 + 100_000,
        bq0,
        bq0,
    ))?;
    let ok_px = 100 * E8 + 15_400_000; // ln(1.00154)*sqrt(60)*1e4 = 119.19 bps <= 120.0
    run.process_event(&ev_obbo(
        t + SEC - 5 * MS,
        "DOGEUSDT",
        ok_px + obump,
        ok_px + obump + 100_000,
    ))?;
    run.process_event(&ev_otrade(
        t + SEC - 2 * MS,
        "DOGEUSDT",
        Side::Long,
        ok_px + obump,
        500 * E8,
    ))?;
    run.process_event(&ev_book(
        t + SEC,
        "DOGEUSDT",
        ok_px,
        ok_px + 100_000,
        bq1,
        E8,
    ))?;
    run.process_event(&ev_trade(
        t + SEC + 10 * MS,
        "DOGEUSDT",
        Side::Short,
        ok_px,
        bq1 + 1_000 * E8,
    ))?;
    t = open_pos(
        &mut run,
        t + 10 * SEC,
        "SOLUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    t = open_pos(
        &mut run,
        t + 10 * SEC,
        "ZETAUSDT",
        Side::Long,
        E8,
        10_000,
        5_000 * E8,
    )?;
    let p3 = run
        .process_event(&ev_book(
            t + 2 * SEC,
            "DOGEUSDT",
            ok_px,
            ok_px + 100_000,
            bq0,
            bq0,
        ))?
        .ok_or("expected pulse in step (c)")?;
    for s in &p3.snapshots {
        check(
            s.active_slots == 3,
            &format!(
                "{:?}: expected 3 open slots after <= 120 bps entries, got {}",
                s.arm, s.active_slots
            ),
        )?;
    }

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "VolCap test drift != 0")?;
    Ok(())
}

#[test]
fn test_m3_cycle_v1_v2_isolated_on_standard_12_and_zero_v3_symbols() -> TestResult {
    let reg = active_arm_registry();
    check(
        ArmId::ALL.len() == 11 && reg.len() == 11,
        "must have 11 arms",
    )?;

    let expected = [
        (ArmId::M1Ref, "M1_REF", "M1_Ref"),
        (ArmId::M1CycleV1, "M1_CYCLE_V1", "M1_CycleV1"),
        (ArmId::M1CycleV2, "M1_CYCLE_V2", "M1_CycleV2"),
        (ArmId::M1FortressV3, "M1_FORTRESS_V3", "M1_FortressV3"),
        (ArmId::M3Ref, "M3_REF", "M3_Ref"),
        (ArmId::M3CycleV1, "M3_CYCLE_V1", "M3_CycleV1"),
        (ArmId::M3CycleV2, "M3_CYCLE_V2", "M3_CycleV2"),
        (ArmId::M4Ref, "M4_REF", "M4_Ref"),
        (ArmId::M4CycleV1, "M4_CYCLE_V1", "M4_CycleV1"),
        (ArmId::M4CycleV2, "M4_CYCLE_V2", "M4_CycleV2"),
        (ArmId::M4FortressV3, "M4_FORTRESS_V3", "M4_FortressV3"),
    ];
    for (idx, (id, name, vdir)) in expected.iter().enumerate() {
        let pol = reg[idx];
        let spec = pol.spec();
        check(
            ArmId::ALL[idx] == *id
                && spec.id == *id
                && id.as_str() == *name
                && spec.name == *name
                && pol.vault_dir_name() == *vdir
                && !name.contains("CYCLE_V3")
                && !vdir.contains("CycleV3")
                && *name != "M1_CYCLE_V3"
                && *name != "M4_CYCLE_V3"
                && (!name.starts_with("M3")
                    || (!name.contains("FORTRESS") && !name.contains("V3"))),
            &format!("arm registry mismatch at {idx}: {spec:?}"),
        )?;
    }

    let check_m3 = |pol: &dyn ArmPolicy, var: CycleFlushVariant| -> TestResult {
        check(
            pol.allowed_symbols() == STANDARD_12
                && pol.symbol_mask() == SymbolMask::all_standard_12()
                && !pol.uses_treasury_option_a_plus()
                && pol.uses_surgical_pruning_v13()
                && !pol.uses_emergency_pruning_2a_2b()
                && pol.cycle_flush_variant() == Some(var)
                && pol.max_entry_sigma_60s_bps() == Some(120.0),
            "M3 cycle policy contract mismatch",
        )
    };
    check_m3(&M3_V1_POLICY, CycleFlushVariant::V1)?;
    check_m3(&M3_V2_POLICY, CycleFlushVariant::V2)?;

    let dir = TempDirGuard::new("v41b_m3_isolation")?;
    let mut run = AblationRunner::with_tiers(0.0, 60, &[CapitalTier::tier1000()]);
    run.enable_vaults(&dir.0)?;
    for (idx, (sym, tk)) in [
        (ORACLE_SYMBOL, 100_000),
        ("SOLUSDT", 100_000),
        ("ADAUSDT", 100_000),
        ("ZETAUSDT", 10_000),
        ("AAVEUSDT", 100_000),
    ]
    .iter()
    .enumerate()
    {
        run.process_event(&ev_spec((idx as i64) + 1, sym, *tk, 10_000_000))?;
    }
    run.process_event(&ev_obbo(10, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        11,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut t = 20 * SEC;
    for _ in 0..2 {
        t = push_long_tp_win(&mut run, t, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
        t = push_long_tp_win(&mut run, t, "ADAUSDT", 100 * E8, 100_000, 1_000 * E8)?;
        t = push_long_tp_win(&mut run, t, "ZETAUSDT", E8, 10_000, 5_000 * E8)?;
        t = push_long_tp_win(&mut run, t, "AAVEUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    }
    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "M3 isolation drift != 0")?;

    for vdir in ["M3_CycleV1", "M3_CycleV2"] {
        let trs: Vec<VaultTradeRecord> = fs::read_to_string(dir.0.join(vdir).join("trades.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str)
            .collect::<Result<Vec<_>, _>>()?;
        let syms: BTreeSet<&str> = trs.iter().map(|r| r.symbol.as_str()).collect();
        check(
            syms.contains("SOLUSDT")
                && syms.contains("ADAUSDT")
                && !syms.contains("ZETAUSDT")
                && !syms.contains("AAVEUSDT"),
            &format!("{vdir} traded wrong symbols: {syms:?}"),
        )?;
        let asum: VaultArmSummary =
            serde_json::from_str(&fs::read_to_string(dir.0.join(vdir).join("summary.json"))?)?;
        check(
            asum.max_abs_drift_e8 == 0
                && asum
                    .by_symbol
                    .iter()
                    .all(|b| b.symbol != "ZETAUSDT" && b.symbol != "AAVEUSDT"),
            &format!("{vdir} summary isolation check failed"),
        )?;
    }

    // Confirm M1_CycleV1 traded ZETAUSDT and M4_CycleV1 traded AAVEUSDT
    let m1_syms: BTreeSet<String> = fs::read_to_string(dir.0.join("M1_CycleV1/trades.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<VaultTradeRecord>(l).map(|r| r.symbol))
        .collect::<Result<_, _>>()?;
    let m4_syms: BTreeSet<String> = fs::read_to_string(dir.0.join("M4_CycleV1/trades.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str::<VaultTradeRecord>(l).map(|r| r.symbol))
        .collect::<Result<_, _>>()?;
    check(
        m1_syms.contains("ZETAUSDT") && m4_syms.contains("AAVEUSDT"),
        "witness trades missing on M1_CycleV1 or M4_CycleV1",
    )?;
    Ok(())
}

#[test]
fn test_uniform_tier_naming_44_portfolios_e2e_zero_drift() -> TestResult {
    check(
        DEFAULT_TIERS_CSV == "100,200,1000,2000",
        "DEFAULT_TIERS_CSV mismatch",
    )?;
    let expected_tiers = [
        (100u64, 3_281_250_000_i128),
        (200, 6_562_500_000),
        (1000, 32_812_500_000),
        (2000, 65_625_000_000),
    ];
    check(
        CapitalTier::ALL.len() == 4,
        "CapitalTier::ALL must have 4 tiers",
    )?;
    for (idx, (usd, exp_clip)) in expected_tiers.iter().enumerate() {
        let t = CapitalTier::ALL[idx];
        check(
            t == CapitalTier::from_usd(*usd)
                && t.initial_wallet_e8() == i128::from(*usd) * E8_128
                && t.target_clip_e8() == *exp_clip,
            &format!("tier {usd} mismatch: {t:?} clip={}", t.target_clip_e8()),
        )?;
    }
    check(
        CapitalTier::from_usd(64).to_string() == "Tier64"
            && CapitalTier::from_usd(2000).to_string() == "Tier2000",
        "CapitalTier Display naming mismatch",
    )?;
    check(
        (t_crit_holm(329)? - 4.1705).abs() < 0.0002,
        "t_crit_holm(329) mismatch",
    )?;

    let dir = TempDirGuard::new("v41b_cli_36_portfolios")?;
    let tape_path = dir.0.join("tape_24.ndjson");
    let out_jsonl = dir.0.join("pulses.jsonl");
    let cli_summary_json = dir.0.join("cli_summary.json");
    let trades_jsonl = dir.0.join("cli_trades.jsonl");
    let vault_dir = dir.0.join("vaults");

    let union = all_v13_tradeable_union();
    let mut syms_24 = Vec::with_capacity(24);
    syms_24.push(ORACLE_SYMBOL);
    syms_24.extend(union);
    check(syms_24.len() == 24, "expected 24 symbols")?;

    {
        let mut bw = BufWriter::new(File::create(&tape_path)?);
        for ev in seed_24_specs_events(&syms_24) {
            writeln!(bw, "{}", serde_json::to_string(&ev)?)?;
        }
        let mut t = 10 * SEC;
        let t_anchor = t;
        for _ in 0..30 {
            for (sym, px, tk, fq) in [
                ("SOLUSDT", 100 * E8, 100_000, 1_000 * E8),
                ("ZETAUSDT", E8, 10_000, 5_000 * E8),
                ("AAVEUSDT", 100 * E8, 100_000, 1_000 * E8),
            ] {
                let (seq, t_next) = build_tp_win_seq(t, sym, px, tk, fq);
                for ev in seq {
                    writeln!(bw, "{}", serde_json::to_string(&ev)?)?;
                }
                t = t_next;
            }
        }
        let t26 = t_anchor + 26 * HOUR;
        for (i, (sym, px, tk)) in [
            ("SOLUSDT", 100 * E8, 100_000),
            ("ZETAUSDT", E8, 10_000),
            ("AAVEUSDT", 100 * E8, 100_000),
        ]
        .iter()
        .enumerate()
        {
            let ev = ev_book(
                t26 + (i as i64) * SEC,
                sym,
                *px,
                *px + *tk,
                1_000 * E8,
                1_000 * E8,
            );
            writeln!(bw, "{}", serde_json::to_string(&ev)?)?;
        }
        bw.flush()?;
    }

    fn pstr(p: &std::path::Path) -> Result<&str, &'static str> {
        p.to_str().ok_or("non-utf8 path")
    }
    let _out = run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        pstr(&tape_path)?,
        "--rtt-ms",
        "0",
        "--out-jsonl",
        pstr(&out_jsonl)?,
        "--summary-json",
        pstr(&cli_summary_json)?,
        "--trades-jsonl",
        pstr(&trades_jsonl)?,
        "--vault-dir",
        pstr(&vault_dir)?,
        "--pulse-secs",
        "30",
    ])?;

    let cli_sum_txt = fs::read_to_string(&cli_summary_json)?;
    let sum_all_txt = fs::read_to_string(vault_dir.join("summary_all.json"))?;
    let latest_txt = fs::read_to_string(vault_dir.join("latest_state.json"))?;
    for (label, txt) in [
        ("cli_summary.json", &cli_sum_txt),
        ("summary_all.json", &sum_all_txt),
        ("latest_state.json", &latest_txt),
    ] {
        check(
            !txt.contains("Micro64") && !txt.contains("Control2000"),
            &format!("legacy tier label found in {label}"),
        )?;
    }

    let cli_sum: AblationSummary = serde_json::from_str(&cli_sum_txt)?;
    let sum_all: VaultSummaryAll = serde_json::from_str(&sum_all_txt)?;
    let latest: VaultLatestState = serde_json::from_str(&latest_txt)?;
    check(
        cli_sum.m_cum_ref == 329
            && cli_sum.specs_loaded == 24
            && cli_sum.portfolios.len() == 44
            && cli_sum.global_max_abs_drift_e8 == 0
            && sum_all.arm_vaults.len() == 11
            && sum_all.summary.portfolios.len() == 44
            && sum_all.global_max_abs_drift_e8 == 0
            && latest.snapshots.len() == 44
            && latest.global_max_abs_drift_e8 == 0,
        "44-portfolio CLI / summary_all / latest_state check failed",
    )?;

    for arm in ArmId::ALL {
        let vdir = policy_for(arm).vault_dir_name();
        let adir = vault_dir.join(vdir);
        for fname in [
            "summary.json",
            "trades.jsonl",
            "events.jsonl",
            "regime_1m.jsonl",
        ] {
            let txt = fs::read_to_string(adir.join(fname))?;
            check(
                !txt.contains("Micro64") && !txt.contains("Control2000"),
                &format!("legacy tier label found in {vdir}/{fname}"),
            )?;
        }
        let asum: VaultArmSummary =
            serde_json::from_str(&fs::read_to_string(adir.join("summary.json"))?)?;
        let has_reg = fs::read_to_string(adir.join("regime_1m.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(serde_json::from_str::<VaultRegimeRecord>)
            .collect::<Result<Vec<_>, _>>()?
            .iter()
            .any(|r| r.tiers.len() == 4);
        check(
            asum.tiers.len() == 4 && asum.max_abs_drift_e8 == 0 && has_reg,
            &format!("{vdir} expected 4 tiers & zero drift"),
        )?;
    }
    Ok(())
}

#[test]
fn test_no_qfix_extended_only_30m_liq_cooldown_and_no_e6_cap() -> TestResult {
    let tier = CapitalTier::tier1000();

    // Part A: 30m exact IsolatedLiquidation cooldown on M4_V1_POLICY (DOGEUSDT)
    let mut r_a = AblationRunner::with_policies_and_tiers(0.0, 1, vec![&M4_V1_POLICY], &[tier]);
    for sym in ["BTCUSDT", "DOGEUSDT"] {
        r_a.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    r_a.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_a.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;
    let t_open = open_pos(
        &mut r_a,
        10 * SEC,
        "DOGEUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    let t_liq = t_open + 5 * SEC;
    r_a.process_event(&ev_book(
        t_liq,
        "DOGEUSDT",
        78 * E8,
        78 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    let px = 100 * E8;
    let tick = 100_000;
    let jump = px / 1_000;
    let obump = px / 250;
    r_a.process_event(&ev_book(
        t_liq + 1_794 * SEC,
        "DOGEUSDT",
        px,
        px + tick,
        bq0,
        bq0,
    ))?;
    r_a.process_event(&ev_obbo(t_liq + 1_794 * SEC, "DOGEUSDT", px, px + tick))?;
    r_a.process_event(&ev_book(
        t_liq + 1_795 * SEC,
        "DOGEUSDT",
        px + jump,
        px + jump + tick,
        bq0,
        4 * bq0,
    ))?;
    r_a.process_event(&ev_book(
        t_liq + 1_796 * SEC,
        "DOGEUSDT",
        px,
        px + tick,
        100 * E8,
        100 * E8,
    ))?;
    r_a.process_event(&ev_obbo(t_liq + 1_796 * SEC, "DOGEUSDT", px, px + tick))?;

    // Blocked at 29m59s (1799s)
    let t_1799 = t_liq + 1_799 * SEC;
    r_a.process_event(&ev_obbo(
        t_1799 - 15 * MS,
        "DOGEUSDT",
        px + obump,
        px + obump + tick,
    ))?;
    r_a.process_event(&ev_otrade(
        t_1799 - 10 * MS,
        "DOGEUSDT",
        Side::Long,
        px + obump,
        500 * E8,
    ))?;
    let mut p_blk = r_a.process_event(&ev_book(t_1799, "DOGEUSDT", px, px + tick, 200 * E8, E8))?;
    r_a.process_event(&ev_obbo(t_1799 + 10 * MS, "DOGEUSDT", px, px + tick))?;
    if let Some(p) = r_a.process_event(&ev_book(
        t_1799 + 990 * MS,
        "DOGEUSDT",
        px,
        px + tick,
        200 * E8,
        E8,
    ))? {
        p_blk = Some(p);
    }
    let p_blk = p_blk.ok_or("expected pulse at 1799s")?;
    let s_blk = &p_blk.snapshots[0];
    check(
        s_blk.liquidations_count == 1
            && s_blk.active_slots == 0
            && s_blk.resting_entries == 0
            && s_blk.veto_breakdown.slot_cap >= 1,
        &format!("DOGEUSDT must be blocked at 1799s (29m59s), got {s_blk:?}"),
    )?;

    // Accepted at exact 30m00s (1800s)
    let t_1800 = t_liq + 1_800 * SEC;
    r_a.process_event(&ev_obbo(
        t_1800 - 15 * MS,
        "DOGEUSDT",
        px + obump,
        px + obump + tick,
    ))?;
    r_a.process_event(&ev_otrade(
        t_1800 - 10 * MS,
        "DOGEUSDT",
        Side::Long,
        px + obump,
        500 * E8,
    ))?;
    r_a.process_event(&ev_book(t_1800, "DOGEUSDT", px, px + tick, bq1, E8))?;
    r_a.process_event(&ev_trade(
        t_1800 + 10 * MS,
        "DOGEUSDT",
        Side::Short,
        px,
        bq1 + 1_000 * E8,
    ))?;
    let p_ok = r_a
        .process_event(&ev_book(
            t_1800 + 2 * SEC,
            "DOGEUSDT",
            px,
            px + tick,
            bq0,
            bq0,
        ))?
        .ok_or("expected pulse at 1800s")?;
    check(
        p_ok.snapshots[0].active_slots == 1,
        "DOGEUSDT must be accepted at exact 1800s (30m00s)",
    )?;
    check(
        r_a.finish(0)?.global_max_abs_drift_e8 == 0,
        "Part A drift != 0",
    )?;

    // Part B: Open all 6 EXTRA_6 + 4 STANDARD_12 = 10 concurrent slots on M4_V1_POLICY (no E6_cap)
    let mut r_b = AblationRunner::with_policies_and_tiers(0.0, 1, vec![&M4_V1_POLICY], &[tier]);
    r_b.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    for (idx, sym) in UNIVERSE_18.iter().enumerate() {
        let tk = if *sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        r_b.process_event(&ev_spec((idx as i64) + 2, sym, tk, 10_000_000))?;
    }
    r_b.process_event(&ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_b.process_event(&ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut tb = 10 * SEC;
    let plan: [(&str, Side, i64, i64); 10] = [
        ("EDENUSDT", Side::Long, 100 * E8, 100_000),
        ("ENAUSDT", Side::Long, 100 * E8, 100_000),
        ("STRKUSDT", Side::Long, 100 * E8, 100_000),
        ("1000PEPEUSDT", Side::Short, E8, 10_000),
        ("AAVEUSDT", Side::Short, 100 * E8, 100_000),
        ("ALGOUSDT", Side::Short, 100 * E8, 100_000),
        ("SOLUSDT", Side::Long, 100 * E8, 100_000),
        ("SUIUSDT", Side::Long, 100 * E8, 100_000),
        ("AVAXUSDT", Side::Short, 100 * E8, 100_000),
        ("LINKUSDT", Side::Short, 100 * E8, 100_000),
    ];
    for (sym, side, spx, stk) in plan {
        tb = open_pos(&mut r_b, tb, sym, side, spx, stk, 2_000 * E8)? + 10 * SEC;
    }

    // 11th symbol must be rejected by MAX_TOTAL_SLOTS == 10
    let vetoes_before = r_b
        .process_event(&ev_book(
            tb + 2 * SEC,
            "SOLUSDT",
            100 * E8,
            100 * E8 + 100_000,
            bq0,
            bq0,
        ))?
        .ok_or("expected pulse at 10 slots")?
        .snapshots[0]
        .veto_breakdown
        .slot_cap;
    let _ = open_pos(
        &mut r_b,
        tb + 10 * SEC,
        "NEARUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    let p_10 = r_b
        .process_event(&ev_book(
            tb + 25 * SEC,
            "SOLUSDT",
            100 * E8,
            100 * E8 + 100_000,
            bq0,
            bq0,
        ))?
        .ok_or("expected pulse after 11th attempt")?;
    let s_10 = &p_10.snapshots[0];
    let open_syms: BTreeSet<&str> = p_10
        .open_positions
        .iter()
        .map(|o| o.symbol.as_str())
        .collect();
    check(
        s_10.active_slots == 10
            && s_10.active_longs == 5
            && s_10.active_shorts == 5
            && s_10.veto_breakdown.slot_cap > vetoes_before
            && EXTRA_6.iter().all(|sym| open_syms.contains(sym))
            && ["SOLUSDT", "SUIUSDT", "AVAXUSDT", "LINKUSDT"]
                .iter()
                .all(|sym| open_syms.contains(sym)),
        &format!("expected all 6 EXTRA_6 + 4 STANDARD_12 = 10 slots, got {open_syms:?}"),
    )?;
    check(
        r_b.finish(0)?.global_max_abs_drift_e8 == 0,
        "Part B drift != 0",
    )?;
    Ok(())
}

#[test]
fn test_tp_standard_preserved_and_post_close_emits_tier_names() -> TestResult {
    for arm in ArmId::ALL {
        let pol = policy_for(arm);
        for (sigma, exp) in [(15.0, 10.0), (20.0, 12.0), (40.0, 16.0)] {
            check(
                pol.resolve_tp_bps(sigma, None) == Some(exp),
                &format!("{arm:?} resolve_tp_bps({sigma}) != {exp}"),
            )?;
        }
        check(
            pol.resolve_tp_bps(20.0, Some(13.5)) == Some(13.5),
            &format!("{arm:?} must preserve existing TP"),
        )?;
    }

    let dir = TempDirGuard::new("v41b_post_close_tiers")?;
    let mut run =
        AblationRunner::with_policies_and_tiers(0.0, 60, vec![&M3_V1_POLICY], &CapitalTier::ALL);
    run.enable_vaults(&dir.0)?;
    for sym in ["BTCUSDT", "SOLUSDT"] {
        run.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    run.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // Open & TP-close SOLUSDT across all 4 tiers simultaneously
    let t_open = open_pos(
        &mut run,
        10 * SEC,
        "SOLUSDT",
        Side::Long,
        100 * E8,
        100_000,
        10_000 * E8,
    )?;
    let t_close = t_open + 6 * SEC;
    let tp_px = 100 * E8 + 17_000_000;
    let bq0 = 1_000 * E8;
    run.process_event(&ev_book(
        t_close,
        "SOLUSDT",
        tp_px,
        tp_px + 100_000,
        bq0,
        bq0,
    ))?;
    run.process_event(&ev_obbo(t_close, "SOLUSDT", tp_px, tp_px + 100_000))?;
    run.process_event(&ev_trade(
        t_close + 10 * MS,
        "SOLUSDT",
        Side::Long,
        tp_px + 100_000,
        50_000 * E8,
    ))?;

    // Trigger post-close BookL2 horizons across +15s .. +305s
    for step_s in [15_i64, 30, 60, 180, 305] {
        let mid_px = tp_px + step_s * 10_000;
        run.process_event(&ev_book(
            t_close + 10 * MS + step_s * SEC,
            "SOLUSDT",
            mid_px,
            mid_px + 100_000,
            bq0,
            bq0,
        ))?;
    }

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "post-close test zero drift failed",
    )?;

    let trades_raw = fs::read_to_string(dir.0.join("M3_CycleV1/trades.jsonl"))?;
    let events_raw = fs::read_to_string(dir.0.join("M3_CycleV1/events.jsonl"))?;
    check(
        !trades_raw.contains("Micro64")
            && !trades_raw.contains("Control2000")
            && !events_raw.contains("Micro64")
            && !events_raw.contains("Control2000"),
        "legacy tier names leaked into M3_CycleV1 logs",
    )?;

    let mut tp_tiers = BTreeSet::new();
    for line in trades_raw.lines().filter(|l| !l.trim().is_empty()) {
        let tr: VaultTradeRecord = serde_json::from_str(line)?;
        if tr.exit_reason == ExitReason::TakeProfitSv {
            tp_tiers.insert(tr.tier.to_string());
        }
    }
    let mut pc_tiers = BTreeSet::new();
    for line in events_raw.lines().filter(|l| !l.trim().is_empty()) {
        let ev: serde_json::Value = serde_json::from_str(line)?;
        if ev["event_type"] == "post_close_update" {
            let tier_s = ev["tier"]
                .as_str()
                .ok_or("missing tier in post_close_update")?
                .to_owned();
            check(
                ev["completed"] == true
                    && ev["mo_15s_bps"].is_f64()
                    && ev["mo_30s_bps"].is_f64()
                    && ev["mo_60s_bps"].is_f64()
                    && ev["mo_180s_bps"].is_f64()
                    && ev["mo_300s_bps"].is_f64(),
                &format!("incomplete post_close_update record: {ev}"),
            )?;
            pc_tiers.insert(tier_s);
        }
    }
    let expected_set: BTreeSet<String> = ["Tier100", "Tier200", "Tier1000", "Tier2000"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    check(
        tp_tiers == expected_set && pc_tiers == expected_set,
        &format!("expected all 4 Tier* names in TP={tp_tiers:?} & PostClose={pc_tiers:?}"),
    )?;
    Ok(())
}
