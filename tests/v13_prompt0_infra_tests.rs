use std::collections::{BTreeMap, BTreeSet};
use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use vortex_alfa::application::ablation_fifo::{
    FifoDualClockEngine, OrderIntent, OrderRequest, WireAction,
};
use vortex_alfa::application::ablation_hooks::{funding_tp_shift_e8, passes_min_entry_clip};
use vortex_alfa::application::ablation_market_1m::Market1mRecord;
use vortex_alfa::application::ablation_runner::{AblationRunner, AblationSummary};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultLatestState, VaultRegimeRecord, VaultSummaryAll,
    VaultTradeRecord,
};
use vortex_alfa::domain::arms::common_layers::check_slot_cap_only;
use vortex_alfa::domain::arms::m3_sprt_bounded::SprtTracker;
use vortex_alfa::domain::arms::{
    active_arm_registry, ArmPolicy, ArmSpec, EntryVeto, ExitMode, SymbolMask, TpPlacementMode,
};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, LiveEvent, QueueAbortReason,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

type TestResult = Result<(), Box<dyn Error>>;
const E8: i64 = SCALE_E8 as i64;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;

fn check(cond: bool, msg: &str) -> TestResult {
    if !cond {
        return Err(msg.into());
    }
    Ok(())
}

fn temp_dir(prefix: &str) -> Result<PathBuf, Box<dyn Error>> {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let dir = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn ev_spec(t: i64, sym: &str, tick: i64, step: i64) -> String {
    json!({
        "type": "Spec", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "tick_size_e8": tick, "qty_step_e8": step, "min_order_qty_e8": step,
        "min_notional_e8": 5 * E8, "funding_interval_mins": 480
    })
    .to_string()
}

fn ev_book(t: i64, sym: &str, bid: i64, ask: i64, bq: i64, aq: i64) -> String {
    let d = (ask - bid).max(1);
    json!({
        "type": "BookL2", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "bids": [[bid, bq], [bid - d, bq]],
        "asks": [[ask, aq], [ask + d, aq]]
    })
    .to_string()
}

fn ev_trade(t: i64, sym: &str, side: &str, px: i64, qty: i64) -> String {
    json!({
        "type": "Trade", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "side": side, "price_e8": px, "qty_e8": qty
    })
    .to_string()
}

fn ev_obbo(t: i64, sym: &str, bid: i64, ask: i64) -> String {
    json!({
        "type": "OracleBbo", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "bid_e8": bid, "ask_e8": ask, "bid_qty_e8": 10 * E8, "ask_qty_e8": 10 * E8
    })
    .to_string()
}

fn ev_otrade(t: i64, sym: &str, side: &str, px: i64, qty: i64) -> String {
    json!({
        "type": "OracleTrade", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "side": side, "price_e8": px, "qty_e8": qty
    })
    .to_string()
}

fn ev_fund(t: i64, sym: &str, rate: f64, mark_px: i64, settle: bool) -> String {
    json!({
        "type": "FundingTick", "recv_ns": t, "exch_ns": t, "symbol": sym,
        "funding_rate": rate, "next_funding_ns": t + 3600 * SEC,
        "mark_price_e8": mark_px, "is_settlement": settle
    })
    .to_string()
}

fn build_golden_v12_tape_ndjson() -> String {
    let syms: [(&str, i64, i64); 12] = [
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
    let mut evs = Vec::with_capacity(115);
    for (i, (sym, tick, step)) in syms.iter().enumerate() {
        evs.push(ev_spec((i as i64) + 1, sym, *tick, *step));
    }
    evs.push(ev_spec(13, "BTCUSDT", 10_000_000, 100_000));
    evs.push("{malformed_golden_line_1".to_string());
    evs.push(ev_obbo(SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8));
    evs.push(ev_otrade(
        SEC + 10 * MS,
        "BTCUSDT",
        "Long",
        50_000 * E8,
        5 * E8,
    ));
    // Scenario A: SOLUSDT (t=2s..11s)
    evs.extend([
        ev_book(
            2 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            3 * SEC,
            "SOLUSDT",
            150 * E8 + 15_000_000,
            150 * E8 + 16_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            4 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_obbo(
            4 * SEC + 5 * MS,
            "SOLUSDT",
            150 * E8 + 4_500_000,
            150 * E8 + 5_500_000,
        ),
        ev_otrade(
            4 * SEC + 10 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 5_000_000,
            50 * E8,
        ),
        ev_book(
            4 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            100 * E8,
            E8,
        ),
        ev_trade(
            4 * SEC + 25 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 1_000_000,
            60 * E8,
        ),
        ev_book(
            4 * SEC + 40 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            100 * E8,
            E8,
        ),
        ev_trade(
            4 * SEC + 50 * MS,
            "SOLUSDT",
            "Short",
            150 * E8,
            100 * E8 + 10_000_000,
        ),
        ev_book(
            4 * SEC + 70 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(4 * SEC + 80 * MS, "SOLUSDT", "Short", 150 * E8, 50 * E8),
        ev_book(
            4 * SEC + 100 * MS,
            "SOLUSDT",
            150 * E8 + 2_000_000,
            150 * E8 + 3_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            6 * SEC,
            "SOLUSDT",
            150 * E8 + 11_000_000,
            150 * E8 + 12_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            6 * SEC + 10 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 12_000_000,
            50 * E8,
        ),
        ev_book(
            8 * SEC,
            "SOLUSDT",
            150 * E8 + 26_000_000,
            150 * E8 + 27_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            8 * SEC + 10 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 27_000_000,
            50 * E8,
        ),
        ev_book(
            10 * SEC,
            "SOLUSDT",
            150 * E8 + 14_000_000,
            150 * E8 + 15_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            10 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8 + 14_000_000,
            150 * E8 + 15_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            10 * SEC + 30 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 16_000_000,
            50 * E8,
        ),
    ]);
    // Scenario B: SUIUSDT (t=20s..30s)
    evs.extend([
        ev_book(
            20 * SEC,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            21 * SEC,
            "SUIUSDT",
            2 * E8 + 70_000,
            2 * E8 + 80_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            22 * SEC,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        ),
        ev_obbo(22 * SEC + 5 * MS, "SUIUSDT", 2 * E8, 2 * E8 + 10_000),
        ev_book(
            22 * SEC + 20 * MS,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        ),
        ev_trade(
            22 * SEC + 25 * MS,
            "SUIUSDT",
            "Long",
            2 * E8 + 10_000,
            200 * E8,
        ),
        ev_book(
            22 * SEC + 40 * MS,
            "SUIUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        ),
        ev_trade(22 * SEC + 50 * MS, "SUIUSDT", "Short", 2 * E8, 500 * E8),
        ev_fund(23 * SEC, "SUIUSDT", 0.0001, 2 * E8, true),
        ev_book(
            24 * SEC,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            26 * SEC,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            26 * SEC + 50 * MS,
            "SUIUSDT",
            2 * E8 - 940_000,
            2 * E8 - 930_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            30 * SEC,
            "SUIUSDT",
            2 * E8 + 180_000,
            2 * E8 + 190_000,
            50 * E8,
            50 * E8,
        ),
        ev_trade(
            30 * SEC + 10 * MS,
            "SUIUSDT",
            "Long",
            2 * E8 + 200_000,
            500 * E8,
        ),
    ]);
    // Scenario C: AVAXUSDT (t=40s..46s)
    evs.extend([
        ev_book(
            40 * SEC,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            41 * SEC,
            "AVAXUSDT",
            30 * E8 + 6_000_000,
            30 * E8 + 6_100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            42 * SEC,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            20 * E8,
            20 * E8,
        ),
        ev_obbo(
            42 * SEC + 5 * MS,
            "AVAXUSDT",
            29 * E8 + 90_000_000,
            29 * E8 + 90_100_000,
        ),
        ev_otrade(
            42 * SEC + 10 * MS,
            "AVAXUSDT",
            "Short",
            29 * E8 + 90_000_000,
            100 * E8,
        ),
        ev_book(
            42 * SEC + 20 * MS,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_trade(
            42 * SEC + 25 * MS,
            "AVAXUSDT",
            "Long",
            30 * E8 + 100_000,
            100 * E8,
        ),
        ev_book(
            42 * SEC + 40 * MS,
            "AVAXUSDT",
            30 * E8,
            30 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_trade(42 * SEC + 50 * MS, "AVAXUSDT", "Short", 30 * E8, 200 * E8),
        ev_book(
            46 * SEC,
            "AVAXUSDT",
            23 * E8 + 90_000_000,
            24 * E8,
            20 * E8,
            20 * E8,
        ),
    ]);
    // Scenario D: XRPUSDT (t=50s..55s)
    evs.extend([
        ev_book(
            50 * SEC,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            51 * SEC,
            "XRPUSDT",
            2 * E8 + 400_000,
            2 * E8 + 410_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            52 * SEC,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            50 * E8,
            50 * E8,
        ),
        ev_obbo(
            52 * SEC + 5 * MS,
            "XRPUSDT",
            2 * E8 + 60_000,
            2 * E8 + 70_000,
        ),
        ev_otrade(
            52 * SEC + 10 * MS,
            "XRPUSDT",
            "Long",
            2 * E8 + 65_000,
            200 * E8,
        ),
        ev_book(
            52 * SEC + 20 * MS,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        ),
        ev_trade(
            52 * SEC + 25 * MS,
            "XRPUSDT",
            "Long",
            2 * E8 + 10_000,
            200 * E8,
        ),
        ev_book(
            52 * SEC + 40 * MS,
            "XRPUSDT",
            2 * E8,
            2 * E8 + 10_000,
            200 * E8,
            5 * E8,
        ),
        ev_trade(52 * SEC + 50 * MS, "XRPUSDT", "Short", 2 * E8, 500 * E8),
        ev_book(
            53 * SEC,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            55 * SEC,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(
            55 * SEC + 50 * MS,
            "XRPUSDT",
            2 * E8 - 1_400_000,
            2 * E8 - 1_390_000,
            50 * E8,
            50 * E8,
        ),
    ]);
    // Scenario E: LINKUSDT (t=60s..65.5s)
    evs.extend([
        ev_book(
            60 * SEC,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            61 * SEC,
            "LINKUSDT",
            15 * E8 + 3_000_000,
            15 * E8 + 3_100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            62 * SEC,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            20 * E8,
            20 * E8,
        ),
        ev_obbo(
            62 * SEC + 5 * MS,
            "LINKUSDT",
            15 * E8 + 400_000,
            15 * E8 + 500_000,
        ),
        ev_otrade(
            62 * SEC + 10 * MS,
            "LINKUSDT",
            "Long",
            15 * E8 + 450_000,
            80 * E8,
        ),
        ev_book(
            62 * SEC + 20 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_trade(
            62 * SEC + 25 * MS,
            "LINKUSDT",
            "Long",
            15 * E8 + 100_000,
            100 * E8,
        ),
        ev_book(
            62 * SEC + 40 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_obbo(
            63 * SEC,
            "LINKUSDT",
            14 * E8 + 99_800_000,
            14 * E8 + 99_900_000,
        ),
        ev_otrade(
            63 * SEC + 5 * MS,
            "LINKUSDT",
            "Short",
            14 * E8 + 99_800_000,
            200 * E8,
        ),
        ev_book(
            63 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_obbo(
            64 * SEC,
            "LINKUSDT",
            14 * E8 + 95_000_000,
            14 * E8 + 95_100_000,
        ),
        ev_book(
            64 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8,
            15 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_book(
            65 * SEC + 500 * MS,
            "LINKUSDT",
            15 * E8 + 500_000,
            15 * E8 + 600_000,
            20 * E8,
            20 * E8,
        ),
    ]);
    // Scenario F: NEARUSDT & DOGEUSDT (t=80s..286s)
    evs.extend([
        ev_book(
            80 * SEC,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 1_000_000,
            50 * E8,
            E8,
        ),
        ev_trade(
            80 * SEC + 10 * MS,
            "NEARUSDT",
            "Long",
            5 * E8 + 1_000_000,
            50 * E8,
        ),
        ev_obbo(82 * SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8),
        ev_obbo(83 * SEC, "BTCUSDT", 49_900 * E8, 49_901 * E8),
        ev_otrade(83 * SEC + 5 * MS, "BTCUSDT", "Short", 49_900 * E8, 50 * E8),
        ev_book(
            83 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            84 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8 + 1_000_000,
            5 * E8 + 1_100_000,
            20 * E8,
            20 * E8,
        ),
        ev_book(
            85 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8,
            5 * E8 + 100_000,
            100 * E8,
            E8,
        ),
        ev_obbo(
            85 * SEC + 25 * MS,
            "NEARUSDT",
            5 * E8 + 200_000,
            5 * E8 + 300_000,
        ),
        ev_otrade(
            85 * SEC + 30 * MS,
            "NEARUSDT",
            "Long",
            5 * E8 + 250_000,
            50 * E8,
        ),
        ev_trade(
            85 * SEC + 35 * MS,
            "NEARUSDT",
            "Long",
            5 * E8 + 100_000,
            100 * E8,
        ),
        ev_obbo(98 * SEC, "BTCUSDT", 50_000 * E8, 50_001 * E8),
        ev_otrade(98 * SEC + 5 * MS, "BTCUSDT", "Long", 50_000 * E8, 100 * E8),
        ev_book(100 * SEC, "DOGEUSDT", E8, E8 + 10_000, 50 * E8, 50 * E8),
        ev_book(
            101 * SEC,
            "DOGEUSDT",
            E8 + 200_000,
            E8 + 210_000,
            50 * E8,
            50 * E8,
        ),
        ev_book(102 * SEC, "DOGEUSDT", E8, E8 + 10_000, 50 * E8, 50 * E8),
        ev_obbo(102 * SEC + 5 * MS, "DOGEUSDT", E8 + 30_000, E8 + 40_000),
        ev_otrade(
            102 * SEC + 10 * MS,
            "DOGEUSDT",
            "Long",
            E8 + 35_000,
            200 * E8,
        ),
        ev_book(
            102 * SEC + 20 * MS,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            300 * E8,
            5 * E8,
        ),
        ev_trade(
            102 * SEC + 25 * MS,
            "DOGEUSDT",
            "Long",
            E8 + 10_000,
            300 * E8,
        ),
        ev_book(
            102 * SEC + 40 * MS,
            "DOGEUSDT",
            E8,
            E8 + 10_000,
            300 * E8,
            5 * E8,
        ),
        ev_trade(102 * SEC + 50 * MS, "DOGEUSDT", "Short", E8, 600 * E8),
    ]);
    for sec in [135, 170, 210, 250, 283, 285] {
        evs.push(ev_book(
            sec * SEC,
            "DOGEUSDT",
            E8 + 10_000,
            E8 + 20_000,
            50 * E8,
            50 * E8,
        ));
    }
    evs.push("not_json_golden_line_2".to_string());
    evs.push(ev_book(
        286 * SEC,
        "DOGEUSDT",
        E8 + 20_000,
        E8 + 30_000,
        50 * E8,
        50 * E8,
    ));
    evs.join("\n") + "\n"
}

fn dir_entry_names(dir: &Path) -> Result<Vec<String>, Box<dyn Error>> {
    let mut names = Vec::new();
    for ent in fs::read_dir(dir)? {
        names.push(ent?.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

#[test]
fn tiers_5_scales_zero_drift() -> TestResult {
    let dir = temp_dir("va3_p0_tiers5")?;
    let tape_p = dir.join("golden.ndjson");
    let pulses_p = dir.join("pulses.jsonl");
    let summary_p = dir.join("summary.json");
    let trades_p = dir.join("trades.jsonl");
    let tape = build_golden_v12_tape_ndjson();
    check(
        tape.lines().count() == 115,
        "golden tape must have 115 lines",
    )?;
    fs::write(&tape_p, tape)?;

    let args = vec![
        "vortex-alfa".to_string(),
        "paper-live-ablation".to_string(),
        "--input".to_string(),
        tape_p.display().to_string(),
        "--rtt-ms".to_string(),
        "4.0".to_string(),
        "--pulse-secs".to_string(),
        "30".to_string(),
        "--tiers".to_string(),
        "64,200,500,1000,2000".to_string(),
        "--out-jsonl".to_string(),
        pulses_p.display().to_string(),
        "--summary-json".to_string(),
        summary_p.display().to_string(),
        "--trades-jsonl".to_string(),
        trades_p.display().to_string(),
    ];
    let _out = run_cli(args)?;

    let summary: AblationSummary = serde_json::from_str(&fs::read_to_string(&summary_p)?)?;
    check(summary.m_cum_ref == 329, "summary.m_cum_ref must be 329")?;
    check(
        summary.portfolios.len() == 55,
        "expected 11 arms x 5 tiers = 55 portfolios",
    )?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "global_max_abs_drift_e8 must be 0",
    )?;

    let default_labels: Vec<String> = CapitalTier::ALL.iter().map(|t| t.label()).collect();
    check(
        default_labels == ["Tier100", "Tier200", "Tier1000", "Tier2000"],
        "CapitalTier::ALL must contain 4 V4.1 tiers",
    )?;

    let expected_tiers = [
        (
            CapitalTier::from_usd(64),
            "Tier64",
            6_400_000_000_i128,
            2_100_000_000_i128,
        ),
        (
            CapitalTier::from_usd(200),
            "Tier200",
            20_000_000_000,
            6_562_500_000,
        ),
        (
            CapitalTier::from_usd(500),
            "Tier500",
            50_000_000_000,
            16_406_250_000,
        ),
        (
            CapitalTier::from_usd(1000),
            "Tier1000",
            100_000_000_000,
            32_812_500_000,
        ),
        (
            CapitalTier::tier2000(),
            "Tier2000",
            200_000_000_000,
            65_625_000_000,
        ),
    ];
    for (tier, lbl, exp_w0, exp_clip) in expected_tiers {
        check(tier.label() == lbl, "tier label mismatch")?;
        check(
            tier.initial_wallet_e8() == exp_w0,
            "tier initial_wallet_e8 mismatch",
        )?;
        check(
            tier.target_clip_e8() == exp_clip,
            "tier target_clip_e8 mismatch",
        )?;
    }
    for arm in ArmId::ALL {
        let mut arm_tiers = Vec::new();
        for p in summary.portfolios.iter().filter(|p| p.arm == arm) {
            check(
                p.max_abs_drift_e8 == 0,
                "portfolio max_abs_drift_e8 must be 0",
            )?;
            arm_tiers.push(p.tier.label());
        }
        let expected_labels: Vec<String> = expected_tiers.iter().map(|t| t.1.to_string()).collect();
        check(arm_tiers == expected_labels, "arm tier list mismatch")?;
    }
    check(
        summary.m1_v1_minus_m1_ref.len() == 5
            && summary.m1_v2_minus_m1_ref.len() == 5
            && summary.m1_fortress_v3_minus_m1_ref.len() == 5
            && summary.m1_fortress_v3_minus_m1_v1.len() == 5
            && summary.m3_v1_minus_m3_ref.len() == 5
            && summary.m3_v2_minus_m3_ref.len() == 5
            && summary.m4_v1_minus_m4_ref.len() == 5
            && summary.m4_v2_minus_m4_ref.len() == 5
            && summary.m4_fortress_v3_minus_m4_ref.len() == 5
            && summary.m4_fortress_v3_minus_m4_v1.len() == 5
            && summary.m1_ref_minus_m3_ref.len() == 5
            && summary.m4_ref_minus_m3_ref.len() == 5,
        "all 12 V4.2 differential pairs must include all 5 tiers",
    )?;

    for bad in [
        "",
        "5",
        "64,64",
        "abc",
        "10,20,30,40,50,60,70,80,90,100,110",
    ] {
        check(
            CapitalTier::parse_tiers_csv(bad).is_err(),
            &format!("must reject '{bad}'"),
        )?;
    }
    fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn isolated_vaults_zero_cross_contamination() -> TestResult {
    let dir = temp_dir("va3_p0_vaults")?;
    let tape_p = dir.join("golden.ndjson");
    let pulses_p = dir.join("pulses.jsonl");
    let summary_p = dir.join("summary.json");
    let vault_root = dir.join("vaults");
    fs::write(&tape_p, build_golden_v12_tape_ndjson())?;

    let args = vec![
        "vortex-alfa".to_string(),
        "paper-live-ablation".to_string(),
        "--input".to_string(),
        tape_p.display().to_string(),
        "--rtt-ms".to_string(),
        "4.0".to_string(),
        "--pulse-secs".to_string(),
        "30".to_string(),
        "--tiers".to_string(),
        "64,200,500,1000,2000".to_string(),
        "--vault-dir".to_string(),
        vault_root.display().to_string(),
        "--out-jsonl".to_string(),
        pulses_p.display().to_string(),
        "--summary-json".to_string(),
        summary_p.display().to_string(),
    ];
    let _out = run_cli(args)?;

    let mut expected_root = vec![
        "M1_Ref".to_string(),
        "M1_CycleV1".to_string(),
        "M1_CycleV2".to_string(),
        "M1_FortressV3".to_string(),
        "M3_Ref".to_string(),
        "M3_CycleV1".to_string(),
        "M3_CycleV2".to_string(),
        "M4_Ref".to_string(),
        "M4_CycleV1".to_string(),
        "M4_CycleV2".to_string(),
        "M4_FortressV3".to_string(),
        "latest_state.json".to_string(),
        "market_1m.jsonl".to_string(),
        "summary_all.json".to_string(),
    ];
    expected_root.sort();
    check(
        dir_entry_names(&vault_root)? == expected_root,
        "vault root entries mismatch",
    )?;

    let expected_files = vec![
        "events.jsonl".to_string(),
        "open_snap_15m.jsonl".to_string(),
        "regime_1m.jsonl".to_string(),
        "summary.json".to_string(),
        "trades.jsonl".to_string(),
    ];
    let mut expected_arm_files: BTreeMap<ArmId, (&str, &str)> = BTreeMap::new();
    expected_arm_files.insert(ArmId::M1Ref, ("M1_Ref", "M1Ref"));
    expected_arm_files.insert(ArmId::M1CycleV1, ("M1_CycleV1", "M1CycleV1"));
    expected_arm_files.insert(ArmId::M1CycleV2, ("M1_CycleV2", "M1CycleV2"));
    expected_arm_files.insert(ArmId::M1FortressV3, ("M1_FortressV3", "M1FortressV3"));
    expected_arm_files.insert(ArmId::M3Ref, ("M3_Ref", "M3Ref"));
    expected_arm_files.insert(ArmId::M3CycleV1, ("M3_CycleV1", "M3CycleV1"));
    expected_arm_files.insert(ArmId::M3CycleV2, ("M3_CycleV2", "M3CycleV2"));
    expected_arm_files.insert(ArmId::M4Ref, ("M4_Ref", "M4Ref"));
    expected_arm_files.insert(ArmId::M4CycleV1, ("M4_CycleV1", "M4CycleV1"));
    expected_arm_files.insert(ArmId::M4CycleV2, ("M4_CycleV2", "M4CycleV2"));
    expected_arm_files.insert(ArmId::M4FortressV3, ("M4_FortressV3", "M4FortressV3"));

    for (&arm_id, &(sub, arm_json)) in &expected_arm_files {
        let adir = vault_root.join(sub);
        check(
            dir_entry_names(&adir)? == expected_files,
            "arm vault files mismatch",
        )?;

        let mut trades = Vec::new();
        for (i, line) in fs::read_to_string(adir.join("trades.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .enumerate()
        {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(v["arm"] == arm_json, "cross-contamination in trades.jsonl")?;
            let tr: VaultTradeRecord = serde_json::from_str(line)?;
            check(
                tr.arm == arm_id && tr.trade_id == (i as u64) + 1,
                "trade_id monotonic",
            )?;
            check(tr.drift_e8 == 0, "trade drift_e8 must be 0")?;
            check(
                tr.gross_e8 - tr.fee_in_e8 - tr.fee_out_e8 - tr.funding_e8 == tr.net_e8,
                "trade PnL identity failed",
            )?;
            if matches!(arm_id, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref) {
                check(
                    tr.effective_clip_e8 > 0
                        && tr.sinking_fund_after_e8 >= 0
                        && tr.vault_pending_e8 >= 0
                        && tr.vault_locked_e8 >= 0
                        && tr.compound_e8 >= 0
                        && tr.treasury_phase != "None",
                    "V4 Ref Option A+ treasury fields mismatch",
                )?;
            } else {
                check(
                    tr.effective_clip_e8 > 0
                        && tr.sinking_fund_after_e8 == 0
                        && tr.vault_pending_e8 == 0
                        && tr.vault_locked_e8 >= 0
                        && tr.compound_e8 == 0
                        && tr.treasury_phase == "None",
                    "V4 Cycle trade treasury placeholder mismatch",
                )?;
            }
            check(
                tr.hold_ns >= 0 && tr.dual_clock_gap_ns >= 0 && tr.min_dist_liq_pct >= 0.0,
                "trade ranges",
            )?;
            trades.push(tr);
        }

        let mut mk_ids = BTreeSet::new();
        let mut qa_dedup: BTreeMap<(String, i64), usize> = BTreeMap::new();
        let mut liq_cnt = 0usize;
        let mut fund_cnt = 0usize;
        let mut has_eof_null_mk = false;
        for line in fs::read_to_string(adir.join("events.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(v["arm"] == arm_json, "cross-contamination in events.jsonl")?;
            match serde_json::from_str::<VaultEventRecord>(line)? {
                VaultEventRecord::MarkoutUpdate {
                    trade_id,
                    markout_60s_bps,
                    completed,
                    ..
                } => {
                    mk_ids.insert(trade_id);
                    if markout_60s_bps.is_none() && !completed {
                        has_eof_null_mk = true;
                    }
                }
                VaultEventRecord::QueueAbort { symbol, ts_ns, .. } => {
                    *qa_dedup.entry((symbol, ts_ns)).or_default() += 1;
                }
                VaultEventRecord::Liquidation { .. } => liq_cnt += 1,
                VaultEventRecord::FundingSettlement { .. } => fund_cnt += 1,
                VaultEventRecord::FeederStatus { .. }
                | VaultEventRecord::VaultSweep { .. }
                | VaultEventRecord::PruneAction { .. }
                | VaultEventRecord::CycleFlush { .. }
                | VaultEventRecord::PostCloseUpdate { .. }
                | VaultEventRecord::SlotVetoSignal { .. }
                | VaultEventRecord::FlightBlackbox60s(_)
                | VaultEventRecord::ShieldVetoSignal(_) => {}
            }
        }
        check(
            mk_ids.len() == trades.len() && (trades.is_empty() || has_eof_null_mk),
            "every trade_id must emit MarkoutUpdate including EOF null drain",
        )?;
        for (&(ref sym, ts), &cnt) in &qa_dedup {
            check(
                cnt == 1,
                &format!("queue_abort must be deduplicated for {sym}@{ts}, got {cnt}"),
            )?;
        }
        if matches!(
            arm_id,
            ArmId::M3Ref
                | ArmId::M3CycleV1
                | ArmId::M3CycleV2
                | ArmId::M4Ref
                | ArmId::M4CycleV1
                | ArmId::M4CycleV2
                | ArmId::M4FortressV3
        ) {
            check(
                !trades.is_empty(),
                &format!("{arm_id:?} should record trades on STANDARD_12 golden tape"),
            )?;
        }
        let _ = (liq_cnt, fund_cnt);

        let reg_raw = fs::read_to_string(adir.join("regime_1m.jsonl"))?;
        let reg_lines: Vec<&str> = reg_raw.lines().filter(|l| !l.trim().is_empty()).collect();
        check(!reg_lines.is_empty(), "regime_1m.jsonl non-empty")?;
        for line in reg_lines {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == arm_json && v.get("symbols").is_none(),
                "cross-contamination or symbols[] in regime_1m.jsonl",
            )?;
            let r: VaultRegimeRecord = serde_json::from_str(line)?;
            check(r.arm == arm_id && r.tiers.len() == 5, "regime fields")?;
            for t in r.tiers {
                if matches!(arm_id, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref) {
                    check(
                        t.max_abs_drift_e8 == 0
                            && t.effective_clip_e8 > 0
                            && t.sinking_fund_e8 >= 0
                            && t.vault_pending_e8 >= 0
                            && t.vault_locked_e8 >= 0
                            && t.compound_e8 >= 0
                            && t.cycle_flush.is_none(),
                        "V4 Ref regime tier treasury checks",
                    )?;
                } else {
                    check(
                        t.sinking_fund_e8 == 0
                            && t.vault_pending_e8 == 0
                            && t.vault_locked_e8 >= 0
                            && t.compound_e8 >= 0
                            && t.effective_clip_e8 > 0
                            && t.cycle_flush.is_some()
                            && t.max_abs_drift_e8 == 0,
                        "V4 Cycle regime tier fields",
                    )?;
                }
            }
        }

        let arm_sum: VaultArmSummary =
            serde_json::from_str(&fs::read_to_string(adir.join("summary.json"))?)?;
        check(
            arm_sum.arm == arm_id
                && arm_sum.tiers.len() == 5
                && arm_sum.max_abs_drift_e8 == 0
                && arm_sum.fill_ratio_curve.len() == 5,
            "arm summary checks",
        )?;
        let sum_net: i128 = trades.iter().map(|t| t.net_e8).sum();
        let sum_fees: i128 = trades.iter().map(|t| t.fee_in_e8 + t.fee_out_e8).sum();
        let sum_fund: i128 = trades.iter().map(|t| t.funding_e8).sum();
        let sym_net: i128 = arm_sum.by_symbol.iter().map(|s| s.net_e8).sum();
        let sym_tr: u64 = arm_sum.by_symbol.iter().map(|s| s.trades).sum();
        let curve_tr: u64 = arm_sum.fill_ratio_curve.iter().map(|c| c.trades).sum();
        check(
            trades.len() as u64 == arm_sum.trades_closed
                && sum_net == arm_sum.realized_net_e8
                && sum_fees == arm_sum.fees_e8
                && sum_fund == arm_sum.funding_e8
                && sym_net == arm_sum.realized_net_e8
                && sym_tr == arm_sum.trades_closed
                && curve_tr == arm_sum.trades_closed,
            "vault trades/by_symbol/summary reconciliation",
        )?;
    }

    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(vault_root.join("latest_state.json"))?)?;
    check(
        latest.snapshots.len() == 55 && latest.global_max_abs_drift_e8 == 0,
        "latest_state",
    )?;
    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(vault_root.join("summary_all.json"))?)?;
    let mut mkt_cnt = 0usize;
    for line in fs::read_to_string(vault_root.join("market_1m.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
    {
        mkt_cnt += 1;
        let m: Market1mRecord = serde_json::from_str(line)?;
        check(
            m.symbols.len() == 13,
            &format!("expected 13 symbols in market_1m, got {}", m.symbols.len()),
        )?;
    }
    check(mkt_cnt > 0, "market_1m.jsonl must be non-empty")?;
    check(
        sum_all.arm_vaults.len() == 11
            && sum_all.global_max_abs_drift_e8 == 0
            && sum_all.summary.portfolios.len() == 55
            && sum_all.summary.global_max_abs_drift_e8 == 0,
        "summary_all",
    )?;

    // Also verify +60s completed MarkoutUpdate and record_feeder_status replication.
    let v2 = dir.join("vault_mk60");
    let mut runner = AblationRunner::with_policies_and_tiers(
        4.0,
        30,
        vec![&HOOK_BASE_LONG],
        &[CapitalTier::tier2000()],
    );
    runner.enable_vaults(&v2)?;
    let spec: LiveEvent = serde_json::from_str(&ev_spec(1, "SOLUSDT", 1_000_000, 10_000_000))?;
    runner.process_event(&spec)?;
    runner.record_feeder_status(2 * SEC, "RECONNECT", "ws ok")?;
    for s in [
        ev_book(
            2 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            2 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            2 * SEC + 25 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 1_000_000,
            50 * E8,
        ),
        ev_trade(2 * SEC + 35 * MS, "SOLUSDT", "Short", 150 * E8, 50 * E8),
        ev_book(
            4 * SEC,
            "SOLUSDT",
            150 * E8 + 10_000_000,
            150 * E8 + 11_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            4 * SEC + 10 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 11_000_000,
            50 * E8,
        ),
        ev_book(
            5 * SEC + 500 * MS,
            "SOLUSDT",
            150 * E8 + 12_000_000,
            150 * E8 + 13_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            10 * SEC,
            "SOLUSDT",
            150 * E8 + 14_000_000,
            150 * E8 + 15_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            20 * SEC,
            "SOLUSDT",
            150 * E8 + 16_000_000,
            150 * E8 + 17_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            70 * SEC,
            "SOLUSDT",
            150 * E8 + 20_000_000,
            150 * E8 + 21_000_000,
            10 * E8,
            10 * E8,
        ),
    ] {
        let ev: LiveEvent = serde_json::from_str(&s)?;
        runner.process_event(&ev)?;
    }
    let _ = runner.finish(0)?;
    let ev_txt = fs::read_to_string(v2.join("M1_CycleV1").join("events.jsonl"))?;
    let parsed_evs: Vec<VaultEventRecord> = ev_txt
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let has_full_mk = parsed_evs.iter().any(|e| {
        matches!(
            e,
            VaultEventRecord::MarkoutUpdate {
                completed: true,
                markout_1s_bps: Some(_),
                markout_5s_bps: Some(_),
                markout_15s_bps: Some(_),
                markout_60s_bps: Some(_),
                ..
            }
        )
    });
    let has_feeder = parsed_evs.iter().any(
        |e| matches!(e, VaultEventRecord::FeederStatus { status, .. } if status == "RECONNECT"),
    );
    check(
        has_full_mk && has_feeder,
        "expected completed +60s markout and feeder_status",
    )?;
    fs::remove_dir_all(&dir)?;
    Ok(())
}

struct TestHookPolicy {
    id: ArmId,
    name: &'static str,
    tp_mode: TpPlacementMode,
    funding_tp: bool,
    cancel_entry_on_close: bool,
    min_clip_ratio: f64,
}

impl ArmPolicy for TestHookPolicy {
    fn spec(&self) -> ArmSpec {
        ArmSpec {
            id: self.id,
            name: self.name,
            symbol_mask: SymbolMask::ALL_12,
            exit_mode: ExitMode::PassiveTp(self.tp_mode),
            uses_anti_loss_entry: false,
            uses_green_opt: false,
            uses_sprt_exit: false,
        }
    }
    fn check_entry(
        &self,
        sig: &EntrySignal,
        nl: usize,
        ns: usize,
        busy: bool,
    ) -> Result<(), EntryVeto> {
        check_slot_cap_only(sig.side, nl, ns, busy)
    }
    fn should_abort_queue(
        &self,
        _: Side,
        _: i64,
        _: i64,
        _: f64,
        _: f64,
        _: f64,
    ) -> Option<QueueAbortReason> {
        None
    }
    fn resolve_tp_bps(&self, _: f64, existing: Option<f64>) -> Option<f64> {
        Some(existing.unwrap_or(6.0))
    }
    fn evaluate_active_exit(
        &self,
        _: &mut SprtTracker,
        _: f64,
        _: f64,
        _: i64,
        _: i64,
    ) -> Option<ExitReason> {
        None
    }
    fn telemetry_sl_bps(&self, _: &SprtTracker, _: f64) -> Option<f64> {
        None
    }
    fn funding_indexed_tp(&self) -> bool {
        self.funding_tp
    }
    fn cancel_resting_entry_on_close(&self) -> bool {
        self.cancel_entry_on_close
    }
    fn min_entry_clip_ratio(&self) -> f64 {
        self.min_clip_ratio
    }
}

static HOOK_BASE_LONG: TestHookPolicy = TestHookPolicy {
    id: ArmId::M1CycleV1,
    name: "HOOK_BASE_LONG",
    tp_mode: TpPlacementMode::PerFill,
    funding_tp: false,
    cancel_entry_on_close: false,
    min_clip_ratio: 0.0,
};
static HOOK_FUNDED: TestHookPolicy = TestHookPolicy {
    id: ArmId::M1Ref,
    name: "HOOK_FUNDED",
    tp_mode: TpPlacementMode::PerFill,
    funding_tp: true,
    cancel_entry_on_close: false,
    min_clip_ratio: 0.0,
};
static HOOK_BASE_UNI: TestHookPolicy = TestHookPolicy {
    id: ArmId::M4CycleV1,
    name: "HOOK_BASE_UNI",
    tp_mode: TpPlacementMode::UnifiedReplace,
    funding_tp: false,
    cancel_entry_on_close: false,
    min_clip_ratio: 0.0,
};
static HOOK_HARDENED_UNI: TestHookPolicy = TestHookPolicy {
    id: ArmId::M4Ref,
    name: "HOOK_HARDENED_UNI",
    tp_mode: TpPlacementMode::UnifiedReplace,
    funding_tp: false,
    cancel_entry_on_close: true,
    min_clip_ratio: 0.0,
};
static HOOK_MIN_CLIP_50: TestHookPolicy = TestHookPolicy {
    id: ArmId::M3Ref,
    name: "HOOK_MIN_CLIP_50",
    tp_mode: TpPlacementMode::PerFill,
    funding_tp: false,
    cancel_entry_on_close: false,
    min_clip_ratio: 0.50,
};

fn parse_evs(lines: Vec<String>) -> Result<Vec<LiveEvent>, Box<dyn Error>> {
    lines
        .into_iter()
        .map(|s| serde_json::from_str::<LiveEvent>(&s).map_err(Into::into))
        .collect()
}

fn run_hook1_direction(is_long: bool) -> TestResult {
    let mut r = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&HOOK_BASE_LONG, &HOOK_FUNDED],
        &[CapitalTier::tier2000()],
    );
    let (bid, ask) = (150 * E8, 150 * E8 + 1_000_000);
    let (fill_side, tp_side, entry_px, fund_rate) = if is_long {
        ("Short", "Long", bid, 0.0005)
    } else {
        ("Long", "Short", ask, -0.0005)
    };
    let (b_base, a_base, t_base) = if is_long {
        (
            150 * E8 + 8_000_000,
            150 * E8 + 20_000_000,
            150 * E8 + 10_000_000,
        )
    } else {
        (
            149 * E8 + 80_000_000,
            149 * E8 + 93_000_000,
            149 * E8 + 90_000_000,
        )
    };
    let (b_fun, a_fun, t_fun) = if is_long {
        (
            150 * E8 + 16_000_000,
            150 * E8 + 22_000_000,
            150 * E8 + 18_000_000,
        )
    } else {
        (
            149 * E8 + 78_000_000,
            149 * E8 + 85_000_000,
            149 * E8 + 83_000_000,
        )
    };
    let sig_side = if is_long { "Long" } else { "Short" };
    let seq = parse_evs(vec![
        ev_spec(1, "SOLUSDT", 1_000_000, 10_000_000),
        ev_book(2 * SEC, "SOLUSDT", bid, ask, 10 * E8, 10 * E8),
        ev_book(2 * SEC + 10 * MS, "SOLUSDT", bid, ask, 10 * E8, 10 * E8),
        ev_trade(2 * SEC + 15 * MS, "SOLUSDT", sig_side, ask, 20 * E8),
        ev_book(2 * SEC + 20 * MS, "SOLUSDT", bid, ask, 10 * E8, 10 * E8),
        ev_trade(2 * SEC + 25 * MS, "SOLUSDT", fill_side, entry_px, 40 * E8),
        ev_fund(3 * SEC, "SOLUSDT", fund_rate, 150 * E8, true),
        ev_book(
            3 * SEC + 10 * MS,
            "SOLUSDT",
            b_base,
            a_base,
            10 * E8,
            10 * E8,
        ),
        ev_trade(3 * SEC + 15 * MS, "SOLUSDT", tp_side, t_base, 40 * E8),
        ev_book(4 * SEC, "SOLUSDT", b_fun, a_fun, 10 * E8, 10 * E8),
        ev_trade(4 * SEC + 15 * MS, "SOLUSDT", tp_side, t_fun, 40 * E8),
    ])?;
    let mut base_net = None;
    let mut funded_net = None;
    for ev in &seq {
        r.process_event_with(ev, &mut |tr| {
            if tr.arm == ArmId::M1CycleV1 {
                base_net = Some((tr.net_e8, tr.exit_reason));
            } else {
                funded_net = Some((tr.net_e8, tr.exit_reason));
            }
            Ok(())
        })?;
    }
    let summary = r.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "hook1 drift must be 0",
    )?;
    let (bn, br) = base_net.ok_or("missing base hook1 trade")?;
    let (fn_, fr) = funded_net.ok_or("missing funded hook1 trade")?;
    check(
        br == ExitReason::TakeProfitSv && fr == ExitReason::TakeProfitSv,
        "both TakeProfitSv",
    )?;
    check(
        bn < 0 && fn_ > 0,
        &format!("expected base<0 funded>0, got base={bn}, funded={fn_}"),
    )?;
    Ok(())
}

fn run_hook2_cancel_and_race() -> TestResult {
    // 2a: Residual Entry cancelled immediately on close before 2s stale timeout
    let mut r = AblationRunner::with_policies_and_tiers(
        4.0,
        1,
        vec![&HOOK_BASE_UNI, &HOOK_HARDENED_UNI],
        &[CapitalTier::tier2000()],
    );
    let seq = parse_evs(vec![
        ev_spec(1, "SOLUSDT", 1_000_000, 10_000_000),
        ev_book(
            3 * SEC + 35 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            3 * SEC + 45 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            3 * SEC + 50 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 1_000_000,
            40 * E8,
        ),
        ev_book(
            3 * SEC + 60 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            3 * SEC + 65 * MS,
            "SOLUSDT",
            "Short",
            150 * E8,
            1_100_000_000,
        ),
        ev_book(
            3 * SEC + 80 * MS,
            "SOLUSDT",
            150 * E8 + 8_000_000,
            150 * E8 + 9_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            3 * SEC + 90 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 10_000_000,
            50 * E8,
        ),
        ev_book(
            4 * SEC + 35 * MS,
            "SOLUSDT",
            150 * E8 + 8_000_000,
            150 * E8 + 9_000_000,
            10 * E8,
            10 * E8,
        ),
    ])?;
    let mut pulse_res = None;
    for ev in &seq {
        if let Some(p) = r.process_event(ev)? {
            pulse_res = Some(p);
        }
    }
    let p = pulse_res.ok_or("expected pulse at 4.035s")?;
    let base_s = p
        .snapshots
        .iter()
        .find(|s| s.arm == ArmId::M4CycleV1)
        .ok_or("base snap")?;
    let hard_s = p
        .snapshots
        .iter()
        .find(|s| s.arm == ArmId::M4Ref)
        .ok_or("hard snap")?;
    check(
        base_s.resting_entries == 1,
        "base leaves residual entry resting",
    )?;
    check(
        hard_s.resting_entries == 0,
        "hook2 cancels residual entry on close",
    )?;
    let sum = r.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "hook2a drift must be 0")?;

    // 2b: FIFO in-flight [t2, t2+4ms) race safety
    let mut fifo = FifoDualClockEngine::new(4.0);
    fifo.on_book(
        "SOLUSDT",
        1,
        1,
        &[[150 * E8, 10 * E8]],
        &[[150 * E8 + 1_000_000, 10 * E8]],
    );
    let tp1 = fifo.submit(
        WireAction::Place(OrderRequest {
            symbol: "SOLUSDT".into(),
            side: Side::Short,
            price_e8: 150 * E8 + 10_000_000,
            qty_e8: 100_000_000,
            post_only: true,
            intent: OrderIntent::Exit {
                reason: ExitReason::TakeProfitSv,
                tranche_idx: 0,
            },
        }),
        10 * MS,
        10 * MS,
    );
    fifo.on_book(
        "SOLUSDT",
        20 * MS,
        20 * MS,
        &[[150 * E8, 10 * E8]],
        &[[150 * E8 + 10_000_000, 10 * E8]],
    );
    let _tp2_inflight = fifo.submit(
        WireAction::Place(OrderRequest {
            symbol: "SOLUSDT".into(),
            side: Side::Short,
            price_e8: 150 * E8 + 10_000_000,
            qty_e8: 200_000_000,
            post_only: true,
            intent: OrderIntent::Exit {
                reason: ExitReason::TakeProfitSv,
                tranche_idx: 0,
            },
        }),
        22 * MS,
        22 * MS,
    );
    let _ = tp1;
    let cancelled = fifo.cancel_all_for_symbol("SOLUSDT", false, 23 * MS, 23 * MS);
    check(
        cancelled == 2,
        "cancel_all_for_symbol must cancel both resting tp1 and in-flight tp2",
    )?;
    fifo.on_book(
        "SOLUSDT",
        30 * MS,
        30 * MS,
        &[[150 * E8, 10 * E8]],
        &[[150 * E8 + 10_000_000, 10 * E8]],
    );
    check(
        fifo.resting_for_symbol("SOLUSDT").is_empty(),
        "zero orphan TPs after RTT release",
    )?;

    // 2c: AblationRunner [t2, t2+4ms) in-flight TP race across liquidation -> new trade must not close <4ms via orphan
    let mut r2 = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&HOOK_BASE_UNI, &HOOK_HARDENED_UNI],
        &[CapitalTier::tier2000()],
    );
    let seq2 = parse_evs(vec![
        ev_spec(1, "SOLUSDT", 1_000_000, 10_000_000),
        ev_book(
            2 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            2 * SEC + 10 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            2 * SEC + 15 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 1_000_000,
            40 * E8,
        ),
        ev_book(
            2 * SEC + 25 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            2 * SEC + 30 * MS,
            "SOLUSDT",
            "Short",
            150 * E8,
            1_100_000_000,
        ),
        ev_book(
            2 * SEC + 40 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(2 * SEC + 50 * MS, "SOLUSDT", "Short", 150 * E8, 330_000_000),
        ev_book(
            2 * SEC + 51 * MS,
            "SOLUSDT",
            120 * E8,
            120 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            10 * SEC,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_book(
            10 * SEC + 10 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            10 * SEC + 12 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 1_000_000,
            40 * E8,
        ),
        ev_book(
            10 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8,
            150 * E8 + 1_000_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(
            10 * SEC + 25 * MS,
            "SOLUSDT",
            "Short",
            150 * E8,
            2_000_000_000,
        ),
        ev_trade(
            10 * SEC + 26 * MS,
            "SOLUSDT",
            "Long",
            150 * E8 + 10_000_000,
            5_000_000_000,
        ),
    ])?;
    let mut sub4ms_base = false;
    let mut sub4ms_hard = false;
    for ev in &seq2 {
        r2.process_event_with(ev, &mut |tr| {
            if tr.exit_reason == ExitReason::TakeProfitSv && tr.hold_secs < 0.004 {
                if tr.arm == ArmId::M4CycleV1 {
                    sub4ms_base = true;
                } else {
                    sub4ms_hard = true;
                }
            }
            Ok(())
        })?;
    }
    let sum2 = r2.finish(0)?;
    check(sum2.global_max_abs_drift_e8 == 0, "hook2c drift must be 0")?;
    check(
        sub4ms_base && !sub4ms_hard,
        "hook2 prevents orphaned TP sub-4ms close on subsequent trade",
    )?;
    Ok(())
}

fn run_hook3_min_entry_clip() -> TestResult {
    check(
        passes_min_entry_clip(3_000_000_000, 2_100_000_000, 0.0),
        "ratio 0 always passes",
    )?;
    check(
        !passes_min_entry_clip(200_000_000, 2_100_000_000, 0.50),
        "$2*5=$10 < $10.50 rejects",
    )?;
    check(
        passes_min_entry_clip(210_000_000, 2_100_000_000, 0.50),
        "$2.10*5=$10.50 passes",
    )?;
    check(
        !passes_min_entry_clip(410_000_000, 2_100_000_000, 1.0),
        "$4.10*5 < $21 rejects",
    )?;
    check(
        passes_min_entry_clip(420_000_000, 2_100_000_000, 1.0),
        "$4.20*5 >= $21 passes",
    )?;

    let mut r = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&HOOK_BASE_LONG, &HOOK_MIN_CLIP_50],
        &[CapitalTier::from_usd(64)],
    );
    for s in [
        ev_spec(1, "SOLUSDT", 100_000, 10_000_000),
        ev_spec(2, "SUIUSDT", 100_000, 100_000_000),
        ev_spec(3, "DOGEUSDT", 10_000, 100_000_000),
    ] {
        let spec: LiveEvent = serde_json::from_str(&s)?;
        r.process_event(&spec)?;
    }

    let mut t = SEC;
    for _ in 0..14 {
        let evs = parse_evs(vec![
            ev_book(t, "SOLUSDT", 10 * E8, 10 * E8 + 100_000, 10 * E8, 10 * E8),
            ev_book(
                t + 10 * MS,
                "SOLUSDT",
                10 * E8,
                10 * E8 + 100_000,
                10 * E8,
                10 * E8,
            ),
            ev_trade(t + 15 * MS, "SOLUSDT", "Long", 10 * E8 + 100_000, 30 * E8),
            ev_book(
                t + 20 * MS,
                "SOLUSDT",
                10 * E8,
                10 * E8 + 100_000,
                10 * E8,
                10 * E8,
            ),
            ev_trade(t + 25 * MS, "SOLUSDT", "Short", 10 * E8, 50 * E8),
            ev_book(
                t + 35 * MS,
                "SOLUSDT",
                8 * E8,
                8 * E8 + 100_000,
                10 * E8,
                10 * E8,
            ),
        ])?;
        for ev in &evs {
            r.process_event(ev)?;
        }
        t += 10 * SEC;
    }
    // 15th liquidation on SUIUSDT ($16, qty_step=1 -> 1.0 SUI = $16 -> $3.20 margin) -> wallet ~$1.90
    let evs15 = parse_evs(vec![
        ev_book(t, "SUIUSDT", 16 * E8, 16 * E8 + 100_000, 10 * E8, 10 * E8),
        ev_book(
            t + 10 * MS,
            "SUIUSDT",
            16 * E8,
            16 * E8 + 100_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(t + 15 * MS, "SUIUSDT", "Long", 16 * E8 + 100_000, 30 * E8),
        ev_book(
            t + 20 * MS,
            "SUIUSDT",
            16 * E8,
            16 * E8 + 100_000,
            10 * E8,
            10 * E8,
        ),
        ev_trade(t + 25 * MS, "SUIUSDT", "Short", 16 * E8, 50 * E8),
        ev_book(
            t + 35 * MS,
            "SUIUSDT",
            12 * E8,
            12 * E8 + 100_000,
            10 * E8,
            10 * E8,
        ),
    ])?;
    for ev in &evs15 {
        r.process_event(ev)?;
    }
    t += 10 * SEC;
    // Wallet ~$1.90 -> free*5 ~$9.50 >= $5 min_notional, < 0.50*$21=$10.50
    let evs16 = parse_evs(vec![
        ev_book(t, "DOGEUSDT", E8, E8 + 10_000, 10 * E8, 10 * E8),
        ev_book(t + 10 * MS, "DOGEUSDT", E8, E8 + 10_000, 10 * E8, 10 * E8),
        ev_trade(t + 15 * MS, "DOGEUSDT", "Long", E8 + 10_000, 30 * E8),
        ev_book(t + 20 * MS, "DOGEUSDT", E8, E8 + 10_000, 10 * E8, 10 * E8),
        ev_trade(t + 25 * MS, "DOGEUSDT", "Short", E8, 50 * E8),
    ])?;
    for ev in &evs16 {
        r.process_event(ev)?;
    }
    let summary = r.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "hook3 drift must be 0",
    )?;
    let base = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M1CycleV1)
        .ok_or("base")?;
    let gated = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M3Ref)
        .ok_or("gated")?;
    check(
        base.trades_closed == 16
            && gated.trades_closed == 15
            && gated.skipped_min_notional_count >= 1,
        &format!(
            "hook3 must block degraded entry under 50% clip: base={}, gated={}, skips={}",
            base.trades_closed, gated.trades_closed, gated.skipped_min_notional_count
        ),
    )?;
    Ok(())
}

#[test]
fn dormant_v13_hooks_unit_and_integration() -> TestResult {
    let expected_dirs = [
        "M1_Ref",
        "M1_CycleV1",
        "M1_CycleV2",
        "M1_FortressV3",
        "M3_Ref",
        "M3_CycleV1",
        "M3_CycleV2",
        "M4_Ref",
        "M4_CycleV1",
        "M4_CycleV2",
        "M4_FortressV3",
    ];
    for (pol, exp_dir) in active_arm_registry().iter().zip(expected_dirs) {
        let is_ref = matches!(pol.spec().id, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref);
        check(
            pol.funding_indexed_tp(),
            "funding_indexed_tp active on all V4 arms",
        )?;
        check(
            pol.cancel_resting_entry_on_close(),
            "cancel_resting_entry_on_close active on all V4 arms",
        )?;
        check(
            (pol.min_entry_clip_ratio() - 0.50).abs() < 1e-12,
            "min_entry_clip_ratio must be 0.50 on all V4 arms",
        )?;
        check(
            pol.uses_surgical_pruning_v13(),
            "L0/L1 surgical pruning active on all V4 arms",
        )?;
        check(
            pol.uses_treasury_option_a_plus() == is_ref
                && pol.uses_emergency_pruning_2a_2b() == is_ref
                && pol.cycle_flush_variant().is_none() == is_ref
                && pol.max_entry_sigma_60s_bps() == if is_ref { None } else { Some(120.0) },
            "Option A+ and L2A/L2B active only on V4.1 Ref arms; CycleFlush+VolCap(120) only on Cycle arms",
        )?;
        check(pol.vault_dir_name() == exp_dir, "vault_dir_name mismatch")?;
    }
    check(
        funding_tp_shift_e8(0, E8) == 0 && funding_tp_shift_e8(-10, E8) == 0,
        "shift non-pos",
    )?;
    check(
        funding_tp_shift_e8(10_000_000, 0) == 0 && funding_tp_shift_e8(1, 2 * E8) == 1,
        "shift ceil",
    )?;

    run_hook1_direction(true)?;
    run_hook1_direction(false)?;
    run_hook2_cancel_and_race()?;
    run_hook3_min_entry_clip()?;
    Ok(())
}
