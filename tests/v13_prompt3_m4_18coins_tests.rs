use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_runner::{AblationPulse, AblationSummary};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultLatestState, VaultRegimeRecord, VaultSummaryAll,
    VaultTradeRecord,
};
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::m4_m2_steroids_18::M4_POLICY;
use vortex_alfa::domain::arms::universes::{
    all_v13_tradeable_union, build_mask_for_list, EXTRA_6, HIVOL_12, ORACLE_SYMBOL, STANDARD_12,
    UNIVERSE_18,
};
use vortex_alfa::domain::arms::{policy_for, ArmPolicy, SymbolMask};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, InstrumentSpecE8, LiveEvent, VetoCounts,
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

fn clean_sig(sym: &str, side: Side, score_abs: f64) -> EntrySignal {
    let s = side.sign_f64();
    EntrySignal {
        symbol: sym.into(),
        side,
        score_3f: s * score_abs,
        ofi_l1: s * 0.6,
        tfi_5s: s * 0.5,
        l2_geom: s * 0.4,
        u_bps: s * 1.5,
        binance_tfi_5s: s * 0.2,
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
    }
}

fn push_long_cycle(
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

fn push_open_hold(
    evs: &mut Vec<String>,
    t0: i64,
    sym: &str,
    side: Side,
    px: i64,
    tk: i64,
    fill_qty: i64,
) -> i64 {
    let (bq0, bq1) = (50 * E8, 200 * E8);
    let jump = (px / 1000).max(10 * tk);
    let ask0 = px + tk;
    evs.extend([
        j(ev_obbo(t0, sym, px, ask0)),
        j(ev_book(t0, sym, px, ask0, bq0, bq0)),
        j(ev_book(t0 + SEC, sym, px + jump, px + jump + tk, bq0, bq0)),
        j(ev_book(t0 + 2 * SEC, sym, px, ask0, bq0, bq0)),
        j(ev_obbo(t0 + 2 * SEC, sym, px, ask0)),
    ]);
    let shift = (px / 2_000).max(5 * tk);
    let (obid, oside, b_b, b_a, fill_side, fill_px) = match side {
        Side::Long => (px + shift, Side::Long, bq1, E8, Side::Short, px),
        Side::Short => (px - shift, Side::Short, E8, bq1, Side::Long, ask0),
    };
    evs.extend([
        j(ev_obbo(t0 + 5 * SEC + 5 * MS, sym, obid, obid + tk)),
        j(ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            oside,
            obid + tk,
            500 * E8,
        )),
        j(ev_book(t0 + 5 * SEC + 20 * MS, sym, px, ask0, b_b, b_a)),
        j(ev_trade(
            t0 + 5 * SEC + 30 * MS,
            sym,
            fill_side,
            fill_px,
            bq1 + fill_qty,
        )),
        j(ev_book(t0 + 5 * SEC + 40 * MS, sym, px, ask0, b_b, b_a)),
    ]);
    t0 + 6 * SEC
}

#[test]
fn m4_universe_18_invariants() -> TestResult {
    check(STANDARD_12.len() == 12, "STANDARD_12 len == 12")?;
    check(EXTRA_6.len() == 6, "EXTRA_6 len == 6")?;
    check(UNIVERSE_18.len() == 18, "UNIVERSE_18 len == 18")?;

    let std_set: BTreeSet<&str> = STANDARD_12.iter().copied().collect();
    let ex_set: BTreeSet<&str> = EXTRA_6.iter().copied().collect();
    let u18_set: BTreeSet<&str> = UNIVERSE_18.iter().copied().collect();
    check(
        ex_set.len() == 6 && u18_set.len() == 18,
        "EXTRA_6 (6) & UNIVERSE_18 (18) must be unique",
    )?;
    check(
        std_set.is_disjoint(&ex_set),
        "EXTRA_6 and STANDARD_12 must be strictly disjoint",
    )?;
    check(
        UNIVERSE_18[..12] == STANDARD_12 && UNIVERSE_18[12..] == EXTRA_6,
        "UNIVERSE_18 must equal STANDARD_12 + EXTRA_6",
    )?;
    check(
        !ex_set.contains(ORACLE_SYMBOL) && !u18_set.contains(ORACLE_SYMBOL),
        "BTCUSDT must never appear in EXTRA_6 or UNIVERSE_18",
    )?;

    let json_path =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("DOCS/v13_extra6_universe_ex_ante.json");
    let parsed: serde_json::Value = serde_json::from_str(&fs::read_to_string(&json_path)?)?;
    let json_syms: Vec<&str> = parsed["selected_symbols"]
        .as_array()
        .ok_or("missing selected_symbols")?
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    check(
        json_syms == EXTRA_6,
        "Rust EXTRA_6 must match DOCS/v13_extra6_universe_ex_ante.json 1:1",
    )?;

    let union_rust = all_v13_tradeable_union();
    let union_json: Vec<&str> = parsed["union_all_universes"]["tradeable_symbols"]
        .as_array()
        .ok_or("missing union_all_universes.tradeable_symbols")?
        .iter()
        .filter_map(|v| v.as_str())
        .collect();
    check(
        union_rust == union_json && union_rust.len() <= 30 && !union_rust.contains(&ORACLE_SYMBOL),
        "all_v13_tradeable_union must match ex-ante JSON union (<= 30, no BTCUSDT)",
    )?;

    let m4 = policy_for(ArmId::M4Ref);
    let spec = m4.spec();
    check(
        spec.id == ArmId::M4Ref
            && spec.name == "M4_REF"
            && spec.symbol_mask == SymbolMask::from_count(18)
            && m4.allowed_symbols() == UNIVERSE_18
            && m4.vault_dir_name() == "M4_Ref"
            && m4.funding_indexed_tp()
            && m4.cancel_resting_entry_on_close()
            && (m4.min_entry_clip_ratio() - 0.50).abs() < 1e-12
            && m4.uses_treasury_option_a_plus()
            && m4.uses_surgical_pruning_v13(),
        "M4_POLICY metadata/hooks/universe mismatch",
    )?;

    let mut specs_with_btc: Vec<InstrumentSpecE8> = vec![InstrumentSpecE8 {
        symbol: ORACLE_SYMBOL.into(),
        tick_size_e8: 10_000_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * i128::from(E8),
        funding_interval_mins: 480,
    }];
    for s in UNIVERSE_18 {
        specs_with_btc.push(InstrumentSpecE8 {
            symbol: s.into(),
            tick_size_e8: 100_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 5 * i128::from(E8),
            funding_interval_mins: 480,
        });
    }
    let mask = build_mask_for_list(&specs_with_btc, m4.allowed_symbols());
    check(
        !mask.contains(0) && mask.count() == 18,
        "M4 mask must cover 18 pairs and exclude BTCUSDT",
    )?;
    for (u_bps, sc) in [(0.0, 0.50), (1.5, 0.45), (1.5, 0.55), (2.0, 0.65)] {
        let mut sig = clean_sig(EXTRA_6[0], Side::Long, sc);
        sig.u_bps = u_bps;
        check(
            m4.check_entry(&sig, 3, 0, false) == M3_POLICY.check_entry(&sig, 3, 0, false)
                && m4.should_abort_queue(Side::Long, 80, 100, 0.0, -u_bps - 0.6, 0.0)
                    == M3_POLICY.should_abort_queue(Side::Long, 80, 100, 0.0, -u_bps - 0.6, 0.0)
                && m4.resolve_tp_bps(22.0, None) == M3_POLICY.resolve_tp_bps(22.0, None),
            "M4 must delegate 100% identically to M2SteroidsConfig kernel as M3",
        )?;
    }
    Ok(())
}

#[test]
fn full_25_portfolios_5_isolated_vaults_zero_drift() -> TestResult {
    let dir = TempDirGuard::new("va3_p3_vaults25")?;
    let tape_p = dir.0.join("multi_union.ndjson");
    let v_dir = dir.0.join("vaults");
    let p_out = dir.0.join("pulses.jsonl");
    let s_out = dir.0.join("summary.json");

    let std_set: BTreeSet<&str> = STANDARD_12.iter().copied().collect();
    let hi_set: BTreeSet<&str> = HIVOL_12.iter().copied().collect();
    let u18_set: BTreeSet<&str> = UNIVERSE_18.iter().copied().collect();
    let hivol_only = HIVOL_12
        .iter()
        .copied()
        .find(|s| !u18_set.contains(s))
        .ok_or("need symbol in HIVOL_12 \\ UNIVERSE_18")?;
    let extra_excl = EXTRA_6
        .iter()
        .copied()
        .find(|s| !hi_set.contains(s))
        .unwrap_or(EXTRA_6[0]);

    let union = all_v13_tradeable_union();
    let mut all_syms: BTreeSet<&str> = union.iter().copied().collect();
    all_syms.insert(ORACLE_SYMBOL);
    all_syms.insert("DECOYUSDT");

    let mut evs = Vec::new();
    for (idx, sym) in all_syms.iter().enumerate() {
        let (tk, st) = if *sym == hivol_only || *sym == extra_excl {
            (10_000, 10_000_000)
        } else {
            (100_000, 10_000_000)
        };
        evs.push(j(ev_spec((idx as i64) + 1, sym, tk, st)));
    }
    evs.extend([
        j(ev_obbo(SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            SEC + 10 * MS,
            ORACLE_SYMBOL,
            Side::Long,
            50_000 * E8,
            10 * E8,
        )),
        j(ev_book(
            SEC + 20 * MS,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            50 * E8,
            50 * E8,
        )),
        j(ev_trade(
            SEC + 30 * MS,
            ORACLE_SYMBOL,
            Side::Long,
            50_001 * E8,
            20 * E8,
        )),
    ]);

    let mut t = 2 * SEC;
    // 1. Standard-only SOLUSDT -> M0, M2, M3, M4 trade; M1 excludes
    t = push_long_cycle(&mut evs, t, "SOLUSDT", 100 * E8, 100_000, 50 * E8);
    // 2. HiVol-only outside UNIVERSE_18 -> only M1 trades
    t = push_long_cycle(&mut evs, t, hivol_only, E8, 10_000, 5_000 * E8);
    // 3. EXTRA_6 symbol outside STANDARD_12 (and outside HIVOL_12 when disjoint) -> M4 trades, M0/M2/M3 exclude
    t = push_long_cycle(&mut evs, t, extra_excl, E8, 10_000, 5_000 * E8);
    // 4. Out-of-universe decoy -> ignored by all 5 arms
    t = push_long_cycle(&mut evs, t, "DECOYUSDT", 100 * E8, 100_000, 50 * E8);
    for sec_off in [35_i64, 70_i64] {
        evs.push(j(ev_book(
            t + sec_off * SEC,
            extra_excl,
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
            && sum_all.summary.specs_loaded == all_syms.len()
            && sum_all.summary.portfolios.len() == 55
            && sum_all.arm_vaults.len() == 11,
        "5-tier multi-universe run must yield 55 portfolios, 11 vaults, m_cum_ref=329, 0 drift",
    )?;
    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(v_dir.join("latest_state.json"))?)?;
    check(
        latest.snapshots.len() == 55 && latest.global_max_abs_drift_e8 == 0,
        "latest_state must hold 55 snapshots with 0 drift",
    )?;

    let mut opt_a_plus_verified = 0usize;
    for dir_name in ["M1_Ref", "M3_Ref", "M4_Ref"] {
        let arm_sum: VaultArmSummary = serde_json::from_str(&fs::read_to_string(
            v_dir.join(dir_name).join("summary.json"),
        )?)?;
        check(
            arm_sum.tiers.len() == 5
                && arm_sum.treasury_tiers.len() == 5
                && arm_sum.max_abs_drift_e8 == 0,
            &format!("{dir_name} must hold 5 treasury tiers"),
        )?;
        let mut locked_map = BTreeMap::new();
        for tt in &arm_sum.treasury_tiers {
            check(
                tt.treasury_phase != "None",
                &format!("{dir_name}: Option A+ treasury must be active"),
            )?;
            locked_map.insert(tt.tier, tt.vault_locked_e8);
        }
        for ts in &arm_sum.tiers {
            let vl = *locked_map.get(&ts.tier).ok_or("missing tier")?;
            check(
                ts.wallet_e8 + vl - ts.tier.initial_wallet_e8() == ts.realized_net_e8
                    && ts.max_abs_drift_e8 == 0,
                "Option A+ accounting identity op_wallet + vault_locked - w0 == realized_net failed",
            )?;
            opt_a_plus_verified += 1;
        }
    }
    check(
        opt_a_plus_verified == 15,
        "all 15 Option A+ portfolios (M1_Ref/M3_Ref/M4_Ref x 5 tiers) must satisfy zero-drift identity",
    )?;

    let vaults_spec = [
        ("M1_Ref", "M1Ref", &hi_set, 12usize),
        ("M1_CycleV1", "M1CycleV1", &hi_set, 12usize),
        ("M1_CycleV2", "M1CycleV2", &hi_set, 12usize),
        ("M1_FortressV3", "M1FortressV3", &hi_set, 12usize),
        ("M3_Ref", "M3Ref", &std_set, 12usize),
        ("M3_CycleV1", "M3CycleV1", &std_set, 12usize),
        ("M3_CycleV2", "M3CycleV2", &std_set, 12usize),
        ("M4_Ref", "M4Ref", &u18_set, 18usize),
        ("M4_CycleV1", "M4CycleV1", &u18_set, 18usize),
        ("M4_CycleV2", "M4CycleV2", &u18_set, 18usize),
        ("M4_FortressV3", "M4FortressV3", &u18_set, 18usize),
    ];
    for (dir_name, arm_json, allowed_set, _exp_regime_syms) in vaults_spec {
        let adir = v_dir.join(dir_name);
        let mut tr_syms = BTreeSet::new();
        for line in fs::read_to_string(adir.join("trades.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == arm_json,
                &format!("cross-arm contamination in {dir_name}/trades.jsonl"),
            )?;
            let tr: VaultTradeRecord = serde_json::from_str(line)?;
            check(
                allowed_set.contains(tr.symbol.as_str())
                    && tr.symbol != ORACLE_SYMBOL
                    && tr.symbol != "DECOYUSDT",
                &format!("cross-universe trade {} in {}", tr.symbol, dir_name),
            )?;
            tr_syms.insert(tr.symbol);
        }
        match dir_name {
            "M4_Ref" | "M4_CycleV1" | "M4_CycleV2" | "M4_FortressV3" => check(
                tr_syms.contains("SOLUSDT")
                    && tr_syms.contains(extra_excl)
                    && !tr_syms.contains(hivol_only),
                "M4 family must trade SOLUSDT & extra_excl and exclude hivol_only",
            )?,
            "M1_Ref" | "M1_CycleV1" | "M1_CycleV2" | "M1_FortressV3" => check(
                tr_syms.contains(hivol_only) && !tr_syms.contains("SOLUSDT"),
                "M1 family must trade hivol_only and exclude SOLUSDT",
            )?,
            _ => check(
                tr_syms.contains("SOLUSDT")
                    && !tr_syms.contains(extra_excl)
                    && !tr_syms.contains(hivol_only),
                "M3 family must trade SOLUSDT and exclude EXTRA_6 & HIVOL_12",
            )?,
        }

        let mut has_fund_extra = false;
        for line in fs::read_to_string(adir.join("events.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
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
                if symbol == extra_excl {
                    has_fund_extra = true;
                }
            }
        }
        if matches!(
            dir_name,
            "M4_Ref" | "M4_CycleV1" | "M4_CycleV2" | "M4_FortressV3"
        ) {
            check(
                has_fund_extra,
                "M4 family must log FundingSettlement for extra_excl",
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
fn m4_slot_cap_parity_with_m3_and_causal_diffs_present() -> TestResult {
    // 1. Unit parity between M4_POLICY and M3_POLICY across identical slot/imbalance matrix
    for (nl, ns, side, score, msg) in [
        (2, 0, Side::Long, 0.48, "3L allowed"),
        (3, 0, Side::Long, 0.55, "C01: 4L < 0.576 vetoed"),
        (3, 0, Side::Long, 0.60, "4L >= 0.576 passes"),
        (4, 0, Side::Long, 0.95, "|N_L - N_S| > 4 vetoed"),
        (5, 2, Side::Long, 0.95, "same_side >= 5 vetoed"),
        (4, 4, Side::Long, 0.60, "5L/4S (9th slot) allowed"),
        (5, 4, Side::Short, 0.60, "5L/5S (10th slot) allowed"),
        (
            5,
            5,
            Side::Long,
            0.95,
            "11th slot vetoed at MAX_TOTAL_SLOTS = 10",
        ),
        (
            5,
            5,
            Side::Short,
            0.95,
            "11th short slot vetoed at MAX_TOTAL_SLOTS = 10",
        ),
    ] {
        let sig = clean_sig(EXTRA_6[0], side, score);
        check(
            M4_POLICY.check_entry(&sig, nl, ns, false)
                == M3_POLICY.check_entry(&sig, nl, ns, false),
            &format!("M4 vs M3 check_entry parity failed: {msg}"),
        )?;
    }

    // 2. E2E CLI run with 14 UNIVERSE_18 symbols (8 STANDARD_12 + 6 EXTRA_6) alternating Long/Short
    let dir = TempDirGuard::new("va3_p3_slots14")?;
    let tape_p = dir.0.join("slots14.ndjson");
    let v_dir = dir.0.join("vaults");
    let p_out = dir.0.join("pulses.jsonl");
    let s_out = dir.0.join("summary.json");

    let syms14: Vec<&str> = STANDARD_12[..8]
        .iter()
        .chain(EXTRA_6.iter())
        .copied()
        .collect();
    check(syms14.len() == 14, "expected 14 symbols")?;

    let mut evs = Vec::new();
    for (idx, sym) in syms14.iter().enumerate() {
        evs.push(j(ev_spec((idx as i64) + 1, sym, 10_000, 10_000_000)));
    }
    evs.push(j(ev_spec(15, ORACLE_SYMBOL, 10_000_000, 100_000)));
    evs.push(j(ev_obbo(SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8)));

    let mut t = 2 * SEC;
    for (idx, sym) in syms14.iter().enumerate() {
        let side = if idx % 2 == 0 {
            Side::Long
        } else {
            Side::Short
        };
        t = push_open_hold(&mut evs, t, sym, side, 10 * E8, 10_000, 200 * E8);
    }
    for sec_off in [20_i64, 45_i64] {
        evs.push(j(ev_book(
            t + sec_off * SEC,
            syms14[0],
            10 * E8,
            10 * E8 + 10_000,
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
        "20",
        "--tiers",
        "2000",
        "--vault-dir",
        v_dir.to_str().ok_or("vdir")?,
        "--out-jsonl",
        p_out.to_str().ok_or("pout")?,
        "--summary-json",
        s_out.to_str().ok_or("sout")?,
    ])?;

    for line in fs::read_to_string(&p_out)?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        let pulse: AblationPulse = serde_json::from_str(line)?;
        for s in pulse.snapshots.iter().filter(|x| x.arm == ArmId::M4Ref) {
            let imb = (s.active_longs as isize) - (s.active_shorts as isize);
            check(
                s.active_slots <= 10
                    && s.active_longs <= 5
                    && s.active_shorts <= 5
                    && imb.abs() <= 4
                    && s.active_slots + s.resting_entries <= 10,
                "M4Ref pulse violated M3-identical slot governance (<= 10 total, <= 5/side, |N_L-N_S| <= 4)",
            )?;
        }
    }

    let summary: AblationSummary = serde_json::from_str(&fs::read_to_string(&s_out)?)?;
    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(v_dir.join("summary_all.json"))?)?;
    check(
        summary.global_max_abs_drift_e8 == 0 && sum_all.global_max_abs_drift_e8 == 0,
        "14-signal run must maintain zero drift",
    )?;
    let m4 = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M4Ref)
        .ok_or("missing M4Ref portfolio")?;
    let m3 = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M3Ref)
        .ok_or("missing M3Ref portfolio")?;
    check(
        m4.trades_closed == 10 && m4.veto_breakdown.slot_cap >= 4 && m3.trades_closed == 8,
        &format!(
            "expected M4Ref=10 closed (8 std + 2 extra, >=4 slot_cap vetoes) and M3Ref=8 closed; got m4={} vetoes={} m3={}",
            m4.trades_closed, m4.veto_breakdown.slot_cap, m3.trades_closed
        ),
    )?;

    for s_obj in [&summary, &sum_all.summary] {
        check(
            s_obj.m1_v1_minus_m1_ref.len() == 1
                && s_obj.m1_v2_minus_m1_ref.len() == 1
                && s_obj.m1_fortress_v3_minus_m1_ref.len() == 1
                && s_obj.m1_fortress_v3_minus_m1_v1.len() == 1
                && s_obj.m3_v1_minus_m3_ref.len() == 1
                && s_obj.m3_v2_minus_m3_ref.len() == 1
                && s_obj.m4_v1_minus_m4_ref.len() == 1
                && s_obj.m4_v2_minus_m4_ref.len() == 1
                && s_obj.m4_fortress_v3_minus_m4_ref.len() == 1
                && s_obj.m4_fortress_v3_minus_m4_v1.len() == 1
                && s_obj.m1_ref_minus_m3_ref.len() == 1
                && s_obj.m4_ref_minus_m3_ref.len() == 1,
            "summary & summary_all must populate all 12 V4.2 differentials",
        )?;
        let exp_net = ((m4.realized_net_e8 - m3.realized_net_e8) as f64) / (SCALE_E8 as f64);
        let exp_eq = ((m4.equity_mtm_e8 - m3.equity_mtm_e8) as f64) / (SCALE_E8 as f64);
        check(
            (s_obj.m4_ref_minus_m3_ref[0].1.net_usd_diff - exp_net).abs() < 1e-9
                && (s_obj.m4_ref_minus_m3_ref[0].1.equity_mtm_usd_diff - exp_eq).abs() < 1e-9,
            "M4Ref - M3Ref differential arithmetic mismatch",
        )?;
    }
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
        j(ev_spec(13, ORACLE_SYMBOL, 10_000_000, 100_000)),
        "{malformed_golden_line_1".into(),
        j(ev_obbo(SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            SEC + 10 * MS,
            ORACLE_SYMBOL,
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
        j(ev_obbo(82 * SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8)),
        j(ev_obbo(83 * SEC, ORACLE_SYMBOL, 49_900 * E8, 49_901 * E8)),
        j(ev_otrade(
            83 * SEC + 5 * MS,
            ORACLE_SYMBOL,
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
        j(ev_obbo(98 * SEC, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8)),
        j(ev_otrade(
            98 * SEC + 5 * MS,
            ORACLE_SYMBOL,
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
fn frozen_parity_m0_m1_m2_m3_on_golden_tape() -> TestResult {
    let dir = TempDirGuard::new("va3_p3_parity")?;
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
        "default mode must yield 44 portfolios (11 arms x 4 tiers), m_cum_ref=329, and 0 drift",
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

    let v_m1 = VetoCounts {
        oracle: 1,
        vol_cap: 0,
        ..Default::default()
    };
    let v_m3 = VetoCounts {
        oracle: 22,
        friction: 2,
        vol_cap: 0,
        btc_guard: 1,
        ..Default::default()
    };
    let expected_2k = [
        (
            ArmId::M1Ref,
            CapitalTier::tier2000(),
            199_983_496_700_i128,
            -16_503_300_i128,
            22_503_300_i128,
            0_i128,
            1_u64,
            0_u64,
            0_u64,
            v_m1,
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
    for (arm, tier, w, net, fee, fund, tr_c, liq, qa, veto) in expected_2k {
        let p = summary
            .portfolios
            .iter()
            .find(|x| x.arm == arm && x.tier == tier)
            .ok_or("missing V4.1 default Tier2000 ref portfolio")?;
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
            &format!("default Tier2000 parity mismatch for {:?}", arm),
        )?;
    }
    let ref_lines = fs::read_to_string(&t_p)?
        .lines()
        .filter(|l| l.contains("\"M1Ref\"") || l.contains("\"M3Ref\"") || l.contains("\"M4Ref\""))
        .count();
    check(
        ref_lines == 28,
        &format!("expected 28 trades (7 x 4 tiers) across M1Ref/M3Ref/M4Ref, got {ref_lines}"),
    )?;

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
        "2-tier mode must yield 22 portfolios, m_cum_ref=329, and 0 drift",
    )?;
    let expected = [
        (
            ArmId::M1Ref,
            CapitalTier::from_usd(64),
            6_398_844_769_i128,
            -1_155_231_i128,
            1_575_231_i128,
            0_i128,
            1_u64,
            0_u64,
            0_u64,
            v_m1,
        ),
        (
            ArmId::M1Ref,
            CapitalTier::tier2000(),
            199_983_496_700,
            -16_503_300,
            22_503_300,
            0,
            1,
            0,
            0,
            v_m1,
        ),
        (
            ArmId::M3Ref,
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
            .ok_or("missing V4.1 ref 2-tier portfolio")?;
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
    let ref_lines_64 = fs::read_to_string(&t_64)?
        .lines()
        .filter(|l| l.contains("\"M1Ref\"") || l.contains("\"M3Ref\"") || l.contains("\"M4Ref\""))
        .count();
    check(
        ref_lines_64 == 14,
        &format!("expected 14 trades across M1Ref/M3Ref/M4Ref in 2-tier mode, got {ref_lines_64}"),
    )?;
    Ok(())
}
