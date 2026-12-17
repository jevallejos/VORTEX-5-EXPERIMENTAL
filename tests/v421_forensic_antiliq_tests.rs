#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::mem::size_of;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_flight_recorder::{
    clamp_i128_to_i64, FlightBlackboxRecord, FlightRecorder, FlightSample1s, FlightTrigger,
};
use vortex_alfa::application::ablation_market_1m::{
    Market1mRecord, MarketBar1mSlot, MarketBar1mTracker,
};
use vortex_alfa::application::ablation_runner::{AblationRunner, ClosedTradeRecord, M_CUM_REF};
use vortex_alfa::application::ablation_shield_veto::{
    classify_shield_veto, ShieldVetoDedup, ShieldVetoLayer,
};
use vortex_alfa::application::ablation_trade_traj::{TradeTrajectory5, TrajTickInput};
use vortex_alfa::application::ablation_vault_types::{
    VaultEventRecord, VaultSummaryAll, VaultTradeRecord,
};
use vortex_alfa::domain::arms::fortress_v3_variants::M1_FORTRESS_V3_POLICY;
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::policy_for;
use vortex_alfa::domain::arms::universes::{all_v13_tradeable_union, HIVOL_12, ORACLE_SYMBOL};
use vortex_alfa::domain::signals::ablation_signals::SignalEngine;
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, LiveEvent, VetoLayer,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};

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

fn ev_funding(
    t: i64,
    sym: &str,
    fr: f64,
    mark_px_e8: i64,
    index_px_e8: i64,
    is_settlement: bool,
) -> LiveEvent {
    LiveEvent::FundingTick {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        funding_rate: fr,
        next_funding_ns: t + 8 * 3_600 * SEC,
        mark_price_e8: mark_px_e8,
        index_price_e8: index_px_e8,
        is_settlement,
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

fn seed_sigma_calm(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 1_000 * E8;
    let jump = (px / 1_000).max(tick);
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

/// Opens a long position on `sym` and returns `(end_ts_ns, fill_ts_ns)` for `rtt_ms = 0.0`.
fn open_long(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<(i64, i64), Box<dyn Error>> {
    let ts = seed_sigma_calm(run, t0, sym, px, tick)?;
    let (bq0, bq1, obump) = (1_000 * E8, 10_000 * E8, (px / 250).max(tick));
    let t = ts + 3 * SEC;
    let t_fill = t + 80 * MS;
    for ev in [
        ev_obbo(t + 5 * MS, sym, px + obump, px + obump + tick),
        ev_otrade(t + 10 * MS, sym, Side::Long, px + obump, 500 * E8),
        ev_book(t + 20 * MS, sym, px, px + tick, bq1, E8),
        ev_book(t + 75 * MS, sym, px, px + tick, bq1, E8),
        ev_trade(t_fill, sym, Side::Short, px, bq1 + fill_qty),
        ev_obbo(t + 140 * MS, sym, px, px + tick),
        ev_book(t + 140 * MS, sym, px, px + tick, bq0, bq0),
    ] {
        run.process_event(&ev)?;
    }
    Ok((t + 140 * MS, t_fill))
}

fn fire_long_signal(run: &mut AblationRunner, sym: &str, t: i64, px: i64, tick: i64) -> TestResult {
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

fn read_jsonl_values(path: &Path) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    read_jsonl::<serde_json::Value>(path)
}

#[test]
fn market_1m_enrichment_mark_index_basis_funding_l1_vol_hawkes_and_carryover() -> TestResult {
    // 1. Unit assertions across all 9 new Market1mSymbol fields + asymmetric L1 + carryover
    let mut tr = MarketBar1mTracker::new();
    let syms = vec![
        "SOLUSDT".to_string(),
        "ADAUSDT".to_string(),
        "BTCUSDT".to_string(),
    ];
    let se = SignalEngine::new();
    let bsp = BTreeMap::new();

    // SOLUSDT: asymmetric L1 mins (bid min=200*E8, ask min=100*E8+20_000), buy/sell vols, max basis, Hawkes
    tr.on_book_l2(0, (100 * E8, 2 * E8), (100 * E8 + 20_000, 5 * E8));
    tr.on_book_l2(0, (100 * E8, 6 * E8), (100 * E8 + 20_000, E8));
    tr.on_trade(0, Side::Long, 100 * E8, 3 * E8);
    tr.on_trade(0, Side::Long, 102 * E8, E8);
    tr.on_trade(0, Side::Short, 99 * E8, 2 * E8);
    tr.on_funding_tick(0, 0.0001, 100 * E8 + 50_000_000, 100 * E8); // +50 bps basis
    tr.on_funding_tick(0, -0.00025, 99 * E8 + 80_000_000, 100 * E8); // -20 bps basis, fr = -25_000
    tr.on_hawkes(0, 0.25);
    tr.on_hawkes(0, 0.85);
    tr.on_hawkes(0, 0.40);

    // ADAUSDT: book L2 only, never received funding/trade/hawkes
    tr.on_book_l2(1, (10 * E8, 4 * E8), (10 * E8 + 10_000, 7 * E8));

    let p1 = tr.build_pulse_record((1, 60 * SEC, 0.0), &syms, &se, &bsp);
    let sol1 = &p1.symbols[0];
    let ada1 = &p1.symbols[1];
    let btc1 = &p1.symbols[2];

    check(
        sol1.ticks_1m == 2
            && sol1.close_mark_e8 == Some(99 * E8_128 + 80_000_000)
            && sol1.close_index_e8 == Some(100 * E8_128)
            && sol1
                .max_abs_basis_1m_bps
                .is_some_and(|b| (b - 50.0).abs() < 1e-3)
            && sol1.funding_rate_e8 == Some(-25_000)
            && sol1.min_bid_l1_e8 == Some(200 * E8_128)
            && sol1.min_ask_l1_e8 == Some(100 * E8_128 + 20_000)
            && sol1.min_l1_depth_e8 == sol1.min_ask_l1_e8
            && sol1.buy_vol_1m_e8 == 402 * E8_128
            && sol1.sell_vol_1m_e8 == 198 * E8_128
            && (sol1.max_hawkes_rho_1m - 0.85).abs() < 1e-5,
        &format!("SOLUSDT pulse 1 enrichment mismatch: {sol1:?}"),
    )?;

    check(
        ada1.ticks_1m == 1
            && ada1.close_mark_e8.is_none()
            && ada1.close_index_e8.is_none()
            && ada1.max_abs_basis_1m_bps.is_none()
            && ada1.funding_rate_e8.is_none()
            && ada1.min_bid_l1_e8 == Some(40 * E8_128)
            && ada1.min_ask_l1_e8 == Some(70 * E8_128 + 70_000)
            && ada1.buy_vol_1m_e8 == 0
            && ada1.sell_vol_1m_e8 == 0
            && ada1.max_hawkes_rho_1m == 0.0,
        &format!("ADAUSDT pulse 1 never-received checks failed: {ada1:?}"),
    )?;

    check(
        btc1.ticks_1m == 0
            && btc1.mid_e8.is_none()
            && btc1.close_mark_e8.is_none()
            && btc1.close_index_e8.is_none()
            && btc1.max_abs_basis_1m_bps.is_none()
            && btc1.funding_rate_e8.is_none()
            && btc1.min_bid_l1_e8.is_none()
            && btc1.min_ask_l1_e8.is_none()
            && btc1.buy_vol_1m_e8 == 0
            && btc1.sell_vol_1m_e8 == 0
            && btc1.max_hawkes_rho_1m == 0.0,
        &format!("BTCUSDT unseeded symbol must have None/0: {btc1:?}"),
    )?;

    // Pulse 2: only BTCUSDT ticks; SOLUSDT & ADAUSDT have ticks_1m == 0
    tr.on_book_l2(2, (50_000 * E8, E8), (50_001 * E8, E8));
    let p2 = tr.build_pulse_record((2, 120 * SEC, 0.0), &syms, &se, &bsp);
    let sol2 = &p2.symbols[0];
    let ada2 = &p2.symbols[1];

    check(
        sol2.ticks_1m == 0
            && sol2.mid_e8 == Some(100 * E8_128 + 10_000)
            && sol2.min_bid_l1_e8.is_none()
            && sol2.min_ask_l1_e8.is_none()
            && sol2.min_l1_depth_e8.is_none()
            && sol2.buy_vol_1m_e8 == 0
            && sol2.sell_vol_1m_e8 == 0
            && sol2.max_hawkes_rho_1m == 0.0
            && sol2.close_mark_e8 == Some(99 * E8_128 + 80_000_000)
            && sol2.close_index_e8 == Some(100 * E8_128)
            && sol2.funding_rate_e8 == Some(-25_000)
            && sol2
                .max_abs_basis_1m_bps
                .is_some_and(|b| (b - 20.0).abs() < 1e-3),
        &format!("SOLUSDT pulse 2 causal carryover mismatch: {sol2:?}"),
    )?;

    check(
        ada2.ticks_1m == 0
            && ada2.mid_e8 == ada1.mid_e8
            && ada2.close_mark_e8.is_none()
            && ada2.close_index_e8.is_none()
            && ada2.max_abs_basis_1m_bps.is_none()
            && ada2.funding_rate_e8.is_none()
            && ada2.min_bid_l1_e8.is_none()
            && ada2.min_ask_l1_e8.is_none(),
        &format!("ADAUSDT pulse 2 carryover mismatch: {ada2:?}"),
    )?;

    // 2. E2E verification through AblationRunner -> market_1m.jsonl
    let dir = TempDirGuard::new("v421_mkt1m_enrich")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    for s in [ORACLE_SYMBOL, "ZETAUSDT", "DOGEUSDT"] {
        run.process_event(&ev_spec(1, s, 10_000, 1_000_000))?;
    }
    // Minute 1: ZETAUSDT receives book, buy/sell trades, and 2 funding ticks
    run.process_event(&ev_book(
        2 * SEC,
        "ZETAUSDT",
        10 * E8,
        10 * E8 + 10_000,
        3 * E8,
        9 * E8,
    ))?;
    run.process_event(&ev_book(
        3 * SEC,
        "ZETAUSDT",
        10 * E8,
        10 * E8 + 10_000,
        8 * E8,
        2 * E8,
    ))?;
    run.process_event(&ev_trade(4 * SEC, "ZETAUSDT", Side::Long, 10 * E8, 5 * E8))?;
    run.process_event(&ev_trade(5 * SEC, "ZETAUSDT", Side::Short, 10 * E8, 4 * E8))?;
    run.process_event(&ev_funding(
        6 * SEC,
        "ZETAUSDT",
        0.00015,
        10 * E8 + 300_000,
        10 * E8,
        false,
    ))?; // 3 bps
    run.process_event(&ev_funding(
        7 * SEC,
        "ZETAUSDT",
        0.00020,
        10 * E8 - 100_000,
        10 * E8,
        false,
    ))?; // 1 bp
    run.process_event(&ev_book(
        8 * SEC,
        "DOGEUSDT",
        5 * E8,
        5 * E8 + 10_000,
        4 * E8,
        4 * E8,
    ))?;
    // Trigger pulse 1 at 62s and pulse 2 at 122s (ZETAUSDT silent in minute 2)
    run.process_event(&ev_book(
        62 * SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        E8,
        E8,
    ))?;
    run.process_event(&ev_book(
        122 * SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        E8,
        E8,
    ))?;
    run.finish(0)?;

    let mkt: Vec<Market1mRecord> = read_jsonl(&dir.0.join("market_1m.jsonl"))?;
    check(mkt.len() >= 2, "expected >= 2 pulses in market_1m.jsonl")?;
    let z1 = mkt[0]
        .symbols
        .iter()
        .find(|s| s.symbol == "ZETAUSDT")
        .ok_or("missing ZETAUSDT p1")?;
    let d1 = mkt[0]
        .symbols
        .iter()
        .find(|s| s.symbol == "DOGEUSDT")
        .ok_or("missing DOGEUSDT p1")?;
    let z2 = mkt[1]
        .symbols
        .iter()
        .find(|s| s.symbol == "ZETAUSDT")
        .ok_or("missing ZETAUSDT p2")?;
    check(
        z1.close_mark_e8 == Some(10 * E8_128 - 100_000)
            && z1.close_index_e8 == Some(10 * E8_128)
            && z1
                .max_abs_basis_1m_bps
                .is_some_and(|b| (b - 3.0).abs() < 1e-2)
            && z1.funding_rate_e8 == Some(20_000)
            && z1.min_bid_l1_e8 == Some(30 * E8_128)
            && z1.min_ask_l1_e8 == Some(20 * E8_128 + 20_000)
            && z1.buy_vol_1m_e8 == 50 * E8_128
            && z1.sell_vol_1m_e8 == 40 * E8_128
            && z1.max_hawkes_rho_1m > 0.0,
        &format!("E2E ZETAUSDT p1 enrichment mismatch: {z1:?}"),
    )?;
    check(
        d1.close_mark_e8.is_none()
            && d1.close_index_e8.is_none()
            && d1.max_abs_basis_1m_bps.is_none()
            && d1.funding_rate_e8.is_none(),
        &format!("E2E DOGEUSDT p1 must have null mark/index/basis/funding: {d1:?}"),
    )?;
    check(
        z2.ticks_1m == 0
            && z2.min_bid_l1_e8.is_none()
            && z2.min_ask_l1_e8.is_none()
            && z2.buy_vol_1m_e8 == 0
            && z2.sell_vol_1m_e8 == 0
            && z2.max_hawkes_rho_1m == 0.0
            && z2.close_mark_e8 == z1.close_mark_e8
            && z2.close_index_e8 == z1.close_index_e8
            && z2.funding_rate_e8 == z1.funding_rate_e8,
        &format!("E2E ZETAUSDT p2 carryover mismatch: {z2:?}"),
    )?;
    Ok(())
}

#[test]
fn funding_tick_retrocompat_without_mark_or_index_never_fabricates_index() -> TestResult {
    let legacy_json = r#"{"type":"FundingTick","recv_ns":5000000000,"exch_ns":5000000000,"symbol":"ZETAUSDT","funding_rate":0.0,"next_funding_ns":28805000000000,"mark_price_e8":10100000000}"#;
    let alias_both = r#"{"type":"FundingTick","recv_ns":5000000000,"exch_ns":5000000000,"symbol":"DOGEUSDT","funding_rate":-0.0003,"next_funding_ns":28805000000000,"mark_px_e8":500000000,"index_px_e8":499500000}"#;
    let alias_mark_only = r#"{"type":"FundingTick","recv_ns":5000000000,"exch_ns":5000000000,"symbol":"UNIUSDT","funding_rate":0.0001,"next_funding_ns":28805000000000,"mark_px_e8":800000000}"#;

    let ev_leg: LiveEvent = serde_json::from_str(legacy_json)?;
    let ev_ab: LiveEvent = serde_json::from_str(alias_both)?;
    let ev_amo: LiveEvent = serde_json::from_str(alias_mark_only)?;

    check(
        matches!(
            &ev_leg,
            LiveEvent::FundingTick {
                mark_price_e8: 10_100_000_000,
                index_price_e8: 0,
                is_settlement: false,
                ..
            }
        ),
        &format!("legacy FundingTick retrocompat mismatch: {ev_leg:?}"),
    )?;
    check(
        matches!(
            &ev_ab,
            LiveEvent::FundingTick {
                mark_price_e8: 500_000_000,
                index_price_e8: 499_500_000,
                ..
            }
        ),
        &format!("mark_px_e8/index_px_e8 alias mismatch: {ev_ab:?}"),
    )?;
    check(
        matches!(
            &ev_amo,
            LiveEvent::FundingTick {
                mark_price_e8: 800_000_000,
                index_price_e8: 0,
                ..
            }
        ),
        &format!("mark_px_e8-only alias mismatch: {ev_amo:?}"),
    )?;

    let dir = TempDirGuard::new("v421_funding_retro")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    for s in [ORACLE_SYMBOL, "ZETAUSDT", "DOGEUSDT", "UNIUSDT"] {
        run.process_event(&ev_spec(1, s, 10_000, 1_000_000))?;
    }
    run.process_event(&ev_book(
        2 * SEC,
        "ZETAUSDT",
        100 * E8,
        100 * E8 + 10_000,
        10 * E8,
        10 * E8,
    ))?;
    run.process_event(&ev_book(
        2 * SEC,
        "DOGEUSDT",
        5 * E8,
        5 * E8 + 10_000,
        10 * E8,
        10 * E8,
    ))?;
    run.process_event(&ev_book(
        2 * SEC,
        "UNIUSDT",
        8 * E8,
        8 * E8 + 10_000,
        10 * E8,
        10 * E8,
    ))?;
    // ZETAUSDT uses legacy FundingTick (funding_rate == 0.0, mark = 101*E8, index = 0)
    run.process_event(&ev_leg)?;
    // DOGEUSDT receives zero mark & zero index with funding_rate == 0.0
    run.process_event(&ev_funding(6 * SEC, "DOGEUSDT", 0.0, 0, 0, false))?;
    // Trigger pulse
    run.process_event(&ev_book(
        62 * SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        E8,
        E8,
    ))?;
    run.finish(0)?;

    let recs = read_jsonl_values(&dir.0.join("market_1m.jsonl"))?;
    check(!recs.is_empty(), "expected >= 1 market_1m record")?;
    let syms = recs[0]["symbols"].as_array().ok_or("symbols array")?;
    let find_sym = |name: &str| {
        syms.iter()
            .find(|v| v["symbol"].as_str() == Some(name))
            .ok_or_else(|| format!("missing {name}"))
    };

    let zeta = find_sym("ZETAUSDT")?;
    check(
        !zeta["mid_e8"].is_null()
            && zeta["close_mark_e8"].as_i64() == Some(10_100_000_000)
            && zeta["close_index_e8"].is_null()
            && zeta["max_abs_basis_1m_bps"].is_null()
            && zeta["funding_rate_e8"].as_i64() == Some(0),
        &format!("ZETAUSDT fabricated index or null funding_rate_e8: {zeta}"),
    )?;

    let doge = find_sym("DOGEUSDT")?;
    check(
        !doge["mid_e8"].is_null()
            && doge["close_mark_e8"].is_null()
            && doge["close_index_e8"].is_null()
            && doge["max_abs_basis_1m_bps"].is_null()
            && doge["funding_rate_e8"].as_i64() == Some(0),
        &format!("DOGEUSDT zero mark/index check failed: {doge}"),
    )?;

    let uni = find_sym("UNIUSDT")?;
    check(
        !uni["mid_e8"].is_null()
            && uni["close_mark_e8"].is_null()
            && uni["close_index_e8"].is_null()
            && uni["max_abs_basis_1m_bps"].is_null()
            && uni["funding_rate_e8"].is_null(),
        &format!("UNIUSDT without FundingTick must have all 4 fields null: {uni}"),
    )?;
    Ok(())
}

#[test]
fn drawdown_ladder_clean_tp_all_null() -> TestResult {
    let dir = TempDirGuard::new("v421_ladder_clean_tp")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let px = 100 * E8;
    let tick = 10_000;
    let (mut t, _) = open_long(&mut run, 10 * SEC, "ZETAUSDT", px, tick, 500 * E8)?;
    // Slight dip (-50 bps < 200 bps) then TP fill
    t += 3 * SEC;
    let dip = 99 * E8 + 50_000_000;
    run.process_event(&ev_book(
        t,
        "ZETAUSDT",
        dip,
        dip + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;
    let tp_px = px + (px * 17) / 10_000;
    run.process_event(&ev_book(
        t + 2 * SEC,
        "ZETAUSDT",
        tp_px,
        tp_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_trade(
        t + 3 * SEC,
        "ZETAUSDT",
        Side::Long,
        tp_px + tick,
        5_000 * E8,
    ))?;

    let mut closed_cb: Vec<ClosedTradeRecord> = Vec::new();
    let sum = run.finish_with(0, &mut |r| {
        closed_cb.push(r.clone());
        Ok(())
    })?;
    check(sum.global_max_abs_drift_e8 == 0, "clean TP drift != 0")?;
    check(closed_cb.is_empty(), "trade should close before EOF")?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    let raw_trades = read_jsonl_values(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    check(
        trades.len() == 1 && raw_trades.len() == 1,
        "expected 1 clean TP trade",
    )?;

    let tr = &trades[0];
    check(
        tr.exit_reason == ExitReason::TakeProfitSv
            && tr.sec_to_mae_200_bp.is_none()
            && tr.sec_to_mae_500_bp.is_none()
            && tr.sec_to_mae_945_bp.is_none()
            && tr.sec_to_mae_1500_bp.is_none()
            && tr.best_recovery_after_500bp_bps.is_none(),
        &format!("clean TP ladder fields must all be None: {tr:?}"),
    )?;

    let obj = raw_trades[0].as_object().ok_or("trade JSON object")?;
    for key in [
        "sec_to_mae_200_bp",
        "sec_to_mae_500_bp",
        "sec_to_mae_945_bp",
        "sec_to_mae_1500_bp",
        "best_recovery_after_500bp_bps",
    ] {
        check(
            obj.get(key) == Some(&serde_json::Value::Null),
            &format!("clean TP raw JSON key {key} must be explicit null: {obj:?}"),
        )?;
    }
    Ok(())
}

#[test]
fn drawdown_ladder_recovery_after_500bp_to_tp() -> TestResult {
    // 1. Unit verification on TradeTrajectory5
    let mut traj = TradeTrajectory5::default();
    let ets = 100 * SEC;
    let epx = 100 * E8;
    // +50 bps favorable excursion BEFORE touching -500 bps must NOT pollute recovery
    traj.on_ladder_tick(ets + 2 * SEC, ets, Side::Long, epx, 100 * E8 + 50_000_000);
    check(
        traj.best_recovery_after_500bp_bps().is_none(),
        "pre-500bp +50bp excursion must not set best_recovery_after_500bp_bps",
    )?;
    // Drop to -620 bps at t=10s
    traj.on_ladder_tick(ets + 10 * SEC, ets, Side::Long, epx, 93 * E8 + 80_000_000);
    check(
        traj.sec_to_mae_200_bp() == Some(10)
            && traj.sec_to_mae_500_bp() == Some(10)
            && traj.sec_to_mae_945_bp().is_none()
            && traj.sec_to_mae_1500_bp().is_none(),
        &format!("unit ladder milestones mismatch at -620bp: {traj:?}"),
    )?;
    // Recover to +15 bps at t=20s via TrajTickInput
    traj.on_book_tick(&TrajTickInput {
        ts_ns: ets + 20 * SEC,
        entry_ts_ns: ets,
        side: Side::Long,
        entry_px_e8: epx,
        mark_px_e8: 100 * E8 + 15_000_000,
        qty_e8: E8,
        total_filled_qty_e8: E8,
        target_notional_e8: 100 * E8_128,
        open_fee_e8: 200_000,
        open_fund_e8: 0,
        mae_abs_bps: 620.0,
    });
    check(
        traj.best_recovery_after_500bp_bps() == Some(15),
        &format!(
            "unit recovery mismatch: {:?}",
            traj.best_recovery_after_500bp_bps()
        ),
    )?;

    // 2. E2E verification through AblationRunner -> trades.jsonl
    let dir = TempDirGuard::new("v421_ladder_rec_tp")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let px = 100 * E8;
    let tick = 10_000;
    let (_, t_entry) = open_long(&mut run, 10 * SEC, "ZETAUSDT", px, tick, 500 * E8)?;

    // +50 bps favorable excursion at t_entry + 2s (FifoDualClockEngine::on_book does not fill resting TP)
    let fav_px = 100 * E8 + 50_000_000;
    run.process_event(&ev_book(
        t_entry + 2 * SEC,
        "ZETAUSDT",
        fav_px,
        fav_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // -620 bps adverse excursion at t_entry + 10s
    let adv_px = 93 * E8 + 80_000_000;
    run.process_event(&ev_book(
        t_entry + 10 * SEC,
        "ZETAUSDT",
        adv_px,
        adv_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Subsequent TP fill (+15..+17 bps) at t_entry + 20s
    let tp_px = px + (px * 17) / 10_000;
    run.process_event(&ev_book(
        t_entry + 19 * SEC,
        "ZETAUSDT",
        tp_px - 20_000,
        tp_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_trade(
        t_entry + 20 * SEC,
        "ZETAUSDT",
        Side::Long,
        tp_px + tick,
        5_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "recovery TP drift != 0")?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    check(trades.len() == 1, "expected 1 recovery TP trade")?;
    let tr = &trades[0];
    check(
        tr.exit_reason == ExitReason::TakeProfitSv
            && tr.sec_to_mae_200_bp == Some(10)
            && tr.sec_to_mae_500_bp == Some(10)
            && tr.sec_to_mae_945_bp.is_none()
            && tr.sec_to_mae_1500_bp.is_none()
            && tr
                .best_recovery_after_500bp_bps
                .is_some_and(|r| r > 0 && r < 40),
        &format!("E2E recovery after 500bp ladder mismatch: {tr:?}"),
    )?;
    Ok(())
}

#[test]
fn drawdown_ladder_isolated_liquidation_non_decreasing_milestones() -> TestResult {
    let dir = TempDirGuard::new("v421_ladder_liq")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let px = 100 * E8;
    let tick = 10_000;

    // Case A: Progressive drawdown on ZETAUSDT -> 5s (200bp), 15s (500bp), 30s (945bp), 45s (1500bp), 60s liq
    let (_, t_a) = open_long(&mut run, 10 * SEC, "ZETAUSDT", px, tick, 500 * E8)?;
    for (dt_s, drop_px) in [
        (5_i64, 97 * E8 + 50_000_000),  // -250 bps
        (15_i64, 94 * E8 + 50_000_000), // -550 bps
        (30_i64, 90 * E8),              // -1000 bps
        (45_i64, 84 * E8 + 50_000_000), // -1550 bps
        (60_i64, 80 * E8),              // -2000 bps -> IsolatedLiquidation
    ] {
        run.process_event(&ev_book(
            t_a + dt_s * SEC,
            "ZETAUSDT",
            drop_px,
            drop_px + tick,
            1_000 * E8,
            1_000 * E8,
        ))?;
    }

    // Case B: Instant gap liquidation on DOGEUSDT at t_b + 12s -> all 4 milestones equal (12)
    let (_, t_b) = open_long(&mut run, t_a + 100 * SEC, "DOGEUSDT", px, tick, 500 * E8)?;
    let gap_px = 80 * E8; // -2000 bps
    run.process_event(&ev_book(
        t_b + 12 * SEC,
        "DOGEUSDT",
        gap_px,
        gap_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "liq drift != 0")?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    let prog = trades
        .iter()
        .find(|t| t.symbol == "ZETAUSDT")
        .ok_or("missing progressive liq trade")?;
    let gap = trades
        .iter()
        .find(|t| t.symbol == "DOGEUSDT")
        .ok_or("missing gap liq trade")?;

    check(
        prog.exit_reason == ExitReason::IsolatedLiquidation
            && prog.sec_to_mae_200_bp == Some(5)
            && prog.sec_to_mae_500_bp == Some(15)
            && prog.sec_to_mae_945_bp == Some(30)
            && prog.sec_to_mae_1500_bp == Some(45),
        &format!("progressive liq milestones mismatch: {prog:?}"),
    )?;

    match (
        gap.sec_to_mae_200_bp,
        gap.sec_to_mae_500_bp,
        gap.sec_to_mae_945_bp,
        gap.sec_to_mae_1500_bp,
    ) {
        (Some(a), Some(b), Some(c), Some(d)) => check(
            gap.exit_reason == ExitReason::IsolatedLiquidation
                && a == 12
                && a <= b
                && b <= c
                && c <= d,
            &format!("gap liq non-decreasing mismatch: {gap:?}"),
        )?,
        other => return Err(format!("gap liq milestones must all be Some, got {other:?}").into()),
    }
    Ok(())
}

#[test]
fn drawdown_ladder_emitted_on_eof_mtm_and_all_close_reasons() -> TestResult {
    let dir = TempDirGuard::new("v421_ladder_all_reasons")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier100()],
    );
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let px = 100 * E8;
    let tick = 10_000;

    // 1. ZETAUSDT -> TakeProfitSv
    let (t1, _) = open_long(&mut run, 10 * SEC, "ZETAUSDT", px, tick, 500 * E8)?;
    let tp_px = px + (px * 17) / 10_000;
    run.process_event(&ev_book(
        t1 + 2 * SEC,
        "ZETAUSDT",
        tp_px - 20_000,
        tp_px + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_trade(
        t1 + 3 * SEC,
        "ZETAUSDT",
        Side::Long,
        tp_px + tick,
        5_000 * E8,
    ))?;

    // 2. DOGEUSDT -> IsolatedLiquidation
    let (_, t2) = open_long(&mut run, t1 + 10 * SEC, "DOGEUSDT", px, tick, 500 * E8)?;
    run.process_event(&ev_book(
        t2 + 7 * SEC,
        "DOGEUSDT",
        80 * E8,
        80 * E8 + tick,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // 3. UNIUSDT -> left open through -250 bps -> EndOfStreamMtm on finish
    let (_, t3) = open_long(&mut run, t2 + 15 * SEC, "UNIUSDT", px, 100_000, 500 * E8)?;
    let dip_250 = 97 * E8 + 50_000_000;
    run.process_event(&ev_book(
        t3 + 8 * SEC,
        "UNIUSDT",
        dip_250,
        dip_250 + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "all-reasons drift != 0")?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    let raw_trades = read_jsonl_values(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    check(
        trades.len() == 3 && raw_trades.len() == 3,
        "expected 3 trades across 3 exit reasons",
    )?;

    let reasons: BTreeSet<ExitReason> = trades.iter().map(|t| t.exit_reason).collect();
    check(
        reasons.contains(&ExitReason::TakeProfitSv)
            && reasons.contains(&ExitReason::IsolatedLiquidation)
            && reasons.contains(&ExitReason::EndOfStreamMtm),
        &format!("missing expected exit reasons: {reasons:?}"),
    )?;

    let eof_tr = trades
        .iter()
        .find(|t| t.exit_reason == ExitReason::EndOfStreamMtm)
        .ok_or("missing EOF MTM trade")?;
    check(
        eof_tr.sec_to_mae_200_bp == Some(8) && eof_tr.sec_to_mae_500_bp.is_none(),
        &format!("EOF MTM ladder values mismatch: {eof_tr:?}"),
    )?;

    for raw in &raw_trades {
        let obj = raw.as_object().ok_or("trade JSON must be object")?;
        for key in [
            "sec_to_mae_200_bp",
            "sec_to_mae_500_bp",
            "sec_to_mae_945_bp",
            "sec_to_mae_1500_bp",
            "best_recovery_after_500bp_bps",
        ] {
            check(
                obj.contains_key(key),
                &format!(
                    "missing key {key} on trade exit_reason={}: {obj:?}",
                    raw["exit_reason"]
                ),
            )?;
        }
    }
    Ok(())
}

#[test]
fn flight_recorder_zero_events_in_normal_operation() -> TestResult {
    let dir = TempDirGuard::new("v421_flight_zero")?;
    let mut run = AblationRunner::with_tiers(0.0, 60, &CapitalTier::ALL);
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let mut t = 10 * SEC;
    for (sym, tk) in [
        ("SOLUSDT", 100_000),
        ("ZETAUSDT", 10_000),
        ("AAVEUSDT", 100_000),
    ] {
        let px = 100 * E8;
        let (t_end, _) = open_long(&mut run, t, sym, px, tk, 5_000 * E8)?;
        let dip = 99 * E8 + 50_000_000; // -50 bps normal drawdown (well above DistLiq <= 10%)
        run.process_event(&ev_book(
            t_end + SEC,
            sym,
            dip,
            dip + tk,
            1_000 * E8,
            1_000 * E8,
        ))?;
        let tp_px = px + (px * 17) / 10_000;
        run.process_event(&ev_book(
            t_end + 3 * SEC,
            sym,
            tp_px - 20_000,
            tp_px + tk,
            1_000 * E8,
            1_000 * E8,
        ))?;
        run.process_event(&ev_trade(
            t_end + 4 * SEC,
            sym,
            Side::Long,
            tp_px + tk,
            10_000 * E8,
        ))?;
        t = t_end + 65 * SEC;
    }

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "normal op drift != 0")?;

    for arm in ArmId::ALL {
        let adir = dir.0.join(policy_for(arm).vault_dir_name());
        let trades: Vec<VaultTradeRecord> = read_jsonl(&adir.join("trades.jsonl"))?;
        check(
            !trades.is_empty(),
            &format!("{arm:?} must close normal trades"),
        )?;
        let evs = read_jsonl_values(&adir.join("events.jsonl"))?;
        let bb_cnt = evs
            .iter()
            .filter(|v| v["event_type"].as_str() == Some("flight_blackbox_60s"))
            .count();
        check(
            bb_cnt == 0,
            &format!("{arm:?} emitted {bb_cnt} flight_blackbox_60s events in normal operation"),
        )?;
    }
    Ok(())
}

#[test]
fn flight_recorder_near_liq_and_liq_dump_chronological_and_dedup_300s_inter_tier() -> TestResult {
    let dir = TempDirGuard::new("v421_flight_dedup")?;
    let mut run =
        AblationRunner::with_policies_and_tiers(0.0, 60, vec![&M1_V1_POLICY], &CapitalTier::ALL);
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let px = 100 * E8;
    let tick = 10_000;
    let (mut t, _) = open_long(&mut run, 100 * SEC, "ZETAUSDT", px, tick, 5_000 * E8)?;

    // 75 seconds of 1 Hz BookL2 + Trade + FundingTick at neutral/slight-red (-50 bps)
    let hold_px = 99 * E8 + 50_000_000;
    t = (t / SEC + 2) * SEC;
    for s in 0..75_i64 {
        let ts = t + s * SEC;
        run.process_event(&ev_book(
            ts,
            "ZETAUSDT",
            hold_px,
            hold_px + tick,
            5 * E8,
            8 * E8,
        ))?;
        run.process_event(&ev_trade(
            ts + 100 * MS,
            "ZETAUSDT",
            Side::Long,
            hold_px,
            2 * E8,
        ))?;
        run.process_event(&ev_trade(
            ts + 200 * MS,
            "ZETAUSDT",
            Side::Short,
            hold_px,
            E8,
        ))?;
        run.process_event(&ev_funding(
            ts + 300 * MS,
            "ZETAUSDT",
            0.0001,
            hold_px,
            hold_px,
            false,
        ))?;
    }

    // Cross DistLiq <= 10% (MAE = 1000 bps >= 944.5 bps) at t + 75s
    let near_px = 90 * E8;
    let t_near = t + 75 * SEC;
    run.process_event(&ev_book(
        t_near,
        "ZETAUSDT",
        near_px,
        near_px + tick,
        3 * E8,
        9 * E8,
    ))?;

    // Hold 30 seconds at -1000 bps with 1 Hz ticks
    for s in 1..=30_i64 {
        let ts = t_near + s * SEC;
        run.process_event(&ev_book(
            ts,
            "ZETAUSDT",
            near_px,
            near_px + tick,
            3 * E8,
            9 * E8,
        ))?;
        run.process_event(&ev_funding(
            ts + 100 * MS,
            "ZETAUSDT",
            0.0001,
            near_px,
            near_px,
            false,
        ))?;
    }

    // 31s after near_liq, drop to -2000 bps -> IsolatedLiquidation across all 4 tiers
    let liq_px = 80 * E8;
    let t_liq = t_near + 31 * SEC;
    run.process_event(&ev_book(
        t_liq,
        "ZETAUSDT",
        liq_px,
        liq_px + tick,
        2 * E8,
        12 * E8,
    ))?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "flight recorder E2E drift != 0",
    )?;

    let trades: Vec<VaultTradeRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    let liq_trades: Vec<_> = trades
        .iter()
        .filter(|tr| tr.exit_reason == ExitReason::IsolatedLiquidation)
        .collect();
    check(
        liq_trades.len() == 4,
        &format!(
            "expected 4 liquidated trades across 4 tiers, got {}",
            liq_trades.len()
        ),
    )?;

    let evs: Vec<VaultEventRecord> = read_jsonl(&dir.0.join("M1_CycleV1").join("events.jsonl"))?;
    let bbs: Vec<&FlightBlackboxRecord> = evs
        .iter()
        .filter_map(|e| match e {
            VaultEventRecord::FlightBlackbox60s(rec) => Some(rec),
            _ => None,
        })
        .collect();

    let near_bbs: Vec<&&FlightBlackboxRecord> = bbs
        .iter()
        .filter(|b| b.trigger == FlightTrigger::NearLiq10pct)
        .collect();
    let liq_bbs: Vec<&&FlightBlackboxRecord> = bbs
        .iter()
        .filter(|b| b.trigger == FlightTrigger::IsolatedLiquidation)
        .collect();

    check(
        near_bbs.len() == 1 && liq_bbs.len() == 1,
        &format!(
            "expected exactly 1 near_liq_10pct and 1 isolated_liquidation across 4 tiers, got near={} liq={}",
            near_bbs.len(),
            liq_bbs.len()
        ),
    )?;

    let nrec = near_bbs[0];
    let lrec = liq_bbs[0];
    check(
        nrec.dist_liq_pct <= 10.0
            && !nrec.samples.is_empty()
            && nrec.samples.len() <= 60
            && nrec.samples.iter().all(|s| s.sec_epoch > 0)
            && nrec
                .samples
                .windows(2)
                .all(|w| w[0].sec_epoch < w[1].sec_epoch),
        &format!("near_liq_10pct blackbox validation failed: {nrec:?}"),
    )?;
    check(
        lrec.ts_ns > nrec.ts_ns + 29 * SEC
            && lrec.dist_liq_pct == 0.0
            && !lrec.samples.is_empty()
            && lrec.samples.len() <= 60
            && lrec.samples.iter().all(|s| s.sec_epoch > 0)
            && lrec
                .samples
                .windows(2)
                .all(|w| w[0].sec_epoch < w[1].sec_epoch),
        &format!("isolated_liquidation blackbox validation failed: {lrec:?}"),
    )?;

    // Also verify exact JSON event_type and trigger string encodings
    let raw_evs = read_jsonl_values(&dir.0.join("M1_CycleV1").join("events.jsonl"))?;
    let raw_bbs: Vec<_> = raw_evs
        .iter()
        .filter(|v| v["event_type"].as_str() == Some("flight_blackbox_60s"))
        .collect();
    check(
        raw_bbs.len() == 2
            && raw_bbs
                .iter()
                .any(|v| v["trigger"].as_str() == Some("near_liq_10pct"))
            && raw_bbs
                .iter()
                .any(|v| v["trigger"].as_str() == Some("isolated_liquidation")),
        &format!("raw JSON trigger/event_type mismatch: {raw_bbs:?}"),
    )?;
    Ok(())
}

#[test]
fn flight_recorder_out_of_order_ts_and_i128_overflow_zero_panics() -> TestResult {
    check(
        clamp_i128_to_i64(i128::MAX) == i64::MAX
            && clamp_i128_to_i64(i128::MIN) == i64::MIN
            && clamp_i128_to_i64(42) == 42,
        "clamp_i128_to_i64 saturation mismatch",
    )?;
    check(
        FlightRecorder::calc_dist_liq_pct(f64::NAN) == 0.0
            && FlightRecorder::calc_dist_liq_pct(f64::INFINITY) == 0.0
            && FlightRecorder::calc_dist_liq_pct(f64::NEG_INFINITY) == 0.0,
        "non-finite dist_liq_pct must sanitize to 0.0",
    )?;

    let mut fr = FlightRecorder::new();
    // 1. ts_ns <= 0 must be ignored cleanly
    for bad_ts in [i64::MIN, -1, 0] {
        fr.on_book_l2(0, bad_ts, (100 * E8, E8), (101 * E8, E8), 10.0, 0.5);
        fr.on_trade(0, bad_ts, Side::Long, (100 * E8, E8), (10.0, 0.5));
        fr.on_funding_tick(0, bad_ts, 100 * E8);
        check(
            !fr.should_emit(0, 0, Side::Long, FlightTrigger::NearLiq10pct, bad_ts),
            "bad ts should not emit",
        )?;
    }
    check(
        fr.snapshot_samples(0).is_empty(),
        "bad ts must leave ring empty",
    )?;

    // 2. Extreme i64::MAX + non-finite floats at ts = 100*SEC saturate safely
    fr.on_book_l2(
        0,
        100 * SEC,
        (i64::MAX, i64::MAX),
        (i64::MAX, i64::MAX),
        f64::NAN,
        f64::INFINITY,
    );
    fr.on_trade(
        0,
        100 * SEC + 100 * MS,
        Side::Long,
        (i64::MAX, i64::MAX),
        (f64::INFINITY, f64::NAN),
    );
    fr.on_trade(
        0,
        100 * SEC + 200 * MS,
        Side::Long,
        (i64::MAX, i64::MAX),
        (f64::NAN, f64::NEG_INFINITY),
    );
    fr.on_funding_tick(0, 100 * SEC + 300 * MS, i64::MAX);

    // 3. Out-of-order decreasing timestamps (90s, 80s, 70s) must NOT overwrite or corrupt ring
    fr.on_book_l2(0, 90 * SEC, (E8, E8), (E8 + 100, E8), 5.0, 0.1);
    fr.on_trade(0, 80 * SEC, Side::Short, (E8, E8), (5.0, 0.1));
    fr.on_funding_tick(0, 70 * SEC, E8);

    let s0 = fr.snapshot_samples(0);
    check(
        s0.len() == 1
            && s0[0].sec_epoch == 100
            && s0[0].mid_e8 == i64::MAX
            && s0[0].mark_e8 == i64::MAX
            && s0[0].bid_l1_e8 == i64::MAX
            && s0[0].ask_l1_e8 == i64::MAX
            && s0[0].buy_vol_1s_e8 == i64::MAX
            && s0[0].sigma_60s_bps == 0.0
            && s0[0].hawkes_rho == 0.0,
        &format!("extreme saturation / out-of-order sample mismatch: {s0:?}"),
    )?;

    // 4. OOB indices and extreme ts_ns = i64::MAX on slot 1
    fr.on_book_l2(usize::MAX, 100 * SEC, (E8, E8), (E8, E8), 1.0, 0.0);
    fr.on_trade(usize::MAX, 100 * SEC, Side::Long, (E8, E8), (1.0, 0.0));
    fr.on_funding_tick(usize::MAX, 100 * SEC, E8);
    check(
        fr.snapshot_samples(usize::MAX).is_empty(),
        "OOB snapshot must be empty",
    )?;

    fr.on_book_l2(1, i64::MAX, (E8, E8), (E8 + 100, E8), 10.0, 0.3);
    let rec = fr
        .try_build_record(
            (0, 1),
            (
                ArmId::M1CycleV1,
                CapitalTier::tier100(),
                "ZETAUSDT",
                Side::Long,
                FlightTrigger::IsolatedLiquidation,
            ),
            (i64::MAX, i64::MAX, f64::NAN, f64::INFINITY),
            i64::MAX,
        )
        .ok_or("try_build_record at i64::MAX should succeed")?;
    check(
        rec.mae_bps == 0.0 && rec.dist_liq_pct == 0.0 && rec.samples.len() == 1,
        &format!("extreme record sanitization mismatch: {rec:?}"),
    )?;
    Ok(())
}

#[test]
fn shield_veto_signal_tier100_only_dedup_1m_storm_and_volcap() -> TestResult {
    // 1. Unit checks for ShieldVetoDedup & classify_shield_veto
    let mut dedup = ShieldVetoDedup::new();
    let t0 = 1_000 * SEC;
    check(
        dedup.should_emit(0, 0, Side::Long, ShieldVetoLayer::StormShield, t0)
            && !dedup.should_emit(
                0,
                0,
                Side::Long,
                ShieldVetoLayer::StormShield,
                t0 + 60 * SEC - 1,
            )
            && dedup.should_emit(
                0,
                0,
                Side::Long,
                ShieldVetoLayer::StormShield,
                t0 + 60 * SEC,
            )
            && dedup.should_emit(0, 0, Side::Long, ShieldVetoLayer::VolCap, t0 + 10 * SEC)
            && dedup.should_emit(
                0,
                0,
                Side::Short,
                ShieldVetoLayer::StormShield,
                t0 + 10 * SEC,
            )
            && !dedup.should_emit(16, 0, Side::Long, ShieldVetoLayer::VolCap, t0)
            && !dedup.should_emit(0, 24, Side::Long, ShieldVetoLayer::VolCap, t0),
        "ShieldVetoDedup 60s window or OOB bounds mismatch",
    )?;
    let sample_sig = EntrySignal {
        symbol: "DOGEUSDT".into(),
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
        sigma_60s_bps: 90.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 10 * E8,
        ask_e8: 10 * E8 + 10_000,
        bid_qty_e8: 1_000 * E8,
        ask_qty_e8: 100 * E8,
    };
    check(
        classify_shield_veto(VetoLayer::StormShield, &sample_sig)
            .is_some_and(|i| i.layer == ShieldVetoLayer::StormShield)
            && classify_shield_veto(VetoLayer::VolCap, &sample_sig)
                .is_some_and(|i| i.layer == ShieldVetoLayer::VolCap)
            && classify_shield_veto(VetoLayer::SlotCap, &sample_sig).is_none(),
        "classify_shield_veto layer mapping mismatch",
    )?;

    // 2. E2E verification across M1_V1_POLICY and M1_FORTRESS_V3_POLICY x 4 tiers
    let dir = TempDirGuard::new("v421_shield_veto_e2e")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        60,
        vec![&M1_V1_POLICY, &M1_FORTRESS_V3_POLICY],
        &CapitalTier::ALL,
    );
    run.enable_vaults(&dir.0)?;
    seed_24_specs(&mut run)?;

    let bq0 = 1_000 * E8;
    // Seed FundingTick marks on ZETAUSDT (VolCap probe) and DOGEUSDT (StormShield probe)
    run.process_event(&ev_funding(
        2 * SEC,
        "ZETAUSDT",
        0.0001,
        10 * E8,
        10 * E8,
        false,
    ))?;
    run.process_event(&ev_funding(
        2 * SEC,
        "DOGEUSDT",
        0.0001,
        10 * E8,
        10 * E8,
        false,
    ))?;

    // Part A: VolCap (sigma_60s > 120.0) on ZETAUSDT at t=10s, t=30s (<60s dedup), t=75s (>=60s re-emit)
    let z_px = 10 * E8;
    let z_tk = 10_000;
    let z_jump = (z_px * 150) / 10_000; // +-150 bps -> sigma_60s > 200 bps > 120.0
    for ts_base in [10 * SEC, 72 * SEC] {
        run.process_event(&ev_obbo(ts_base, "ZETAUSDT", z_px, z_px + z_tk))?;
        run.process_event(&ev_book(ts_base, "ZETAUSDT", z_px, z_px + z_tk, bq0, bq0))?;
        run.process_event(&ev_book(
            ts_base + SEC,
            "ZETAUSDT",
            z_px + z_jump,
            z_px + z_jump + z_tk,
            bq0,
            bq0,
        ))?;
        run.process_event(&ev_book(
            ts_base + 2 * SEC,
            "ZETAUSDT",
            z_px,
            z_px + z_tk,
            bq0,
            bq0,
        ))?;
        fire_long_signal(&mut run, "ZETAUSDT", ts_base + 3 * SEC, z_px, z_tk)?;
        if ts_base == 10 * SEC {
            // Second signal 20s later (< 60s window) must be deduplicated
            fire_long_signal(&mut run, "ZETAUSDT", ts_base + 23 * SEC, z_px, z_tk)?;
        }
    }

    // Part B: StormShield on DOGEUSDT (>= 120 closed 1m storm samples, med_4h >= 72.0, sigma_60s <= 120.0)
    let d_px = 10 * E8;
    let d_tk = 10_000;
    let mut t_st = inject_storm_minutes(&mut run, 180 * SEC, &[("DOGEUSDT", d_px, d_tk)], 122)?;
    let doge_si = all_v13_tradeable_union()
        .iter()
        .position(|&s| s == "DOGEUSDT")
        .ok_or("missing DOGEUSDT")?
        + 1;
    check(
        run.storm_shield().is_active(doge_si),
        "DOGEUSDT storm shield must be active",
    )?;

    // Seed calm sigma (~49..77 bps <= 120.0) and fire 2 signals within 60s, then 1 signal >= 60s later
    t_st = seed_sigma_calm(&mut run, t_st + 5 * SEC, "DOGEUSDT", d_px, d_tk)?;
    fire_long_signal(&mut run, "DOGEUSDT", t_st + 3 * SEC, d_px, d_tk)?;
    fire_long_signal(&mut run, "DOGEUSDT", t_st + 23 * SEC, d_px, d_tk)?;
    let t_st2 = seed_sigma_calm(&mut run, t_st + 64 * SEC, "DOGEUSDT", d_px, d_tk)?;
    fire_long_signal(&mut run, "DOGEUSDT", t_st2 + 3 * SEC, d_px, d_tk)?;

    // Part C: Fill all 10 slots on M1_CycleV1 to ensure slot_veto_signal still emits without interference
    let mut t_sl = t_st2 + 20 * SEC;
    for sym in HIVOL_12
        .iter()
        .filter(|&&s| s != "DOGEUSDT" && s != "ZETAUSDT")
        .take(10)
    {
        let tk = if *sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        let (te, _) = open_long(&mut run, t_sl, sym, 100 * E8, tk, 5_000 * E8)?;
        t_sl = te + 2 * SEC;
    }
    let t_sv = seed_sigma_calm(&mut run, t_sl + 5 * SEC, "ZETAUSDT", z_px, z_tk)?;
    fire_long_signal(&mut run, "ZETAUSDT", t_sv + 3 * SEC, z_px, z_tk)?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "shield veto E2E drift != 0",
    )?;

    let f3_evs = read_jsonl_values(&dir.0.join("M1_FortressV3").join("events.jsonl"))?;
    let v1_evs = read_jsonl_values(&dir.0.join("M1_CycleV1").join("events.jsonl"))?;

    let f3_shields: Vec<_> = f3_evs
        .iter()
        .filter(|v| v["event_type"].as_str() == Some("shield_veto_signal"))
        .collect();
    let v1_shields: Vec<_> = v1_evs
        .iter()
        .filter(|v| v["event_type"].as_str() == Some("shield_veto_signal"))
        .collect();
    let v1_slots: Vec<_> = v1_evs
        .iter()
        .filter(|v| v["event_type"].as_str() == Some("slot_veto_signal"))
        .collect();

    // Strict Tier100-only exclusivity across all emitted shield_veto_signal events
    check(
        f3_shields
            .iter()
            .chain(v1_shields.iter())
            .all(|v| v["tier"].as_str() == Some("Tier100")),
        "shield_veto_signal must NEVER emit for Tier200/1000/2000",
    )?;

    // Verify StormShield on FortressV3
    let f3_storm: Vec<_> = f3_shields
        .iter()
        .filter(|v| v["layer"].as_str() == Some("storm_shield"))
        .collect();
    check(
        f3_storm.len() == 2
            && f3_storm.iter().all(|v| {
                v["tier"].as_str() == Some("Tier100")
                    && v["med_4h_bps"].as_f64().is_some_and(|m| m >= 72.0)
                    && v["mark_e8"].as_i64().is_some_and(|m| m > 0)
                    && v["min_bid_l1_e8"].as_i64().is_some_and(|b| b > 0)
                    && v["min_ask_l1_e8"].as_i64().is_some_and(|a| a > 0)
            }),
        &format!("M1_FortressV3 storm_shield verification failed: {f3_storm:?}"),
    )?;

    // Verify zero slot_veto_signal interference
    check(
        !v1_slots.is_empty(),
        "M1_CycleV1 must still emit slot_veto_signal normally without shield veto interference",
    )?;

    // Verify VolCap counter actually fired across all 4 tiers in both arms
    let v1_vc_cnt: u64 = sum
        .portfolios
        .iter()
        .filter(|p| p.arm == ArmId::M1CycleV1)
        .map(|p| p.veto_breakdown.vol_cap)
        .sum();
    let f3_vc_cnt: u64 = sum
        .portfolios
        .iter()
        .filter(|p| p.arm == ArmId::M1FortressV3)
        .map(|p| p.veto_breakdown.vol_cap)
        .sum();
    check(
        v1_vc_cnt >= 12 && f3_vc_cnt >= 12,
        &format!("VolCap entry veto must trigger on all 4 tiers (v1={v1_vc_cnt} f3={f3_vc_cnt})"),
    )?;

    // Verify VolCap on both M1_CycleV1 and M1_FortressV3 (Tier100 only, dedup 1/min -> 2 events)
    let v1_volcap: Vec<_> = v1_shields
        .iter()
        .filter(|v| v["layer"].as_str() == Some("vol_cap"))
        .collect();
    let f3_volcap: Vec<_> = f3_shields
        .iter()
        .filter(|v| v["layer"].as_str() == Some("vol_cap"))
        .collect();
    check(
        v1_volcap.len() == 2
            && f3_volcap.len() == 2
            && v1_volcap.iter().chain(f3_volcap.iter()).all(|v| {
                v["tier"].as_str() == Some("Tier100")
                    && v["sigma_60s_bps"].as_f64().is_some_and(|s| s > 120.0)
                    && v["mark_e8"].as_i64().is_some_and(|m| m > 0)
                    && v["min_bid_l1_e8"].as_i64().is_some_and(|b| b > 0)
                    && v["min_ask_l1_e8"].as_i64().is_some_and(|a| a > 0)
            }),
        &format!(
            "vol_cap shield_veto_signal missing/dedup mismatch (veto_counts v1={v1_vc_cnt} f3={f3_vc_cnt}): v1_volcap={} f3_volcap={} f3_storm={}",
            v1_volcap.len(),
            f3_volcap.len(),
            f3_storm.len()
        ),
    )?;
    Ok(())
}

#[test]
fn struct_sizes_zero_alloc_compile_and_runtime_assertions() -> TestResult {
    const _: () = assert!(size_of::<MarketBar1mSlot>() <= 224);
    const _: () = assert!(size_of::<TradeTrajectory5>() <= 64);
    const _: () = assert!(size_of::<FlightSample1s>() <= 96);

    let sz_mkt = size_of::<MarketBar1mSlot>();
    let sz_traj = size_of::<TradeTrajectory5>();
    let sz_flt = size_of::<FlightSample1s>();
    check(
        sz_mkt <= 224 && sz_mkt == 208,
        &format!("MarketBar1mSlot size mismatch: {sz_mkt}"),
    )?;
    check(
        sz_traj <= 64 && sz_traj == 48,
        &format!("TradeTrajectory5 size mismatch: {sz_traj}"),
    )?;
    check(
        sz_flt <= 96 && sz_flt == 72,
        &format!("FlightSample1s size mismatch: {sz_flt}"),
    )?;

    let def = TradeTrajectory5::default();
    check(
        def.sec_to_mae_200_bp().is_none()
            && def.sec_to_mae_500_bp().is_none()
            && def.sec_to_mae_945_bp().is_none()
            && def.sec_to_mae_1500_bp().is_none()
            && def.best_recovery_after_500bp_bps().is_none(),
        &format!("TradeTrajectory5::default DrawdownLadder getters must be None: {def:?}"),
    )?;
    Ok(())
}

fn build_24_symbol_parity_stream() -> Vec<LiveEvent> {
    let union = all_v13_tradeable_union();
    let mut evs = vec![ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000)];
    for (idx, &sym) in union.iter().enumerate() {
        let tk = if sym == "ZETAUSDT" || sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        evs.push(ev_spec((idx as i64) + 2, sym, tk, 1_000_000));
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
    for &sym in &union {
        let px = 100 * E8;
        let tk = if sym == "ZETAUSDT" || sym == "1000PEPEUSDT" {
            10_000
        } else {
            100_000
        };
        evs.push(ev_book(SEC, sym, px, px + tk, 10 * E8, 10 * E8));
        evs.push(ev_funding(SEC + 10 * MS, sym, 0.0001, px, px, false));
    }

    let push_open_long =
        |out: &mut Vec<LiveEvent>, t0: i64, sym: &str, px: i64, tk: i64, qty: i64| {
            let (bq0, bq1) = (1_000 * E8, 10_000 * E8);
            let (jump, obump) = ((px / 1_000).max(tk), (px / 250).max(tk));
            out.extend([
                ev_obbo(t0, sym, px, px + tk),
                ev_book(t0, sym, px, px + tk, bq0, bq0),
                ev_book(t0 + SEC, sym, px + jump, px + jump + tk, bq0, bq0),
                ev_book(t0 + 2 * SEC, sym, px, px + tk, bq0, bq0),
                ev_obbo(t0 + 2 * SEC, sym, px, px + tk),
                ev_obbo(t0 + 5 * SEC + 5 * MS, sym, px + obump, px + obump + tk),
                ev_otrade(
                    t0 + 5 * SEC + 10 * MS,
                    sym,
                    Side::Long,
                    px + obump,
                    500 * E8,
                ),
                ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + tk, bq1, E8),
                ev_book(t0 + 5 * SEC + 75 * MS, sym, px, px + tk, bq1, E8),
                ev_trade(t0 + 5 * SEC + 80 * MS, sym, Side::Short, px, bq1 + qty),
                ev_obbo(t0 + 5 * SEC + 140 * MS, sym, px, px + tk),
                ev_book(t0 + 5 * SEC + 140 * MS, sym, px, px + tk, bq0, bq0),
            ]);
            t0 + 5 * SEC + 140 * MS
        };

    let mut t = 5 * SEC;
    // 1. DOGEUSDT (all 11 arms): dip -250 bps then TakeProfitSv win
    let px = 100 * E8;
    t = push_open_long(&mut evs, t, "DOGEUSDT", px, 100_000, 5_000 * E8);
    let dip = 97 * E8 + 50_000_000;
    let tp = px + (px * 17) / 10_000;
    evs.extend([
        ev_book(
            t + 2 * SEC,
            "DOGEUSDT",
            dip,
            dip + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_book(
            t + 4 * SEC,
            "DOGEUSDT",
            tp - 20_000,
            tp + 100_000,
            1_000 * E8,
            1_000 * E8,
        ),
        ev_trade(
            t + 5 * SEC,
            "DOGEUSDT",
            Side::Long,
            tp + 100_000,
            10_000 * E8,
        ),
    ]);

    // 2. SOLUSDT (M3 & M4) and ZETAUSDT (M1): clean TakeProfitSv win
    t += 70 * SEC;
    for (sym, tk) in [("SOLUSDT", 100_000), ("ZETAUSDT", 10_000)] {
        let te = push_open_long(&mut evs, t, sym, px, tk, 5_000 * E8);
        evs.extend([
            ev_book(
                te + 2 * SEC,
                sym,
                tp - 20_000,
                tp + tk,
                1_000 * E8,
                1_000 * E8,
            ),
            ev_trade(te + 3 * SEC, sym, Side::Long, tp + tk, 10_000 * E8),
        ]);
        t = te + 10 * SEC;
    }

    // 3. ADAUSDT (M3 & M4) & IOTXUSDT (M1): funding settlement while open -> closed by EndOfStreamMtm
    t += 65 * SEC;
    for (sym, tk) in [("ADAUSDT", 100_000), ("IOTXUSDT", 100_000)] {
        let te = push_open_long(&mut evs, t, sym, px, tk, 5_000 * E8);
        evs.push(ev_funding(te + 2 * SEC, sym, 0.0001, px, px, true));
        t = te + 5 * SEC;
    }

    evs.push(ev_book(
        t + 70 * SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        10 * E8,
        10 * E8,
    ));
    evs
}

#[test]
fn e2e_44_portfolios_strategy_invariance_and_accounting_parity() -> TestResult {
    let stream = build_24_symbol_parity_stream();

    // Run 1: No vaults
    let mut r_plain = AblationRunner::with_tiers(0.0, 60, &CapitalTier::ALL);
    let mut trades_plain: Vec<ClosedTradeRecord> = Vec::new();
    for ev in &stream {
        r_plain.process_event_with(ev, &mut |tr| {
            trades_plain.push(tr.clone());
            Ok(())
        })?;
    }
    let sum_plain = r_plain.finish_with(0, &mut |tr| {
        trades_plain.push(tr.clone());
        Ok(())
    })?;

    // Run 2: Vaults enabled with post_close_telemetry = false
    let dir = TempDirGuard::new("v421_44_parity")?;
    let mut r_vault = AblationRunner::with_tiers(0.0, 60, &CapitalTier::ALL);
    r_vault.enable_vaults_with_options(&dir.0, false)?;
    check(
        !r_vault.has_post_close_telemetry(),
        "post_close_telemetry must be disabled",
    )?;
    let mut trades_vault: Vec<ClosedTradeRecord> = Vec::new();
    for ev in &stream {
        r_vault.process_event_with(ev, &mut |tr| {
            trades_vault.push(tr.clone());
            Ok(())
        })?;
    }
    let sum_vault = r_vault.finish_with(0, &mut |tr| {
        trades_vault.push(tr.clone());
        Ok(())
    })?;

    // Strategy invariance: 1:1 identical ClosedTradeRecord vectors & all 44 ArmMetricsSnapshot fields
    check(
        !trades_plain.is_empty() && trades_plain == trades_vault,
        &format!(
            "ClosedTradeRecord parity mismatch: plain={} vault={}",
            trades_plain.len(),
            trades_vault.len()
        ),
    )?;
    check(
        sum_plain.m_cum_ref == M_CUM_REF
            && M_CUM_REF == 329
            && sum_vault.m_cum_ref == 329
            && sum_plain.global_max_abs_drift_e8 == 0
            && sum_vault.global_max_abs_drift_e8 == 0
            && sum_plain.portfolios.len() == 44
            && sum_vault.portfolios.len() == 44,
        "44-portfolio header / m_cum_ref=329 / zero drift check failed",
    )?;

    for (a, b) in sum_plain.portfolios.iter().zip(sum_vault.portfolios.iter()) {
        check(
            a.arm == b.arm
                && a.tier == b.tier
                && a.wallet_e8 == b.wallet_e8
                && a.equity_mtm_e8 == b.equity_mtm_e8
                && a.unrealized_pnl_e8 == b.unrealized_pnl_e8
                && a.realized_net_e8 == b.realized_net_e8
                && a.fees_e8 == b.fees_e8
                && a.funding_e8 == b.funding_e8
                && a.trades_closed == b.trades_closed
                && a.wins == b.wins
                && a.losses == b.losses
                && a.liquidations_count == b.liquidations_count
                && a.queue_aborts_count == b.queue_aborts_count
                && a.veto_breakdown == b.veto_breakdown
                && a == b,
            &format!("snapshot parity mismatch for {:?}/{:?}", a.arm, a.tier),
        )?;
    }

    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(dir.0.join("summary_all.json"))?)?;
    check(
        sum_all.global_max_abs_drift_e8 == 0 && sum_all.arm_vaults.len() == 11,
        "summary_all.json invariant failed",
    )?;

    // Check market_1m.jsonl has all 24 symbols and all 9 new keys
    let mkt_vals = read_jsonl_values(&dir.0.join("market_1m.jsonl"))?;
    check(mkt_vals.len() >= 3, "expected >= 3 market_1m pulses")?;
    for mv in &mkt_vals {
        let syms = mv["symbols"].as_array().ok_or("market_1m symbols array")?;
        check(syms.len() == 24, "market_1m pulse must include 24 symbols")?;
        for s in syms {
            let obj = s.as_object().ok_or("market_1m symbol object")?;
            for k in [
                "close_mark_e8",
                "close_index_e8",
                "max_abs_basis_1m_bps",
                "funding_rate_e8",
                "min_bid_l1_e8",
                "min_ask_l1_e8",
                "buy_vol_1m_e8",
                "sell_vol_1m_e8",
                "max_hawkes_rho_1m",
            ] {
                check(obj.contains_key(k), &format!("market_1m missing key {k}"))?;
            }
        }
    }

    // Check all 11 arms: 0 post_close_update, 0 "symbols" in regime_1m.jsonl, 5 ladder keys in trades.jsonl
    for arm in ArmId::ALL {
        let adir = dir.0.join(policy_for(arm).vault_dir_name());
        let evs = read_jsonl_values(&adir.join("events.jsonl"))?;
        check(
            !evs.iter()
                .any(|v| v["event_type"].as_str() == Some("post_close_update")),
            &format!("{arm:?} emitted post_close_update with post_close_telemetry=false"),
        )?;
        let regs = read_jsonl_values(&adir.join("regime_1m.jsonl"))?;
        check(
            !regs.is_empty() && regs.iter().all(|v| v.get("symbols").is_none()),
            &format!("{arm:?} regime_1m.jsonl missing or leaked symbols"),
        )?;
        let trs = read_jsonl_values(&adir.join("trades.jsonl"))?;
        check(
            !trs.is_empty(),
            &format!("{arm:?} expected >= 1 trade in trades.jsonl"),
        )?;
        for tr in &trs {
            let obj = tr.as_object().ok_or("trade JSON object")?;
            for k in [
                "sec_to_mae_200_bp",
                "sec_to_mae_500_bp",
                "sec_to_mae_945_bp",
                "sec_to_mae_1500_bp",
                "best_recovery_after_500bp_bps",
            ] {
                check(
                    obj.contains_key(k),
                    &format!("{arm:?} trades.jsonl missing key {k}"),
                )?;
            }
        }
    }
    Ok(())
}
