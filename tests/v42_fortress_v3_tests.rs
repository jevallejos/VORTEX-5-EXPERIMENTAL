#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeSet;
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_market_1m::{Market1mRecord, OpenSnap15mRecord};
use vortex_alfa::application::ablation_runner::{AblationRunner, AblationSummary, M_CUM_REF};
use vortex_alfa::application::ablation_storm_shield::{
    StormShieldTracker, STORM_SHIELD_ACTIVATE_MED4H_BPS, STORM_SHIELD_BUCKET_NS,
    STORM_SHIELD_RELEASE_MED2H_BPS, STORM_SHIELD_WINDOW_2H_MIN, STORM_SHIELD_WINDOW_4H_MIN,
};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultLatestState, VaultRegimeRecord, VaultSummaryAll,
    VaultTradeRecord,
};
use vortex_alfa::domain::arms::fortress_v3_variants::{
    M1_FORTRESS_V3_POLICY, M4_FORTRESS_V3_POLICY,
};
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::m2_steroids_core::HYPER1200_CAP_WOP_SCALED;
use vortex_alfa::domain::arms::m4_cycle_variants::M4_V1_POLICY;
use vortex_alfa::domain::arms::universes::{
    all_v13_tradeable_union, HIVOL_12, ORACLE_SYMBOL, STANDARD_12, UNIVERSE_18,
};
use vortex_alfa::domain::arms::{active_arm_registry, policy_for, ArmPolicy, ACTIVE_ARMS};
use vortex_alfa::domain::cycle_flush::CycleFlushVariant;
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, LiveEvent,
};
use vortex_alfa::domain::stats::t_crit_holm;
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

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
        let ns = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let p = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), ns));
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

fn seed_24_specs(run: &mut AblationRunner) -> TestResult {
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    for (idx, sym) in all_v13_tradeable_union().iter().enumerate() {
        let tk = if *sym == "ZETAUSDT" || *sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        run.process_event(&ev_spec((idx as i64) + 2, sym, tk, 1_000_000))?;
    }
    run.process_event(&ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;
    Ok(())
}

fn open_long(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 1_000 * E8;
    let bq1 = 10_000 * E8;
    let jump = (px / 1_000).max(tick);
    let obump = (px / 250).max(tick);
    for ev in [
        ev_obbo(t0, sym, px, px + tick),
        ev_book(t0, sym, px, px + tick, bq0, bq0),
        ev_book(t0 + SEC, sym, px + jump, px + jump + tick, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tick, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tick),
        ev_obbo(t0 + 5 * SEC + 5 * MS, sym, px + obump, px + obump + tick),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            Side::Long,
            px + obump,
            500 * E8,
        ),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + tick, bq1, E8),
        ev_book(t0 + 5 * SEC + 75 * MS, sym, px, px + tick, bq1, E8),
        ev_trade(t0 + 5 * SEC + 80 * MS, sym, Side::Short, px, bq1 + fill_qty),
        ev_obbo(t0 + 5 * SEC + 140 * MS, sym, px, px + tick),
        ev_book(t0 + 5 * SEC + 140 * MS, sym, px, px + tick, bq0, bq0),
    ] {
        run.process_event(&ev)?;
    }
    Ok(t0 + 5 * SEC + 140 * MS)
}

fn push_long_tp_win(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let mut t = open_long(run, t0, sym, px, tick, fill_qty)?;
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

/// Injects `minutes` closed 1m bars on `sym` with a 1s jump of +12 bps at second 59 (sigma_60s ~ 93 bps in [72, 120]).
fn inject_storm_minutes(
    run: &mut AblationRunner,
    t_start: i64,
    syms: &[(&str, i64, i64)],
    minutes: usize,
) -> Result<i64, Box<dyn Error>> {
    let mut t = (t_start / MIN + 1) * MIN;
    let bq0 = 1_000 * E8;
    for _ in 0..minutes {
        for &(sym, px, tk) in syms {
            let dip_48bp = (px * 48) / 10_000;
            run.process_event(&ev_book(t + 49 * SEC, sym, px, px + tk, bq0, bq0))?;
            run.process_event(&ev_book(
                t + 50 * SEC,
                sym,
                px - dip_48bp,
                px - dip_48bp + tk,
                bq0,
                bq0,
            ))?;
            run.process_event(&ev_book(t + 51 * SEC, sym, px, px + tk, bq0, bq0))?;
            run.process_event(&ev_book(
                t + 52 * SEC,
                sym,
                px - dip_48bp,
                px - dip_48bp + tk,
                bq0,
                bq0,
            ))?;
            run.process_event(&ev_book(t + 53 * SEC, sym, px, px + tk, bq0, bq0))?;
            run.process_event(&ev_book(t + 59 * SEC, sym, px, px + tk, bq0, bq0))?;
        }
        t += MIN;
    }
    // Emit first tick of next minute with calm baseline so final closed minute commits cleanly
    for &(sym, px, tk) in syms {
        run.process_event(&ev_book(t + 120 * SEC, sym, px, px + tk, bq0, bq0))?;
        run.process_event(&ev_obbo(t + 120 * SEC, sym, px, px + tk))?;
    }
    Ok(t + 125 * SEC)
}

fn read_jsonl<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>, Box<dyn Error>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<T>(l)?))
        .collect()
}

fn sample_sig(sym: &str, score: f64, sigma: f64) -> EntrySignal {
    EntrySignal {
        symbol: sym.to_string(),
        side: Side::Long,
        score_3f: score,
        ofi_l1: 0.7,
        tfi_5s: 0.7,
        l2_geom: 0.6,
        u_bps: 3.0,
        binance_tfi_5s: 0.5,
        eta_t: 0.1,
        deta_dt: 0.0,
        r_signed: 1.0,
        spread_bps: 1.0,
        sigma_60s_bps: sigma,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 100 * E8,
        ask_e8: 100 * E8 + 10_000,
        bid_qty_e8: 1_000 * E8,
        ask_qty_e8: 100 * E8,
    }
}

fn ref_median(vals: &[f64]) -> f64 {
    let mut s = vals.to_vec();
    s.sort_by(f64::total_cmp);
    let n = s.len();
    if n % 2 == 1 {
        s[n / 2]
    } else {
        0.5 * (s[n / 2 - 1] + s[n / 2])
    }
}

/// Exact port of Python `compute_shield_flags` from `lab_v42_v3_fortress_lab2.py` (L1848-L1867).
fn py_compute_shield_flags(sigmas: &[f64], release_bps: f64) -> Vec<u8> {
    let mut st = 0u8;
    let mut flags = Vec::with_capacity(sigmas.len());
    for idx in 0..sigmas.len() {
        let s4 = &sigmas[idx.saturating_sub(239)..=idx];
        let s2 = &sigmas[idx.saturating_sub(119)..=idx];
        let sig4h = ref_median(s4);
        let sig2h = ref_median(s2);
        if st == 0 {
            if (idx + 1) >= 120 && sig4h >= 72.0 {
                st = 1;
            }
        } else if sig2h <= release_bps {
            st = 0;
        }
        flags.push(st);
    }
    flags
}

#[test]
fn test_arm_matrix_11_arms_canonical_order_m1_m3_m4_and_m3_no_fortress() -> TestResult {
    let reg = active_arm_registry();
    check(
        ACTIVE_ARMS.len() == 11 && reg.len() == 11 && ArmId::ALL.len() == 11,
        "expected exactly 11 arms",
    )?;
    let expected = [
        (ArmId::M1Ref, "M1_REF", "M1_Ref", false),
        (ArmId::M1CycleV1, "M1_CYCLE_V1", "M1_CycleV1", false),
        (ArmId::M1CycleV2, "M1_CYCLE_V2", "M1_CycleV2", false),
        (ArmId::M1FortressV3, "M1_FORTRESS_V3", "M1_FortressV3", true),
        (ArmId::M3Ref, "M3_REF", "M3_Ref", false),
        (ArmId::M3CycleV1, "M3_CYCLE_V1", "M3_CycleV1", false),
        (ArmId::M3CycleV2, "M3_CYCLE_V2", "M3_CycleV2", false),
        (ArmId::M4Ref, "M4_REF", "M4_Ref", false),
        (ArmId::M4CycleV1, "M4_CYCLE_V1", "M4_CycleV1", false),
        (ArmId::M4CycleV2, "M4_CYCLE_V2", "M4_CycleV2", false),
        (ArmId::M4FortressV3, "M4_FORTRESS_V3", "M4_FortressV3", true),
    ];
    for (idx, &(id, name, vdir, exp_shield)) in expected.iter().enumerate() {
        let p = reg[idx];
        let dp = policy_for(id);
        check(
            ArmId::ALL[idx] == id
                && p.spec().id == id
                && dp.spec().id == id
                && id.as_str() == name
                && p.spec().name == name
                && p.vault_dir_name() == vdir
                && p.uses_storm_shield_a24() == exp_shield,
            &format!("canonical matrix mismatch at idx {idx}: {id:?}"),
        )?;
        if id.as_str().starts_with("M3") {
            check(
                !p.uses_storm_shield_a24()
                    && !name.contains("FORTRESS")
                    && !vdir.contains("Fortress"),
                "SCAR-LOCK: 0 FortressV3 allowed in M3",
            )?;
        }
    }

    for (f3, v1, exp_syms) in [
        (
            &M1_FORTRESS_V3_POLICY as &dyn ArmPolicy,
            &M1_V1_POLICY as &dyn ArmPolicy,
            &HIVOL_12[..],
        ),
        (
            &M4_FORTRESS_V3_POLICY as &dyn ArmPolicy,
            &M4_V1_POLICY as &dyn ArmPolicy,
            &UNIVERSE_18[..],
        ),
    ] {
        check(
            f3.allowed_symbols() == exp_syms
                && f3.allowed_symbols() == v1.allowed_symbols()
                && f3.symbol_mask() == v1.symbol_mask()
                && f3.stub_hyper_cap_wop_scaled() == Some(HYPER1200_CAP_WOP_SCALED)
                && f3.stub_hyper_cap_wop_scaled() == Some(120_000)
                && f3.cycle_flush_variant() == Some(CycleFlushVariant::V1)
                && f3.max_entry_sigma_60s_bps() == Some(120.0)
                && !f3.uses_treasury_option_a_plus()
                && f3.uses_surgical_pruning_v13()
                && !f3.uses_emergency_pruning_2a_2b()
                && f3.funding_indexed_tp()
                && f3.cancel_resting_entry_on_close()
                && (f3.min_entry_clip_ratio() - 0.50).abs() < 1e-12
                && f3.uses_storm_shield_a24()
                && !v1.uses_storm_shield_a24(),
            "FortressV3 1:1 inheritance from V1 + Hyper1200 + A2.4 failed",
        )?;
        for sigma in [15.0, 25.0, 90.0, 120.0, 125.0] {
            let sig = sample_sig(exp_syms[0], 0.65, sigma);
            check(
                f3.check_entry(&sig, 0, 0, false) == v1.check_entry(&sig, 0, 0, false)
                    && f3.check_entry(&sig, 3, 0, false) == v1.check_entry(&sig, 3, 0, false)
                    && f3.resolve_tp_bps(sigma, None) == v1.resolve_tp_bps(sigma, None)
                    && f3.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
                        == v1.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0),
                "FortressV3 domain hooks must match V1 identically",
            )?;
        }
    }
    check(
        STANDARD_12.len() == 12 && HIVOL_12.len() == 12 && UNIVERSE_18.len() == 18,
        "universe constants intact",
    )?;
    Ok(())
}

#[test]
fn test_storm_shield_a24_hysteresis_exact_parity_72_to_40_zero_lookahead() -> TestResult {
    check(
        STORM_SHIELD_WINDOW_4H_MIN == 240
            && STORM_SHIELD_WINDOW_2H_MIN == 120
            && (STORM_SHIELD_ACTIVATE_MED4H_BPS - 72.0).abs() < 1e-12
            && (STORM_SHIELD_RELEASE_MED2H_BPS - 40.0).abs() < 1e-12
            && STORM_SHIELD_BUCKET_NS == 60_000_000_000,
        "A2.4 constants mismatch",
    )?;

    // 1. 450-minute exact parity sequence against Python compute_shield_flags
    let mut seq = Vec::with_capacity(520);
    for m in 0..520 {
        let v = if m < 119 {
            85.0
        } else if m == 119 {
            72.0
        } else if m < 240 {
            50.0
        } else if m < 300 {
            42.0
        } else if m < 365 {
            35.0
        } else {
            90.0
        };
        seq.push(v);
    }
    let py_flags = py_compute_shield_flags(&seq, STORM_SHIELD_RELEASE_MED2H_BPS);
    let mut tr = StormShieldTracker::new();
    let mut saw_active = false;
    let mut saw_released = false;
    for (idx, &v) in seq.iter().enumerate() {
        check(
            tr.push_closed_minute(0, idx as i64, v),
            "push_closed_minute failed",
        )?;
        let st = u8::from(tr.is_active(0));
        check(
            st == py_flags[idx],
            &format!(
                "Lab2 parity mismatch at m={idx}: rust={st} py={} med4={} med2={}",
                py_flags[idx],
                tr.last_med4h_bps(0),
                tr.last_med2h_bps(0)
            ),
        )?;
        if st == 1 {
            saw_active = true;
        } else if saw_active {
            saw_released = true;
        }
    }
    check(
        saw_active && saw_released && tr.is_active(0),
        "must observe activation, release, and re-activation",
    )?;

    // 2. Exact boundary checks: 71.99 vs 72.0 and 40.01 vs 40.0 (even and odd window medians)
    let mut b_low = StormShieldTracker::new();
    for m in 0..130_i64 {
        b_low.push_closed_minute(0, m, 71.99);
        check(!b_low.is_active(0), "71.99 must never activate A2.4")?;
    }
    let mut b_hi = StormShieldTracker::new();
    for m in 0..119_i64 {
        b_hi.push_closed_minute(1, m, 72.0);
        check(!b_hi.is_active(1), "warmup < 120 must never activate")?;
    }
    b_hi.push_closed_minute(1, 119, 72.0);
    check(
        b_hi.is_active(1) && (b_hi.active_mask() & (1 << 1)) != 0,
        "exact 120 samples @ 72.0 must activate",
    )?;
    for m in 120..240_i64 {
        b_hi.push_closed_minute(1, m, 40.01);
        check(
            b_hi.is_active(1),
            "40.01 > 40.0 must keep shield active in grey zone",
        )?;
    }
    for m in 240..360_i64 {
        b_hi.push_closed_minute(1, m, 40.0);
    }
    check(
        !b_hi.is_active(1) && b_hi.active_mask() == 0,
        "med_2h == 40.0 must release shield",
    )?;

    // 3. Pathological inputs + strict zero-lookahead check via observe_tick
    let mut causal = StormShieldTracker::new();
    check(
        !causal.is_active(24) && !causal.is_active(usize::MAX),
        "OOB safe",
    )?;
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.01] {
        check(
            !causal.push_closed_minute(0, 0, bad),
            "non-finite/negative sigma must be rejected",
        )?;
    }
    check(
        !causal.push_closed_minute(24, 0, 80.0) && causal.sample_count(0) == 0,
        "OOB push rejected and sample_count stays 0",
    )?;

    for m in 0..119_i64 {
        let _ = causal.observe_tick(2, m * MIN + 30 * SEC, 80.0);
    }
    // Same minute 119 tick (120th minute in-progress): MUST NOT commit until minute 120 begins!
    let c119 = causal.observe_tick(2, 119 * MIN + 30 * SEC, 80.0);
    check(
        c119 && causal.sample_count(2) == 119 && !causal.is_active(2),
        "minute 119 in-progress must not lookahead",
    )?;
    check(
        !causal.observe_tick(2, 118 * MIN, 10.0),
        "backward tick ignored",
    )?;
    // Minute 120 begins with calm 10.0 sigma: commits closed minute 119 (80.0) -> activates!
    let c120 = causal.observe_tick(2, 120 * MIN + 5 * SEC, 10.0);
    check(
        c120 && causal.sample_count(2) == 120 && causal.is_active(2),
        "minute 120 tick must activate purely from closed minutes 0..=119",
    )?;
    Ok(())
}

#[test]
fn test_fortress_v3_parity_with_v1_when_calm_and_divergence_on_storm() -> TestResult {
    // Part A: Calm parity across all 11 arms x 4 tiers
    let mut r_calm = AblationRunner::with_tiers(0.0, 60, &CapitalTier::ALL);
    seed_24_specs(&mut r_calm)?;
    let mut t = 10 * SEC;
    for _ in 0..3 {
        t = push_long_tp_win(&mut r_calm, t, "ZETAUSDT", E8, 10_000, 5_000 * E8)?;
        t = push_long_tp_win(&mut r_calm, t, "DOGEUSDT", E8, 10_000, 5_000 * E8)?;
    }
    let sum_calm = r_calm.finish(0)?;
    check(sum_calm.global_max_abs_drift_e8 == 0, "calm drift != 0")?;
    for tier in CapitalTier::ALL {
        for (v1_id, f3_id) in [
            (ArmId::M1CycleV1, ArmId::M1FortressV3),
            (ArmId::M4CycleV1, ArmId::M4FortressV3),
        ] {
            let a = sum_calm
                .portfolios
                .iter()
                .find(|p| p.arm == v1_id && p.tier == tier)
                .ok_or("missing V1")?;
            let b = sum_calm
                .portfolios
                .iter()
                .find(|p| p.arm == f3_id && p.tier == tier)
                .ok_or("missing FortressV3")?;
            check(
                a.wallet_e8 == b.wallet_e8
                    && a.equity_mtm_e8 == b.equity_mtm_e8
                    && a.realized_net_e8 == b.realized_net_e8
                    && a.fees_e8 == b.fees_e8
                    && a.funding_e8 == b.funding_e8
                    && a.trades_closed == b.trades_closed
                    && a.wins == b.wins
                    && a.losses == b.losses
                    && a.veto_breakdown == b.veto_breakdown
                    && b.veto_breakdown.storm_shield == 0,
                &format!("calm parity failed for {f3_id:?} @ {tier}"),
            )?;
        }
    }

    // Part B: Storm divergence on DOGEUSDT (sigma in [72, 120] bps -> V1 enters, FortressV3 vetoes cleanly)
    let dir = TempDirGuard::new("v42_f3_storm_div")?;
    let mut r_st = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![
            &M1_V1_POLICY,
            &M1_FORTRESS_V3_POLICY,
            &M4_V1_POLICY,
            &M4_FORTRESS_V3_POLICY,
        ],
        &[CapitalTier::tier2000()],
    );
    r_st.enable_vaults(&dir.0)?;
    seed_24_specs(&mut r_st)?;
    let doge_si = all_v13_tradeable_union()
        .iter()
        .position(|&s| s == "DOGEUSDT")
        .ok_or("missing DOGEUSDT")?
        + 1;
    let t_after = inject_storm_minutes(&mut r_st, 10 * SEC, &[("DOGEUSDT", E8, 10_000)], 122)?;
    check(
        r_st.storm_shield().is_active(doge_si),
        &format!(
            "DOGEUSDT shield must be active after 122 storm minutes (n={} med4={})",
            r_st.storm_shield().sample_count(doge_si),
            r_st.storm_shield().last_med4h_bps(doge_si)
        ),
    )?;
    let _ = push_long_tp_win(&mut r_st, t_after, "DOGEUSDT", E8, 10_000, 5_000 * E8)?;
    let sum_st = r_st.finish(0)?;
    check(sum_st.global_max_abs_drift_e8 == 0, "storm drift != 0")?;

    for (v1_id, f3_id, f3_dir) in [
        (ArmId::M1CycleV1, ArmId::M1FortressV3, "M1_FortressV3"),
        (ArmId::M4CycleV1, ArmId::M4FortressV3, "M4_FortressV3"),
    ] {
        let v1_s = sum_st
            .portfolios
            .iter()
            .find(|p| p.arm == v1_id)
            .ok_or("missing V1 storm")?;
        let f3_s = sum_st
            .portfolios
            .iter()
            .find(|p| p.arm == f3_id)
            .ok_or("missing F3 storm")?;
        check(
            v1_s.trades_closed >= 1
                && v1_s.veto_breakdown.storm_shield == 0
                && f3_s.trades_closed == 0
                && f3_s.veto_breakdown.storm_shield >= 1,
            &format!("storm divergence failed: v1={v1_s:?} f3={f3_s:?}"),
        )?;
        let evs: Vec<VaultEventRecord> = read_jsonl(&dir.0.join(f3_dir).join("events.jsonl"))?;
        check(
            !evs.iter()
                .any(|e| matches!(e, VaultEventRecord::SlotVetoSignal { .. })),
            &format!("{f3_dir} must NEVER emit SlotVetoSignal on StormShield veto"),
        )?;
        let asum: VaultArmSummary = serde_json::from_str(&fs::read_to_string(
            dir.0.join(f3_dir).join("summary.json"),
        )?)?;
        let regs: Vec<VaultRegimeRecord> = read_jsonl(&dir.0.join(f3_dir).join("regime_1m.jsonl"))?;
        check(
            asum.storm_shield_vetoes >= 1
                && regs.iter().any(|r| r.tiers[0].storm_shield_vetoes >= 1),
            &format!("{f3_dir} storm_shield_vetoes missing in summary/regime_1m"),
        )?;
    }
    Ok(())
}

#[test]
fn test_fortress_v3_drain_only_preserves_open_exits_tp_hyper1200_and_cycle_flush() -> TestResult {
    let dir = TempDirGuard::new("v42_f3_drain_only")?;
    let tier = CapitalTier::tier100();
    let mut run =
        AblationRunner::with_policies_and_tiers(0.0, 0, vec![&M1_FORTRESS_V3_POLICY], &[tier]);
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let t_anchor = 10 * SEC;
    let mut t = t_anchor;
    for _ in 0..25 {
        t = push_long_tp_win(&mut run, t, "ZETAUSDT", E8, 10_000, 5_000 * E8)?;
    }
    // Open 3 positions BEFORE storm activation:
    // 1. DOGEUSDT (full fill -> will exit via TakeProfitSv during storm)
    t = open_long(
        &mut run,
        t + 5 * SEC,
        "DOGEUSDT",
        100 * E8,
        10_000,
        500 * E8,
    )?;
    // 2. UNIUSDT (stub 0.04 = $4 < 15% of $32.81 -> will exit via Hyper1200 PruneAntiStub during storm)
    let t_uni = open_long(
        &mut run,
        t + 5 * SEC,
        "UNIUSDT",
        100 * E8,
        100_000,
        4_000_000,
    )?;
    // 3. IOTXUSDT (mature red -40 bps -> will exit via CycleFlushV1 NET_50_50 during storm)
    t = open_long(
        &mut run,
        t_uni + 5 * SEC,
        "IOTXUSDT",
        100 * E8,
        100_000,
        30_000_000,
    )?;
    run.process_event(&ev_book(
        t + 2 * SEC,
        "IOTXUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Activate StormShield A2.4 across DOGEUSDT, UNIUSDT, IOTXUSDT, and FILUSDT (~93 bps/min for 122 min)
    t = inject_storm_minutes(
        &mut run,
        t + 5 * SEC,
        &[
            ("DOGEUSDT", 100 * E8, 10_000),
            ("UNIUSDT", 100 * E8, 100_000),
            ("IOTXUSDT", 99 * E8 + 60_000_000, 100_000),
            ("FILUSDT", 10 * E8, 100_000),
        ],
        122,
    )?;
    // Re-anchor IOTXUSDT at -40 bps (99.60) and UNIUSDT at $97.30 (Hyper1200 <= $0.12)
    run.process_event(&ev_book(
        t + SEC,
        "IOTXUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // 0. Probe new entry on shielded FILUSDT during active storm -> must be vetoed by StormShield!
    let _ = push_long_tp_win(&mut run, t + 5 * SEC, "FILUSDT", 10 * E8, 100_000, 500 * E8)?;

    // 1. Trigger TakeProfitSv on open DOGEUSDT while shield is active
    let doge_tp = 100 * E8 + 17_000_000;
    run.process_event(&ev_book(
        t + 150 * SEC,
        "DOGEUSDT",
        doge_tp,
        doge_tp + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_trade(
        t + 151 * SEC,
        "DOGEUSDT",
        Side::Long,
        doge_tp + 10_000,
        5_000 * E8,
    ))?;

    // 2. Trigger Hyper1200 PruneAntiStub on open UNIUSDT ($97.30, cost ~$0.11 <= $0.12, age > 30m)
    let uni_drop = 9_730_000_000_i64;
    let t_evict = (t + 160 * SEC).max(t_uni + 31 * MIN);
    run.process_event(&ev_book(
        t_evict,
        "UNIUSDT",
        uni_drop,
        uni_drop + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_book(
        t_evict + 65 * SEC,
        "UNIUSDT",
        uni_drop,
        uni_drop + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // 3. Cross 24h boundary -> triggers CycleFlushV1 on mature red IOTXUSDT + NET_50_50 vault transfer!
    let t24 = (t_anchor + HOUR_24 + 5 * SEC).max(t_evict + 70 * SEC);
    run.process_event(&ev_book(
        t24,
        "IOTXUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_book(
        t24 + SEC,
        "ZETAUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0 && sum.portfolios[0].veto_breakdown.storm_shield >= 1,
        "drain-only drift != 0 or missing StormShield veto on FILUSDT",
    )?;
    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_FortressV3/trades.jsonl"))?;
    let evs = fs::read_to_string(dir.0.join("M1_FortressV3/events.jsonl"))?;
    check(
        trades
            .iter()
            .any(|tr| tr.symbol == "DOGEUSDT" && tr.exit_reason == ExitReason::TakeProfitSv)
            && trades
                .iter()
                .any(|tr| tr.symbol == "UNIUSDT" && tr.exit_reason == ExitReason::PruneAntiStub)
            && trades
                .iter()
                .any(|tr| tr.symbol == "IOTXUSDT" && tr.exit_reason == ExitReason::CycleFlushV1)
            && !trades.iter().any(|tr| tr.symbol == "FILUSDT")
            && trades.iter().all(|tr| tr.drift_e8 == 0),
        &format!("drain-only exit preservation failed: {trades:?}"),
    )?;
    let cf_ev = evs
        .lines()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("missing CycleFlush event during active storm")?;
    let np = i128::from(cf_ev["net_post_e8"].as_i64().ok_or("np")?);
    let vt = i128::from(cf_ev["vault_transfer_e8"].as_i64().ok_or("vt")?);
    check(
        vt > 0 && vt == np / 2 && cf_ev["drift_e8"] == 0,
        &format!("NET_50_50 vault transfer mismatch: np={np} vt={vt}"),
    )?;
    Ok(())
}

#[test]
fn test_m_cum_329_t_crit_41705_and_12_causal_differentials() -> TestResult {
    check(M_CUM_REF == 329, "M_CUM_REF must equal 329")?;
    let tc = t_crit_holm(M_CUM_REF)?;
    check(
        (tc - 4.1705).abs() < 0.0002,
        &format!("t_crit_holm(329) mismatch: {tc}"),
    )?;

    let mut run = AblationRunner::with_tiers(0.0, 60, &CapitalTier::ALL);
    seed_24_specs(&mut run)?;
    let mut t = 10 * SEC;
    for sym in ["SOLUSDT", "ZETAUSDT", "AAVEUSDT"] {
        let tk = if sym == "ZETAUSDT" { 10_000 } else { 100_000 };
        t = push_long_tp_win(&mut run, t, sym, 10 * E8, tk, 500 * E8)?;
    }
    let summary: AblationSummary = run.finish(0)?;
    check(
        summary.m_cum_ref == 329
            && summary.portfolios.len() == 44
            && summary.global_max_abs_drift_e8 == 0,
        "summary 11x4 header mismatch",
    )?;
    let diffs = [
        (ArmId::M1CycleV1, ArmId::M1Ref, &summary.m1_v1_minus_m1_ref),
        (ArmId::M1CycleV2, ArmId::M1Ref, &summary.m1_v2_minus_m1_ref),
        (
            ArmId::M1FortressV3,
            ArmId::M1Ref,
            &summary.m1_fortress_v3_minus_m1_ref,
        ),
        (
            ArmId::M1FortressV3,
            ArmId::M1CycleV1,
            &summary.m1_fortress_v3_minus_m1_v1,
        ),
        (ArmId::M3CycleV1, ArmId::M3Ref, &summary.m3_v1_minus_m3_ref),
        (ArmId::M3CycleV2, ArmId::M3Ref, &summary.m3_v2_minus_m3_ref),
        (ArmId::M4CycleV1, ArmId::M4Ref, &summary.m4_v1_minus_m4_ref),
        (ArmId::M4CycleV2, ArmId::M4Ref, &summary.m4_v2_minus_m4_ref),
        (
            ArmId::M4FortressV3,
            ArmId::M4Ref,
            &summary.m4_fortress_v3_minus_m4_ref,
        ),
        (
            ArmId::M4FortressV3,
            ArmId::M4CycleV1,
            &summary.m4_fortress_v3_minus_m4_v1,
        ),
        (ArmId::M1Ref, ArmId::M3Ref, &summary.m1_ref_minus_m3_ref),
        (ArmId::M4Ref, ArmId::M3Ref, &summary.m4_ref_minus_m3_ref),
    ];
    for (arm_a, arm_b, dvec) in diffs {
        check(dvec.len() == 4, "each differential must cover 4 tiers")?;
        for (tier, dm) in dvec {
            let pa = summary
                .portfolios
                .iter()
                .find(|p| p.arm == arm_a && p.tier == *tier)
                .ok_or("missing arm_a")?;
            let pb = summary
                .portfolios
                .iter()
                .find(|p| p.arm == arm_b && p.tier == *tier)
                .ok_or("missing arm_b")?;
            let exp_net = ((pa.realized_net_e8 - pb.realized_net_e8) as f64) / (E8_128 as f64);
            let exp_eq = ((pa.equity_mtm_e8 - pb.equity_mtm_e8) as f64) / (E8_128 as f64);
            check(
                (dm.net_usd_diff - exp_net).abs() < 1e-9
                    && (dm.equity_mtm_usd_diff - exp_eq).abs() < 1e-9,
                "differential reconciliation mismatch",
            )?;
        }
    }
    Ok(())
}

#[test]
fn test_full_e2e_11_arms_44_portfolios_zero_drift() -> TestResult {
    let dir = TempDirGuard::new("v42_f3_e2e_11x4")?;
    let tape_p = dir.0.join("tape.ndjson");
    let pulses_p = dir.0.join("pulses.jsonl");
    let sum_p = dir.0.join("summary.json");
    let vault_dir = dir.0.join("vaults");

    let union = all_v13_tradeable_union();
    let mut evs = vec![ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000)];
    for (i, s) in union.iter().enumerate() {
        let tk = if *s == "ZETAUSDT" || *s == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        evs.push(ev_spec((i as i64) + 2, s, tk, 10_000_000));
    }
    evs.push(ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8));
    evs.push(ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ));
    evs.push(ev_book(
        SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        10 * E8,
        10 * E8,
    ));
    for &s in &union {
        evs.push(ev_book(
            SEC,
            s,
            100 * E8,
            100 * E8 + 10_000,
            10 * E8,
            10 * E8,
        ));
    }
    let mut t = 5 * SEC;
    for sym in ["SOLUSDT", "ZETAUSDT", "AAVEUSDT"] {
        let (px, tk) = (100 * E8, 10_000);
        let (jump, obump, tp_px) = (px / 500, px / 250, px + (px * 17) / 10_000);
        evs.extend([
            ev_obbo(t, sym, px, px + tk),
            ev_book(t, sym, px, px + tk, 1_000 * E8, 1_000 * E8),
            ev_book(
                t + SEC,
                sym,
                px + jump,
                px + jump + tk,
                1_000 * E8,
                1_000 * E8,
            ),
            ev_book(t + 2 * SEC, sym, px, px + tk, 1_000 * E8, 1_000 * E8),
            ev_obbo(t + 2 * SEC, sym, px, px + tk),
            ev_obbo(t + 5 * SEC + 5 * MS, sym, px + obump, px + obump + tk),
            ev_otrade(t + 5 * SEC + 10 * MS, sym, Side::Long, px + obump, 500 * E8),
            ev_book(t + 5 * SEC + 20 * MS, sym, px, px + tk, 10_000 * E8, E8),
            ev_book(t + 5 * SEC + 75 * MS, sym, px, px + tk, 10_000 * E8, E8),
            ev_trade(t + 5 * SEC + 80 * MS, sym, Side::Short, px, 11_000 * E8),
            ev_obbo(t + 5 * SEC + 140 * MS, sym, px, px + tk),
            ev_book(
                t + 5 * SEC + 140 * MS,
                sym,
                px,
                px + tk,
                1_000 * E8,
                1_000 * E8,
            ),
            ev_book(t + 7 * SEC, sym, tp_px, tp_px + tk, 1_000 * E8, 1_000 * E8),
            ev_obbo(t + 7 * SEC, sym, tp_px, tp_px + tk),
            ev_trade(
                t + 7 * SEC + 10 * MS,
                sym,
                Side::Long,
                tp_px + tk,
                10_000 * E8,
            ),
        ]);
        t += 125 * SEC;
    }
    for m in 6..=20_i64 {
        evs.push(ev_book(
            m * MIN,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            10 * E8,
            10 * E8,
        ));
    }
    let ndjson: String = evs
        .iter()
        .map(|e| serde_json::to_string(e).map(|s| s + "\n"))
        .collect::<Result<_, _>>()?;
    fs::write(&tape_p, ndjson)?;

    let _cli = run_cli(vec![
        "vortex-alfa".to_string(),
        "paper-live-ablation".to_string(),
        "--input".to_string(),
        tape_p.display().to_string(),
        "--rtt-ms".to_string(),
        "0.0".to_string(),
        "--tiers".to_string(),
        "100,200,1000,2000".to_string(),
        "--pulse-secs".to_string(),
        "60".to_string(),
        "--out-jsonl".to_string(),
        pulses_p.display().to_string(),
        "--summary-json".to_string(),
        sum_p.display().to_string(),
        "--vault-dir".to_string(),
        vault_dir.display().to_string(),
    ])?;

    let sum_txt = fs::read_to_string(&sum_p)?;
    let sum_all_txt = fs::read_to_string(vault_dir.join("summary_all.json"))?;
    let latest_txt = fs::read_to_string(vault_dir.join("latest_state.json"))?;
    let sum: AblationSummary = serde_json::from_str(&sum_txt)?;
    let sum_all: VaultSummaryAll = serde_json::from_str(&sum_all_txt)?;
    let latest: VaultLatestState = serde_json::from_str(&latest_txt)?;
    check(
        sum.m_cum_ref == 329
            && sum.portfolios.len() == 44
            && sum.global_max_abs_drift_e8 == 0
            && sum_all.arm_vaults.len() == 11
            && latest.snapshots.len() == 44
            && latest.global_max_abs_drift_e8 == 0,
        "11x4 summary / summary_all / latest_state count or drift failed",
    )?;
    let got_arms: Vec<ArmId> = sum.portfolios.iter().step_by(4).map(|p| p.arm).collect();
    check(
        got_arms == ArmId::ALL,
        "portfolio ordering must follow canonical M1 -> M3 -> M4 order",
    )?;
    check(
        !vault_dir.join("M3_FortressV3").exists(),
        "M3_FortressV3 directory must NOT exist",
    )?;

    let mkt: Vec<Market1mRecord> = read_jsonl(&vault_dir.join("market_1m.jsonl"))?;
    let exp_syms: BTreeSet<String> = union
        .iter()
        .copied()
        .chain(std::iter::once(ORACLE_SYMBOL))
        .map(str::to_owned)
        .collect();
    check(
        mkt.len() >= 15
            && mkt.iter().all(|r| {
                r.symbols.len() == 24
                    && r.symbols
                        .iter()
                        .map(|s| s.symbol.clone())
                        .collect::<BTreeSet<_>>()
                        == exp_syms
                    && r.symbols.iter().all(|s| s.mid_e8.is_some())
            }),
        "market_1m.jsonl 24-symbol 100% mid_e8 check failed",
    )?;

    let legacy = [
        "Micro64",
        "Tier500",
        "Control2000",
        "ARMED",
        "DISARMED",
        "entry_freeze",
        "CycleFlushV3",
    ];
    for txt in [&sum_txt, &sum_all_txt, &latest_txt] {
        for tok in legacy {
            check(!txt.contains(tok), &format!("legacy token {tok} leaked"))?;
        }
    }
    for arm in ArmId::ALL {
        let adir = vault_dir.join(policy_for(arm).vault_dir_name());
        let snaps: Vec<OpenSnap15mRecord> = read_jsonl(&adir.join("open_snap_15m.jsonl"))?;
        let trades: Vec<VaultTradeRecord> = read_jsonl(&adir.join("trades.jsonl"))?;
        check(
            snaps.iter().any(|s| s.pulse_seq == 15)
                && !trades.is_empty()
                && trades.iter().all(|tr| tr.drift_e8 == 0),
            &format!("{arm:?} missing pulse 15 or non-zero trade drift"),
        )?;
        for fname in [
            "trades.jsonl",
            "events.jsonl",
            "regime_1m.jsonl",
            "summary.json",
        ] {
            let txt = fs::read_to_string(adir.join(fname))?;
            for tok in legacy {
                check(
                    !txt.contains(tok),
                    &format!("{arm:?}/{fname} leaked legacy token {tok}"),
                )?;
            }
        }
    }
    Ok(())
}
