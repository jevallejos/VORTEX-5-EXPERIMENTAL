#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_runner::AblationRunner;
use vortex_alfa::application::ablation_vault_types::{VaultArmSummary, VaultTradeRecord};
use vortex_alfa::domain::arms::m1_anti_loss_sv::M1_POLICY;
use vortex_alfa::domain::arms::m1_cycle_variants::{M1_V1_POLICY, M1_V2_POLICY};
use vortex_alfa::domain::arms::m3_cycle_variants::{M3_V1_POLICY, M3_V2_POLICY};
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::m4_cycle_variants::{M4_V1_POLICY, M4_V2_POLICY};
use vortex_alfa::domain::arms::m4_m2_steroids_18::M4_POLICY;
use vortex_alfa::domain::arms::universes::ORACLE_SYMBOL;
use vortex_alfa::domain::arms::ArmPolicy;
use vortex_alfa::domain::cycle_flush::{
    compute_cycle_settlement, g_min_e8, is_protected_baby_red, ratio_bps_ceil, ratio_pct_f64,
    ratio_within_theta_bps, CycleEvalAction, CycleFlushState, CycleFlushVariant, CyclePhase,
    THETA_CAP_BPS,
};
use vortex_alfa::domain::signals::ablation_types::{
    CapitalTier, EntrySignal, ExitReason, LiveEvent, VetoLayer,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};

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

fn ev_fund(t: i64, sym: &str, rate: f64, mark_px: i64) -> LiveEvent {
    LiveEvent::FundingTick {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        funding_rate: rate,
        next_funding_ns: t + 8 * HOUR,
        mark_price_e8: mark_px,
        index_price_e8: 0,
        is_settlement: true,
    }
}

/// Submits an entry signal on `sym` (`side`) WITHOUT executing a counterparty fill trade (useful to probe cooldown vetoes without polluting 5s TFI).
fn probe_entry_signal_no_trade(
    run: &mut AblationRunner,
    t_sig: i64,
    sym: &str,
    side: Side,
    px: i64,
    tick: i64,
) -> TestResult {
    let t0 = t_sig - 5 * SEC - 20 * MS;
    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    let jump = px / 500;
    let obump = px / 250;
    let (ora_px, bids_sig, asks_sig) = match side {
        Side::Long => (px + obump, vec![[px, bq1]], vec![[px + tick, E8]]),
        Side::Short => (px - obump, vec![[px, E8]], vec![[px + tick, bq1]]),
    };
    let seq = [
        ev_obbo(t0, sym, px, px + tick),
        ev_book(t0, sym, px, px + tick, bq0, bq0),
        ev_book(t0 + SEC, sym, px + jump, px + jump + tick, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tick, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tick),
        ev_obbo(t_sig - 15 * MS, sym, ora_px, ora_px + tick),
        ev_otrade(t_sig - 10 * MS, sym, side, ora_px, 500 * E8),
        LiveEvent::BookL2 {
            recv_ns: t_sig,
            exch_ns: t_sig,
            symbol: sym.into(),
            bids: bids_sig,
            asks: asks_sig,
        },
        ev_obbo(t_sig + 20 * MS, sym, px, px + tick),
        ev_book(t_sig + 30 * MS, sym, px, px + tick, bq0, bq0),
    ];
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(())
}

/// Seeds volatility + positive Binance oracle and submits an entry on `sym` (`side`) at `t_sig`.
fn submit_entry_at_exact_sig(
    run: &mut AblationRunner,
    t_sig: i64,
    sym: &str,
    side: Side,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let t0 = t_sig - 5 * SEC - 20 * MS;
    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    let jump = px / 500;
    let obump = px / 250;
    let (ora_px, fill_side, bids_sig, asks_sig, fill_px) = match side {
        Side::Long => (
            px + obump,
            Side::Short,
            vec![[px, bq1]],
            vec![[px + tick, E8]],
            px,
        ),
        Side::Short => (
            px - obump,
            Side::Long,
            vec![[px, E8]],
            vec![[px + tick, bq1]],
            px + tick,
        ),
    };
    let seq = [
        ev_obbo(t0, sym, px, px + tick),
        ev_book(t0, sym, px, px + tick, bq0, bq0),
        ev_book(t0 + SEC, sym, px + jump, px + jump + tick, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tick, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tick),
        ev_obbo(t_sig - 15 * MS, sym, ora_px, ora_px + tick),
        ev_otrade(t_sig - 10 * MS, sym, side, ora_px, 500 * E8),
        LiveEvent::BookL2 {
            recv_ns: t_sig,
            exch_ns: t_sig,
            symbol: sym.into(),
            bids: bids_sig,
            asks: asks_sig,
        },
        ev_trade(t_sig + 10 * MS, sym, fill_side, fill_px, bq1 + fill_qty),
        ev_obbo(t_sig + 20 * MS, sym, px, px + tick),
        ev_book(t_sig + 30 * MS, sym, px, px + tick, bq0, bq0),
    ];
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t_sig + 30 * MS)
}

fn push_long_tp_win(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let mut t = submit_entry_at_exact_sig(
        run,
        t0 + 5 * SEC + 20 * MS,
        sym,
        Side::Long,
        px,
        tick,
        fill_qty,
    )?;
    t += 2 * SEC;
    let tp_px = px + (px * 17) / 10_000;
    run.process_event(&ev_book(
        t,
        sym,
        tp_px,
        tp_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(t, sym, tp_px, tp_px + tick))?;
    run.process_event(&ev_trade(
        t + 10 * MS,
        sym,
        Side::Long,
        tp_px + tick,
        10_000 * E8,
    ))?;
    t += 120 * SEC;
    run.process_event(&ev_book(t, sym, px, px + tick, 1_000 * E8, 1_000 * E8))?;
    run.process_event(&ev_obbo(t, sym, px, px + tick))?;
    Ok(t + SEC)
}

fn read_arm_trades(dir: &Path, vdir: &str) -> Result<Vec<VaultTradeRecord>, Box<dyn Error>> {
    let raw = fs::read_to_string(dir.join(vdir).join("trades.jsonl"))?;
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(Into::into))
        .collect()
}

fn read_arm_events(dir: &Path, vdir: &str) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    let raw = fs::read_to_string(dir.join(vdir).join("events.jsonl"))?;
    raw.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| serde_json::from_str(l).map_err(Into::into))
        .collect()
}

fn read_arm_summary(dir: &Path, vdir: &str) -> Result<VaultArmSummary, Box<dyn Error>> {
    serde_json::from_str(&fs::read_to_string(dir.join(vdir).join("summary.json"))?)
        .map_err(Into::into)
}

#[test]
fn redteam_1_no_zombie_stops_cycle_arms_vs_ref_control() -> TestResult {
    let policies: Vec<&'static dyn ArmPolicy> = vec![
        &M3_POLICY,
        &M3_V1_POLICY,
        &M3_V2_POLICY,
        &M1_POLICY,
        &M1_V1_POLICY,
        &M1_V2_POLICY,
        &M4_POLICY,
        &M4_V1_POLICY,
        &M4_V2_POLICY,
    ];
    let cycle_dirs = [
        "M3_CycleV1",
        "M3_CycleV2",
        "M1_CycleV1",
        "M1_CycleV2",
        "M4_CycleV1",
        "M4_CycleV2",
    ];
    let ref_dirs = ["M3_Ref", "M1_Ref", "M4_Ref"];

    // Branch A: Same-tick crash on DOGEUSDT (traded by M3/M1/M4) to dist_liq = 8.0% (-1144.5 bps -> 0.8855 * E8)
    let dir_a = TempDirGuard::new("v4_rt1a")?;
    let mut r_a = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        policies.clone(),
        &[CapitalTier::tier2000()],
    );
    r_a.enable_vaults(&dir_a.0)?;
    r_a.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    r_a.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;
    r_a.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_a.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let t = submit_entry_at_exact_sig(
        &mut r_a,
        15 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Long,
        E8,
        10_000,
        5_000 * E8,
    )?;
    let crash_8pct = 88_550_000_i64;
    r_a.process_event(&ev_book(
        t + 10 * SEC,
        "DOGEUSDT",
        crash_8pct,
        crash_8pct + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;
    r_a.process_event(&ev_book(
        t + 10 * SEC + 5 * MS,
        "DOGEUSDT",
        crash_8pct,
        crash_8pct + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;
    let sum_a = r_a.finish(0)?;
    check(sum_a.global_max_abs_drift_e8 == 0, "RT1A zero drift")?;

    for rdir in ref_dirs {
        let trs = read_arm_trades(&dir_a.0, rdir)?;
        check(
            trs.len() == 1 && trs[0].exit_reason == ExitReason::PruneEmergency,
            &format!("RT1A {rdir} must fire PruneEmergency at dist_liq=8%, got {trs:?}"),
        )?;
    }
    for cdir in cycle_dirs {
        let trs = read_arm_trades(&dir_a.0, cdir)?;
        check(
            trs.len() == 1 && trs[0].exit_reason == ExitReason::EndOfStreamMtm,
            &format!("RT1A {cdir} must emit 0 PruneEmergency at dist_liq=8%, got {trs:?}"),
        )?;
    }

    // Branch B: Chronic 24h + 700 bps (0.9300 * E8, dist_liq=12.445% > 10%, G < G_min so CycleFlush won't mask)
    let dir_b = TempDirGuard::new("v4_rt1b")?;
    let mut r_b =
        AblationRunner::with_policies_and_tiers(0.0, 0, policies, &[CapitalTier::tier2000()]);
    r_b.enable_vaults(&dir_b.0)?;
    r_b.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    r_b.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;
    r_b.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_b.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut tb = 10 * SEC;
    for _ in 0..22 {
        tb = push_long_tp_win(&mut r_b, tb, "DOGEUSDT", E8, 10_000, 5_000 * E8)?;
    }
    tb = submit_entry_at_exact_sig(
        &mut r_b,
        tb + 5 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Long,
        E8,
        10_000,
        150 * E8,
    )?;
    let chronic_px = 93_000_000_i64;
    let t_chr = tb + 24 * HOUR + 10 * SEC;
    r_b.process_event(&ev_book(
        t_chr,
        "DOGEUSDT",
        chronic_px,
        chronic_px + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;
    r_b.process_event(&ev_book(
        t_chr + 5 * MS,
        "DOGEUSDT",
        chronic_px,
        chronic_px + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;
    let sum_b = r_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "RT1B zero drift")?;

    for rdir in ref_dirs {
        let evs = read_arm_events(&dir_b.0, rdir)?;
        let chr_n = evs
            .iter()
            .filter(|e| e["action"] == "chronic_taker_close")
            .count();
        check(
            chr_n == 1,
            &format!("RT1B {rdir} must emit 1 chronic_taker_close, got {chr_n}"),
        )?;
    }
    for cdir in cycle_dirs {
        let trs = read_arm_trades(&dir_b.0, cdir)?;
        check(
            !trs.iter()
                .any(|x| x.exit_reason == ExitReason::PruneEmergency),
            &format!("RT1B {cdir} must emit 0 PruneEmergency on 24h + 700bps"),
        )?;
    }

    // Branch C: Universe isolation across M3_* (SOLUSDT), M1_* (ZETAUSDT), M4_* (EDENUSDT)
    let dir_c = TempDirGuard::new("v4_rt1c")?;
    let univ_policies: Vec<&'static dyn ArmPolicy> = vec![
        &M3_V1_POLICY,
        &M3_V2_POLICY,
        &M1_V1_POLICY,
        &M1_V2_POLICY,
        &M4_V1_POLICY,
        &M4_V2_POLICY,
    ];
    let mut r_c = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        univ_policies,
        &[CapitalTier::from_usd(64)],
    );
    r_c.enable_vaults(&dir_c.0)?;
    r_c.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    r_c.process_event(&ev_spec(2, "SOLUSDT", 100_000, 10_000_000))?;
    r_c.process_event(&ev_spec(3, "ZETAUSDT", 10_000, 10_000_000))?;
    r_c.process_event(&ev_spec(4, "EDENUSDT", 100_000, 10_000_000))?;
    r_c.process_event(&ev_obbo(5, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_c.process_event(&ev_otrade(
        6,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut tc = 10 * SEC;
    tc = push_long_tp_win(&mut r_c, tc, "SOLUSDT", 100 * E8, 100_000, 100 * E8)?;
    tc = push_long_tp_win(&mut r_c, tc, "ZETAUSDT", E8, 10_000, 1_000 * E8)?;
    let _ = push_long_tp_win(&mut r_c, tc, "EDENUSDT", 10 * E8, 100_000, 100 * E8)?;
    let sum_c = r_c.finish(0)?;
    check(sum_c.global_max_abs_drift_e8 == 0, "RT1C zero drift")?;

    for (cdir, exp_sym, forbidden_sym) in [
        ("M3_CycleV1", "SOLUSDT", "ZETAUSDT"),
        ("M3_CycleV2", "SOLUSDT", "EDENUSDT"),
        ("M1_CycleV1", "ZETAUSDT", "SOLUSDT"),
        ("M1_CycleV2", "ZETAUSDT", "SOLUSDT"),
        ("M4_CycleV1", "EDENUSDT", "ZETAUSDT"),
        ("M4_CycleV2", "SOLUSDT", "ZETAUSDT"),
    ] {
        let trs = read_arm_trades(&dir_c.0, cdir)?;
        check(
            trs.iter().any(|x| x.symbol == exp_sym)
                && !trs.iter().any(|x| x.symbol == forbidden_sym),
            &format!("RT1C {cdir}: expected {exp_sym} and forbidden {forbidden_sym}"),
        )?;
    }

    Ok(())
}

#[test]
fn redteam_2_real_5x_liq_and_isolated_bidirectional_30m_cooldown() -> TestResult {
    let dir = TempDirGuard::new("v4_rt2")?;
    let tiers = [CapitalTier::from_usd(500), CapitalTier::tier2000()];
    let cycle_policies: Vec<&'static dyn ArmPolicy> = vec![
        &M3_V1_POLICY,
        &M3_V2_POLICY,
        &M1_V1_POLICY,
        &M1_V2_POLICY,
        &M4_V1_POLICY,
        &M4_V2_POLICY,
    ];
    let mut run = AblationRunner::with_policies_and_tiers(0.0, 0, cycle_policies, &tiers);
    run.enable_vaults(&dir.0)?;
    run.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    run.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;
    run.process_event(&ev_spec(3, "UNIUSDT", 100_000, 10_000_000))?;
    run.process_event(&ev_obbo(4, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        5,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // Tier500 clip ~$164 -> 100% fill; Tier2000 clip ~$656 -> 66 DOGE = ~10% stub (<15%)
    let mut t = submit_entry_at_exact_sig(
        &mut run,
        15 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Long,
        E8,
        10_000,
        66 * E8,
    )?;
    // L0 PruneAntiStub closes ONLY Tier2000 stub at +31m; Tier500 stays open!
    t += 31 * MIN;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        E8,
        E8 + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;
    t += 65 * SEC;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        E8,
        E8 + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;

    // Crash DOGEUSDT past -1944.5 bps (dist_liq <= 0%: bid=80_540_000, ask=80_550_000 -> mid=-1945.5 bps) -> IsolatedLiquidation on Tier500 ONLY
    let t_liq = t + 10 * SEC;
    let liq_px = 80_540_000_i64;
    run.process_event(&ev_obbo(t_liq, "DOGEUSDT", liq_px, liq_px + 10_000))?;
    run.process_event(&ev_book(
        t_liq,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        5_000 * E8,
        5_000 * E8,
    ))?;

    // (a) Different tier of SAME arm (Tier2000 DOGEUSDT) enters & completes TP cleanly at t_liq + 90s (past 60s VolCap window while Tier500 is in 1800s cooldown)
    let _ = push_long_tp_win(
        &mut run,
        t_liq + 90 * SEC,
        "DOGEUSDT",
        liq_px,
        10_000,
        5_000 * E8,
    )?;
    // (b) Different symbol of SAME tier (Tier500 UNIUSDT) enters & completes TP cleanly at t_liq + 250s
    let _ = push_long_tp_win(
        &mut run,
        t_liq + 250 * SEC,
        "UNIUSDT",
        10 * E8,
        100_000,
        5_000 * E8,
    )?;

    // (c) Bidirectional block: Short at t_liq + 29m40s (1780s) & Long at exact t_liq + 29m59s (1799s) BOTH vetoed on (arm, Tier500, DOGEUSDT)
    probe_entry_signal_no_trade(
        &mut run,
        t_liq + 1_780 * SEC,
        "DOGEUSDT",
        Side::Short,
        liq_px,
        10_000,
    )?;
    let t_sig_29m59 = t_liq + 1_799 * SEC;
    let t_prep = t_sig_29m59 - 5 * SEC;
    let jump_u = liq_px / 500;
    let obump = liq_px / 250;
    run.process_event(&ev_obbo(t_prep, "DOGEUSDT", liq_px, liq_px + 10_000))?;
    run.process_event(&ev_book(
        t_prep,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        100 * E8,
        100 * E8,
    ))?;
    run.process_event(&ev_book(
        t_prep + SEC,
        "DOGEUSDT",
        liq_px + jump_u,
        liq_px + jump_u + 10_000,
        100 * E8,
        100 * E8,
    ))?;
    run.process_event(&ev_book(
        t_prep + 2 * SEC,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        100 * E8,
        100 * E8,
    ))?;
    run.process_event(&ev_obbo(
        t_prep + 2 * SEC,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
    ))?;
    // Clear previous OFI delta with identical flat baseline inside [t_sig_29m59 - 2s, t_sig_29m59]
    run.process_event(&ev_book(
        t_sig_29m59 - 100 * MS,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        100 * E8,
        100 * E8,
    ))?;
    run.process_event(&ev_obbo(
        t_sig_29m59 - 15 * MS,
        "DOGEUSDT",
        liq_px + obump,
        liq_px + obump + 10_000,
    ))?;
    run.process_event(&ev_otrade(
        t_sig_29m59 - 10 * MS,
        "DOGEUSDT",
        Side::Long,
        liq_px + obump,
        500 * E8,
    ))?;
    // Long signal at exact 29m59s (1799s): positive OFI (+199) -> valid signal -> blocked by cooldown!
    run.process_event(&ev_book(
        t_sig_29m59,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        200 * E8,
        E8,
    ))?;

    // (d) Exact unlock at t_liq + 30m00s (1800s): add +4800 positive OFI without negative reversion -> unlocks right at 1800s!
    let t_unlock = t_liq + 1_800 * SEC;
    run.process_event(&ev_book(
        t_unlock,
        "DOGEUSDT",
        liq_px,
        liq_px + 10_000,
        5_000 * E8,
        E8,
    ))?;
    run.process_event(&ev_trade(
        t_unlock + 10 * MS,
        "DOGEUSDT",
        Side::Short,
        liq_px,
        10_000 * E8,
    ))?;
    let tp_unlock = liq_px + (liq_px * 17) / 10_000;
    run.process_event(&ev_book(
        t_unlock + 2 * SEC,
        "DOGEUSDT",
        tp_unlock,
        tp_unlock + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_trade(
        t_unlock + 2 * SEC + 10 * MS,
        "DOGEUSDT",
        Side::Long,
        tp_unlock + 10_000,
        10_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "RT2 zero drift")?;

    for cdir in [
        "M3_CycleV1",
        "M3_CycleV2",
        "M1_CycleV1",
        "M1_CycleV2",
        "M4_CycleV1",
        "M4_CycleV2",
    ] {
        let trs = read_arm_trades(&dir.0, cdir)?;
        let asum = read_arm_summary(&dir.0, cdir)?;
        let t500_doge: Vec<_> = trs
            .iter()
            .filter(|x| x.tier == CapitalTier::from_usd(500) && x.symbol == "DOGEUSDT")
            .collect();
        let t500_uni: Vec<_> = trs
            .iter()
            .filter(|x| x.tier == CapitalTier::from_usd(500) && x.symbol == "UNIUSDT")
            .collect();
        let t2k_doge_tp = trs.iter().any(|x| {
            x.tier == CapitalTier::tier2000()
                && x.symbol == "DOGEUSDT"
                && x.exit_reason == ExitReason::TakeProfitSv
                && x.first_fill_ts_ns > t_liq
                && x.first_fill_ts_ns < t_liq + 150 * SEC
        });
        check(
            t500_doge.len() == 2
                && t500_doge[0].exit_reason == ExitReason::IsolatedLiquidation
                && t500_doge[1].exit_reason == ExitReason::TakeProfitSv
                && t500_doge[1].signal_ts_ns == t_unlock
                && asum.tiers[0].veto_breakdown.slot_cap >= 2
                && t500_uni.len() == 1
                && t500_uni[0].exit_reason == ExitReason::TakeProfitSv
                && t2k_doge_tp,
            &format!(
                "RT2 {cdir}: Tier500 liq+30m cooldown isolation failed: t500_doge={t500_doge:?} uni={t500_uni:?}"
            ),
        )?;
    }
    Ok(())
}

#[test]
fn redteam_3_preserved_l0_antistub_and_l1_breakeven_decay_on_cycle_arms() -> TestResult {
    let cycle_policies: Vec<&'static dyn ArmPolicy> = vec![
        &M3_V1_POLICY,
        &M3_V2_POLICY,
        &M1_V1_POLICY,
        &M1_V2_POLICY,
        &M4_V1_POLICY,
        &M4_V2_POLICY,
    ];
    let cycle_dirs = [
        "M3_CycleV1",
        "M3_CycleV2",
        "M1_CycleV1",
        "M1_CycleV2",
        "M4_CycleV1",
        "M4_CycleV2",
    ];

    // Part A: L0 AntiStub across all 6 V4.1 Cycle arms (10% fill < 15%, age > 30m -> PruneAntiStub)
    let dir_a = TempDirGuard::new("v4_rt3a")?;
    let mut r_a = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        cycle_policies.clone(),
        &[CapitalTier::tier2000()],
    );
    r_a.enable_vaults(&dir_a.0)?;
    r_a.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    r_a.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;
    r_a.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_a.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut t = submit_entry_at_exact_sig(
        &mut r_a,
        15 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Long,
        E8,
        10_000,
        66 * E8, // ~10% of $656 clip -> stub
    )?;
    t += 31 * MIN;
    r_a.process_event(&ev_book(
        t,
        "DOGEUSDT",
        99_980_000,
        99_990_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    t += 65 * SEC;
    r_a.process_event(&ev_book(
        t,
        "DOGEUSDT",
        99_980_000,
        99_990_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    t += 10 * MS;
    r_a.process_event(&ev_book(
        t,
        "DOGEUSDT",
        99_980_000,
        99_990_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum_a = r_a.finish(0)?;
    check(sum_a.global_max_abs_drift_e8 == 0, "RT3A zero drift")?;

    for cdir in cycle_dirs {
        let trs = read_arm_trades(&dir_a.0, cdir)?;
        let evs = read_arm_events(&dir_a.0, cdir)?;
        check(
            trs.len() == 1
                && trs[0].exit_reason == ExitReason::PruneAntiStub
                && trs[0].prune_rule == "AntiStub"
                && evs.iter().any(|e| e["action"] == "maker_bbo_evict")
                && evs.iter().any(|e| e["action"] == "taker_fallback_close"),
            &format!("RT3A {cdir}: L0 PruneAntiStub failed: {trs:?}"),
        )?;
    }

    // Part B: L1 Breakeven-Decay (> 8h, MAE > 120 bps -> passive +4 bps + funding, NEVER closes red via L1)
    let dir_b = TempDirGuard::new("v4_rt3b")?;
    let mut r_b =
        AblationRunner::with_policies_and_tiers(0.0, 0, cycle_policies, &[CapitalTier::tier2000()]);
    r_b.enable_vaults(&dir_b.0)?;
    r_b.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    r_b.process_event(&ev_spec(2, "DOGEUSDT", 100_000, 10_000_000))?;
    r_b.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    r_b.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut tb = submit_entry_at_exact_sig(
        &mut r_b,
        15 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Long,
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    // Pay +2.0 bps funding cost
    tb += SEC;
    r_b.process_event(&ev_fund(tb, "DOGEUSDT", 0.0002, 100 * E8))?;
    // Push MAE to -150 bps (> 120 bps threshold)
    tb += SEC;
    r_b.process_event(&ev_book(
        tb,
        "DOGEUSDT",
        98 * E8 + 50_000_000,
        98 * E8 + 50_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    // Advance 8h05m with price STILL red (99.80 -> L1 moves TP to +4 bps + 2 bps = 100.06, never closes red!)
    tb += 8 * HOUR + 5 * MIN;
    r_b.process_event(&ev_book(
        tb,
        "DOGEUSDT",
        99 * E8 + 80_000_000,
        99 * E8 + 80_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    // Advance another 1h still below breakeven TP (100.03 < 100.06 -> stays open)
    tb += HOUR;
    r_b.process_event(&ev_book(
        tb,
        "DOGEUSDT",
        100 * E8 + 3_000_000,
        100 * E8 + 3_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    // Bounce to 100.08 -> passive Maker fill right at breakeven+4bps+funding (100.06)!
    tb += 10 * SEC;
    r_b.process_event(&ev_book(
        tb,
        "DOGEUSDT",
        100 * E8 + 7_000_000,
        100 * E8 + 7_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    r_b.process_event(&ev_trade(
        tb + 10 * MS,
        "DOGEUSDT",
        Side::Long,
        100 * E8 + 8_000_000,
        10_000 * E8,
    ))?;
    let sum_b = r_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "RT3B zero drift")?;

    for cdir in cycle_dirs {
        let trs = read_arm_trades(&dir_b.0, cdir)?;
        let evs = read_arm_events(&dir_b.0, cdir)?;
        check(
            trs.len() == 1
                && trs[0].exit_reason == ExitReason::TakeProfitSv
                && trs[0].prune_rule == "BreakevenDecay"
                && trs[0].exit_px_e8 >= 100 * E8 + 6_000_000
                && trs[0].net_e8 >= -100_000
                && evs.iter().any(|e| e["rule"] == "BreakevenDecay"),
            &format!("RT3B {cdir}: L1 BreakevenDecay failed: {trs:?}"),
        )?;
    }

    Ok(())
}

#[test]
fn redteam_4_v41_two_state_fsm_no_entry_freeze_and_baby_vs_mature_flush() -> TestResult {
    // 4a: Unit proof that V4.1 CycleFlushState has strictly 2 states (Locked24h <-> Watching),
    // enforces Baby Immunity on all-baby books, and settles directly via StartTakerExec.
    let w_op = 2_000 * E8_128; // G_min = $20
    let t0 = 1_000 * SEC;
    for var in [CycleFlushVariant::V1, CycleFlushVariant::V2] {
        let mut fsm = CycleFlushState::new(var);
        fsm.on_operational_delta(200 * E8_128);
        check(
            fsm.evaluate(t0, w_op, 0, 0, 0, false) == CycleEvalAction::None
                && fsm.phase == CyclePhase::Locked24h,
            "init must stay Locked24h",
        )?;
        // Even with 10% W_op gain and 0 reds before 24h, stays strictly Locked24h
        check(
            fsm.evaluate(t0 + HOUR_24 - MIN, w_op, 0, 0, 0, false) == CycleEvalAction::None
                && fsm.phase == CyclePhase::Locked24h,
            "pre-24h must remain Locked24h without early exit",
        )?;
        let t24 = t0 + HOUR_24;
        // At >=24h with ONLY baby reds (total_reds=1, mature_reds=0) -> Watching, CycleEvalAction::None
        check(
            fsm.evaluate(t24, w_op, 1, 0, 0, false) == CycleEvalAction::None
                && fsm.phase == CyclePhase::Watching,
            "all-baby red book must stay Watching without flush",
        )?;
        // With flush_in_progress=true, does not re-trigger StartTakerExec
        check(
            fsm.evaluate(t24 + SEC, w_op, 1, 1, 4 * E8_128, true) == CycleEvalAction::None
                && fsm.phase == CyclePhase::Watching,
            "flush_in_progress=true must suppress duplicate StartTakerExec",
        )?;
        // Mature red within theta triggers StartTakerExec while remaining in Watching
        check(
            fsm.evaluate(t24 + 2 * SEC, w_op, 1, 1, 4 * E8_128, false)
                == CycleEvalAction::StartTakerExec
                && fsm.phase == CyclePhase::Watching,
            "mature red within theta must trigger StartTakerExec",
        )?;
        let cset = fsm.settle_and_complete(t24 + 3 * SEC, w_op, w_op + 196 * E8_128, -4 * E8_128);
        check(
            fsm.phase == CyclePhase::Locked24h
                && fsm.cycles_completed == 1
                && fsm.cycle_op_gain_e8 == 0
                && cset.vault_transfer_e8 == 98 * E8_128,
            "settle_and_complete must reset to Locked24h and transfer 50% of net_post",
        )?;
    }
    check(
        CyclePhase::Locked24h.as_str() == "LOCKED_24H"
            && CyclePhase::Watching.as_str() == "WATCHING"
            && is_protected_baby_red(29 * MIN + 59 * SEC, -249_000_000, 100 * E8_128)
            && !is_protected_baby_red(30 * MIN, -10_000_000, 100 * E8_128)
            && !is_protected_baby_red(10 * MIN, -250_000_000, 100 * E8_128),
        "2-state phase strings or Baby Immunity boundary mismatch",
    )?;

    // 4b + 4c E2E on M4_V2_POLICY (rtt_ms=5.0, pulse_secs=600):
    // - Mature red AVAXUSDT (>= 30m) closes via CycleFlushV2
    // - Baby red NEARUSDT (< 30m & -40 bps > -250 bps) is SPARED (babies_spared == 1)
    // - Green SUIUSDT (+9 bps) stays open
    // - No entry_freeze: resting LINKUSDT placed 500ms before flush stays resting across trigger & fills;
    //   new XRPUSDT placed DURING flush (flush_in_progress=true) & ADAUSDT placed AFTER flush both fill!
    let dir = TempDirGuard::new("v4_rt4_e2e")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        5.0,
        600,
        vec![&M4_V2_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;
    for sym in [
        "BTCUSDT", "SOLUSDT", "AVAXUSDT", "NEARUSDT", "SUIUSDT", "LINKUSDT",
    ] {
        run.process_event(&ev_spec(1, sym, 100_000, 10_000_000))?;
    }
    for sym in ["XRPUSDT", "ADAUSDT"] {
        run.process_event(&ev_spec(1, sym, 10_000, 10_000_000))?;
    }
    run.process_event(&ev_obbo(2, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let t_start = 10 * SEC;
    let mut t = t_start;
    for _ in 0..45 {
        t = push_long_tp_win(&mut run, t, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    }
    // Open mature red AVAXUSDT (2.0 AVAX @ 100.00 -> 99.60, -40 bps, >22h old at flush)
    t = submit_entry_at_exact_sig(
        &mut run,
        t + 10 * SEC,
        "AVAXUSDT",
        Side::Long,
        100 * E8,
        100_000,
        200_000_000,
    )?;
    t += 2 * SEC;
    run.process_event(&ev_book(
        t,
        "AVAXUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let t_flush = t_start + HOUR_24;
    // Sync pulse cadence so t_flush - 600s emits a pulse, guaranteeing an exact pulse at t_flush
    run.process_event(&ev_book(
        t_flush - 1_200 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Open baby red NEARUSDT (15m < 30m before t_flush, -40 bps > -250 bps -> SPARED!)
    let t_near = submit_entry_at_exact_sig(
        &mut run,
        t_flush - 900 * SEC,
        "NEARUSDT",
        Side::Long,
        100 * E8,
        100_000,
        200_000_000,
    )?;
    run.process_event(&ev_book(
        t_near + SEC,
        "NEARUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Open green Short SUIUSDT (10m before t_flush, +9 bps -> GREEN & stays open, keeps side balance neutral)
    let t_sui = submit_entry_at_exact_sig(
        &mut run,
        t_flush - 620 * SEC,
        "SUIUSDT",
        Side::Short,
        100 * E8,
        100_000,
        200_000_000,
    )?;
    run.process_event(&ev_book(
        t_sui + SEC,
        "SUIUSDT",
        99 * E8 + 91_000_000,
        99 * E8 + 91_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_book(
        t_flush - 600 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Interleave resting LINKUSDT entry (signal at t_flush - 500ms) and during-flush XRPUSDT entry (signal at t_flush + 2ms)
    let bq0 = 1_000 * E8;
    let bq1 = 5_000 * E8;
    let link_px = 15 * E8;
    let link_tick = 100_000;
    let xrp_px = 2 * E8;
    let xrp_tick = 10_000;
    let pre_seq = [
        ev_obbo(
            t_flush - 5_520 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
        ),
        ev_book(
            t_flush - 5_520 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
            bq0,
            bq0,
        ),
        ev_obbo(t_flush - 5_018 * MS, "XRPUSDT", xrp_px, xrp_px + xrp_tick),
        ev_book(
            t_flush - 5_018 * MS,
            "XRPUSDT",
            xrp_px,
            xrp_px + xrp_tick,
            bq0,
            bq0,
        ),
        ev_book(
            t_flush - 4_520 * MS,
            "LINKUSDT",
            link_px + link_px / 500,
            link_px + link_px / 500 + link_tick,
            bq0,
            bq0,
        ),
        ev_book(
            t_flush - 4_018 * MS,
            "XRPUSDT",
            xrp_px + xrp_px / 500,
            xrp_px + xrp_px / 500 + xrp_tick,
            bq0,
            bq0,
        ),
        ev_book(
            t_flush - 3_520 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
            bq0,
            bq0,
        ),
        ev_obbo(
            t_flush - 3_520 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
        ),
        ev_book(
            t_flush - 3_018 * MS,
            "XRPUSDT",
            xrp_px,
            xrp_px + xrp_tick,
            bq0,
            bq0,
        ),
        ev_obbo(t_flush - 3_018 * MS, "XRPUSDT", xrp_px, xrp_px + xrp_tick),
        ev_obbo(
            t_flush - 515 * MS,
            "LINKUSDT",
            link_px + link_px / 250,
            link_px + link_px / 250 + link_tick,
        ),
        ev_otrade(
            t_flush - 510 * MS,
            "LINKUSDT",
            Side::Long,
            link_px + link_px / 250,
            500 * E8,
        ),
        ev_book(
            t_flush - 500 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
            bq1,
            E8,
        ),
        ev_obbo(
            t_flush - 13 * MS,
            "XRPUSDT",
            xrp_px + xrp_px / 250,
            xrp_px + xrp_px / 250 + xrp_tick,
        ),
        ev_otrade(
            t_flush - 10 * MS,
            "XRPUSDT",
            Side::Long,
            xrp_px + xrp_px / 250,
            500 * E8,
        ),
    ];
    for ev in &pre_seq {
        run.process_event(ev)?;
    }

    // Trigger CycleFlushV2 at exact t_flush -> emits pulse with WATCHING & resting LINKUSDT intact (no entry_freeze!)
    let p_flush = run
        .process_event(&ev_book(
            t_flush,
            "AVAXUSDT",
            99 * E8 + 60_000_000,
            99 * E8 + 60_100_000,
            1_000 * E8,
            1_000 * E8,
        ))?
        .ok_or("expected pulse at exact t_flush")?;
    let flush_tel = p_flush.snapshots[0]
        .cycle_flush
        .as_ref()
        .ok_or("missing cycle_flush telemetry at t_flush")?;
    check(
        flush_tel.cycle_state == "WATCHING"
            && p_flush.snapshots[0].resting_entries == 1
            && flush_tel.red_positions_count == 1
            && flush_tel.babies_spared == 1,
        &format!(
            "expected WATCHING + resting_entries=1 + 1 mature + 1 baby spared, got rest={} tel={flush_tel:?}",
            p_flush.snapshots[0].resting_entries
        ),
    )?;

    // Place new XRPUSDT entry DURING flush (while AVAXUSDT TakerClose is in-flight for 5ms RTT!)
    run.process_event(&ev_book(
        t_flush + 2 * MS,
        "XRPUSDT",
        xrp_px,
        xrp_px + xrp_tick,
        bq1,
        E8,
    ))?;

    // Release AVAXUSDT TakerClose & settle Cycle 1 at +10ms, then fill pre-flush LINKUSDT & during-flush XRPUSDT
    let post_seq = [
        ev_book(
            t_flush + 10 * MS,
            "AVAXUSDT",
            99 * E8 + 60_000_000,
            99 * E8 + 60_100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_trade(
            t_flush + 12 * MS,
            "LINKUSDT",
            Side::Short,
            link_px,
            bq1 + 4_500_000_000,
        ),
        ev_trade(
            t_flush + 14 * MS,
            "XRPUSDT",
            Side::Short,
            xrp_px,
            bq1 + 350 * E8,
        ),
        ev_obbo(t_flush + 20 * MS, "LINKUSDT", link_px, link_px + link_tick),
        ev_book(
            t_flush + 20 * MS,
            "LINKUSDT",
            link_px,
            link_px + link_tick,
            bq0,
            bq0,
        ),
        ev_obbo(t_flush + 22 * MS, "XRPUSDT", xrp_px, xrp_px + xrp_tick),
        ev_book(
            t_flush + 22 * MS,
            "XRPUSDT",
            xrp_px,
            xrp_px + xrp_tick,
            bq0,
            bq0,
        ),
    ];
    for ev in &post_seq {
        run.process_event(ev)?;
    }

    // Also submit & fill a new ADAUSDT entry AFTER flush completes
    let _ = submit_entry_at_exact_sig(
        &mut run,
        t_flush + 20 * SEC,
        "ADAUSDT",
        Side::Short,
        E8,
        10_000,
        700 * E8,
    )?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "RT4 E2E zero drift")?;

    // Verify regime_1m.jsonl only ever recorded LOCKED_24H or WATCHING
    let reg_raw = fs::read_to_string(dir.0.join("M4_CycleV2/regime_1m.jsonl"))?;
    for line in reg_raw.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line)?;
        let st = v["tiers"][0]["cycle_flush"]["cycle_state"]
            .as_str()
            .ok_or("missing cycle_state in regime_1m")?;
        check(
            st == "LOCKED_24H" || st == "WATCHING",
            &format!("unexpected V4.1 cycle_state in regime_1m: {st}"),
        )?;
    }

    let trs = read_arm_trades(&dir.0, "M4_CycleV2")?;
    let evs = read_arm_events(&dir.0, "M4_CycleV2")?;
    let cf = evs
        .iter()
        .find(|e| e["event_type"] == "cycle_flush")
        .ok_or("missing RT4 CycleFlush event")?;
    let reds_closed = cf["reds_closed"].as_u64().ok_or("reds_closed")?;
    let babies_spared = cf["babies_spared"].as_u64().ok_or("babies_spared")?;
    let tf = cf["taker_fills"].as_u64().ok_or("taker_fills")?;
    let cf_drift = i128::from(cf["drift_e8"].as_i64().ok_or("drift_e8")?);
    let np = i128::from(cf["net_post_e8"].as_i64().ok_or("net_post_e8")?);
    let vt = i128::from(
        cf["vault_transfer_e8"]
            .as_i64()
            .ok_or("vault_transfer_e8")?,
    );

    let avax = trs
        .iter()
        .find(|x| x.symbol == "AVAXUSDT")
        .ok_or("missing AVAX")?;
    let near = trs
        .iter()
        .find(|x| x.symbol == "NEARUSDT")
        .ok_or("missing NEAR")?;
    let sui = trs
        .iter()
        .find(|x| x.symbol == "SUIUSDT")
        .ok_or("missing SUI")?;
    let link = trs
        .iter()
        .find(|x| x.symbol == "LINKUSDT")
        .ok_or("missing LINK")?;
    let xrp = trs
        .iter()
        .find(|x| x.symbol == "XRPUSDT")
        .ok_or("missing XRP")?;
    let ada = trs
        .iter()
        .find(|x| x.symbol == "ADAUSDT")
        .ok_or("missing ADA")?;

    check(
        reds_closed == 1
            && babies_spared == 1
            && tf == 1
            && cf_drift == 0
            && vt == np / 2
            && avax.exit_reason == ExitReason::CycleFlushV2
            && near.exit_reason == ExitReason::EndOfStreamMtm
            && sui.exit_reason == ExitReason::EndOfStreamMtm
            && link.signal_ts_ns == t_flush - 500 * MS
            && link.first_fill_ts_ns == t_flush + 12 * MS
            && link.exit_reason == ExitReason::EndOfStreamMtm
            && xrp.signal_ts_ns == t_flush + 2 * MS
            && xrp.first_fill_ts_ns == t_flush + 14 * MS
            && xrp.exit_reason == ExitReason::EndOfStreamMtm
            && ada.signal_ts_ns > t_flush
            && ada.exit_reason == ExitReason::EndOfStreamMtm,
        "RT4 E2E no-freeze + baby-vs-mature flush check failed",
    )?;
    Ok(())
}

#[test]
fn redteam_5_pathological_guards_zero_panic_nan_overflow_drift() -> TestResult {
    // 1. Domain boundary guards: G=0, G<0, W_op=0, W_op<0, N_red=999, Baby Immunity, huge i128, negative liq_debt
    check(
        g_min_e8(CycleFlushVariant::V1, 0) == i128::MAX
            && g_min_e8(CycleFlushVariant::V2, -500) == i128::MAX
            && g_min_e8(CycleFlushVariant::V1, 100 * E8_128) == E8_128
            && CapitalTier::from_usd(64).label() == "Tier64",
        "W_op <= 0 must sentinel g_min cleanly without overflow",
    )?;
    check(
        ratio_bps_ceil(100, 0).is_none()
            && ratio_bps_ceil(100, -50).is_none()
            && ratio_bps_ceil(0, 100) == Some(0)
            && ratio_bps_ceil(-50, 100) == Some(0),
        "ratio_bps_ceil must handle G <= 0 and L <= 0 safely",
    )?;
    check(
        !ratio_within_theta_bps(100, 0, 1_500)
            && !ratio_within_theta_bps(100, -1, 1_500)
            && ratio_within_theta_bps(0, 1, 0),
        "ratio_within_theta must reject non-positive G",
    )?;
    check(
        !is_protected_baby_red(-1, -100, 100 * E8_128)
            && !is_protected_baby_red(10 * MIN, -100, 0)
            && !is_protected_baby_red(10 * MIN, -100, -500)
            && !is_protected_baby_red(10 * MIN, 0, 100 * E8_128)
            && !is_protected_baby_red(10 * MIN, 500, 100 * E8_128)
            && !is_protected_baby_red(30 * MIN, -100, 100 * E8_128)
            && !is_protected_baby_red(10 * MIN, -250_000_000, 100 * E8_128)
            && is_protected_baby_red(10 * MIN, -249_000_000, 100 * E8_128),
        "is_protected_baby_red pathological boundary checks failed",
    )?;

    let big = i128::MAX / 2;
    let big_l = i128::MAX / 4;
    let _ = ratio_bps_ceil(big_l, big);
    let _ = ratio_within_theta_bps(big_l, big, THETA_CAP_BPS);
    let pct_huge = ratio_pct_f64(big, 1);
    check(
        pct_huge.is_finite() && (pct_huge - 9999.99).abs() < 1e-9,
        "ratio_pct_f64 must clamp huge ratios cleanly without Inf/NaN",
    )?;
    let big_set = compute_cycle_settlement(big, big, big, -big_l, -999_999 * E8_128);
    check(
        big_set.debt_paid_e8 == 0
            && big_set.liq_debt_after_e8 == 0
            && big_set.vault_transfer_e8 >= 0
            && big_set.actual_red_cost_e8 == big_l
            && big_set.net_post_e8 == big - big_l
            && big_set.capital_retained_e8 == big_set.net_post_e8 - big_set.vault_transfer_e8,
        "huge i128 + negative liq_debt settlement conservation without overflow",
    )?;
    let big_debt_set = compute_cycle_settlement(big, big + big_l, big, -big_l, big);
    check(
        big_debt_set.debt_paid_e8 == big - big_l
            && big_debt_set.liq_debt_after_e8 == big_l
            && big_debt_set.vault_transfer_e8 == 0,
        "huge i128 liq_debt carve-out check failed",
    )?;

    // 2. VolCap NaN / +INFINITY / -INFINITY / boundary checks on Cycle arms vs Ref arms
    let base_sig = EntrySignal {
        symbol: "DOGEUSDT".into(),
        side: Side::Long,
        score_3f: 0.80,
        ofi_l1: 0.90,
        tfi_5s: 0.80,
        l2_geom: 0.80,
        u_bps: 5.0,
        binance_tfi_5s: 0.50,
        eta_t: 0.10,
        deta_dt: 0.0,
        r_signed: 0.50,
        spread_bps: 1.0,
        sigma_60s_bps: 20.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: E8,
        ask_e8: E8 + 10_000,
        bid_qty_e8: 100 * E8,
        ask_qty_e8: 100 * E8,
    };
    let cycle_pols: [&'static dyn ArmPolicy; 6] = [
        &M3_V1_POLICY,
        &M3_V2_POLICY,
        &M1_V1_POLICY,
        &M1_V2_POLICY,
        &M4_V1_POLICY,
        &M4_V2_POLICY,
    ];
    for pol in cycle_pols {
        for bad_sig in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, 120.0001] {
            let mut sig = base_sig.clone();
            sig.sigma_60s_bps = bad_sig;
            let res = pol.check_entry(&sig, 0, 0, false);
            check(
                res.is_err_and(|v| v.layer == VetoLayer::VolCap),
                &format!("VolCap failed to reject sigma_60s_bps={bad_sig}"),
            )?;
        }
        let mut ok_sig = base_sig.clone();
        ok_sig.sigma_60s_bps = 120.0;
        check(
            pol.check_entry(&ok_sig, 0, 0, false).is_ok(),
            "sigma_60s_bps == 120.0 must pass VolCap",
        )?;
    }
    for ref_pol in [&M3_POLICY as &dyn ArmPolicy, &M1_POLICY, &M4_POLICY] {
        let mut high_sig = base_sig.clone();
        high_sig.sigma_60s_bps = 200.0;
        check(
            ref_pol.check_entry(&high_sig, 0, 0, false).is_ok(),
            "Ref arms must NOT enforce VolCap at 200.0 bps",
        )?;
        for bad_sig in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut sig = base_sig.clone();
            sig.sigma_60s_bps = bad_sig;
            check(
                ref_pol
                    .check_entry(&sig, 0, 0, false)
                    .is_err_and(|v| v.layer == VetoLayer::Friction),
                "Ref arms must reject non-finite sigma via Friction without panic",
            )?;
        }
    }

    // 3. Backward timestamps & N_red = 999 on CycleFlushState::evaluate across V1 and V2
    for var in [CycleFlushVariant::V1, CycleFlushVariant::V2] {
        let mut st = CycleFlushState::new(var);
        let t_anchor = 50_000 * SEC;
        st.on_operational_delta(-100 * E8_128);
        st.evaluate(t_anchor, 0, 999, 999, 50 * E8_128, false);
        // Feed backward timestamp (< t_anchor), then jump forward > 56h, then backward again
        for &(ts, w, delta_g, l) in &[
            (t_anchor - 10 * HOUR, 0, 0, 50 * E8_128),
            (
                t_anchor + 24 * HOUR,
                2_000 * E8_128,
                100 * E8_128,
                50 * E8_128,
            ),
            (
                t_anchor + 60 * HOUR,
                2_000 * E8_128,
                -5 * E8_128,
                999 * E8_128,
            ),
            (
                t_anchor + 10 * HOUR,
                2_000 * E8_128,
                15 * E8_128,
                999 * E8_128,
            ),
            (t_anchor + 70 * HOUR, 2_000 * E8_128, 0, big_l),
        ] {
            st.on_operational_delta(delta_g);
            let act = st.evaluate(ts, w, 999, 999, l, false);
            check(
                act == CycleEvalAction::None && st.limbo_ns >= 0,
                &format!(
                    "{var:?} pathological input triggered unexpected transition or negative limbo"
                ),
            )?;
            let tel = st.telemetry(ts, w, 0, 999, 0, l);
            check(
                tel.cycle_elapsed_secs.is_finite()
                    && tel.cycle_elapsed_h.is_finite()
                    && tel.ratio_pct.is_finite()
                    && tel.theta_pct.is_finite()
                    && tel.limbo_secs.is_finite()
                    && tel.limbo_hours.is_finite()
                    && tel.theta_bps.is_none_or(|tb| tb <= THETA_CAP_BPS),
                &format!("{var:?} telemetry non-finite or exceeded cap: {tel:?}"),
            )?;
        }
    }

    // 4. End-to-end AblationRunner with M1_V1_POLICY, M3_V1_POLICY, M4_V2_POLICY & CapitalTier::tier100(),
    // backward timestamps & huge price swings -> 0 drift, 0 NaN/panic
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY, &M3_V1_POLICY, &M4_V2_POLICY],
        &[CapitalTier::tier100()],
    );
    run.process_event(&ev_spec(1, "BTCUSDT", 100_000, 100_000))?;
    run.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;
    run.process_event(&ev_obbo(10 * SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_book(
        10 * SEC,
        "DOGEUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_book(
        5 * SEC,
        "DOGEUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?; // backward ts!
    run.process_event(&ev_book(
        10 * SEC + 36 * HOUR,
        "DOGEUSDT",
        500 * E8,
        500 * E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?; // huge price swing!
    run.process_event(&ev_book(
        10 * SEC + 72 * HOUR,
        "DOGEUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0
            && sum.portfolios.len() == 3
            && sum
                .portfolios
                .iter()
                .all(|p| p.max_abs_drift_e8 == 0 && p.win_rate.is_finite()),
        "RT5 pathological runner drift/finite check failed",
    )?;

    Ok(())
}
