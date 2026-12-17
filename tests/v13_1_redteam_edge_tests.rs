use std::error::Error;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::application::ablation_hooks::passes_min_entry_clip;
use vortex_alfa::application::ablation_pruning::PruneRule;
use vortex_alfa::application::ablation_runner::{AblationRunner, ClosedTradeRecord};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultLatestState, VaultSummaryAll, VaultTradeRecord,
};
use vortex_alfa::domain::arms::m1_anti_loss_sv::M1_POLICY;
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::m4_cycle_variants::M4_V1_POLICY;
use vortex_alfa::domain::arms::m4_m2_steroids_18::M4_POLICY;
use vortex_alfa::domain::arms::ArmPolicy;
use vortex_alfa::domain::signals::ablation_types::{ArmId, CapitalTier, ExitReason, LiveEvent};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type TestResult = Result<(), Box<dyn Error>>;
const E8_64: i64 = SCALE_E8 as i64;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const HOUR: i64 = 3_600 * SEC;
static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);
impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let id = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("{prefix}_{}_{id}", std::process::id()));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
        Ok(Self(dir))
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

fn ev_spec_mins(t: i64, sym: &str, tick: i64, step: i64, mins: u32) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        tick_size_e8: tick,
        qty_step_e8: step,
        min_order_qty_e8: step,
        min_notional_e8: 5 * E8_64,
        funding_interval_mins: mins,
    }
}

fn ev_spec(t: i64, sym: &str, tick: i64, step: i64) -> LiveEvent {
    ev_spec_mins(t, sym, tick, step, 480)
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
        bid_qty_e8: 100 * E8_64,
        ask_qty_e8: 100 * E8_64,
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
    rate: f64,
    mark_px: i64,
    next_ns: i64,
    is_settlement: bool,
) -> LiveEvent {
    LiveEvent::FundingTick {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        funding_rate: rate,
        next_funding_ns: next_ns,
        mark_price_e8: mark_px,
        index_price_e8: 0,
        is_settlement,
    }
}

fn seq_open_side(
    t0: i64,
    sym: &str,
    side: Side,
    px: i64,
    fill_qty: i64,
    cancel_entry: bool,
) -> (Vec<LiveEvent>, i64) {
    let bq0 = 2_000 * E8_64;
    let bq1 = 5_000 * E8_64;
    let tk = px / 10_000;
    let jump = px / 1000;
    let shift = px / 1000;
    let s = side.sign_i128() as i64;
    let (wb, wa) = if side == Side::Long {
        (bq1, E8_64)
    } else {
        (E8_64, bq1)
    };
    let (fill_aggr, fill_px) = if side == Side::Long {
        (Side::Short, px)
    } else {
        (Side::Long, px + tk)
    };
    let mut seq = vec![
        ev_obbo(t0, sym, px, px + tk),
        ev_book(t0, sym, px, px + tk, bq0, bq0),
        ev_book(t0 + SEC, sym, px + s * jump, px + s * jump + tk, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tk, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tk),
        ev_obbo(
            t0 + 5 * SEC + 5 * MS,
            sym,
            px + s * shift,
            px + s * shift + tk,
        ),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            side,
            px + s * shift + if side == Side::Long { tk } else { 0 },
            500 * E8_64,
        ),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + tk, wb, wa),
        ev_book(t0 + 5 * SEC + 80 * MS, sym, px, px + tk, wb, wa),
        ev_trade(
            t0 + 5 * SEC + 90 * MS,
            sym,
            fill_aggr,
            fill_px,
            bq1 + fill_qty,
        ),
    ];
    if cancel_entry {
        seq.push(ev_obbo(
            t0 + 5 * SEC + 100 * MS,
            sym,
            px - s * shift,
            px - s * shift + tk,
        ));
        seq.push(ev_book(t0 + 5 * SEC + 110 * MS, sym, px, px + tk, wb, wa));
        seq.push(ev_obbo(t0 + 5 * SEC + 170 * MS, sym, px, px + tk));
        seq.push(ev_book(t0 + 5 * SEC + 170 * MS, sym, px, px + tk, wb, wa));
    } else {
        seq.push(ev_book(t0 + 5 * SEC + 150 * MS, sym, px, px + tk, wb, wa));
    }
    (seq, t0 + 5 * SEC + 170 * MS)
}

fn seq_long_tp_win(t0: i64, sym: &str, px: i64, fill_qty: i64) -> (Vec<LiveEvent>, i64) {
    let (mut seq, mut t) = seq_open_side(t0, sym, Side::Long, px, fill_qty, false);
    t += 2 * SEC;
    let tp = px + (px * 18) / 10_000;
    let tk = px / 10_000;
    seq.push(ev_obbo(t, sym, tp, tp + tk));
    seq.push(ev_book(t, sym, tp, tp + tk, 5_000 * E8_64, 5_000 * E8_64));
    seq.push(ev_trade(
        t + 10 * MS,
        sym,
        Side::Long,
        tp + tk,
        10_000 * E8_64,
    ));
    t += 5 * SEC;
    seq.push(ev_book(t, sym, px, px + tk, 2_000 * E8_64, 2_000 * E8_64));
    (seq, t + 10 * SEC)
}

fn feed(run: &mut AblationRunner, seq: &[LiveEvent]) -> TestResult {
    for ev in seq {
        run.process_event(ev)?;
    }
    Ok(())
}

fn read_vault_trades(dir: &Path, vdir: &str) -> Result<Vec<VaultTradeRecord>, Box<dyn Error>> {
    let raw = fs::read_to_string(dir.join(vdir).join("trades.jsonl"))?;
    let mut out = Vec::new();
    for ln in raw.lines().filter(|l| !l.trim().is_empty()) {
        out.push(serde_json::from_str(ln)?);
    }
    Ok(out)
}

fn read_vault_events(dir: &Path, vdir: &str) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    let raw = fs::read_to_string(dir.join(vdir).join("events.jsonl"))?;
    let mut out = Vec::new();
    for ln in raw.lines().filter(|l| !l.trim().is_empty()) {
        out.push(serde_json::from_str(ln)?);
    }
    Ok(out)
}

fn read_arm_summary(dir: &Path, vdir: &str) -> Result<VaultArmSummary, Box<dyn Error>> {
    Ok(serde_json::from_str(&fs::read_to_string(
        dir.join(vdir).join("summary.json"),
    )?)?)
}

fn is_emg_prune(e: &serde_json::Value) -> bool {
    e["event_type"] == "prune_action" && e["action"] == "emergency_taker_close"
}

fn is_chr_prune(e: &serde_json::Value) -> bool {
    e["event_type"] == "prune_action" && e["action"] == "chronic_taker_close"
}

#[test]
fn redteam_1_flash_gap_liquidation_precedence_zero_disguise() -> TestResult {
    // Part A: Single flash-gap BookL2 from dist_liq=+12.045% straight to -2.05% across M1/M3/M4 (Tier64, Tier200).
    let dir_a = TempDirGuard::new("va3_rt1a")?;
    let tiers_a = [CapitalTier::from_usd(64), CapitalTier::from_usd(200)];
    let mut run_a = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M1_POLICY, &M3_POLICY, &M4_POLICY],
        &tiers_a,
    );
    run_a.enable_vaults(&dir_a.0)?;
    run_a.process_event(&ev_spec(1, "DOGEUSDT", 10_000, 10_000))?;

    let (open_seq, mut t) = seq_open_side(SEC, "DOGEUSDT", Side::Long, E8_64, 1_000 * E8_64, false);
    feed(&mut run_a, &open_seq)?;

    t += 10 * SEC;
    let mut early_closes = 0usize;
    run_a.process_event_with(
        &ev_book(
            t,
            "DOGEUSDT",
            92_600_000,
            92_610_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut |_| {
            early_closes += 1;
            Ok(())
        },
    )?;
    check(early_closes == 0, "RT1A: dist_liq=+12.045% must not close")?;

    // Single instantaneous jump to -2,149.5 bps (dist_liq = -2.05%)
    let mut flash_reasons = Vec::new();
    run_a.process_event_with(
        &ev_book(
            t + 10 * MS,
            "DOGEUSDT",
            78_500_000,
            78_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut |tr: &ClosedTradeRecord| {
            flash_reasons.push(tr.exit_reason);
            Ok(())
        },
    )?;
    run_a.process_event(&ev_book(
        t + 20 * MS,
        "DOGEUSDT",
        78_500_000,
        78_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    check(
        flash_reasons.len() == 6
            && flash_reasons
                .iter()
                .all(|&r| r == ExitReason::IsolatedLiquidation),
        &format!("RT1A: expected 6 immediate IsolatedLiquidation closes, got {flash_reasons:?}"),
    )?;

    let sum_a = run_a.finish(0)?;
    check(sum_a.global_max_abs_drift_e8 == 0, "RT1A: drift must be 0")?;
    for vdir in ["M1_Ref", "M3_Ref", "M4_Ref"] {
        let trs = read_vault_trades(&dir_a.0, vdir)?;
        let evs = read_vault_events(&dir_a.0, vdir)?;
        let arm = read_arm_summary(&dir_a.0, vdir)?;
        let prune_emg = evs.iter().filter(|e| is_emg_prune(e)).count();
        let any_prune = evs
            .iter()
            .filter(|e| e["event_type"] == "prune_action")
            .count();
        let liq_evs = evs
            .iter()
            .filter(|e| e["event_type"] == "liquidation")
            .count();
        check(
            trs.len() == 2
                && trs.iter().all(|tr| {
                    tr.exit_reason == ExitReason::IsolatedLiquidation
                        && tr.prune_rule == PruneRule::None.as_str()
                        && tr.fill_ratio >= 0.99
                })
                && prune_emg == 0
                && any_prune == 0
                && liq_evs == 2,
            &format!("{vdir}: RT1A disguise or missing liquidation: trs={trs:?} prune={any_prune} liq={liq_evs}"),
        )?;
        for (sn, tt) in arm.tiers.iter().zip(arm.treasury_tiers.iter()) {
            check(
                sn.liquidations_count == 1
                    && tt.prunes_emergency == 0
                    && tt.vault_locked_e8 == 0
                    && sn.wallet_e8 + tt.vault_locked_e8 - sn.tier.initial_wallet_e8()
                        == sn.realized_net_e8,
                &format!("{vdir}/{}: RT1A summary invariant failed", sn.tier),
            )?;
        }
    }

    // Part B: Mark-price FundingTick flash-gap with vault_locked_e8 > 0 intact & SF == 0 on M3 Tier64.
    let dir_b = TempDirGuard::new("va3_rt1b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::from_usd(64)],
    );
    run_b.enable_vaults(&dir_b.0)?;
    run_b.process_event(&ev_spec(1, "SOLUSDT", 10_000, 10_000))?;
    run_b.process_event(&ev_spec(2, "UNIUSDT", 10_000, 10_000))?;

    let mut tb = SEC;
    for _ in 0..140 {
        let (sq, nt) = seq_long_tp_win(tb, "SOLUSDT", E8_64, 50 * E8_64);
        feed(&mut run_b, &sq)?;
        tb = nt;
    }
    let (osq, mut tb) = seq_open_side(tb, "SOLUSDT", Side::Long, E8_64, 50 * E8_64, false);
    feed(&mut run_b, &osq)?;
    tb += 30 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "SOLUSDT",
        88_000_000,
        88_010_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_book(
        tb + 5 * MS,
        "SOLUSDT",
        88_000_000,
        88_010_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    tb += 5 * SEC;
    let (usq, mut tb) = seq_open_side(tb, "UNIUSDT", Side::Long, E8_64, 50 * E8_64, false);
    feed(&mut run_b, &usq)?;
    tb += 10 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "UNIUSDT",
        92_600_000,
        92_610_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    let mut uni_close = Vec::new();
    run_b.process_event_with(
        &ev_funding(tb + 10 * MS, "UNIUSDT", 0.0, 78_500_000, tb + HOUR, false),
        &mut |tr| {
            uni_close.push((tr.symbol.clone(), tr.exit_reason));
            Ok(())
        },
    )?;
    run_b.process_event(&ev_book(
        tb + 20 * MS,
        "UNIUSDT",
        78_500_000,
        78_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    let sum_b = run_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "RT1B: drift must be 0")?;
    let evs_b = read_vault_events(&dir_b.0, "M3_Ref")?;
    let trs_b = read_vault_trades(&dir_b.0, "M3_Ref")?;
    let arm_b = read_arm_summary(&dir_b.0, "M3_Ref")?;
    let locked_swept = evs_b
        .iter()
        .filter(|e| e["event_type"] == "vault_sweep")
        .filter_map(|e| e["vault_locked_after_e8"].as_i64().map(i128::from))
        .max()
        .unwrap_or(0);
    let uni_emg_prune = evs_b
        .iter()
        .filter(|e| is_emg_prune(e) && e["symbol"] == "UNIUSDT")
        .count();
    let uni_tr = trs_b
        .iter()
        .rfind(|tr| tr.symbol == "UNIUSDT")
        .ok_or("missing UNI trade")?;
    check(
        uni_close == vec![("UNIUSDT".to_string(), ExitReason::IsolatedLiquidation)]
            && uni_tr.exit_reason == ExitReason::IsolatedLiquidation
            && uni_emg_prune == 0
            && arm_b.tiers[0].liquidations_count == 1
            && locked_swept > 0
            && arm_b.treasury_tiers[0].vault_locked_e8 == locked_swept,
        "RT1B: FundingTick mark flash-gap must liquidate cleanly and leave vault_locked_e8 intact",
    )?;
    Ok(())
}

#[test]
fn redteam_2_dual_clock_rtt_reentry_and_tp_collision() -> TestResult {
    // Sub-case A: Breakeven-Decay (>8h, MAE > 150 bps) amends TP, then 4ms RTT burst + full TP cross in flight at +2.5ms.
    let dir_a = TempDirGuard::new("va3_rt2a")?;
    let mut run_a = AblationRunner::with_policies_and_tiers(
        4.0,
        5,
        vec![&M3_POLICY],
        &[CapitalTier::from_usd(200)],
    );
    run_a.enable_vaults(&dir_a.0)?;
    run_a.process_event(&ev_spec(1, "SOLUSDT", 10_000, 10_000))?;

    let (sq_a, mut ta) = seq_open_side(SEC, "SOLUSDT", Side::Long, E8_64, 200 * E8_64, false);
    feed(&mut run_a, &sq_a)?;
    ta += 8 * HOUR + 10 * 60 * SEC;
    run_a.process_event(&ev_book(
        ta,
        "SOLUSDT",
        98_400_000,
        98_410_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    ta += 10 * MS;
    run_a.process_event(&ev_book(
        ta,
        "SOLUSDT",
        98_400_000,
        98_410_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    let t0 = ta + 10 * SEC;
    for (dt_ns, bid) in [
        (0_i64, 90_050_000_i64),
        (500_000, 90_050_000),
        (1_000_000, 90_040_000),
        (2_000_000, 90_030_000),
    ] {
        run_a.process_event(&ev_book(
            t0 + dt_ns,
            "SOLUSDT",
            bid,
            bid + 10_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ))?;
    }
    // t0 + 2.5 ms: attempt to cross the resting Breakeven-Decay TP while Cancel + TakerClose are in flight
    run_a.process_event(&ev_book(
        t0 + 2_500_000,
        "SOLUSDT",
        100_050_000,
        100_060_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_a.process_event(&ev_trade(
        t0 + 2_500_000,
        "SOLUSDT",
        Side::Long,
        100_060_000,
        10_000 * E8_64,
    ))?;
    // t0 + 3.0 ms: still inside 4.0 ms RTT
    run_a.process_event(&ev_book(
        t0 + 3_000_000,
        "SOLUSDT",
        90_020_000,
        90_030_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    let pulse_a = run_a
        .process_event(&ev_book(
            t0 + 10 * SEC,
            "SOLUSDT",
            90_020_000,
            90_030_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ))?
        .ok_or("RT2A: expected pulse at t0 + 10s")?;
    check(
        pulse_a.open_positions.is_empty()
            && pulse_a.snapshots[0].active_slots == 0
            && pulse_a.snapshots[0].resting_entries == 0
            && pulse_a.snapshots[0].zombies_open == 0
            && pulse_a.snapshots[0].trades_closed == 1,
        &format!(
            "RT2A: expected 0 open positions / 1 trade at t0+10s, got {:?}",
            pulse_a.snapshots[0]
        ),
    )?;
    // Sweep both sides with aggressive trades to prove 0 hanging orders in FIFO
    run_a.process_event(&ev_trade(
        t0 + 10 * SEC + 100 * MS,
        "SOLUSDT",
        Side::Long,
        110_000_000,
        50_000 * E8_64,
    ))?;
    run_a.process_event(&ev_trade(
        t0 + 10 * SEC + 110 * MS,
        "SOLUSDT",
        Side::Short,
        80_000_000,
        50_000 * E8_64,
    ))?;
    let sum_a = run_a.finish(0)?;
    let trs_a = read_vault_trades(&dir_a.0, "M3_Ref")?;
    let evs_a = read_vault_events(&dir_a.0, "M3_Ref")?;
    let st_a: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(dir_a.0.join("latest_state.json"))?)?;
    check(
        sum_a.global_max_abs_drift_e8 == 0
            && trs_a.len() == 1
            && evs_a.iter().filter(|e| is_emg_prune(e)).count() == 1
            && evs_a.iter().filter(|e| e["event_type"] == "prune_action" && e["action"] == "requote_breakeven_tp").count() == 1
            && st_a.open_positions.is_empty(),
        "RT2A: expected 1 emergency_taker_close, 1 BE requote, 1 closed trade, 0 ghost positions, 0 drift",
    )?;

    // Sub-case B: Normal resting TP (< 8h), 4ms RTT burst + partial TP cross at +2.5ms -> TakerClose finishes cleanly.
    let dir_b = TempDirGuard::new("va3_rt2b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(
        4.0,
        5,
        vec![&M3_POLICY],
        &[CapitalTier::from_usd(200)],
    );
    run_b.enable_vaults(&dir_b.0)?;
    run_b.process_event(&ev_spec(1, "SOLUSDT", 10_000, 10_000))?;

    let (sq_b, mut tb) = seq_open_side(SEC, "SOLUSDT", Side::Long, E8_64, 200 * E8_64, false);
    feed(&mut run_b, &sq_b)?;
    tb += 30 * SEC;
    for (dt_ns, bid) in [
        (0_i64, 90_050_000_i64),
        (500_000, 90_050_000),
        (1_000_000, 90_040_000),
        (2_000_000, 90_030_000),
    ] {
        run_b.process_event(&ev_book(
            tb + dt_ns,
            "SOLUSDT",
            bid,
            bid + 10_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ))?;
    }
    run_b.process_event(&ev_book(
        tb + 2_500_000,
        "SOLUSDT",
        100_200_000,
        100_210_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_trade(
        tb + 2_500_000,
        "SOLUSDT",
        Side::Long,
        100_210_000,
        25 * E8_64,
    ))?;
    run_b.process_event(&ev_book(
        tb + 3_000_000,
        "SOLUSDT",
        90_020_000,
        90_030_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    let pulse_b = run_b
        .process_event(&ev_book(
            tb + 10 * SEC,
            "SOLUSDT",
            90_020_000,
            90_030_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ))?
        .ok_or("RT2B: expected pulse at t0 + 10s")?;
    check(
        pulse_b.open_positions.is_empty()
            && pulse_b.snapshots[0].active_slots == 0
            && pulse_b.snapshots[0].resting_entries == 0
            && pulse_b.snapshots[0].trades_closed == 1,
        "RT2B: expected 0 open positions and 1 closed trade at t0 + 10s",
    )?;
    run_b.process_event(&ev_trade(
        tb + 10 * SEC + 100 * MS,
        "SOLUSDT",
        Side::Long,
        110_000_000,
        50_000 * E8_64,
    ))?;
    run_b.process_event(&ev_trade(
        tb + 10 * SEC + 110 * MS,
        "SOLUSDT",
        Side::Short,
        80_000_000,
        50_000 * E8_64,
    ))?;
    let sum_b = run_b.finish(0)?;
    let trs_b = read_vault_trades(&dir_b.0, "M3_Ref")?;
    let evs_b = read_vault_events(&dir_b.0, "M3_Ref")?;
    check(
        sum_b.global_max_abs_drift_e8 == 0
            && trs_b.len() == 1
            && trs_b[0].exit_reason == ExitReason::PruneEmergency
            && evs_b.iter().filter(|e| is_emg_prune(e)).count() == 1,
        "RT2B: partial TP collision in RTT must still yield exactly 1 PruneEmergency close & 0 drift",
    )?;
    Ok(())
}

#[test]
fn redteam_3_bidirectional_30m_cooldown_short_to_long_and_tier_isolation() -> TestResult {
    let dir = TempDirGuard::new("va3_rt3")?;
    let tiers = [CapitalTier::from_usd(200), CapitalTier::tier2000()];
    let mut run = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M1_POLICY, &M1_V1_POLICY, &M4_V1_POLICY],
        &tiers,
    );
    run.enable_vaults(&dir.0)?;
    run.process_event(&ev_spec(1, "DOGEUSDT", 10_000, 10_000))?;

    // Open Short on DOGEUSDT (66 units): 100% fill in Tier200, 10% stub in Tier2000.
    let (osq, mut t) = seq_open_side(SEC, "DOGEUSDT", Side::Short, E8_64, 66 * E8_64, true);
    feed(&mut run, &osq)?;
    t += 31 * 60 * SEC;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    t += 65 * SEC;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    t += 10 * MS;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    // M1 Tier2000 stub is now closed via PruneAntiStub (flat, 0 emergency cooldown); M1 Tier200 stays open!

    // Rally UP to +960 bps (dist_liq = 9.856% for Short) -> PruneEmergency ONLY in M1 Tier200 at t_emg
    let t_emg = t + 10 * SEC;
    let post_px = 109_600_000_i64;
    let tk = post_px / 10_000;
    let shift = post_px / 1000;
    let jump = post_px / 500;
    run.process_event(&ev_book(
        t_emg,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run.process_event(&ev_obbo(t_emg, "DOGEUSDT", post_px, post_px + tk))?;
    run.process_event(&ev_book(
        t_emg + 5 * MS,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    // t_emg + 4s: valid LONG signal -> vetoed in M1 Tier200, ENTERS in M1 Tier2000!
    run.process_event(&ev_book(
        t_emg + SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        2_000 * E8_64,
        2_000 * E8_64,
    ))?;
    run.process_event(&ev_obbo(
        t_emg + 4 * SEC - 15 * MS,
        "DOGEUSDT",
        post_px + shift,
        post_px + shift + tk,
    ))?;
    run.process_event(&ev_otrade(
        t_emg + 4 * SEC - 10 * MS,
        "DOGEUSDT",
        Side::Long,
        post_px + shift + tk,
        500 * E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 4 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 4 * SEC + 10 * MS,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        E8_64,
    ))?;
    run.process_event(&ev_trade(
        t_emg + 4 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Short,
        post_px,
        6_000 * E8_64,
    ))?;
    let tp_px = post_px + (post_px * 18) / 10_000;
    run.process_event(&ev_obbo(t_emg + 6 * SEC, "DOGEUSDT", tp_px, tp_px + tk))?;
    run.process_event(&ev_book(
        t_emg + 6 * SEC,
        "DOGEUSDT",
        tp_px,
        tp_px + tk,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run.process_event(&ev_trade(
        t_emg + 6 * SEC + 10 * MS,
        "DOGEUSDT",
        Side::Long,
        tp_px + tk,
        10_000 * E8_64,
    ))?;

    // Warmup sigma & reset b_hat cleanly, test Long signal at t_emg + 1_799s (vetoed) and t_emg + 1_800s (allowed).
    run.process_event(&ev_obbo(
        t_emg + 1_794 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_794 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        2_000 * E8_64,
        2_000 * E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_795 * SEC,
        "DOGEUSDT",
        post_px + jump,
        post_px + jump + tk,
        2_000 * E8_64,
        2_000 * E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_796 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        2_000 * E8_64,
        2_000 * E8_64,
    ))?;
    run.process_event(&ev_obbo(
        t_emg + 1_799 * SEC - 15 * MS,
        "DOGEUSDT",
        post_px + shift,
        post_px + shift + tk,
    ))?;
    run.process_event(&ev_otrade(
        t_emg + 1_799 * SEC - 10 * MS,
        "DOGEUSDT",
        Side::Long,
        post_px + shift + tk,
        500 * E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_799 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_799 * SEC + 10 * MS,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        5_000 * E8_64,
        E8_64,
    ))?;

    // At exact t_emg + 1_800s: new Long signal on positive OFI delta (tfi_5s == 0.0) re-enables M1 Tier200
    run.process_event(&ev_book(
        t_emg + 1_800 * SEC,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        6_000 * E8_64,
        E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 1_800 * SEC + 10 * MS,
        "DOGEUSDT",
        post_px,
        post_px + tk,
        6_000 * E8_64,
        E8_64,
    ))?;
    run.process_event(&ev_trade(
        t_emg + 1_800 * SEC + 20 * MS,
        "DOGEUSDT",
        Side::Short,
        post_px,
        7_000 * E8_64,
    ))?;
    run.process_event(&ev_obbo(t_emg + 1_805 * SEC, "DOGEUSDT", tp_px, tp_px + tk))?;
    run.process_event(&ev_book(
        t_emg + 1_805 * SEC,
        "DOGEUSDT",
        tp_px,
        tp_px + tk,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run.process_event(&ev_trade(
        t_emg + 1_805 * SEC + 10 * MS,
        "DOGEUSDT",
        Side::Long,
        tp_px + tk,
        10_000 * E8_64,
    ))?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "RT3: drift must be 0")?;
    let m1_trs = read_vault_trades(&dir.0, "M1_Ref")?;
    let m1_sum = read_arm_summary(&dir.0, "M1_Ref")?;
    let t200: Vec<_> = m1_trs
        .iter()
        .filter(|x| x.tier == CapitalTier::from_usd(200))
        .collect();
    let c2000: Vec<_> = m1_trs
        .iter()
        .filter(|x| x.tier == CapitalTier::tier2000())
        .collect();
    check(
        t200.len() == 2
            && t200[0].side == Side::Short
            && t200[0].exit_reason == ExitReason::PruneEmergency
            && t200[1].side == Side::Long
            && t200[1].exit_reason == ExitReason::TakeProfitSv
            && t200[1].signal_ts_ns == t_emg + 1_800 * SEC
            && t200[1].first_fill_ts_ns >= t_emg + 1_800 * SEC
            && m1_sum.tiers[0].veto_breakdown.slot_cap >= 2,
        &format!("RT3: M1 Tier200 expected Short PruneEmergency + Long TP >=1800s, got {t200:?}"),
    )?;
    check(
        !c2000
            .iter()
            .any(|x| x.exit_reason == ExitReason::PruneEmergency)
            && c2000.iter().any(|x| {
                x.side == Side::Long
                    && x.exit_reason == ExitReason::TakeProfitSv
                    && x.signal_ts_ns == t_emg + 4 * SEC
                    && x.first_fill_ts_ns < t_emg + 10 * SEC
            })
            && m1_sum.tiers[1].veto_breakdown.slot_cap == 0,
        &format!(
            "RT3: M1 Tier2000 must accept Long at t_emg+4s without tier leakage, got {c2000:?}"
        ),
    )?;
    for vdir in ["M1_CycleV1", "M4_CycleV1"] {
        let trs = read_vault_trades(&dir.0, vdir)?;
        let evs = read_vault_events(&dir.0, vdir)?;
        let asum = read_arm_summary(&dir.0, vdir)?;
        check(
            !trs.iter()
                .any(|x| x.exit_reason == ExitReason::PruneEmergency)
                && evs.iter().all(|e| !is_emg_prune(e))
                && asum.tiers.iter().all(|s| s.veto_breakdown.slot_cap == 0),
            &format!("RT3: {vdir} must remain untouched by L2A/L2B emergency pruning"),
        )?;
    }
    Ok(())
}

#[test]
fn redteam_4_hourly_funding_settlement_and_level2ab_reconciliation() -> TestResult {
    let tiers = [CapitalTier::from_usd(64), CapitalTier::from_usd(500)];
    let policies: Vec<&'static dyn ArmPolicy> = vec![&M1_POLICY, &M3_POLICY];

    // Branch A: 4 hourly settlements paying -0.80%/h (+0.0080 on Long) -> closed via Level 2A emergency_taker_close.
    let dir_a = TempDirGuard::new("va3_rt4a")?;
    let mut run_a = AblationRunner::with_policies_and_tiers(4.0, 0, policies.clone(), &tiers);
    run_a.enable_vaults(&dir_a.0)?;
    run_a.process_event(&ev_spec_mins(1, "DOGEUSDT", 10_000, 10_000, 60))?;
    let (osq, mut ta) = seq_open_side(SEC, "DOGEUSDT", Side::Long, E8_64, 1_000 * E8_64, false);
    feed(&mut run_a, &osq)?;
    for _ in 0..4 {
        ta += HOUR;
        run_a.process_event(&ev_funding(ta, "DOGEUSDT", 0.0080, E8_64, ta + HOUR, true))?;
    }
    ta += 10 * SEC;
    run_a.process_event(&ev_book(
        ta,
        "DOGEUSDT",
        90_500_000,
        90_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_a.process_event(&ev_book(
        ta + 5 * MS,
        "DOGEUSDT",
        90_500_000,
        90_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    let sum_a = run_a.finish(0)?;
    check(sum_a.global_max_abs_drift_e8 == 0, "RT4A: drift must be 0")?;

    for vdir in ["M1_Ref", "M3_Ref"] {
        let trs = read_vault_trades(&dir_a.0, vdir)?;
        let evs = read_vault_events(&dir_a.0, vdir)?;
        let arm = read_arm_summary(&dir_a.0, vdir)?;
        for (sn, tt) in arm.tiers.iter().zip(arm.treasury_tiers.iter()) {
            let tr = trs
                .iter()
                .find(|x| x.tier == sn.tier)
                .ok_or("RT4A missing trade")?;
            let f_evs: Vec<_> = evs
                .iter()
                .filter(|e| {
                    e["event_type"] == "funding_settlement"
                        && e["tier"] == sn.tier.label()
                        && e["symbol"] == "DOGEUSDT"
                })
                .collect();
            let f_sum: i128 = f_evs
                .iter()
                .filter_map(|e| e["funding_cost_e8"].as_i64().map(i128::from))
                .sum();
            let emg_n = evs
                .iter()
                .filter(|e| is_emg_prune(e) && e["tier"] == sn.tier.label())
                .count();
            check(
                sn.wallet_e8 + tt.vault_locked_e8 - sn.tier.initial_wallet_e8()
                    == sn.realized_net_e8
                    && f_evs.len() == 4
                    && tr.funding_cuts_count == 4
                    && f_sum > 0
                    && f_sum == tr.funding_e8
                    && f_sum == sn.funding_e8
                    && tr.net_e8 == tr.gross_e8 - tr.fee_in_e8 - tr.fee_out_e8 - tr.funding_e8
                    && tr.net_e8 == sn.realized_net_e8
                    && tr.exit_reason == ExitReason::PruneEmergency
                    && emg_n == 1,
                &format!(
                    "RT4A {vdir}/{}: funding or E8 reconciliation mismatch",
                    sn.tier
                ),
            )?;
        }
    }

    // Branch B: 4 hourly settlements receiving +0.80%/h (-0.0080 on Long) -> closed via Level 2B chronic_taker_close.
    let dir_b = TempDirGuard::new("va3_rt4b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(4.0, 0, policies, &tiers);
    run_b.enable_vaults(&dir_b.0)?;
    run_b.process_event(&ev_spec_mins(1, "UNIUSDT", 10_000, 10_000, 60))?;
    run_b.process_event(&ev_spec_mins(2, "DOGEUSDT", 10_000, 10_000, 60))?;
    let mut tb = SEC;
    for _ in 0..60 {
        let (sq, nt) = seq_long_tp_win(tb, "UNIUSDT", E8_64, 1_000 * E8_64);
        feed(&mut run_b, &sq)?;
        tb = nt;
    }
    let (osq, mut tb) = seq_open_side(tb, "DOGEUSDT", Side::Long, E8_64, 1_000 * E8_64, false);
    feed(&mut run_b, &osq)?;
    for _ in 0..4 {
        tb += HOUR;
        run_b.process_event(&ev_funding(tb, "DOGEUSDT", -0.0080, E8_64, tb + HOUR, true))?;
    }
    tb += 21 * HOUR;
    run_b.process_event(&ev_book(
        tb,
        "DOGEUSDT",
        93_500_000,
        93_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_book(
        tb + 5 * MS,
        "DOGEUSDT",
        93_500_000,
        93_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    let sum_b = run_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "RT4B: drift must be 0")?;

    for vdir in ["M1_Ref", "M3_Ref"] {
        let trs = read_vault_trades(&dir_b.0, vdir)?;
        let evs = read_vault_events(&dir_b.0, vdir)?;
        let arm = read_arm_summary(&dir_b.0, vdir)?;
        for (sn, tt) in arm.tiers.iter().zip(arm.treasury_tiers.iter()) {
            let t_tier: Vec<_> = trs.iter().filter(|x| x.tier == sn.tier).collect();
            let doge = t_tier
                .iter()
                .find(|x| x.symbol == "DOGEUSDT")
                .ok_or("RT4B missing DOGE")?;
            let net_sum: i128 = t_tier.iter().map(|x| x.net_e8).sum();
            let f_evs: Vec<_> = evs
                .iter()
                .filter(|e| {
                    e["event_type"] == "funding_settlement"
                        && e["tier"] == sn.tier.label()
                        && e["symbol"] == "DOGEUSDT"
                })
                .collect();
            let f_sum: i128 = f_evs
                .iter()
                .filter_map(|e| e["funding_cost_e8"].as_i64().map(i128::from))
                .sum();
            let chr_n = evs
                .iter()
                .filter(|e| is_chr_prune(e) && e["tier"] == sn.tier.label())
                .count();
            check(
                sn.wallet_e8 + tt.vault_locked_e8 - sn.tier.initial_wallet_e8()
                    == sn.realized_net_e8
                    && f_evs.len() == 4
                    && doge.funding_cuts_count == 4
                    && f_sum < 0
                    && f_sum == doge.funding_e8
                    && f_sum == sn.funding_e8
                    && doge.net_e8
                        == doge.gross_e8 - doge.fee_in_e8 - doge.fee_out_e8 - doge.funding_e8
                    && net_sum == sn.realized_net_e8
                    && doge.exit_reason == ExitReason::PruneEmergency
                    && doge.hold_ns >= 24 * HOUR
                    && doge.mae_bps >= 600.0
                    && chr_n == 1,
                &format!(
                    "RT4B {vdir}/{}: funding or chronic reconciliation mismatch",
                    sn.tier
                ),
            )?;
        }
    }
    Ok(())
}

fn build_redteam_5_tape() -> Vec<LiveEvent> {
    let mut evs = Vec::new();
    let syms_std = [
        "SOLUSDT", "AVAXUSDT", "LINKUSDT", "SUIUSDT", "NEARUSDT", "ADAUSDT", "XRPUSDT", "DOTUSDT",
    ];
    let syms_hi = ["ZETAUSDT", "IOTXUSDT"];
    for (i, s) in syms_std.iter().chain(syms_hi.iter()).enumerate() {
        evs.push(ev_spec(i as i64 + 1, s, 10_000, 10_000));
    }
    let mut t = SEC;
    for _ in 0..160 {
        let (sq, nt) = seq_long_tp_win(t, "SOLUSDT", E8_64, 1_000 * E8_64);
        evs.extend(sq);
        t = nt;
    }
    for _ in 0..80 {
        let (sq, nt) = seq_long_tp_win(t, "ZETAUSDT", E8_64, 1_000 * E8_64);
        evs.extend(sq);
        t = nt;
    }
    let (isq, nt) = seq_open_side(t, "IOTXUSDT", Side::Long, E8_64, 1_000 * E8_64, false);
    evs.extend(isq);
    t = nt;
    for sym in &syms_std[..6] {
        let (sq, nt) = seq_open_side(t, sym, Side::Long, E8_64, 1_000 * E8_64, false);
        evs.extend(sq);
        t = nt + 30 * SEC;
        evs.push(ev_book(
            t,
            sym,
            87_500_000,
            87_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ));
        evs.push(ev_book(
            t + 5 * MS,
            sym,
            87_500_000,
            87_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ));
        t += 10 * SEC;
    }
    for sym in ["XRPUSDT", "DOTUSDT"] {
        let (sq, nt) = seq_long_tp_win(t, sym, E8_64, 1_000 * E8_64);
        evs.extend(sq);
        t = nt;
    }
    t += 25 * HOUR;
    evs.push(ev_book(
        t,
        "IOTXUSDT",
        93_500_000,
        93_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ));
    evs.push(ev_book(
        t + 5 * MS,
        "IOTXUSDT",
        93_500_000,
        93_510_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ));
    t += 65 * SEC;
    evs.push(ev_book(
        t,
        "SOLUSDT",
        E8_64,
        E8_64 + 10_000,
        2_000 * E8_64,
        2_000 * E8_64,
    ));
    evs
}

fn check_no_legacy_tier_labels(raw: &str, label: &str) -> TestResult {
    check(
        !raw.contains("\"Micro64\"") && !raw.contains("\"Control2000\""),
        &format!("RT5: forbidden legacy tier label in {label}"),
    )
}

fn verify_v4_observatory_store(vault_dir: &Path) -> TestResult {
    let sum_raw = fs::read_to_string(vault_dir.join("summary_all.json"))?;
    let latest_raw = fs::read_to_string(vault_dir.join("latest_state.json"))?;
    check_no_legacy_tier_labels(&sum_raw, "summary_all.json")?;
    check_no_legacy_tier_labels(&latest_raw, "latest_state.json")?;

    let sum_all: VaultSummaryAll = serde_json::from_str(&sum_raw)?;
    let latest: VaultLatestState = serde_json::from_str(&latest_raw)?;
    let s = &sum_all.summary;
    let diff_count: usize = [
        &s.m1_v1_minus_m1_ref,
        &s.m1_v2_minus_m1_ref,
        &s.m1_fortress_v3_minus_m1_ref,
        &s.m1_fortress_v3_minus_m1_v1,
        &s.m3_v1_minus_m3_ref,
        &s.m3_v2_minus_m3_ref,
        &s.m4_v1_minus_m4_ref,
        &s.m4_v2_minus_m4_ref,
        &s.m4_fortress_v3_minus_m4_ref,
        &s.m4_fortress_v3_minus_m4_v1,
        &s.m1_ref_minus_m3_ref,
        &s.m4_ref_minus_m3_ref,
    ]
    .iter()
    .map(|v| v.len())
    .sum();
    check(
        s.m_cum_ref == 329
            && sum_all.arm_vaults.len() == 11
            && s.portfolios.len() == 55
            && latest.snapshots.len() == 55
            && sum_all.global_max_abs_drift_e8 == 0
            && latest.global_max_abs_drift_e8 == 0
            && diff_count == 60,
        &format!(
            "RT5 vault summary check failed: m_cum_ref={} vaults={} portfolios={} latest={} diffs={}",
            s.m_cum_ref,
            sum_all.arm_vaults.len(),
            s.portfolios.len(),
            latest.snapshots.len(),
            diff_count,
        ),
    )?;
    for arm in ArmId::ALL {
        check(
            sum_all.arm_vaults.iter().any(|v| v.arm == arm),
            &format!("RT5: missing arm_vault for {:?}", arm),
        )?;
    }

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
    for leg in ["M1_CycleV3", "M4_CycleV3"] {
        check(
            !vault_dir.join(leg).exists(),
            &format!("RT5: removed V3 dir {leg} must not exist"),
        )?;
    }
    for dname in expected_dirs {
        let adir = vault_dir.join(dname);
        check(adir.is_dir(), &format!("RT5: missing arm dir {dname}"))?;
        for fname in [
            "summary.json",
            "trades.jsonl",
            "events.jsonl",
            "regime_1m.jsonl",
        ] {
            let p = adir.join(fname);
            check(p.is_file(), &format!("RT5: missing {dname}/{fname}"))?;
            let raw = fs::read_to_string(&p)?;
            check_no_legacy_tier_labels(&raw, &format!("{dname}/{fname}"))?;
        }
        let arm_sum = read_arm_summary(vault_dir, dname)?;
        check(
            arm_sum.tiers.len() == 5
                && arm_sum.tiers[0].tier == CapitalTier::from_usd(64)
                && arm_sum.tiers[0].tier.label() == "Tier64"
                && arm_sum.max_abs_drift_e8 == 0,
            &format!("RT5: {dname}/summary.json tier or drift invariant failed"),
        )?;
    }

    let m1_evs = read_vault_events(vault_dir, "M1_Ref")?;
    check(
        m1_evs
            .iter()
            .any(|e| e["tier"] == "Tier64" && e["action"] == "chronic_taker_close"),
        "RT5: M1_Ref Tier64 events.jsonl missing chronic_taker_close",
    )?;
    let m3_evs = read_vault_events(vault_dir, "M3_Ref")?;
    check(
        m3_evs
            .iter()
            .any(|e| e["tier"] == "Tier64" && e["action"] == "emergency_taker_close")
            && m3_evs
                .iter()
                .any(|e| e["tier"] == "Tier64" && e["event_type"] == "vault_sweep"),
        "RT5: M3_Ref Tier64 events.jsonl missing emergency_taker_close or vault_sweep",
    )?;
    Ok(())
}

#[test]
fn redteam_5_release_binary_deep_deficit_and_observatory_store() -> TestResult {
    let bin = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("target")
        .join("release")
        .join(format!("vortex-alfa{}", std::env::consts::EXE_SUFFIX));
    check(
        bin.is_file(),
        &format!(
            "RT5: release binary missing at {}; run cargo build --release --bin vortex-alfa",
            bin.display()
        ),
    )?;

    let dir = TempDirGuard::new("va3_rt5")?;
    let vault_dir = dir.0.join("vaults");
    let tape = build_redteam_5_tape();
    let mut ndjson = Vec::with_capacity(tape.len() * 128);
    for ev in &tape {
        serde_json::to_writer(&mut ndjson, ev)?;
        ndjson.push(b'\n');
    }

    let mut child = Command::new(&bin)
        .args(["paper-live-ablation", "--input", "-", "--rtt-ms", "4.0"])
        .arg("--out-jsonl")
        .arg(dir.0.join("pulses.jsonl"))
        .arg("--summary-json")
        .arg(dir.0.join("cli_summary.json"))
        .args(["--tiers", "64,200,500,1000,2000", "--vault-dir"])
        .arg(&vault_dir)
        .args(["--pulse-secs", "60"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;

    let mut stdin = child.stdin.take().ok_or("RT5: missing child stdin")?;
    let writer = std::thread::spawn(move || -> std::io::Result<()> {
        stdin.write_all(&ndjson)?;
        stdin.flush()
    });
    let out = child.wait_with_output()?;
    writer.join().map_err(|_| "RT5: stdin writer panicked")??;

    let stderr = String::from_utf8_lossy(&out.stderr);
    check(
        out.status.success() && !stderr.contains("panicked"),
        &format!("RT5: binary failed status={} stderr={stderr}", out.status),
    )?;

    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(vault_dir.join("summary_all.json"))?)?;
    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(vault_dir.join("latest_state.json"))?)?;
    check(
        sum_all.global_max_abs_drift_e8 == 0
            && latest.global_max_abs_drift_e8 == 0
            && sum_all.summary.portfolios.len() == 55
            && sum_all.summary.malformed_lines == 0
            && sum_all.summary.portfolios.iter().all(|p| p.wallet_e8 > 0),
        "RT5: summary_all / latest_state failed drift, count, or positive-wallet check",
    )?;

    let w0_m64 = CapitalTier::from_usd(64).initial_wallet_e8();
    let clip_m64 = CapitalTier::from_usd(64).target_clip_e8();
    for vdir in ["M3_Ref", "M4_Ref"] {
        let arm = read_arm_summary(&vault_dir, vdir)?;
        let evs = read_vault_events(&vault_dir, vdir)?;
        let trs = read_vault_trades(&vault_dir, vdir)?;
        let sn = &arm.tiers[0];
        let tt = &arm.treasury_tiers[0];
        let m64_emg: Vec<_> = evs
            .iter()
            .filter(|e| is_emg_prune(e) && e["tier"] == "Tier64")
            .collect();
        let first_emg_ts = m64_emg[0]["ts_ns"].as_i64().ok_or("missing ts_ns")?;
        let sweeps_m64: Vec<_> = evs
            .iter()
            .filter(|e| e["event_type"] == "vault_sweep" && e["tier"] == "Tier64")
            .collect();
        let locked_pre = sweeps_m64
            .iter()
            .filter_map(|e| e["vault_locked_after_e8"].as_i64().map(i128::from))
            .max()
            .unwrap_or(0);
        let sweep_during_def = sweeps_m64
            .iter()
            .filter_map(|e| e["ts_ns"].as_i64())
            .any(|ts| ts >= first_emg_ts);
        let def_pct = ((w0_m64 - sn.wallet_e8) as f64 / w0_m64 as f64) * 100.0;
        let post_trs: Vec<_> = trs
            .iter()
            .filter(|x| {
                x.tier == CapitalTier::from_usd(64)
                    && (x.symbol == "XRPUSDT" || x.symbol == "DOTUSDT")
            })
            .collect();
        check(
            m64_emg.len() == 6
                && sn.wallet_e8 > 0
                && def_pct > 15.0
                && def_pct < 23.0
                && tt.deficit_e8 > 0
                && tt.sinking_fund_e8 == 0
                && locked_pre > 0
                && tt.vault_locked_e8 == locked_pre
                && !sweep_during_def
                && post_trs.len() == 2
                && post_trs
                    .iter()
                    .all(|x| x.fill_ratio >= 0.50 && x.wallet_after_e8 > 0 && x.drift_e8 == 0)
                && passes_min_entry_clip(sn.wallet_e8, clip_m64, 0.50)
                && !passes_min_entry_clip(clip_m64 / 10 - 1, clip_m64, 0.50),
            &format!("RT5 {vdir}: deep-deficit or Hook 3 check failed (def_pct={def_pct:.2}%)"),
        )?;
    }

    let m1_evs = read_vault_events(&vault_dir, "M1_Ref")?;
    let m1_chr_m64 = m1_evs
        .iter()
        .filter(|e| is_chr_prune(e) && e["tier"] == "Tier64")
        .count();
    let m1_chr_all = m1_evs.iter().filter(|e| is_chr_prune(e)).count();
    check(
        m1_chr_m64 == 1 && m1_chr_all == 5,
        &format!("RT5 M1_Ref: expected 1 Tier64 / 5 total chronic_taker_close, got {m1_chr_m64}/{m1_chr_all}"),
    )?;

    verify_v4_observatory_store(&vault_dir)?;
    Ok(())
}
