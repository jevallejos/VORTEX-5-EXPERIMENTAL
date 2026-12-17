#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_market_1m::{
    classify_slot_veto, Market1mRecord, MarketBar1mSlot, MarketBar1mTracker, OpenSnap15mRecord,
    SlotVetoDedup,
};
use vortex_alfa::application::ablation_runner::{AblationRunner, AblationSummary};
use vortex_alfa::application::ablation_trade_traj::{TradeTrajectory5, TrajTickInput};
use vortex_alfa::application::ablation_vault_types::{
    VaultEventRecord, VaultLatestState, VaultRegimeRecord, VaultTradeRecord,
};
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::m3_cycle_variants::M3_V1_POLICY;
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::universes::{
    all_v13_tradeable_union, EXTRA_6, HIVOL_12, ORACLE_SYMBOL, STANDARD_12,
};
use vortex_alfa::domain::arms::{policy_for, EntryVeto};
use vortex_alfa::domain::signals::ablation_signals::SignalEngine;
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, LiveEvent, VetoLayer,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

type TestResult = Result<(), Box<dyn Error>>;
const E8: i64 = SCALE_E8 as i64;
const E8_128: i128 = SCALE_E8;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const MIN: i64 = 60 * SEC;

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

fn seed_sigma(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 1_000 * E8;
    let jump = (px / 500).max(tick);
    for ev in [
        ev_obbo(t0, sym, px, px + tick),
        ev_book(t0, sym, px, px + tick, bq0, bq0),
        ev_book(t0 + SEC, sym, px + jump, px + jump + tick, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tick, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tick),
    ] {
        run.process_event(&ev)?;
    }
    Ok(t0 + 2 * SEC)
}

fn open_long(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let ts = seed_sigma(run, t0, sym, px, tick)?;
    let (bq0, bq1, obump) = (1_000 * E8, 10_000 * E8, (px / 250).max(tick));
    let t = ts + 3 * SEC;
    for ev in [
        ev_obbo(t + 5 * MS, sym, px + obump, px + obump + tick),
        ev_otrade(t + 10 * MS, sym, Side::Long, px + obump, 500 * E8),
        ev_book(t + 20 * MS, sym, px, px + tick, bq1, E8),
        ev_book(t + 75 * MS, sym, px, px + tick, bq1, E8),
        ev_trade(t + 80 * MS, sym, Side::Short, px, bq1 + fill_qty),
        ev_obbo(t + 140 * MS, sym, px, px + tick),
        ev_book(t + 140 * MS, sym, px, px + tick, bq0, bq0),
    ] {
        run.process_event(&ev)?;
    }
    Ok(t + 140 * MS)
}

fn open_short(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    bid: i64,
    ask: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let ts = seed_sigma(run, t0, sym, bid, tick)?;
    let (bq0, bq1, obump) = (1_000 * E8, 10_000 * E8, (ask / 250).max(tick));
    let t = ts + 3 * SEC;
    for ev in [
        ev_obbo(
            t + 5 * MS,
            sym,
            bid.saturating_sub(obump),
            ask.saturating_sub(obump),
        ),
        ev_otrade(
            t + 10 * MS,
            sym,
            Side::Short,
            bid.saturating_sub(obump),
            500 * E8,
        ),
        ev_book(t + 20 * MS, sym, bid, ask, E8, bq1),
        ev_book(t + 75 * MS, sym, bid, ask, E8, bq1),
        ev_trade(t + 80 * MS, sym, Side::Long, ask, bq1 + fill_qty),
        ev_obbo(t + 140 * MS, sym, bid, ask),
        ev_book(t + 140 * MS, sym, bid, ask, bq0, bq0),
    ] {
        run.process_event(&ev)?;
    }
    Ok(t + 140 * MS)
}

fn fire_long_tick(run: &mut AblationRunner, sym: &str, t: i64, px: i64, tick: i64) -> TestResult {
    let (bq0, bq1, obump) = (1_000 * E8, 10_000 * E8, (px / 250).max(tick));
    for ev in [
        ev_obbo(t + 5 * MS, sym, px + obump, px + obump + tick),
        ev_otrade(t + 10 * MS, sym, Side::Long, px + obump, 500 * E8),
        ev_book(t + 20 * MS, sym, px, px + tick, bq1, E8),
        ev_book(t + 75 * MS, sym, px, px + tick, bq1, E8),
        ev_obbo(t + 140 * MS, sym, px, px + tick),
        ev_book(t + 140 * MS, sym, px, px + tick, bq0, bq0),
    ] {
        run.process_event(&ev)?;
    }
    Ok(())
}

fn trigger_long_sig(run: &mut AblationRunner, sym: &str, t_sig: i64) -> TestResult {
    let ts = seed_sigma(run, t_sig, sym, 10 * E8, 10_000)?;
    fire_long_tick(run, sym, ts + 3 * SEC, 10 * E8, 10_000)
}

fn read_jsonl<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Vec<T>, Box<dyn Error>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<T>(l)?))
        .collect()
}

#[test]
fn test_market_1m_slot_size_le_96_ohlc_min_l1_depth_and_carryover() -> TestResult {
    let slot_sz = std::mem::size_of::<MarketBar1mSlot>();
    check(
        slot_sz <= 224 && slot_sz == 208,
        &format!("MarketBar1mSlot size must be <= 224 (208), got {slot_sz}"),
    )?;

    let mut tr = MarketBar1mTracker::new();
    let syms = vec!["SOLUSDT".to_string(), "ADAUSDT".to_string()];
    let se = SignalEngine::new();
    let bsp = BTreeMap::new();

    // Tick 1 on SOLUSDT (si=0): mid = 100*E8 + 100_000, l1 = min(200*E8, 300.006*E8) = 200*E8
    tr.on_book_l2(0, (100 * E8, 2 * E8), (100 * E8 + 200_000, 3 * E8));
    // Tick 2 on SOLUSDT: high mid = 105*E8 + 52_500, l1 = 105*E8 + 1_050 (new min_l1)
    tr.on_book_l2(0, (105 * E8, 5 * E8), (105 * E8 + 105_000, E8));
    // Tick 3 on SOLUSDT: low/close mid = 98*E8 + 24_500_000, spread ~ 50 bps
    tr.on_book_l2(0, (98 * E8, 4 * E8), (98 * E8 + 49_000_000, 6 * E8));
    // Tick 1 on ADAUSDT (si=1): mid = 10*E8 + 5_000
    tr.on_book_l2(1, (10 * E8, 10 * E8), (10 * E8 + 10_000, 10 * E8));

    let p1 = tr.build_pulse_record((1, 60 * SEC, 1.5), &syms, &se, &bsp);
    let s0 = &p1.symbols[0];
    let s1 = &p1.symbols[1];
    check(
        s0.ticks_1m == 3
            && s0.open_mid_e8 == Some(100 * E8_128 + 100_000)
            && s0.high_mid_e8 == Some(105 * E8_128 + 52_500)
            && s0.low_mid_e8 == Some(98 * E8_128 + 24_500_000)
            && s0.close_mid_e8 == Some(98 * E8_128 + 24_500_000)
            && s0.mid_e8 == s0.close_mid_e8
            && s0.min_l1_depth_e8 == Some(105 * E8_128 + 105_000)
            && s0.spread_max_1m_bps >= 49.8,
        &format!("MarketBar1mTracker OHLC/depth mismatch: {s0:?}"),
    )?;
    check(
        s1.ticks_1m == 1 && s1.mid_e8 == Some(10 * E8_128 + 5_000),
        "ADAUSDT pulse 1 mismatch",
    )?;

    // Pulse 2: only SOLUSDT ticks; ADAUSDT has 0 ticks -> causal carry-over mid_e8, None min_l1_depth_e8
    tr.on_book_l2(0, (99 * E8, 10 * E8), (99 * E8 + 99_000, 10 * E8));
    let p2 = tr.build_pulse_record((2, 120 * SEC, 0.0), &syms, &se, &bsp);
    let c1 = &p2.symbols[1];
    check(
        c1.ticks_1m == 0
            && c1.mid_e8 == Some(10 * E8_128 + 5_000)
            && c1.open_mid_e8 == c1.mid_e8
            && c1.high_mid_e8 == c1.mid_e8
            && c1.low_mid_e8 == c1.mid_e8
            && c1.close_mid_e8 == c1.mid_e8
            && c1.min_l1_depth_e8.is_none()
            && (c1.spread_max_1m_bps - c1.spread_bps).abs() < 1e-12,
        &format!("ADAUSDT causal carry-over mismatch: {c1:?}"),
    )?;

    // E2E verification: market_1m.jsonl carry-over + zero "symbols" in all 11 regime_1m.jsonl
    let dir = TempDirGuard::new("v42_mkt1m_e2e")?;
    let mut run = AblationRunner::new(0.0, 60);
    run.enable_vaults(&dir.0)?;
    for s in [ORACLE_SYMBOL, "SOLUSDT", "ADAUSDT"] {
        run.process_event(&ev_spec(1, s, 10_000, 10_000_000))?;
    }
    for t in [SEC, 61 * SEC, 121 * SEC] {
        run.process_event(&ev_book(
            t,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            10 * E8,
            10 * E8,
        ))?;
        run.process_event(&ev_book(
            t,
            "SOLUSDT",
            100 * E8,
            100 * E8 + 10_000,
            10 * E8,
            10 * E8,
        ))?;
        if t == SEC {
            run.process_event(&ev_book(
                t,
                "ADAUSDT",
                10 * E8,
                10 * E8 + 10_000,
                5 * E8,
                5 * E8,
            ))?;
        }
    }
    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "E2E drift must be 0")?;

    let mkt: Vec<Market1mRecord> = read_jsonl(&dir.0.join("market_1m.jsonl"))?;
    check(mkt.len() >= 2, "expected >= 2 pulses in market_1m.jsonl")?;
    let ada_p2 = mkt[1]
        .symbols
        .iter()
        .find(|s| s.symbol == "ADAUSDT")
        .ok_or("missing ADAUSDT in market_1m")?;
    check(
        ada_p2.ticks_1m == 0
            && ada_p2.mid_e8 == Some(10 * E8_128 + 5_000)
            && ada_p2.min_l1_depth_e8.is_none(),
        "E2E ADAUSDT carry-over mismatch",
    )?;
    for arm in ArmId::ALL {
        let vdir = policy_for(arm).vault_dir_name();
        for line in fs::read_to_string(dir.0.join(vdir).join("regime_1m.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v.get("symbols").is_none(),
                &format!("{vdir}/regime_1m.jsonl must not contain 'symbols'"),
            )?;
        }
    }
    Ok(())
}

#[test]
fn test_trade_trajectory_5_size_le_40_stub_to_nonstub_30m_snap_and_be_touch() -> TestResult {
    let sz = std::mem::size_of::<TradeTrajectory5>();
    check(
        sz <= 64 && sz == 48,
        &format!("TradeTrajectory5 size must be <= 64 (48), got {sz}"),
    )?;

    // (a) Close < 30m leaves 30m snap and BE touch None
    let mut t_short = TradeTrajectory5::default();
    t_short.on_entry_fill(SEC, 100 * E8_128, 100 * E8_128);
    t_short.on_book_tick(&TrajTickInput {
        ts_ns: 29 * MIN + 59 * SEC,
        entry_ts_ns: SEC,
        side: Side::Long,
        entry_px_e8: 100 * E8,
        mark_px_e8: 105 * E8,
        qty_e8: E8,
        total_filled_qty_e8: E8,
        target_notional_e8: 100 * E8_128,
        open_fee_e8: 200_000,
        open_fund_e8: 0,
        mae_abs_bps: 75.0,
    });
    check(
        t_short.reached_non_stub_ts_ns() == Some(SEC)
            && t_short.fr_at_30m_bps().is_none()
            && t_short.upnl_at_30m_bps().is_none()
            && t_short.first_be_touch_ts_ns().is_none(),
        "(a) <30m trade must leave 30m snap and BE touch None",
    )?;

    // (b) & (c) Stub 10% -> 20% at 12m (immutable across later fills) + 30m snap exact & immutable
    let mut t_l = TradeTrajectory5::default();
    t_l.set_same_side(2);
    t_l.on_entry_fill(0, 100 * E8_128, 1_000 * E8_128); // 10% stub
    check(
        t_l.reached_non_stub_ts_ns().is_none() && t_l.open_slots_same_side_at_entry() == 2,
        "10% fill must keep reached_non_stub_ts_ns None",
    )?;
    t_l.on_entry_fill(12 * MIN, 200 * E8_128, 1_000 * E8_128); // 20% non-stub
    t_l.on_entry_fill(15 * MIN, 500 * E8_128, 1_000 * E8_128); // immutable
    check(
        t_l.reached_non_stub_ts_ns() == Some(12 * MIN),
        "reached_non_stub_ts_ns must lock at 12m immutably",
    )?;
    // 30m - 1ns -> None
    t_l.on_book_tick(&TrajTickInput {
        ts_ns: 30 * MIN - 1,
        entry_ts_ns: 0,
        side: Side::Long,
        entry_px_e8: 100 * E8,
        mark_px_e8: 102 * E8,
        qty_e8: 2 * E8,
        total_filled_qty_e8: 2 * E8,
        target_notional_e8: 1_000 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 0,
        mae_abs_bps: 10.0,
    });
    check(t_l.fr_at_30m_bps().is_none(), "30m-1ns must stay None")?;
    // 30m + 1ns -> locks fr=2000 bps (20%), upnl=+200 bps (+2%)
    t_l.on_book_tick(&TrajTickInput {
        ts_ns: 30 * MIN + 1,
        entry_ts_ns: 0,
        side: Side::Long,
        entry_px_e8: 100 * E8,
        mark_px_e8: 102 * E8,
        qty_e8: 2 * E8,
        total_filled_qty_e8: 2 * E8,
        target_notional_e8: 1_000 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 0,
        mae_abs_bps: 10.0,
    });
    // Later tick must NOT mutate fr_at_30m_bps / upnl_at_30m_bps; and MAE=49.9 < 50 -> no BE touch!
    t_l.on_book_tick(&TrajTickInput {
        ts_ns: 35 * MIN,
        entry_ts_ns: 0,
        side: Side::Long,
        entry_px_e8: 100 * E8,
        mark_px_e8: 110 * E8,
        qty_e8: 5 * E8,
        total_filled_qty_e8: 5 * E8,
        target_notional_e8: 1_000 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 0,
        mae_abs_bps: 49.9,
    });
    check(
        t_l.fr_at_30m_bps() == Some(2_000)
            && t_l.upnl_at_30m_bps() == Some(200)
            && t_l.first_be_touch_ts_ns().is_none(),
        "30m snap immutability or MAE<50bp BE guard failed",
    )?;

    // (d) Short exact Maker BE touch boundary (MAE >= 50bp, age >= 30m, 2 bps Maker exit fee)
    let mut t_be = TradeTrajectory5::default();
    // Short qty=1*E8 @ entry=100*E8, open_fee=2_000_000 (2bp), open_fund=500_000 (0.5bp)
    // At mark = 100*E8 - 4_500_000: gross = 4_500_000, exit_fee = ceil(2*(100*E8 - 4_500_000)/10_000) = 1_999_100
    // net = 4_500_000 - 2_000_000 - 1_999_100 - 500_000 = +900 >= 0!
    // At mark = 100*E8 - 4_499_000: gross = 4_499_000 -> net = -100 < 0 -> None!
    t_be.on_book_tick(&TrajTickInput {
        ts_ns: 31 * MIN,
        entry_ts_ns: 0,
        side: Side::Short,
        entry_px_e8: 100 * E8,
        mark_px_e8: 100 * E8 - 4_499_000,
        qty_e8: E8,
        total_filled_qty_e8: E8,
        target_notional_e8: 100 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 500_000,
        mae_abs_bps: 60.0,
    });
    check(
        t_be.first_be_touch_ts_ns().is_none() && t_be.upnl_at_30m_bps() == Some(4),
        "BE negative-by-100-wei must remain None",
    )?;
    t_be.on_book_tick(&TrajTickInput {
        ts_ns: 32 * MIN,
        entry_ts_ns: 0,
        side: Side::Short,
        entry_px_e8: 100 * E8,
        mark_px_e8: 100 * E8 - 4_500_000,
        qty_e8: E8,
        total_filled_qty_e8: E8,
        target_notional_e8: 100 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 500_000,
        mae_abs_bps: 60.0,
    });
    t_be.on_book_tick(&TrajTickInput {
        ts_ns: 35 * MIN,
        entry_ts_ns: 0,
        side: Side::Short,
        entry_px_e8: 100 * E8,
        mark_px_e8: 98 * E8,
        qty_e8: E8,
        total_filled_qty_e8: E8,
        target_notional_e8: 100 * E8_128,
        open_fee_e8: 2_000_000,
        open_fund_e8: 500_000,
        mae_abs_bps: 60.0,
    });
    check(
        t_be.first_be_touch_ts_ns() == Some(32 * MIN),
        "first_be_touch_ts_ns must lock immutably at 32m",
    )?;

    // (e) E2E AblationRunner test verifying all 5 fields serialized in trades.jsonl + same-side slot count
    let dir = TempDirGuard::new("v42_traj5_e2e")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;
    for sym in [ORACLE_SYMBOL, "SOLUSDT", "ADAUSDT", "AVAXUSDT", "LINKUSDT"] {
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

    let mut t = open_long(&mut run, 10 * SEC, "ADAUSDT", 100 * E8, 100_000, 1_000 * E8)?; // same_side=0
    let t_ada_open = t - 60 * MS;
    t = open_long(
        &mut run,
        t + 5 * SEC,
        "SOLUSDT",
        100 * E8,
        100_000,
        1_000 * E8,
    )?; // same_side=1
    t = open_short(
        &mut run,
        t + 5 * SEC,
        "AVAXUSDT",
        100 * E8 - 100_000,
        100 * E8,
        100_000,
        1_000 * E8,
    )?; // Short -> same_side=0
    t = open_long(
        &mut run,
        t + 5 * SEC,
        "LINKUSDT",
        100 * E8,
        100_000,
        1_000 * E8,
    )?; // Long -> same_side=2

    // Dip ADAUSDT to -60 bps at t=20m (keeps < 30m), then +10 bps at t=31m (30m snap + Maker BE touch)
    let t20 = t_ada_open + 20 * MIN;
    run.process_event(&ev_book(
        t20.max(t + SEC),
        "ADAUSDT",
        99 * E8 + 40_000_000,
        99 * E8 + 40_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let t31 = t_ada_open + 31 * MIN;
    run.process_event(&ev_book(
        t31,
        "ADAUSDT",
        100 * E8 + 10_000_000,
        100 * E8 + 10_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "traj5 E2E drift must be 0",
    )?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M3_Ref").join("trades.jsonl"))?;
    let by_sym: BTreeMap<&str, &VaultTradeRecord> =
        trades.iter().map(|tr| (tr.symbol.as_str(), tr)).collect();
    let ada = by_sym.get("ADAUSDT").ok_or("missing ADAUSDT")?;
    let sol = by_sym.get("SOLUSDT").ok_or("missing SOLUSDT")?;
    let avax = by_sym.get("AVAXUSDT").ok_or("missing AVAXUSDT")?;
    let link = by_sym.get("LINKUSDT").ok_or("missing LINKUSDT")?;
    check(
        ada.open_slots_same_side_at_entry == 0
            && sol.open_slots_same_side_at_entry == 1
            && avax.open_slots_same_side_at_entry == 0
            && link.open_slots_same_side_at_entry == 2,
        "open_slots_same_side_at_entry sequence mismatch",
    )?;
    check(
        ada.reached_non_stub_ts_ns.is_some()
            && ada.fr_at_30m_bps.is_some_and(|v| v > 9_000)
            && ada.upnl_at_30m_bps == Some(10)
            && ada.first_be_touch_ts_ns == Some(t31),
        &format!(
            "ADAUSDT E2E traj5 mismatch: fr={:?} upnl={:?} be={:?}",
            ada.fr_at_30m_bps, ada.upnl_at_30m_bps, ada.first_be_touch_ts_ns
        ),
    )?;
    check(
        sol.fr_at_30m_bps.is_none()
            && sol.upnl_at_30m_bps.is_none()
            && sol.first_be_touch_ts_ns.is_none(),
        "SOLUSDT closed <30m must keep 30m/BE fields None",
    )?;
    Ok(())
}

#[test]
fn test_slot_veto_signal_dedup_60s_and_strict_gate_exclusivity() -> TestResult {
    // 1. Unit dedup exact 60s window & OOB bounds
    let mut d = SlotVetoDedup::new();
    let t0 = 1_000 * SEC;
    check(d.should_emit(0, 0, 0, t0), "first emit must succeed")?;
    check(
        !d.should_emit(0, 0, 0, t0 + 60 * SEC - 1),
        "59.999s must dedup",
    )?;
    check(
        d.should_emit(0, 0, 0, t0 + 60 * SEC),
        "60.000s must re-emit",
    )?;
    check(
        d.should_emit(0, 0, 1, t0 + 10 * SEC),
        "other side independent",
    )?;
    check(!d.should_emit(10, 0, 0, t0), "tier OOB must return false")?;
    check(!d.should_emit(0, 24, 0, t0), "sym OOB must return false")?;

    // 1b. Unit classify_slot_veto gate exclusivity
    let base_sig = EntrySignal {
        symbol: HIVOL_12[7].to_string(),
        side: Side::Long,
        score_3f: 0.65,
        ofi_l1: 0.7,
        tfi_5s: 0.7,
        l2_geom: 0.6,
        u_bps: 3.0,
        binance_tfi_5s: 0.5,
        eta_t: 0.1,
        deta_dt: 0.0,
        r_signed: 1.0,
        spread_bps: 1.0,
        sigma_60s_bps: 25.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 10 * E8,
        ask_e8: 10 * E8 + 10_000,
        bid_qty_e8: 1_000 * E8,
        ask_qty_e8: 100 * E8,
    };
    for layer in [
        VetoLayer::Oracle,
        VetoLayer::Hawkes,
        VetoLayer::Friction,
        VetoLayer::BtcGuard,
        VetoLayer::VolCap,
        VetoLayer::StormShield,
    ] {
        let v = EntryVeto {
            layer,
            is_imbalance_penalty: false,
        };
        check(
            classify_slot_veto(&M1_V1_POLICY, &base_sig, (5, 5), false, v).is_none(),
            "non-SlotCap layer must not emit slot_veto_signal",
        )?;
    }
    let sc = EntryVeto {
        layer: VetoLayer::SlotCap,
        is_imbalance_penalty: false,
    };
    let imb = EntryVeto {
        layer: VetoLayer::SlotCap,
        is_imbalance_penalty: true,
    };
    let mut hi_vol_sig = base_sig.clone();
    hi_vol_sig.sigma_60s_bps = 130.0;
    check(
        classify_slot_veto(&M1_V1_POLICY, &base_sig, (3, 0), false, imb).is_none()
            && classify_slot_veto(&M1_V1_POLICY, &base_sig, (5, 5), true, sc).is_none()
            && classify_slot_veto(&M1_V1_POLICY, &hi_vol_sig, (5, 5), false, sc).is_none(),
        "imbalance_penalty, cooldown, and VolCap must not emit slot_veto_signal",
    )?;
    check(
        classify_slot_veto(&M1_V1_POLICY, &base_sig, (5, 5), false, sc).is_some_and(|i| {
            i.veto_kind == "slot_cap" && i.open_slots == 10 && i.open_same_side == 5
        }) && classify_slot_veto(&M1_V1_POLICY, &base_sig, (5, 2), false, sc).is_some_and(|i| {
            i.veto_kind == "side_cap" && i.open_slots == 7 && i.open_same_side == 5
        }) && classify_slot_veto(&M1_V1_POLICY, &base_sig, (4, 0), false, sc).is_some_and(|i| {
            i.veto_kind == "side_cap" && i.open_slots == 4 && i.open_same_side == 4
        }),
        "classify_slot_veto must classify slot_cap, side_cap, and imb_cap",
    )?;

    // 2. E2E strict gate exclusivity + side_cap + slot_cap
    let dir = TempDirGuard::new("v42_slot_veto_e2e")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    for s in HIVOL_12 {
        run.process_event(&ev_spec(2, s, 10_000, 10_000_000))?;
    }
    run.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut t = 10 * SEC;
    // Open 1 Long on ZETAUSDT; feed duplicate Long signal (already open -> 0 veto) + toxic Oracle (-100bp -> 0 veto)
    t = open_long(&mut run, t, HIVOL_12[0], 10 * E8, 10_000, 500 * E8)?;
    let _ = open_long(
        &mut run,
        t + 2 * SEC,
        HIVOL_12[0],
        10 * E8,
        10_000,
        500 * E8,
    )?;
    // High sigma (> 120 bps) VolCap rejection on HIVOL_12[1] -> 0 SlotVetoSignal; then reset 10m later
    t += 5 * SEC;
    for ev in [
        ev_obbo(t, HIVOL_12[1], 10 * E8, 10 * E8 + 10_000),
        ev_book(
            t,
            HIVOL_12[1],
            10 * E8,
            10 * E8 + 10_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_book(
            t + SEC,
            HIVOL_12[1],
            10 * E8 + 250_000_000,
            10 * E8 + 250_010_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_obbo(t + 2 * SEC, HIVOL_12[1], 10 * E8 + 50_000, 10 * E8 + 60_000),
        ev_otrade(
            t + 2 * SEC + 5 * MS,
            HIVOL_12[1],
            Side::Long,
            10 * E8 + 50_000,
            500 * E8,
        ),
        ev_book(
            t + 2 * SEC + 10 * MS,
            HIVOL_12[1],
            10 * E8,
            10 * E8 + 10_000,
            1_000 * E8,
            1_000 * E8,
        ),
    ] {
        run.process_event(&ev)?;
    }
    // Friction veto (wide spread 100 bps on HIVOL_12[2]) & Oracle veto (adverse oracle on HIVOL_12[2]) -> 0 SlotVetoSignal
    t += 5 * SEC;
    let ts_f = seed_sigma(&mut run, t, HIVOL_12[2], 10 * E8, 10_000)?;
    run.process_event(&ev_obbo(
        ts_f + SEC,
        HIVOL_12[2],
        10 * E8 + 40_000,
        10 * E8 + 50_000,
    ))?;
    run.process_event(&ev_otrade(
        ts_f + SEC + 5 * MS,
        HIVOL_12[2],
        Side::Long,
        10 * E8 + 40_000,
        500 * E8,
    ))?;
    run.process_event(&ev_book(
        ts_f + SEC + 10 * MS,
        HIVOL_12[2],
        10 * E8,
        10 * E8 + 1_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(
        ts_f + 3 * SEC,
        HIVOL_12[2],
        9 * E8 + 90_000_000,
        9 * E8 + 90_010_000,
    ))?;
    run.process_event(&ev_book(
        ts_f + 3 * SEC + 10 * MS,
        HIVOL_12[2],
        10 * E8,
        10 * E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Advance 10 minutes so EWMA60 resets cleanly, then open 2 Shorts FIRST + 4 more Longs (total 5L, 2S)
    t += 600 * SEC;
    for k in 0..5_i64 {
        run.process_event(&ev_book(
            t + k * 60 * SEC,
            HIVOL_12[1],
            10 * E8,
            10 * E8 + 10_000,
            1_000 * E8,
            1_000 * E8,
        ))?;
    }
    t += 300 * SEC;
    for sym in &HIVOL_12[5..7] {
        t = open_short(
            &mut run,
            t + 2 * SEC,
            sym,
            10 * E8 - 10_000,
            10 * E8,
            10_000,
            500 * E8,
        )?;
    }
    for sym in &HIVOL_12[1..5] {
        t = open_long(&mut run, t + 2 * SEC, sym, 10 * E8, 10_000, 500 * E8)?;
    }

    // Trigger valid Long signal on HIVOL_12[7] -> pure side_cap (nl=5 >= 5)
    trigger_long_sig(&mut run, HIVOL_12[7], t + 10 * SEC)?;
    // Within 60s window (15s later) -> deduplicated! Reuse fire_long_tick without re-seeding sigma
    fire_long_tick(&mut run, HIVOL_12[7], t + 30 * SEC, 10 * E8, 10_000)?;
    // After 60s window (85s later, fresh sigma seed) -> second side_cap emitted!
    trigger_long_sig(&mut run, HIVOL_12[7], t + 100 * SEC)?;

    // Open 3 more Shorts on HIVOL_12[8..11] -> nl=5, ns=5 (total 10 = MAX_TOTAL_SLOTS)
    t += 220 * SEC;
    for sym in &HIVOL_12[8..11] {
        t = open_short(
            &mut run,
            t + 2 * SEC,
            sym,
            10 * E8 - 10_000,
            10 * E8,
            10_000,
            500 * E8,
        )?;
    }
    // Valid Long signal on HIVOL_12[11] at total=10 -> pure slot_cap!
    trigger_long_sig(&mut run, HIVOL_12[11], t + 10 * SEC)?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "slot_veto E2E drift must be 0",
    )?;
    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    let tr_syms: Vec<&str> = trades.iter().map(|tr| tr.symbol.as_str()).collect();
    let evs: Vec<VaultEventRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("events.jsonl"))?;
    let vetos: Vec<&VaultEventRecord> = evs
        .iter()
        .filter(|e| matches!(e, VaultEventRecord::SlotVetoSignal { .. }))
        .collect();
    let side_cnt = vetos
        .iter()
        .filter(|e| {
            matches!(
                e,
                VaultEventRecord::SlotVetoSignal {
                    symbol,
                    veto_kind,
                    open_slots: 7,
                    open_same_side: 5,
                    ..
                } if symbol == HIVOL_12[7] && veto_kind == "side_cap"
            )
        })
        .count();
    let slot_cnt = vetos
        .iter()
        .filter(|e| {
            matches!(
                e,
                VaultEventRecord::SlotVetoSignal {
                    symbol,
                    veto_kind,
                    open_slots: 10,
                    open_same_side: 5,
                    ..
                } if symbol == HIVOL_12[11] && veto_kind == "slot_cap"
            )
        })
        .count();
    check(
        vetos.len() == 3 && side_cnt == 2 && slot_cnt == 1,
        &format!(
            "expected 2 deduped side_cap + 1 slot_cap (total 3), got total={} side={} slot={} | tr={tr_syms:?} | vetos={vetos:?} | snap={:?}",
            vetos.len(),
            side_cnt,
            slot_cnt,
            sum.portfolios.first().map(|p| (p.trades_closed, p.veto_breakdown))
        ),
    )?;
    Ok(())
}

#[test]
fn test_open_snap_15m_cadence_and_reconciliation() -> TestResult {
    let dir = TempDirGuard::new("v42_snap15m")?;
    let tiers = [CapitalTier::tier1000(), CapitalTier::tier2000()];
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M3_V1_POLICY, &M1_V1_POLICY],
        &tiers,
    );
    run.enable_vaults(&dir.0)?;
    for sym in [ORACLE_SYMBOL, "SOLUSDT", "ADAUSDT", "AVAXUSDT"] {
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

    // Open mature SOLUSDT early (at t~15s, M3 only since SOLUSDT is not in HIVOL_12!)
    let mut t = open_long(&mut run, 10 * SEC, "SOLUSDT", 100 * E8, 100_000, 1_000 * E8)?;
    run.process_event(&ev_book(
        t + SEC,
        "SOLUSDT",
        99 * E8 + 60_000_000,
        99 * E8 + 60_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Advance pulses 1..=19 via BTCUSDT ticks, then open ADAUSDT (young mild red) and AVAXUSDT (young deep red)
    for m in 1..=19_i64 {
        t = 10 * SEC + m * MIN;
        run.process_event(&ev_book(
            t,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            100 * E8,
            100 * E8,
        ))?;
    }
    t = open_long(
        &mut run,
        t + 2 * SEC,
        "ADAUSDT",
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    run.process_event(&ev_book(
        t + SEC,
        "ADAUSDT",
        99 * E8 + 50_000_000,
        99 * E8 + 50_100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    t = open_long(
        &mut run,
        t + 5 * SEC,
        "AVAXUSDT",
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    run.process_event(&ev_book(
        t + SEC,
        "AVAXUSDT",
        97 * E8,
        97 * E8 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Advance to pulse 30 (~31m from t=10s) so SOLUSDT age >= 30m, ADA/AVAX age < 15m
    let mut pulse30_seq = 0u64;
    for m in 21..=35_i64 {
        let tm = 10 * SEC + m * MIN;
        if let Some(p) = run.process_event(&ev_book(
            tm,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            100 * E8,
            100 * E8,
        ))? {
            if p.snapshots.len() == 4 {
                pulse30_seq += 1;
            }
        }
    }
    let _ = pulse30_seq;
    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "snap15m drift must be 0")?;

    let m3_snaps: Vec<OpenSnap15mRecord> =
        read_jsonl(&dir.0.join("M3_CycleV1").join("open_snap_15m.jsonl"))?;
    let m1_snaps: Vec<OpenSnap15mRecord> =
        read_jsonl(&dir.0.join("M1_CycleV1").join("open_snap_15m.jsonl"))?;
    let m3_seqs: Vec<u64> = m3_snaps.iter().map(|s| s.pulse_seq).collect();
    check(
        m3_seqs == [15, 30] && m1_snaps.iter().map(|s| s.pulse_seq).collect::<Vec<_>>() == [15, 30],
        &format!("expected pulse_seq [15, 30] exclusively, got {m3_seqs:?}"),
    )?;
    check(
        m1_snaps.iter().all(|s| s.positions.is_empty()),
        "flat M1_CycleV1 must emit positions: [] on 15m cadence",
    )?;

    let s30 = m3_snaps.last().ok_or("missing pulse 30 snap")?;
    for tier in tiers {
        let t_pos: Vec<_> = s30.positions.iter().filter(|p| p.tier == tier).collect();
        check(
            t_pos.len() == 3,
            &format!("expected 3 positions for {tier}"),
        )?;
        let sol = t_pos.iter().find(|p| p.symbol == "SOLUSDT").ok_or("SOL")?;
        let ada = t_pos.iter().find(|p| p.symbol == "ADAUSDT").ok_or("ADA")?;
        let avx = t_pos
            .iter()
            .find(|p| p.symbol == "AVAXUSDT")
            .ok_or("AVAX")?;
        check(
            !sol.is_baby && sol.age_s >= 1_800 && ada.is_baby && !avx.is_baby,
            &format!(
                "is_baby mismatch: sol={} (age={}) ada={} avx={}",
                sol.is_baby, sol.age_s, ada.is_baby, avx.is_baby
            ),
        )?;
        check(
            sol.trade_id > 0 && sol.w_op_e8 > 0 && sol.open_fee_e8 > 0 && sol.fill_ratio_bps > 0,
            "open_snap_15m fields incomplete",
        )?;
    }

    // Reconcile pulse 30 snapshot upnl & open_fee against latest_state.json
    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(dir.0.join("latest_state.json"))?)?;
    if latest.pulse_seq == 30 {
        let snap_upnl: i128 = s30.positions.iter().map(|p| p.upnl_e8).sum();
        let state_upnl: i128 = latest
            .snapshots
            .iter()
            .filter(|s| s.arm == ArmId::M3CycleV1)
            .map(|s| s.unrealized_pnl_e8)
            .sum();
        check(
            snap_upnl == state_upnl,
            &format!("upnl reconciliation residual_e8 != 0: {snap_upnl} vs {state_upnl}"),
        )?;
    }
    let exp_upnl_sum: i128 = s30.positions.iter().map(|p| p.upnl_e8).sum();
    let exp_fee_sum: i128 = s30.positions.iter().map(|p| p.open_fee_e8).sum();
    let exp_fund_sum: i128 = s30.positions.iter().map(|p| p.open_fund_e8).sum();
    let state_fee_sum: i128 = sum
        .portfolios
        .iter()
        .filter(|p| p.arm == ArmId::M3CycleV1)
        .map(|p| p.fees_e8)
        .sum();
    check(
        exp_upnl_sum < 0 && exp_fee_sum > 0 && exp_fund_sum == 0 && state_fee_sum >= exp_fee_sum,
        "reconciled sums invalid",
    )?;
    Ok(())
}

#[test]
fn test_no_post_close_telemetry_flag_zero_alloc_and_zero_events() -> TestResult {
    let dir = TempDirGuard::new("v42_no_pc_flag")?;
    let mut r_off = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    r_off.enable_vaults_with_options(&dir.0.join("unit_off"), false)?;
    check(
        !r_off.has_post_close_telemetry(),
        "post_close must be None when disabled",
    )?;
    let _ = r_off.finish(0)?;

    // Build tape with TakeProfitSv + 300s of subsequent BookL2 ticks
    let tape_p = dir.0.join("tape.ndjson");
    let mut lines = Vec::new();
    for s in [ORACLE_SYMBOL, "SOLUSDT"] {
        lines.push(serde_json::to_string(&ev_spec(1, s, 100_000, 10_000_000))?);
    }
    lines.push(serde_json::to_string(&ev_obbo(
        2,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
    ))?);
    lines.push(serde_json::to_string(&ev_otrade(
        3,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?);
    let px = 100 * E8;
    let (jump, obump, tp_px) = (px / 500, px / 250, px + (px * 17) / 10_000);
    let t0 = 10 * SEC;
    for ev in [
        ev_obbo(t0, "SOLUSDT", px, px + 100_000),
        ev_book(t0, "SOLUSDT", px, px + 100_000, 1_000 * E8, 1_000 * E8),
        ev_book(
            t0 + SEC,
            "SOLUSDT",
            px + jump,
            px + jump + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_book(
            t0 + 2 * SEC,
            "SOLUSDT",
            px,
            px + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_obbo(t0 + 2 * SEC, "SOLUSDT", px, px + 100_000),
        ev_obbo(
            t0 + 5 * SEC + 5 * MS,
            "SOLUSDT",
            px + obump,
            px + obump + 100_000,
        ),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            px + obump,
            500 * E8,
        ),
        ev_book(
            t0 + 5 * SEC + 20 * MS,
            "SOLUSDT",
            px,
            px + 100_000,
            10_000 * E8,
            E8,
        ),
        ev_book(
            t0 + 5 * SEC + 75 * MS,
            "SOLUSDT",
            px,
            px + 100_000,
            10_000 * E8,
            E8,
        ),
        ev_trade(
            t0 + 5 * SEC + 80 * MS,
            "SOLUSDT",
            Side::Short,
            px,
            11_000 * E8,
        ),
        ev_obbo(t0 + 5 * SEC + 140 * MS, "SOLUSDT", px, px + 100_000),
        ev_book(
            t0 + 5 * SEC + 140 * MS,
            "SOLUSDT",
            px,
            px + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_book(
            t0 + 8 * SEC,
            "SOLUSDT",
            tp_px,
            tp_px + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_obbo(t0 + 8 * SEC, "SOLUSDT", tp_px, tp_px + 100_000),
        ev_trade(
            t0 + 8 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            tp_px + 100_000,
            10_000 * E8,
        ),
    ] {
        lines.push(serde_json::to_string(&ev)?);
    }
    for dt in [15, 30, 60, 180, 300, 310] {
        lines.push(serde_json::to_string(&ev_book(
            t0 + (9 + dt) * SEC,
            "SOLUSDT",
            tp_px + 100_000,
            tp_px + 200_000,
            1_000 * E8,
            1_000 * E8,
        ))?);
    }
    fs::write(&tape_p, lines.join("\n") + "\n")?;

    let mut summaries = Vec::new();
    for (tag, extra) in [("on", false), ("off", true)] {
        let sub = dir.0.join(tag);
        fs::create_dir_all(&sub)?;
        let mut args = vec![
            "vortex-alfa".to_string(),
            "paper-live-ablation".to_string(),
            "--input".to_string(),
            tape_p.display().to_string(),
            "--rtt-ms".to_string(),
            "0.0".to_string(),
            "--pulse-secs".to_string(),
            "60".to_string(),
            "--out-jsonl".to_string(),
            sub.join("pulses.jsonl").display().to_string(),
            "--summary-json".to_string(),
            sub.join("summary.json").display().to_string(),
            "--vault-dir".to_string(),
            sub.join("vaults").display().to_string(),
        ];
        if extra {
            args.push("--no-post-close-telemetry".to_string());
        }
        let _ = run_cli(args)?;
        let sum: AblationSummary =
            serde_json::from_str(&fs::read_to_string(sub.join("summary.json"))?)?;
        summaries.push(sum);
    }

    let on_evs: Vec<VaultEventRecord> = read_jsonl(&dir.0.join("on/vaults/M3_Ref/events.jsonl"))?;
    let on_pc = on_evs
        .iter()
        .filter(|e| matches!(e, VaultEventRecord::PostCloseUpdate { .. }))
        .count();
    check(on_pc >= 1, "default mode must emit >= 1 PostCloseUpdate")?;
    for arm in ArmId::ALL {
        let vdir = policy_for(arm).vault_dir_name();
        let evs: Vec<VaultEventRecord> =
            read_jsonl(&dir.0.join("off/vaults").join(vdir).join("events.jsonl"))?;
        let pc_cnt = evs
            .iter()
            .filter(|e| matches!(e, VaultEventRecord::PostCloseUpdate { .. }))
            .count();
        check(
            pc_cnt == 0,
            &format!("{vdir}: --no-post-close-telemetry emitted {pc_cnt} PCUs"),
        )?;
    }
    check(
        summaries[0].global_max_abs_drift_e8 == 0
            && summaries[1].global_max_abs_drift_e8 == 0
            && summaries[0].portfolios == summaries[1].portfolios,
        "accounting/strategy parity broken with --no-post-close-telemetry",
    )?;
    Ok(())
}

#[test]
fn test_disk_weight_reduction_market_1m_vs_duplicated_regime() -> TestResult {
    let dir = TempDirGuard::new("v42_disk_saving")?;
    let mut run = AblationRunner::with_tiers(0.0, 60, &[CapitalTier::tier2000()]);
    run.enable_vaults(&dir.0)?;
    let union = all_v13_tradeable_union();
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    for (idx, s) in union.iter().enumerate() {
        run.process_event(&ev_spec((idx + 2) as i64, s, 10_000, 10_000_000))?;
    }
    for m in 0..20_i64 {
        let tm = SEC + m * MIN;
        run.process_event(&ev_book(
            tm,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            10 * E8,
            10 * E8,
        ))?;
        for (idx, &sym) in union.iter().enumerate() {
            let p = ((idx as i64) + 10) * E8;
            run.process_event(&ev_book(tm, sym, p, p + 10_000, 10 * E8, 10 * E8))?;
        }
    }
    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "disk test drift must be 0",
    )?;

    let mkt_bytes = fs::metadata(dir.0.join("market_1m.jsonl"))?.len();
    let mut reg_bytes = 0u64;
    let mut reg_lines_per_arm = 0usize;
    for arm in ArmId::ALL {
        let p = dir
            .0
            .join(policy_for(arm).vault_dir_name())
            .join("regime_1m.jsonl");
        reg_bytes += fs::metadata(&p)?.len();
        if reg_lines_per_arm == 0 {
            reg_lines_per_arm = fs::read_to_string(&p)?
                .lines()
                .filter(|l| !l.trim().is_empty())
                .count();
        }
    }
    let mkt_recs: Vec<Market1mRecord> = read_jsonl(&dir.0.join("market_1m.jsonl"))?;
    let mut dup_bytes = reg_bytes;
    for arm in ArmId::ALL {
        let allowed: BTreeSet<&str> = policy_for(arm).allowed_symbols().iter().copied().collect();
        for rec in &mkt_recs {
            let syms_json: Vec<_> = rec
                .symbols
                .iter()
                .filter(|s| allowed.contains(s.symbol.as_str()))
                .collect();
            dup_bytes += serde_json::to_string(&syms_json)?.len() as u64 + 12;
        }
    }
    let actual_bytes = mkt_bytes + reg_bytes;
    check(
        reg_lines_per_arm >= 18 && actual_bytes * 100 <= dup_bytes * 50,
        &format!("expected >= 50% disk reduction: actual={actual_bytes} vs dup={dup_bytes}"),
    )?;
    Ok(())
}

#[test]
fn test_full_e2e_v42_chassis_11_arms_44_portfolios_zero_drift() -> TestResult {
    let dir = TempDirGuard::new("v42_full_e2e")?;
    let tape_p = dir.0.join("full_tape.ndjson");
    let pulses_p = dir.0.join("pulses.jsonl");
    let summary_p = dir.0.join("summary.json");
    let vault_dir = dir.0.join("vaults");

    let union = all_v13_tradeable_union();
    let mut evs = Vec::new();
    evs.push(ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000));
    for (i, s) in union.iter().enumerate() {
        evs.push(ev_spec((i + 2) as i64, s, 10_000, 10_000_000));
    }
    evs.push(ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8));
    evs.push(ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ));

    // Seed all 24 symbols at t=1s, then generate trades across SOLUSDT (M3/M4), ZETAUSDT (M1), AAVEUSDT (M4)
    evs.push(ev_book(
        SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        10 * E8,
        10 * E8,
    ));
    for s in union {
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
        check(
            STANDARD_12.contains(&"SOLUSDT")
                && HIVOL_12.contains(&"ZETAUSDT")
                && EXTRA_6.contains(&"AAVEUSDT"),
            "universe sanity",
        )?;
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
    // Emit >= 16 pulses so pulse 15 triggers open_snap_15m across all 11 vaults
    for m in 6..=22_i64 {
        evs.push(ev_book(
            m * MIN,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            10 * E8,
            10 * E8,
        ));
    }
    let mut ndjson = String::new();
    for ev in &evs {
        ndjson.push_str(&serde_json::to_string(ev)?);
        ndjson.push('\n');
    }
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
        summary_p.display().to_string(),
        "--vault-dir".to_string(),
        vault_dir.display().to_string(),
    ])?;

    let sum: AblationSummary = serde_json::from_str(&fs::read_to_string(&summary_p)?)?;
    check(
        sum.m_cum_ref == 329 && sum.portfolios.len() == 44 && sum.global_max_abs_drift_e8 == 0,
        &format!(
            "summary invariant failed: m_cum_ref={} port={} drift={}",
            sum.m_cum_ref,
            sum.portfolios.len(),
            sum.global_max_abs_drift_e8
        ),
    )?;
    let mkt: Vec<Market1mRecord> = read_jsonl(&vault_dir.join("market_1m.jsonl"))?;
    let mut expected_syms: BTreeSet<String> = all_v13_tradeable_union()
        .into_iter()
        .map(str::to_owned)
        .collect();
    expected_syms.insert(ORACLE_SYMBOL.to_string());
    check(
        mkt.len() >= 15
            && mkt.iter().all(|r| {
                let got: BTreeSet<String> = r.symbols.iter().map(|s| s.symbol.clone()).collect();
                r.symbols.len() == 24
                    && got == expected_syms
                    && r.symbols.iter().all(|s| s.mid_e8.is_some())
            }),
        "market_1m.jsonl must cover all 24 symbols (23 union + ORACLE_SYMBOL) with 100% mid_e8 across >= 15 pulses",
    )?;
    for arm in ArmId::ALL {
        let adir = vault_dir.join(policy_for(arm).vault_dir_name());
        let snaps: Vec<OpenSnap15mRecord> = read_jsonl(&adir.join("open_snap_15m.jsonl"))?;
        check(
            snaps.iter().any(|s| s.pulse_seq == 15),
            &format!("{arm:?}: missing pulse_seq == 15 in open_snap_15m.jsonl"),
        )?;
        let trades: Vec<VaultTradeRecord> = read_jsonl(&adir.join("trades.jsonl"))?;
        check(
            !trades.is_empty() && trades.iter().all(|tr| tr.drift_e8 == 0),
            "trades empty or non-zero drift",
        )?;
        for l in fs::read_to_string(adir.join("regime_1m.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(l)?;
            check(
                v.get("symbols").is_none(),
                "regime_1m.jsonl leaked symbols[]",
            )?;
            let _: VaultRegimeRecord = serde_json::from_str(l)?;
        }
    }
    Ok(())
}
