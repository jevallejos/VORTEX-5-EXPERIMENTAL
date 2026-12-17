use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use vortex_alfa::application::ablation_hooks::funding_tp_shift_e8;
use vortex_alfa::application::ablation_pruning::PruneRule;
use vortex_alfa::application::ablation_runner::{AblationRunner, AblationSummary};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultLatestState, VaultRegimeRecord, VaultSummaryAll,
    VaultTradeRecord,
};
use vortex_alfa::domain::arms::m1_anti_loss_sv::M1_POLICY;
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::universes::{
    build_mask_for_list, HIVOL_12, ORACLE_SYMBOL, STANDARD_12,
};
use vortex_alfa::domain::arms::{policy_for, ArmPolicy};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, InstrumentSpecE8, LiveEvent, QueueAbortReason,
    VetoCounts,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

type TestResult = Result<(), Box<dyn Error>>;
const E8: i64 = SCALE_E8 as i64;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const HOUR: i64 = 3600 * SEC;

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

fn j(e: LiveEvent) -> String {
    serde_json::to_string(&e).unwrap_or_default()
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
    let d = (ask - bid).max(1);
    LiveEvent::BookL2 {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        bids: vec![[bid, bq], [bid - d, bq]],
        asks: vec![[ask, aq], [ask + d, aq]],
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
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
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
        next_funding_ns: t + HOUR,
        mark_price_e8: mark_px,
        index_price_e8: 0,
        is_settlement: true,
    }
}

fn push_m2_steroids_long_cycle(
    evs: &mut Vec<String>,
    t0: i64,
    sym: &str,
    px: i64,
    tk: i64,
    fill_qty: i64,
) -> i64 {
    let (bq0, bq1) = (50 * E8, 200 * E8);
    let jump = (px / 1000).max(10 * tk);
    let ask0 = px + tk;
    let obid = px + (px / 2_000).max(5 * tk);
    evs.extend([
        j(ev_obbo(t0, sym, px, ask0)),
        j(ev_book(t0, sym, px, ask0, bq0, bq0)),
        j(ev_book(t0 + SEC, sym, px + jump, px + jump + tk, bq0, bq0)),
        j(ev_book(t0 + 2 * SEC, sym, px, ask0, bq0, bq0)),
        j(ev_obbo(t0 + 2 * SEC, sym, px, ask0)),
        j(ev_obbo(t0 + 5 * SEC + 5 * MS, sym, obid, obid + tk)),
        j(ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            Side::Long,
            obid + tk,
            500 * E8,
        )),
        j(ev_book(t0 + 5 * SEC + 20 * MS, sym, px, ask0, bq1, E8)),
        j(ev_trade(
            t0 + 5 * SEC + 30 * MS,
            sym,
            Side::Short,
            px,
            bq1 + fill_qty,
        )),
        j(ev_book(t0 + 5 * SEC + 40 * MS, sym, px, ask0, bq1, E8)),
        j(ev_fund(t0 + 6 * SEC, sym, 0.0001, px)),
    ]);
    let tp_hit = px + (px / 400).max(30 * tk);
    evs.extend([
        j(ev_obbo(t0 + 8 * SEC, sym, tp_hit, tp_hit + tk)),
        j(ev_book(
            t0 + 8 * SEC + 5 * MS,
            sym,
            tp_hit,
            tp_hit + tk,
            bq0,
            bq0,
        )),
        j(ev_trade(
            t0 + 8 * SEC + 10 * MS,
            sym,
            Side::Long,
            tp_hit + tk,
            bq0 + fill_qty,
        )),
        j(ev_book(t0 + 10 * SEC, sym, tp_hit, tp_hit + tk, bq0, bq0)),
    ]);
    t0 + 11 * SEC
}

fn open_long_pos(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    fill_qty: i64,
    is_full: bool,
) -> Result<i64, Box<dyn Error>> {
    let (bq0, bq1) = (100 * E8, 200 * E8);
    let jump = px + (px / 500).max(200_000);
    run.process_event(&ev_obbo(t0, sym, px, px + 100_000))?;
    run.process_event(&ev_book(t0, sym, px, px + 100_000, bq0, bq0))?;
    run.process_event(&ev_book(t0 + SEC, sym, jump, jump + 100_000, bq0, bq0))?;
    run.process_event(&ev_book(t0 + 2 * SEC, sym, px, px + 100_000, bq0, bq0))?;
    run.process_event(&ev_obbo(t0 + 2 * SEC, sym, px, px + 100_000))?;
    run.process_event(&ev_obbo(
        t0 + 5 * SEC + 5 * MS,
        sym,
        px + 5_000_000,
        px + 6_000_000,
    ))?;
    run.process_event(&ev_otrade(
        t0 + 5 * SEC + 10 * MS,
        sym,
        Side::Long,
        px + 5_500_000,
        50 * E8,
    ))?;
    run.process_event(&ev_book(
        t0 + 5 * SEC + 20 * MS,
        sym,
        px,
        px + 100_000,
        bq1,
        E8,
    ))?;
    run.process_event(&ev_trade(
        t0 + 5 * SEC + 30 * MS,
        sym,
        Side::Short,
        px,
        bq1 + fill_qty,
    ))?;
    if !is_full {
        run.process_event(&ev_obbo(
            t0 + 5 * SEC + 40 * MS,
            sym,
            px - 5_000_000,
            px - 4_000_000,
        ))?;
        run.process_event(&ev_book(
            t0 + 5 * SEC + 50 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8,
        ))?;
        run.process_event(&ev_obbo(t0 + 5 * SEC + 60 * MS, sym, px, px + 100_000))?;
        run.process_event(&ev_book(
            t0 + 5 * SEC + 60 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8,
        ))?;
    } else {
        run.process_event(&ev_book(
            t0 + 5 * SEC + 40 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8,
        ))?;
    }
    Ok(t0 + 5 * SEC + 100 * MS)
}

#[test]
fn m1_hivol_universe_invariants() -> TestResult {
    check(STANDARD_12.len() == 12, "STANDARD_12 len == 12")?;
    check(HIVOL_12.len() == 12, "HIVOL_12 len == 12")?;
    let uniq: BTreeSet<&str> = HIVOL_12.iter().copied().collect();
    check(uniq.len() == 12, "HIVOL_12 must contain 12 unique symbols")?;
    check(
        !uniq.contains(ORACLE_SYMBOL),
        "HIVOL_12 must not contain BTCUSDT",
    )?;

    let json_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("DOCS/v13_hivol_universe_ex_ante.json");
    let parsed: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json_path)?)?;
    let selected = parsed["selected_symbols"]
        .as_array()
        .ok_or("missing selected_symbols array")?;
    let json_syms: Vec<&str> = selected.iter().filter_map(|v| v.as_str()).collect();
    check(
        json_syms == HIVOL_12,
        "Rust HIVOL_12 must match DOCS/v13_hivol_universe_ex_ante.json 1:1",
    )?;

    // build_mask_for_list must never enable BTCUSDT even if erroneously passed in allowed slice
    let specs: Vec<InstrumentSpecE8> = ["BTCUSDT", "ZETAUSDT", "SOLUSDT"]
        .iter()
        .map(|&s| InstrumentSpecE8 {
            symbol: s.to_string(),
            tick_size_e8: 100_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 5 * i128::from(E8),
            funding_interval_mins: 480,
        })
        .collect();
    let mask = build_mask_for_list(&specs, &["BTCUSDT", "ZETAUSDT"]);
    check(
        !mask.contains(0) && mask.contains(1) && !mask.contains(2) && mask.count() == 1,
        "build_mask_for_list must strictly exclude ORACLE_SYMBOL BTCUSDT",
    )?;
    Ok(())
}

#[test]
fn symbol_mask_strict_disjoint_isolation_25_specs() -> TestResult {
    let dir = TempDirGuard::new("va3_p2_iso25")?;
    let tape_p = dir.0.join("multi25.ndjson");
    let v_dir = dir.0.join("vaults");
    let p_out = dir.0.join("pulses.jsonl");
    let s_out = dir.0.join("summary.json");

    let std_set: BTreeSet<&str> = STANDARD_12.iter().copied().collect();
    let hi_set: BTreeSet<&str> = HIVOL_12.iter().copied().collect();
    let hivol_only: BTreeSet<&str> = hi_set.difference(&std_set).copied().collect();
    let std_only: BTreeSet<&str> = std_set.difference(&hi_set).copied().collect();
    check(
        !hivol_only.is_empty() && !std_only.is_empty(),
        "need non-empty exclusive sets",
    )?;

    let mut all_syms: BTreeSet<&str> = std_set.union(&hi_set).copied().collect();
    all_syms.insert(ORACLE_SYMBOL);
    all_syms.insert("ETHUSDT");
    all_syms.insert("BNBUSDT");
    check(all_syms.len() == 25, "test fixture requires exact 25 specs")?;

    let mut evs = Vec::new();
    for (idx, sym) in all_syms.iter().enumerate() {
        let (tk, st) = if *sym == "ZETAUSDT" || *sym == "IOTXUSDT" {
            (10_000, 10_000_000)
        } else {
            (100_000, 10_000_000)
        };
        evs.push(j(ev_spec((idx as i64) + 1, sym, tk, st)));
    }
    // Seed BTCUSDT oracle + non-oracle book/trade attempts (must never be traded or logged in regime)
    evs.extend([
        j(ev_obbo(SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            SEC + 10 * MS,
            "BTCUSDT",
            Side::Long,
            50_000 * E8,
            10 * E8,
        )),
        j(ev_book(
            SEC + 20 * MS,
            "BTCUSDT",
            50_000 * E8,
            50_001 * E8,
            50 * E8,
            50 * E8,
        )),
        j(ev_trade(
            SEC + 30 * MS,
            "BTCUSDT",
            Side::Long,
            50_001 * E8,
            20 * E8,
        )),
    ]);

    let mut t = 2 * SEC;
    // 1. HiVol-exclusive symbol ZETAUSDT ($1.00, 1000-coin clip -> only M1 trades & logs regime)
    t = push_m2_steroids_long_cycle(&mut evs, t, "ZETAUSDT", E8, 10_000, 5_000 * E8);
    // 2. Standard-exclusive symbol SOLUSDT ($100.00 -> only M0/M2/M3 trade & log regime)
    t = push_m2_steroids_long_cycle(&mut evs, t, "SOLUSDT", 100 * E8, 100_000, 50 * E8);
    // 3. Non-universe symbol ETHUSDT ($100.00 -> ignored by ALL 4 arms)
    t = push_m2_steroids_long_cycle(&mut evs, t, "ETHUSDT", 100 * E8, 100_000, 50 * E8);
    // 4. Second HiVol-exclusive symbol IOTXUSDT ($1.00) + trailing pulses across >30s
    t = push_m2_steroids_long_cycle(&mut evs, t, "IOTXUSDT", E8, 10_000, 5_000 * E8);
    for sec_off in [35_i64, 70_i64] {
        evs.push(j(ev_book(
            t + sec_off * SEC,
            "ZETAUSDT",
            E8 + 30_000,
            E8 + 40_000,
            50 * E8,
            50 * E8,
        )));
        evs.push(j(ev_book(
            t + sec_off * SEC + 10 * MS,
            "SOLUSDT",
            100 * E8 + 300_000,
            100 * E8 + 400_000,
            50 * E8,
            50 * E8,
        )));
    }
    fs::write(&tape_p, evs.join("\n") + "\n")?;

    run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        tape_p.to_str().ok_or("tape")?,
        "--rtt-ms",
        "4.0",
        "--pulse-secs",
        "30",
        "--tiers",
        "64,200,500,1000,2000",
        "--vault-dir",
        v_dir.to_str().ok_or("vdir")?,
        "--out-jsonl",
        p_out.to_str().ok_or("pout")?,
        "--summary-json",
        s_out.to_str().ok_or("sout")?,
    ])?;

    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(v_dir.join("summary_all.json"))?)?;
    check(
        sum_all.global_max_abs_drift_e8 == 0
            && sum_all.summary.m_cum_ref == 329
            && sum_all.summary.specs_loaded == 25
            && sum_all.summary.portfolios.len() == 55
            && sum_all.arm_vaults.len() == 11,
        "25-spec 5-tier run must yield 55 portfolios, 11 vaults, m_cum_ref=329, 0 drift",
    )?;
    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(v_dir.join("latest_state.json"))?)?;
    check(
        latest.snapshots.len() == 55 && latest.global_max_abs_drift_e8 == 0,
        "latest_state 55 snaps",
    )?;

    let m1_dir = v_dir.join("M1_Ref");
    let m1_sum: VaultArmSummary =
        serde_json::from_str(&fs::read_to_string(m1_dir.join("summary.json"))?)?;
    check(
        m1_sum.tiers.len() == 5 && m1_sum.treasury_tiers.len() == 5 && m1_sum.max_abs_drift_e8 == 0,
        "M1 5 tiers",
    )?;
    let mut locked_by_tier = BTreeMap::new();
    for tt in &m1_sum.treasury_tiers {
        check(tt.treasury_phase != "None", "M1 Option A+ treasury active")?;
        locked_by_tier.insert(tt.tier, tt.vault_locked_e8);
    }
    for t_snap in &m1_sum.tiers {
        let vl = *locked_by_tier.get(&t_snap.tier).ok_or("missing M1 tier")?;
        check(
            t_snap.wallet_e8 + vl - t_snap.tier.initial_wallet_e8() == t_snap.realized_net_e8
                && t_snap.max_abs_drift_e8 == 0,
            "M1 Option A+ accounting identity failed",
        )?;
    }

    let vaults_spec = [
        ("M3_Ref", "M3Ref", false, &std_set, &hivol_only),
        ("M3_CycleV1", "M3CycleV1", false, &std_set, &hivol_only),
        ("M3_CycleV2", "M3CycleV2", false, &std_set, &hivol_only),
        ("M1_Ref", "M1Ref", true, &hi_set, &std_only),
        ("M1_CycleV1", "M1CycleV1", true, &hi_set, &std_only),
        ("M1_CycleV2", "M1CycleV2", true, &hi_set, &std_only),
        ("M1_FortressV3", "M1FortressV3", true, &hi_set, &std_only),
    ];
    for (dir_name, arm_json, is_m1, allowed_set, forbidden_set) in vaults_spec {
        let adir = v_dir.join(dir_name);
        let mut tr_syms = BTreeSet::new();
        let tr_raw = fs::read_to_string(adir.join("trades.jsonl"))?;
        for line in tr_raw.lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == arm_json,
                &format!("cross-arm contamination in {dir_name}/trades.jsonl"),
            )?;
            let tr: VaultTradeRecord = serde_json::from_str(line)?;
            check(
                allowed_set.contains(tr.symbol.as_str())
                    && !forbidden_set.contains(tr.symbol.as_str())
                    && tr.symbol != ORACLE_SYMBOL
                    && tr.symbol != "ETHUSDT",
                &format!(
                    "cross-universe trade {} leaked into {}",
                    tr.symbol, dir_name
                ),
            )?;
            tr_syms.insert(tr.symbol);
        }
        if is_m1 {
            check(
                tr_syms.contains("ZETAUSDT") && tr_syms.contains("IOTXUSDT"),
                "M1 must trade ZETAUSDT & IOTXUSDT",
            )?;
        } else {
            check(
                tr_syms.contains("SOLUSDT"),
                &format!("{dir_name} must trade SOLUSDT"),
            )?;
        }

        let ev_raw = fs::read_to_string(adir.join("events.jsonl"))?;
        let mut has_fund_zeta = false;
        for line in ev_raw.lines().filter(|l| !l.trim().is_empty()) {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == arm_json,
                &format!("cross-arm contamination in {dir_name}/events.jsonl"),
            )?;
            if let VaultEventRecord::FundingSettlement { symbol, .. } =
                serde_json::from_str::<VaultEventRecord>(line)?
            {
                check(
                    allowed_set.contains(symbol.as_str()),
                    "funding leaked across universe",
                )?;
                if symbol == "ZETAUSDT" {
                    has_fund_zeta = true;
                }
            }
        }
        if is_m1 {
            check(
                has_fund_zeta,
                "M1_HiVol must log FundingSettlement for ZETAUSDT",
            )?;
        }

        let reg_raw = fs::read_to_string(adir.join("regime_1m.jsonl"))?;
        let reg_lines: Vec<&str> = reg_raw.lines().filter(|l| !l.trim().is_empty()).collect();
        check(!reg_lines.is_empty(), "regime_1m.jsonl non-empty")?;
        for line in reg_lines {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == arm_json && v.get("symbols").is_none(),
                &format!("cross-arm contamination or symbols[] in {dir_name}/regime_1m.jsonl"),
            )?;
            let _reg: VaultRegimeRecord = serde_json::from_str(line)?;
        }
    }
    Ok(())
}

#[test]
fn m1_shares_m2_steroids_core_and_treasury_identity() -> TestResult {
    let m1 = policy_for(ArmId::M1Ref);
    check(
        m1.funding_indexed_tp()
            && m1.cancel_resting_entry_on_close()
            && (m1.min_entry_clip_ratio() - 0.50).abs() < 1e-12
            && m1.uses_treasury_option_a_plus()
            && m1.uses_surgical_pruning_v13()
            && m1.vault_dir_name() == "M1_Ref"
            && m1.allowed_symbols() == HIVOL_12,
        "M1Ref must enable all V1.3 hooks, treasury, pruning, M1_Ref vault, and HIVOL_12",
    )?;
    for (u_bps, sc) in [(0.0, 0.50), (1.5, 0.45), (1.5, 0.55), (2.0, 0.65)] {
        let sig = EntrySignal {
            symbol: "ZETAUSDT".into(),
            side: Side::Long,
            score_3f: sc,
            ofi_l1: 0.6,
            tfi_5s: 0.5,
            l2_geom: 0.4,
            u_bps,
            binance_tfi_5s: 0.2,
            eta_t: 0.2,
            deta_dt: 0.0,
            r_signed: 0.0,
            spread_bps: 1.0,
            sigma_60s_bps: 15.0,
            u_btc_10s_bps: 0.0,
            tfi_btc_5s: 0.0,
            bid_e8: 100 * E8,
            ask_e8: 100 * E8 + 100_000,
            bid_qty_e8: 10 * E8,
            ask_qty_e8: 10 * E8,
        };
        check(
            m1.check_entry(&sig, 3, 0, false) == M3_POLICY.check_entry(&sig, 3, 0, false),
            "M1 check_entry must match M3 M2SteroidsConfig identically",
        )?;
        check(
            m1.should_abort_queue(Side::Long, 80, 100, 0.0, -u_bps - 0.6, 0.0)
                == M3_POLICY.should_abort_queue(Side::Long, 80, 100, 0.0, -u_bps - 0.6, 0.0),
            "M1 should_abort_queue must match M3 identically",
        )?;
    }
    check(
        m1.should_abort_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "M1 must use strict -0.6 bps Oracle queue abort",
    )?;

    // Part A: Option A+ vault sweep + funding-indexed TP shift on HIVOL_12 ZETAUSDT
    let dir_a = TempDirGuard::new("va3_p2_m1_a")?;
    let mut r_a = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M1_POLICY],
        &[CapitalTier::from_usd(64)],
    );
    r_a.enable_vaults(dir_a.0.as_path())?;
    r_a.process_event(&ev_spec(1, "ZETAUSDT", 100_000, 10_000_000))?;
    let mut t = SEC;
    for _ in 0..120 {
        t = open_long_pos(&mut r_a, t, "ZETAUSDT", 100 * E8, 20_000_000, true)?;
        t += SEC;
        r_a.process_event(&ev_fund(t, "ZETAUSDT", 0.0002, 100 * E8))?;
        t += SEC;
        let sh = funding_tp_shift_e8((20_000_000_i128 * 100 * 2) / 10_000, 20_000_000);
        let tp_target = 100 * E8 + 16_000_000 + sh + 200_000;
        r_a.process_event(&ev_obbo(t, "ZETAUSDT", tp_target, tp_target + 100_000))?;
        r_a.process_event(&ev_book(
            t,
            "ZETAUSDT",
            tp_target,
            tp_target + 100_000,
            20 * E8,
            20 * E8,
        ))?;
        r_a.process_event(&ev_trade(
            t + 10 * MS,
            "ZETAUSDT",
            Side::Long,
            tp_target + 100_000,
            50 * E8,
        ))?;
        t += 70 * SEC;
    }
    let sum_a = r_a.finish(0)?;
    check(
        sum_a.global_max_abs_drift_e8 == 0 && sum_a.portfolios[0].trades_closed == 120,
        "M1 Part A 120 trades 0 drift",
    )?;
    let m1_sum_a: VaultArmSummary =
        serde_json::from_str(&fs::read_to_string(dir_a.0.join("M1_Ref/summary.json"))?)?;
    let tt_a = &m1_sum_a.treasury_tiers[0];
    let p_a = &m1_sum_a.tiers[0];
    check(
        tt_a.sweeps_count >= 1
            && tt_a.vault_locked_e8 > 0
            && p_a.wallet_e8 + tt_a.vault_locked_e8 - CapitalTier::from_usd(64).initial_wallet_e8()
                == p_a.realized_net_e8,
        "M1 Option A+ must sweep vault_locked > 0 with exact accounting identity",
    )?;

    // Part B: Level 0 Anti-Stub + Level 1 >= 8h + Level 2 Emergency on ZETAUSDT / IOTXUSDT
    let dir_b = TempDirGuard::new("va3_p2_m1_b")?;
    let mut r_b = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M1_POLICY],
        &[CapitalTier::tier2000()],
    );
    r_b.enable_vaults(dir_b.0.as_path())?;
    r_b.process_event(&ev_spec(1, "ZETAUSDT", 100_000, 10_000_000))?;
    r_b.process_event(&ev_spec(2, "IOTXUSDT", 100_000, 10_000_000))?;
    let mut tb = SEC;
    for _ in 0..45 {
        tb = open_long_pos(&mut r_b, tb, "ZETAUSDT", 100 * E8, 650_000_000, true)?;
        tb += 2 * SEC;
        r_b.process_event(&ev_obbo(
            tb,
            "ZETAUSDT",
            100 * E8 + 17_000_000,
            100 * E8 + 18_000_000,
        ))?;
        r_b.process_event(&ev_book(
            tb,
            "ZETAUSDT",
            100 * E8 + 17_000_000,
            100 * E8 + 18_000_000,
            20 * E8,
            20 * E8,
        ))?;
        r_b.process_event(&ev_trade(
            tb + 10 * MS,
            "ZETAUSDT",
            Side::Long,
            100 * E8 + 18_000_000,
            1_000 * E8,
        ))?;
        tb += 70 * SEC;
    }
    // Stub on IOTXUSDT (3.05% fill ratio -> Level 0 Anti-Stub after 31 min + 60s + 5ms wire RTT)
    tb = open_long_pos(&mut r_b, tb, "IOTXUSDT", 100 * E8, 20_000_000, false)?;
    tb += 31 * 60 * SEC;
    r_b.process_event(&ev_book(
        tb,
        "IOTXUSDT",
        99 * E8 + 98_000_000,
        99 * E8 + 99_000_000,
        20 * E8,
        20 * E8,
    ))?;
    tb += 61 * SEC;
    r_b.process_event(&ev_book(
        tb,
        "IOTXUSDT",
        99 * E8 + 98_000_000,
        99 * E8 + 99_000_000,
        20 * E8,
        20 * E8,
    ))?;
    tb += 5 * MS;
    r_b.process_event(&ev_book(
        tb,
        "IOTXUSDT",
        99 * E8 + 98_000_000,
        99 * E8 + 99_000_000,
        20 * E8,
        20 * E8,
    ))?;
    // Level 1 + Level 2 position on ZETAUSDT
    tb += 10 * SEC;
    tb = open_long_pos(&mut r_b, tb, "ZETAUSDT", 100 * E8, 120_000_000, false)?;
    tb += 9 * HOUR;
    r_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        98 * E8 + 50_000_000,
        98 * E8 + 51_000_000,
        20 * E8,
        20 * E8,
    ))?;
    tb += 60 * SEC;
    r_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        90 * E8 + 5_000_000,
        90 * E8 + 6_000_000,
        20 * E8,
        20 * E8,
    ))?;
    tb += 5 * MS;
    r_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        90 * E8 + 5_000_000,
        90 * E8 + 6_000_000,
        20 * E8,
        20 * E8,
    ))?;

    let sum_b = r_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "M1 Part B zero drift")?;
    let tr_b: Vec<VaultTradeRecord> = fs::read_to_string(dir_b.0.join("M1_Ref/trades.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<_, _>>()?;
    check(
        tr_b.iter().any(|r| {
            r.exit_reason == ExitReason::PruneAntiStub
                && r.prune_rule == PruneRule::AntiStub.as_str()
        }) && tr_b.iter().any(|r| {
            r.exit_reason == ExitReason::PruneEmergency
                && r.prune_rule == PruneRule::Emergency.as_str()
        }),
        "M1 must exercise Level 0 AntiStub & Level 2 Emergency pruning",
    )?;
    let ev_b = fs::read_to_string(dir_b.0.join("M1_Ref/events.jsonl"))?;
    check(
        ev_b.contains("\"BreakevenDecay\""),
        "M1 must log Level 1 BreakevenDecay event",
    )?;
    Ok(())
}

fn build_golden_tape() -> String {
    let syms = [
        ("SOLUSDT", 1_000_000, 10_000_000),
        ("SUIUSDT", 10_000, 100_000_000),
        ("AVAXUSDT", 100_000, 10_000_000),
        ("LINKUSDT", 100_000, 10_000_000),
        ("NEARUSDT", 100_000, 100_000_000),
        ("DOGEUSDT", 10_000, 100_000_000),
        ("XRPUSDT", 10_000, 100_000_000),
        ("ADAUSDT", 10_000, 100_000_000),
        ("UNIUSDT", 100_000, 10_000_000),
        ("DOTUSDT", 100_000, 10_000_000),
        ("PENDLEUSDT", 100_000, 100_000_000),
        ("XLMUSDT", 10_000, 100_000_000),
    ];
    let mut evs: Vec<String> = Vec::with_capacity(115);
    for (i, (s, tk, st)) in syms.iter().enumerate() {
        evs.push(j(ev_spec(i as i64 + 1, s, *tk, *st)));
    }
    evs.extend([
        j(ev_spec(13, "BTCUSDT", 10_000_000, 100_000)),
        "{malformed_golden_line_1".into(),
        j(ev_obbo(SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            SEC + 10 * MS,
            "BTCUSDT",
            Side::Long,
            50_000 * E8,
            5 * E8,
        )),
        j(ev_book(
            2 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_book(
            3 * SEC,
            "SOLUSDT",
            150 * E8 + 30_000_000,
            150 * E8 + 31_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_book(
            4 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_obbo(
            4 * SEC + 5 * MS,
            "SOLUSDT",
            150 * E8 + 4_500_000,
            150 * E8 + 5_500_000,
        )),
        j(ev_otrade(
            4 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8 + 5_000_000,
            50 * E8,
        )),
        j(ev_book(
            4 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            100 * E8,
            E8,
        )),
        j(ev_trade(
            4 * SEC + 25 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8 + 1_000_000,
            60 * E8,
        )),
        j(ev_book(
            4 * SEC + 40 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            100 * E8,
            E8,
        )),
        j(ev_trade(
            4 * SEC + 50 * MS,
            "SOLUSDT",
            Side::Short,
            150 * E8,
            100 * E8 + 10_000_000,
        )),
        j(ev_book(
            4 * SEC + 70 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_trade(
            4 * SEC + 80 * MS,
            "SOLUSDT",
            Side::Short,
            150 * E8,
            50 * E8,
        )),
        j(ev_book(
            4 * SEC + 100 * MS,
            "SOLUSDT",
            150 * E8 + 2_000_000,
            150 * E8 + 3_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_book(
            6 * SEC,
            "SOLUSDT",
            150 * E8 + 11_000_000,
            150 * E8 + 12_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_trade(
            6 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8 + 12_000_000,
            50 * E8,
        )),
        j(ev_book(
            8 * SEC,
            "SOLUSDT",
            150 * E8 + 26_000_000,
            150 * E8 + 27_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_trade(
            8 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8 + 27_000_000,
            50 * E8,
        )),
        j(ev_book(
            10 * SEC,
            "SOLUSDT",
            150 * E8 + 14_000_000,
            150 * E8 + 15_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_book(
            10 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8 + 14_000_000,
            150 * E8 + 15_000_000,
            10 * E8,
            10 * E8,
        )),
        j(ev_trade(
            10 * SEC + 30 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8 + 16_000_000,
            50 * E8,
        )),
        j(ev_book(
            20 * SEC,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            21 * SEC,
            "SUIUSDT",
            2 * E8 + 70_000,
            2 * E8 + 80_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            22 * SEC,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_obbo(
            22 * SEC + 5 * MS,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
        )),
        j(ev_book(
            22 * SEC + 20 * MS,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        )),
        j(ev_trade(
            22 * SEC + 25 * MS,
            "SUIUSDT",
            Side::Long,
            2 * E8 + 10_000,
            200 * E8,
        )),
        j(ev_book(
            22 * SEC + 40 * MS,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        )),
        j(ev_trade(
            22 * SEC + 50 * MS,
            "SUIUSDT",
            Side::Short,
            2 * E8,
            500 * E8,
        )),
        j(ev_fund(23 * SEC, "SUIUSDT", 0.0001, 2 * E8)),
        j(ev_book(
            24 * SEC,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            26 * SEC,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            26 * SEC + 50 * MS,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            30 * SEC,
            "SUIUSDT",
            2 * E8 + 180_000,
            2 * E8 + 190_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_trade(
            30 * SEC + 10 * MS,
            "SUIUSDT",
            Side::Long,
            2 * E8 + 200_000,
            500 * E8,
        )),
        j(ev_book(
            40 * SEC,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            41 * SEC,
            "AVAXUSDT",
            30 * E8 + 6_000_000,
            30 * E8 + 6_100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            42 * SEC,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_obbo(
            42 * SEC + 5 * MS,
            "AVAXUSDT",
            29 * E8 + 90_000_000,
            29 * E8 + 90_100_000,
        )),
        j(ev_otrade(
            42 * SEC + 10 * MS,
            "AVAXUSDT",
            Side::Short,
            29 * E8 + 90_000_000,
            100 * E8,
        )),
        j(ev_book(
            42 * SEC + 20 * MS,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_trade(
            42 * SEC + 25 * MS,
            "AVAXUSDT",
            Side::Long,
            30 * E8 + 100_000,
            100 * E8,
        )),
        j(ev_book(
            42 * SEC + 40 * MS,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_trade(
            42 * SEC + 50 * MS,
            "AVAXUSDT",
            Side::Short,
            30 * E8,
            200 * E8,
        )),
        j(ev_book(
            46 * SEC,
            "AVAXUSDT",
            23 * E8 + 90_000_000,
            24 * E8,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            50 * SEC,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            51 * SEC,
            "XRPUSDT",
            2 * E8 + 400_000,
            2 * E8 + 410_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            52 * SEC,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_obbo(
            52 * SEC + 5 * MS,
            "XRPUSDT",
            2 * E8 + 60_000,
            2 * E8 + 70_000,
        )),
        j(ev_otrade(
            52 * SEC + 10 * MS,
            "XRPUSDT",
            Side::Long,
            2 * E8 + 65_000,
            200 * E8,
        )),
        j(ev_book(
            52 * SEC + 20 * MS,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        )),
        j(ev_trade(
            52 * SEC + 25 * MS,
            "XRPUSDT",
            Side::Long,
            2 * E8 + 10_000,
            200 * E8,
        )),
        j(ev_book(
            52 * SEC + 40 * MS,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        )),
        j(ev_trade(
            52 * SEC + 50 * MS,
            "XRPUSDT",
            Side::Short,
            2 * E8,
            500 * E8,
        )),
        j(ev_book(
            53 * SEC,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            55 * SEC,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            55 * SEC + 50 * MS,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            60 * SEC,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            61 * SEC,
            "LINKUSDT",
            15 * E8 + 3_000_000,
            15 * E8 + 3_100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            62 * SEC,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_obbo(
            62 * SEC + 5 * MS,
            "LINKUSDT",
            15 * E8 + 400_000,
            15 * E8 + 500_000,
        )),
        j(ev_otrade(
            62 * SEC + 10 * MS,
            "LINKUSDT",
            Side::Long,
            15 * E8 + 450_000,
            80 * E8,
        )),
        j(ev_book(
            62 * SEC + 20 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_trade(
            62 * SEC + 25 * MS,
            "LINKUSDT",
            Side::Long,
            15 * E8 + 100_000,
            100 * E8,
        )),
        j(ev_book(
            62 * SEC + 40 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_obbo(
            63 * SEC,
            "LINKUSDT",
            14 * E8 + 99_800_000,
            14 * E8 + 99_900_000,
        )),
        j(ev_otrade(
            63 * SEC + 5 * MS,
            "LINKUSDT",
            Side::Short,
            14 * E8 + 99_800_000,
            200 * E8,
        )),
        j(ev_book(
            63 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_obbo(
            64 * SEC,
            "LINKUSDT",
            14 * E8 + 95_000_000,
            14 * E8 + 95_100_000,
        )),
        j(ev_book(
            64 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_book(
            65 * SEC + 500 * MS,
            "LINKUSDT",
            15 * E8 + 500_000,
            15 * E8 + 600_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            80 * SEC,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 1_000_000,
            50 * E8,
            E8,
        )),
        j(ev_trade(
            80 * SEC + 10 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8 + 1_000_000,
            50 * E8,
        )),
        j(ev_obbo(82 * SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8)),
        j(ev_obbo(83 * SEC, "BTCUSDT", 49_900 * E8, 49_901 * E8)),
        j(ev_otrade(
            83 * SEC + 5 * MS,
            "BTCUSDT",
            Side::Short,
            49_900 * E8,
            50 * E8,
        )),
        j(ev_book(
            83 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            84 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8 + 1_000_000,
            5 * E8 + 1_100_000,
            20 * E8,
            20 * E8,
        )),
        j(ev_book(
            85 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 100_000,
            100 * E8,
            E8,
        )),
        j(ev_obbo(
            85 * SEC + 25 * MS,
            "NEARUSDT",
            5 * E8 + 200_000,
            5 * E8 + 300_000,
        )),
        j(ev_otrade(
            85 * SEC + 30 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8 + 250_000,
            50 * E8,
        )),
        j(ev_trade(
            85 * SEC + 35 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8 + 100_000,
            100 * E8,
        )),
        j(ev_obbo(98 * SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            98 * SEC + 5 * MS,
            "BTCUSDT",
            Side::Long,
            50_000 * E8,
            100 * E8,
        )),
        j(ev_book(
            100 * SEC,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            101 * SEC,
            "DOGEUSDT",
            E8 + 200_000,
            E8 + 210_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_book(
            102 * SEC,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            50 * E8,
            50 * E8,
        )),
        j(ev_obbo(
            102 * SEC + 5 * MS,
            "DOGEUSDT",
            E8 + 30_000,
            E8 + 40_000,
        )),
        j(ev_otrade(
            102 * SEC + 10 * MS,
            "DOGEUSDT",
            Side::Long,
            E8 + 35_000,
            200 * E8,
        )),
        j(ev_book(
            102 * SEC + 20 * MS,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            300 * E8,
            5 * E8,
        )),
        j(ev_trade(
            102 * SEC + 25 * MS,
            "DOGEUSDT",
            Side::Long,
            E8 + 10_000,
            300 * E8,
        )),
        j(ev_book(
            102 * SEC + 40 * MS,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            300 * E8,
            5 * E8,
        )),
        j(ev_trade(
            102 * SEC + 50 * MS,
            "DOGEUSDT",
            Side::Short,
            E8,
            600 * E8,
        )),
    ]);
    for sec in [135, 170, 210, 250, 283, 285] {
        evs.push(j(ev_book(
            sec * SEC,
            "DOGEUSDT",
            E8 + 10_000,
            E8 + 20_000,
            50 * E8,
            50 * E8,
        )));
    }
    evs.push("not_json_golden_line_2".into());
    evs.push(j(ev_book(
        286 * SEC,
        "DOGEUSDT",
        E8 + 20_000,
        E8 + 30_000,
        50 * E8,
        50 * E8,
    )));
    evs.join("\n") + "\n"
}

#[test]
fn frozen_parity_m0_m2_m3_on_golden_tape() -> TestResult {
    let dir = TempDirGuard::new("va3_p2_parity")?;
    let tape_p = dir.0.join("golden.ndjson");
    let p_p = dir.0.join("pulses.jsonl");
    let s_p = dir.0.join("summary.json");
    let t_p = dir.0.join("trades.jsonl");
    fs::write(&tape_p, build_golden_tape())?;

    run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        tape_p.to_str().ok_or("tape")?,
        "--rtt-ms",
        "4.0",
        "--pulse-secs",
        "30",
        "--out-jsonl",
        p_p.to_str().ok_or("p")?,
        "--summary-json",
        s_p.to_str().ok_or("s")?,
        "--trades-jsonl",
        t_p.to_str().ok_or("t")?,
    ])?;
    let summary: AblationSummary = serde_json::from_str(&fs::read_to_string(&s_p)?)?;
    check(
        summary.global_max_abs_drift_e8 == 0
            && summary.portfolios.len() == 44
            && summary.m_cum_ref == 329,
        "default 44 portfolios (11 arms x 4 tiers), m_cum_ref=329, 0 drift",
    )?;
    for arm in ArmId::ALL {
        for tier in CapitalTier::ALL {
            check(
                summary
                    .portfolios
                    .iter()
                    .any(|x| x.arm == arm && x.tier == tier),
                &format!("missing default portfolio for {:?} {:?}", arm, tier),
            )?;
        }
    }

    let v_m3 = VetoCounts {
        oracle: 22,
        hawkes: 0,
        friction: 2,
        vol_cap: 0,
        storm_shield: 0,
        btc_guard: 1,
        slot_cap: 0,
        imbalance_penalty: 0,
    };
    for arm in [ArmId::M3Ref, ArmId::M4Ref] {
        for tier in CapitalTier::ALL {
            let p = summary
                .portfolios
                .iter()
                .find(|x| x.arm == arm && x.tier == tier)
                .ok_or("missing default Ref portfolio")?;
            check(
                p.trades_closed == 3
                    && p.liquidations_count == 0
                    && p.funding_e8 == 0
                    && p.veto_breakdown.vol_cap == 0
                    && p.max_abs_drift_e8 == 0,
                &format!("default Ref parity mismatch for {:?} {:?}", arm, tier),
            )?;
        }
        let p2k = summary
            .portfolios
            .iter()
            .find(|x| x.arm == arm && x.tier == CapitalTier::tier2000())
            .ok_or("missing tier2000 Ref portfolio")?;
        check(
            p2k.wallet_e8 == 199_596_107_060
                && p2k.equity_mtm_e8 == 199_596_107_060
                && p2k.realized_net_e8 == -403_892_940
                && p2k.fees_e8 == 93_092_940
                && p2k.funding_e8 == 0
                && p2k.trades_closed == 3
                && p2k.liquidations_count == 0
                && p2k.queue_aborts_count == 2
                && p2k.veto_breakdown == v_m3
                && p2k.max_abs_drift_e8 == 0,
            &format!("default Tier2000 Ref parity mismatch for {:?}", arm),
        )?;
    }
    for p in &summary.portfolios {
        check(p.max_abs_drift_e8 == 0, "all portfolios 0 drift")?;
        if p.arm == ArmId::M1Ref {
            check(
                p.trades_closed == 1 && p.veto_breakdown.vol_cap == 0,
                &format!(
                    "expected 1 HiVol trade for {:?}, got {}",
                    p.arm, p.trades_closed
                ),
            )?;
        } else if matches!(
            p.arm,
            ArmId::M1CycleV1 | ArmId::M1CycleV2 | ArmId::M1FortressV3
        ) {
            check(
                p.trades_closed == 0 && p.veto_breakdown.vol_cap >= 1,
                &format!(
                    "expected VolCap veto on 154bps golden spike for {:?}, got closed={} vol_cap={}",
                    p.arm, p.trades_closed, p.veto_breakdown.vol_cap
                ),
            )?;
        }
    }
    let _ = fs::read_to_string(&p_p)?;
    let _ = fs::read_to_string(&t_p)?;

    // Explicit 2-tier (64,2000) pass -> 18 portfolios & exact frozen Tier64/Tier2000 parity
    let p_64 = dir.0.join("pulses_64.jsonl");
    let s_64 = dir.0.join("summary_64.json");
    let t_64 = dir.0.join("trades_64.jsonl");
    run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        tape_p.to_str().ok_or("tape")?,
        "--rtt-ms",
        "4.0",
        "--pulse-secs",
        "30",
        "--tiers",
        "64,2000",
        "--out-jsonl",
        p_64.to_str().ok_or("p64")?,
        "--summary-json",
        s_64.to_str().ok_or("s64")?,
        "--trades-jsonl",
        t_64.to_str().ok_or("t64")?,
    ])?;
    let summary_64: AblationSummary = serde_json::from_str(&fs::read_to_string(&s_64)?)?;
    check(
        summary_64.global_max_abs_drift_e8 == 0
            && summary_64.portfolios.len() == 22
            && summary_64.m_cum_ref == 329,
        "2-tier 22 portfolios, m_cum_ref=329, 0 drift",
    )?;
    let expected = [
        (
            ArmId::M3Ref,
            CapitalTier::from_usd(64),
            6_385_151_989_i128,
            -14_848_011_i128,
            3_668_011_i128,
            0_i128,
            3_u64,
            0_u64,
            1_u64,
            v_m3,
        ),
        (
            ArmId::M3Ref,
            CapitalTier::tier2000(),
            199_596_107_060,
            -403_892_940,
            93_092_940,
            0,
            3,
            0,
            2,
            v_m3,
        ),
        (
            ArmId::M4Ref,
            CapitalTier::from_usd(64),
            6_385_151_989,
            -14_848_011,
            3_668_011,
            0,
            3,
            0,
            1,
            v_m3,
        ),
        (
            ArmId::M4Ref,
            CapitalTier::tier2000(),
            199_596_107_060,
            -403_892_940,
            93_092_940,
            0,
            3,
            0,
            2,
            v_m3,
        ),
    ];
    for (arm, tier, w, net, fee, fund, tr_c, liq, qa, veto) in expected {
        let p = summary_64
            .portfolios
            .iter()
            .find(|x| x.arm == arm && x.tier == tier)
            .ok_or("missing V4.1 ref")?;
        check(
            p.wallet_e8 == w
                && p.equity_mtm_e8 == w
                && p.realized_net_e8 == net
                && p.fees_e8 == fee
                && p.funding_e8 == fund
                && p.trades_closed == tr_c
                && p.liquidations_count == liq
                && p.queue_aborts_count == qa
                && p.veto_breakdown == veto
                && p.max_abs_drift_e8 == 0,
            &format!("V4.1 Ref parity mismatch for {:?} {:?}", arm, tier),
        )?;
    }
    let _ = fs::read_to_string(&p_64)?;
    let _ = fs::read_to_string(&t_64)?;
    let _ = json!({"parity": true});
    Ok(())
}
