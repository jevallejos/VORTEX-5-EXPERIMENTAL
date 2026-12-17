use std::error::Error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::application::ablation_pruning::PruneRule;
use vortex_alfa::application::ablation_runner::{AblationRunner, ClosedTradeRecord};
use vortex_alfa::application::ablation_vault_types::{VaultArmSummary, VaultTradeRecord};
use vortex_alfa::domain::arms::m1_anti_loss_sv::M1_POLICY;
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::m4_cycle_variants::M4_V1_POLICY;
use vortex_alfa::domain::arms::m4_m2_steroids_18::M4_POLICY;
use vortex_alfa::domain::arms::ArmPolicy;
use vortex_alfa::domain::signals::ablation_types::{CapitalTier, ExitReason, LiveEvent};
use vortex_alfa::domain::treasury::{
    TreasuryPhase, TreasuryState, TreasuryStep, SINKING_FUND_MAX_BPS, SINKING_FUND_MID_BPS,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type TestResult = Result<(), Box<dyn Error>>;
const E8: i128 = SCALE_E8;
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

fn ev_spec(t: i64, sym: &str, tick: i64, step: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        tick_size_e8: tick,
        qty_step_e8: step,
        min_order_qty_e8: step,
        min_notional_e8: 5 * E8_64,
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

fn open_long_dollar(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    fill_qty: i64,
    cancel_entry: bool,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 2_000 * E8_64;
    let bq1 = 5_000 * E8_64;
    let tk = px / 10_000;
    let jump = px / 1000;
    let shift = px / 1000;
    let mut seq = vec![
        ev_obbo(t0, sym, px, px + tk),
        ev_book(t0, sym, px, px + tk, bq0, bq0),
        ev_book(t0 + SEC, sym, px + jump, px + jump + tk, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, px, px + tk, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + tk),
        ev_obbo(t0 + 5 * SEC + 5 * MS, sym, px + shift, px + shift + tk),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            Side::Long,
            px + shift + tk,
            500 * E8_64,
        ),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + tk, bq1, E8_64),
        ev_book(t0 + 5 * SEC + 80 * MS, sym, px, px + tk, bq1, E8_64),
        ev_trade(t0 + 5 * SEC + 90 * MS, sym, Side::Short, px, bq1 + fill_qty),
    ];
    if cancel_entry {
        seq.push(ev_obbo(
            t0 + 5 * SEC + 100 * MS,
            sym,
            px - shift,
            px - shift + tk,
        ));
        seq.push(ev_book(
            t0 + 5 * SEC + 110 * MS,
            sym,
            px,
            px + tk,
            bq1,
            E8_64,
        ));
        seq.push(ev_obbo(t0 + 5 * SEC + 170 * MS, sym, px, px + tk));
        seq.push(ev_book(
            t0 + 5 * SEC + 170 * MS,
            sym,
            px,
            px + tk,
            bq1,
            E8_64,
        ));
    } else {
        seq.push(ev_book(
            t0 + 5 * SEC + 150 * MS,
            sym,
            px,
            px + tk,
            bq1,
            E8_64,
        ));
    }
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t0 + 5 * SEC + 170 * MS)
}

fn push_long_tp_win(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let mut t = open_long_dollar(run, t0, sym, px, fill_qty, false)?;
    t += 2 * SEC;
    let tp = px + (px * 18) / 10_000;
    let tk = px / 10_000;
    run.process_event(&ev_obbo(t, sym, tp, tp + tk))?;
    run.process_event(&ev_book(t, sym, tp, tp + tk, 5_000 * E8_64, 5_000 * E8_64))?;
    run.process_event(&ev_trade(
        t + 10 * MS,
        sym,
        Side::Long,
        tp + tk,
        10_000 * E8_64,
    ))?;
    t += 5 * SEC;
    run.process_event(&ev_book(t, sym, px, px + tk, 2_000 * E8_64, 2_000 * E8_64))?;
    Ok(t + 10 * SEC)
}

fn read_vault_trades(dir: &Path, vdir: &str) -> Result<Vec<VaultTradeRecord>, Box<dyn Error>> {
    let p = dir.join(vdir).join("trades.jsonl");
    let raw = fs::read_to_string(p)?;
    let mut out = Vec::new();
    for ln in raw.lines().filter(|l| !l.trim().is_empty()) {
        out.push(serde_json::from_str(ln)?);
    }
    Ok(out)
}

fn read_vault_events(dir: &Path, vdir: &str) -> Result<Vec<serde_json::Value>, Box<dyn Error>> {
    let p = dir.join(vdir).join("events.jsonl");
    let raw = fs::read_to_string(p)?;
    let mut out = Vec::new();
    for ln in raw.lines().filter(|l| !l.trim().is_empty()) {
        out.push(serde_json::from_str(ln)?);
    }
    Ok(out)
}

fn read_arm_summary(dir: &Path, vdir: &str) -> Result<VaultArmSummary, Box<dyn Error>> {
    let raw = fs::read_to_string(dir.join(vdir).join("summary.json"))?;
    Ok(serde_json::from_str(&raw)?)
}

fn step_emg(run: &mut AblationRunner, ev: &LiveEvent, emg: &mut Vec<String>) -> TestResult {
    run.process_event_with(ev, &mut |tr: &ClosedTradeRecord| {
        if tr.exit_reason == ExitReason::PruneEmergency {
            emg.push(tr.symbol.clone());
        }
        Ok(())
    })?;
    Ok(())
}

fn all_five_tiers() -> Vec<CapitalTier> {
    vec![
        CapitalTier::from_usd(64),
        CapitalTier::from_usd(200),
        CapitalTier::from_usd(500),
        CapitalTier::from_usd(1000),
        CapitalTier::tier2000(),
    ]
}

#[test]
fn test_1_level2a_unconditional_all_5_tiers_sf_zero_and_vault_locked() -> TestResult {
    // Part A: 5/5 tiers on M1, M3, M4 with SF=0 and realized_net<=0, 100%-fill position crossing DistLiq<=10%
    let dir = TempDirGuard::new("va3_v131_t1a")?;
    let tiers = all_five_tiers();
    let policies: Vec<&'static dyn ArmPolicy> = vec![&M1_POLICY, &M3_POLICY, &M4_POLICY];
    let mut run = AblationRunner::with_policies_and_tiers(4.0, 0, policies, &tiers);
    run.enable_vaults(&dir.0)?;
    run.process_event(&ev_spec(1, "DOGEUSDT", 10_000, 10_000))?;

    let mut t = open_long_dollar(&mut run, SEC, "DOGEUSDT", E8_64, 1_000 * E8_64, false)?;
    // Verify DistLiq <= 10.0%: -950 bps => DistLiq = (1944.5 - 950.0) / 100 = 9.945%
    t += 30 * SEC;
    let crash_bid = 90_500_000_i64;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        crash_bid,
        crash_bid + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    t += 5 * MS;
    run.process_event(&ev_book(
        t,
        "DOGEUSDT",
        crash_bid,
        crash_bid + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0,
        "Test 1A global drift must be 0",
    )?;
    check(
        sum.portfolios.len() == 15,
        "Test 1A must run 3 arms x 5 tiers = 15 portfolios",
    )?;

    for vdir in ["M1_Ref", "M3_Ref", "M4_Ref"] {
        let trades = read_vault_trades(&dir.0, vdir)?;
        let arm_sum = read_arm_summary(&dir.0, vdir)?;
        let evs = read_vault_events(&dir.0, vdir)?;
        check(
            trades.len() == 5,
            &format!(
                "{vdir}: expected 5 trades across 5 tiers, got {}",
                trades.len()
            ),
        )?;
        for tr in &trades {
            let w0 = tr.tier.initial_wallet_e8();
            let loss_pct = (-tr.net_e8 as f64 / w0 as f64) * 100.0;
            check(
                tr.exit_reason == ExitReason::PruneEmergency
                    && tr.prune_rule == PruneRule::Emergency.as_str()
                    && tr.fill_ratio >= 0.99
                    && tr.sinking_fund_after_e8 == 0
                    && loss_pct > 2.9 && loss_pct < 3.5,
                &format!("{vdir}/{}: expected unconditional ~3.15% emergency, got reason={:?} fr={} loss={loss_pct:.3}%", tr.tier, tr.exit_reason, tr.fill_ratio),
            )?;
        }
        let emg_actions = evs
            .iter()
            .filter(|e| {
                e["event_type"] == "prune_action"
                    && e["action"] == "emergency_taker_close"
                    && e["sinking_fund_e8"] == 0
            })
            .count();
        check(
            emg_actions == 5,
            &format!("{vdir}: expected 5 emergency_taker_close events at SF=0, got {emg_actions}"),
        )?;
        for tt in &arm_sum.treasury_tiers {
            let snap = arm_sum
                .tiers
                .iter()
                .find(|s| s.tier == tt.tier)
                .ok_or("missing snap")?;
            check(
                snap.liquidations_count == 0
                    && snap.wallet_e8 < tt.tier.initial_wallet_e8()
                    && tt.deficit_e8 > 0
                    && tt.vault_locked_e8 == 0
                    && tt.sweeps_count == 0
                    && tt.prunes_emergency == 1,
                &format!(
                    "{vdir}/{}: expected HWM deficit active & 0 liquidations",
                    tt.tier
                ),
            )?;
        }
    }

    // Part B: Tier64 with vault_locked_e8 > 0 prior, SF drained to 0 -> 2nd emergency keeps vault_locked untouched & sweeps frozen
    let dir_b = TempDirGuard::new("va3_v131_t1b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::from_usd(64)],
    );
    run_b.enable_vaults(&dir_b.0)?;
    run_b.process_event(&ev_spec(1, "SOLUSDT", 10_000, 10_000))?;
    run_b.process_event(&ev_spec(2, "AVAXUSDT", 10_000, 10_000))?;
    run_b.process_event(&ev_spec(3, "LINKUSDT", 10_000, 10_000))?;

    let mut tb = SEC;
    // Earn sufficient profits on Tier64 so B_max ($2.24) is filled and vault_locked >= $0.64 sweeps
    for _ in 0..140 {
        tb = push_long_tp_win(&mut run_b, tb, "SOLUSDT", E8_64, 50 * E8_64)?;
    }
    // First emergency at -1200 bps ($21 * 12% = $2.52 > B_max $2.26) drains SF cleanly to 0 while leaving vault_locked intact
    tb = open_long_dollar(&mut run_b, tb, "SOLUSDT", E8_64, 50 * E8_64, false)?;
    tb += 30 * SEC;
    let crash1 = 88_000_000_i64;
    run_b.process_event(&ev_book(
        tb,
        "SOLUSDT",
        crash1,
        crash1 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    tb += 5 * MS;
    run_b.process_event(&ev_book(
        tb,
        "SOLUSDT",
        crash1,
        crash1 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    // Second emergency on AVAXUSDT immediately with SF == 0 & vault_locked > 0
    tb += 5 * SEC;
    tb = open_long_dollar(&mut run_b, tb, "AVAXUSDT", E8_64, 50 * E8_64, false)?;
    tb += 30 * SEC;
    let crash2 = 90_500_000_i64;
    run_b.process_event(&ev_book(
        tb,
        "AVAXUSDT",
        crash2,
        crash2 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    tb += 5 * MS;
    run_b.process_event(&ev_book(
        tb,
        "AVAXUSDT",
        crash2,
        crash2 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    // Post-emergency winning trade under W_0 must repay deficit and keep sweeps frozen
    tb += 5 * SEC;
    let _ = push_long_tp_win(&mut run_b, tb, "LINKUSDT", E8_64, 50 * E8_64)?;

    let sum_b = run_b.finish(0)?;
    check(
        sum_b.global_max_abs_drift_e8 == 0,
        "Test 1B global drift must be 0",
    )?;
    let arm_b = read_arm_summary(&dir_b.0, "M3_Ref")?;
    let tt_b = &arm_b.treasury_tiers[0];
    let sn_b = &arm_b.tiers[0];
    let evs_b = read_vault_events(&dir_b.0, "M3_Ref")?;
    let sweeps_ev: Vec<(i64, i128)> = evs_b
        .iter()
        .filter(|e| e["event_type"] == "vault_sweep")
        .filter_map(|e| {
            Some((
                e["ts_ns"].as_i64()?,
                i128::from(e["vault_locked_after_e8"].as_i64()?),
            ))
        })
        .collect();
    let locked_before = sweeps_ev.iter().map(|x| x.1).max().unwrap_or(0);
    let last_sweep_ts = sweeps_ev.iter().map(|x| x.0).max().unwrap_or(0);
    let tr_b = read_vault_trades(&dir_b.0, "M3_Ref")?;
    let emg_b: Vec<&VaultTradeRecord> = tr_b
        .iter()
        .filter(|tr| tr.exit_reason == ExitReason::PruneEmergency)
        .collect();
    check(
        locked_before > 0
            && tt_b.vault_locked_e8 == locked_before
            && tt_b.sweeps_count as usize == sweeps_ev.len()
            && last_sweep_ts < emg_b[0].close_ts_ns
            && tt_b.deficit_e8 > 0
            && sn_b.wallet_e8 < CapitalTier::from_usd(64).initial_wallet_e8()
            && sn_b.wallet_e8 + tt_b.vault_locked_e8 - CapitalTier::from_usd(64).initial_wallet_e8()
                == sn_b.realized_net_e8
            && emg_b.len() == 2
            && emg_b[1].symbol == "AVAXUSDT"
            && emg_b[1].sinking_fund_after_e8 == 0,
        "Test 1B: 2nd emergency at SF=0 must preserve vault_locked_e8, freeze sweeps, and keep zero drift",
    )?;
    Ok(())
}

#[test]
fn test_2_level2a_double_emergency_simultaneous_no_global_cooldown() -> TestResult {
    let dir = TempDirGuard::new("va3_v131_t2")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        4.0,
        60,
        vec![&M3_POLICY],
        &[CapitalTier::from_usd(200)],
    );
    run.enable_vaults(&dir.0)?;
    for (idx, sym) in ["SOLUSDT", "AVAXUSDT", "LINKUSDT"].iter().enumerate() {
        run.process_event(&ev_spec(idx as i64 + 1, sym, 10_000, 10_000))?;
    }

    let mut t = open_long_dollar(&mut run, SEC, "SOLUSDT", E8_64, 200 * E8_64, false)?;
    t += 5 * SEC;
    t = open_long_dollar(&mut run, t, "AVAXUSDT", E8_64, 200 * E8_64, false)?;
    t += 5 * SEC;
    t = open_long_dollar(&mut run, t, "LINKUSDT", E8_64, 200 * E8_64, false)?;

    // Within the same pulse (< 5s, far below 15m global cooldown), all 3 symbols cross DistLiq <= 10.0%
    t += 10 * SEC;
    let mut closed_emg = Vec::new();
    let mut on_tr = |tr: &ClosedTradeRecord| {
        if tr.exit_reason == ExitReason::PruneEmergency {
            closed_emg.push(tr.symbol.clone());
        }
        Ok(())
    };
    run.process_event_with(
        &ev_book(
            t,
            "SOLUSDT",
            90_500_000,
            90_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;
    run.process_event_with(
        &ev_book(
            t + MS,
            "AVAXUSDT",
            89_500_000,
            89_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;
    run.process_event_with(
        &ev_book(
            t + 5 * MS,
            "SOLUSDT",
            90_500_000,
            90_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;
    run.process_event_with(
        &ev_book(
            t + 6 * MS,
            "AVAXUSDT",
            89_500_000,
            89_510_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;
    run.process_event_with(
        &ev_book(
            t + 5 * SEC,
            "LINKUSDT",
            90_000_000,
            90_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;
    run.process_event_with(
        &ev_book(
            t + 5 * SEC + 5 * MS,
            "LINKUSDT",
            90_000_000,
            90_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut on_tr,
    )?;

    check(
        closed_emg
            == vec![
                "SOLUSDT".to_string(),
                "AVAXUSDT".to_string(),
                "LINKUSDT".to_string(),
            ],
        &format!(
            "Test 2: all 3 simultaneous emergencies must evacuate immediately, got {:?}",
            closed_emg
        ),
    )?;
    let sum = run.finish(0)?;
    check(
        sum.global_max_abs_drift_e8 == 0 && sum.portfolios[0].liquidations_count == 0,
        "Test 2: zero drift and zero liquidations",
    )?;
    Ok(())
}

#[test]
fn test_3_level2b_chronic_preserves_sf_net_1to1_and_15m_cooldown() -> TestResult {
    // Part A: Chronic position (age >= 24h, MAE >= 600 bps, DistLiq > 10%) blocked when SF == 0 / net <= 0
    let dir_a = TempDirGuard::new("va3_v131_t3a")?;
    let mut run_a = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    run_a.enable_vaults(&dir_a.0)?;
    run_a.process_event(&ev_spec(1, "SOLUSDT", 10_000, 10_000))?;
    let mut ta = open_long_dollar(&mut run_a, SEC, "SOLUSDT", E8_64, 150 * E8_64, true)?;
    ta += 25 * HOUR;
    run_a.process_event(&ev_book(
        ta,
        "SOLUSDT",
        93_000_000,
        93_010_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    ta += 10 * MS;
    run_a.process_event(&ev_book(
        ta,
        "SOLUSDT",
        93_000_000,
        93_010_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    let sum_a = run_a.finish(0)?;
    let tr_a = read_vault_trades(&dir_a.0, "M3_Ref")?;
    check(
        sum_a.global_max_abs_drift_e8 == 0
            && tr_a.len() == 1
            && tr_a[0].exit_reason == ExitReason::EndOfStreamMtm,
        "Test 3A: Level 2B must NOT fire when SF == 0 or realized_net <= 0",
    )?;

    // Part B: With SF funded, Level 2B fires only when cost <= SF & net - cost > 0, enforces 1-to-1 + 15m cooldown
    let dir_b = TempDirGuard::new("va3_v131_t3b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    run_b.enable_vaults(&dir_b.0)?;
    for (idx, sym) in ["LINKUSDT", "SOLUSDT", "AVAXUSDT"].iter().enumerate() {
        run_b.process_event(&ev_spec(idx as i64 + 1, sym, 10_000, 10_000))?;
    }
    let mut tb = SEC;
    // Build SF ~$38 (B_mid=$35, B_max=$70) on Tier2000 via LINKUSDT TP wins
    for _ in 0..38 {
        tb = push_long_tp_win(&mut run_b, tb, "LINKUSDT", E8_64, 1_000 * E8_64)?;
    }
    // Open LINKUSDT full clip (cost at -700 bps = $46 > SF ~$38 -> blocked by cost <= SF!)
    // plus SOLUSDT (~$140, cost ~$9.80 <= SF) and AVAXUSDT (~$140, cost ~$11.20 <= SF)
    tb = open_long_dollar(&mut run_b, tb, "LINKUSDT", E8_64, 1_000 * E8_64, false)?;
    tb += 5 * SEC;
    tb = open_long_dollar(&mut run_b, tb, "SOLUSDT", E8_64, 140 * E8_64, true)?;
    tb += 5 * SEC;
    tb = open_long_dollar(&mut run_b, tb, "AVAXUSDT", E8_64, 140 * E8_64, true)?;

    tb += 25 * HOUR;
    let mut emg_syms = Vec::new();
    // LINKUSDT has cost > SF (and net - cost < 0): must NOT prune!
    step_emg(
        &mut run_b,
        &ev_book(
            tb,
            "LINKUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 5 * MS,
            "LINKUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    check(
        emg_syms.is_empty(),
        "Test 3B: LINKUSDT with cost > SF must NOT fire Level 2B",
    )?;

    // AVAXUSDT (-800 bps, DistLiq 11.445%) fires Level 2B chronic_taker_close
    tb += SEC;
    step_emg(
        &mut run_b,
        &ev_book(
            tb,
            "AVAXUSDT",
            92_000_000,
            92_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 5 * MS,
            "AVAXUSDT",
            92_000_000,
            92_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    check(
        emg_syms == vec!["AVAXUSDT".to_string()],
        "Test 3B: AVAXUSDT prunes under Level 2B",
    )?;

    // Within 15m cooldown (+10s and +899s), SOLUSDT (-700 bps, DistLiq 12.445%) must remain blocked
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 10 * SEC,
            "SOLUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 899 * SEC,
            "SOLUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    check(
        emg_syms == vec!["AVAXUSDT".to_string()],
        "Test 3B: SOLUSDT must stay blocked before 900s cooldown",
    )?;

    // At exactly +900s, Level 2B cooldown clears and SOLUSDT prunes
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 900 * SEC,
            "SOLUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    step_emg(
        &mut run_b,
        &ev_book(
            tb + 900 * SEC + 5 * MS,
            "SOLUSDT",
            93_000_000,
            93_010_000,
            5_000 * E8_64,
            5_000 * E8_64,
        ),
        &mut emg_syms,
    )?;
    check(
        emg_syms == vec!["AVAXUSDT".to_string(), "SOLUSDT".to_string()],
        &format!("Test 3B: SOLUSDT must prune at +900s, got {:?}", emg_syms),
    )?;

    let sum_b = run_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "Test 3B zero drift")?;
    let evs_b = read_vault_events(&dir_b.0, "M3_Ref")?;
    let chronic_n = evs_b
        .iter()
        .filter(|e| e["event_type"] == "prune_action" && e["action"] == "chronic_taker_close")
        .count();
    check(
        chronic_n == 2,
        &format!("Test 3B: expected 2 chronic_taker_close events, got {chronic_n}"),
    )?;
    Ok(())
}

#[test]
fn test_4_per_symbol_30m_cooldown_post_emergency_event_time() -> TestResult {
    let dir = TempDirGuard::new("va3_v131_t4")?;
    let policies: Vec<&'static dyn ArmPolicy> = vec![
        &M1_POLICY,
        &M3_POLICY,
        &M4_POLICY,
        &M1_V1_POLICY,
        &M4_V1_POLICY,
    ];
    let mut run =
        AblationRunner::with_policies_and_tiers(4.0, 0, policies, &[CapitalTier::from_usd(500)]);
    run.enable_vaults(&dir.0)?;
    // DOGEUSDT & UNIUSDT belong to ALL 5 arms (STANDARD_12 ∩ HIVOL_12 ∩ UNIVERSE_18)
    run.process_event(&ev_spec(1, "DOGEUSDT", 10_000, 10_000))?;
    run.process_event(&ev_spec(2, "UNIUSDT", 10_000, 10_000))?;

    let mut t = open_long_dollar(&mut run, SEC, "DOGEUSDT", E8_64, 500 * E8_64, false)?;
    // Trigger Level 2A emergency on DOGEUSDT at event-time `t_emg`
    t += 30 * SEC;
    let t_emg = t;
    let post_px = 90_500_000_i64;
    run.process_event(&ev_obbo(t_emg, "DOGEUSDT", post_px, post_px + 10_000))?;
    run.process_event(&ev_book(
        t_emg,
        "DOGEUSDT",
        post_px,
        post_px + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run.process_event(&ev_book(
        t_emg + 5 * MS,
        "DOGEUSDT",
        post_px,
        post_px + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    // t_emg + 4s: valid entry signal on DOGEUSDT must be vetoed in M1/M3/M4, while M0/M2 remain untouched
    let _ = open_long_dollar(
        &mut run,
        t_emg + 4 * SEC,
        "DOGEUSDT",
        post_px,
        500 * E8_64,
        false,
    )?;
    // t_emg + 20s: valid entry signal on UNIUSDT (different symbol) MUST enter and close TP in M1/M3/M4
    let _ = push_long_tp_win(&mut run, t_emg + 20 * SEC, "UNIUSDT", E8_64, 500 * E8_64)?;
    // t_emg + 1_794s (+5s signal = t_emg + 1_799s < 1_800s): DOGEUSDT MUST STILL be vetoed!
    let _ = open_long_dollar(
        &mut run,
        t_emg + 1_794 * SEC,
        "DOGEUSDT",
        post_px,
        500 * E8_64,
        false,
    )?;
    // t_emg + 1_800s (+5s signal = t_emg + 1_805s >= t_emg + 1_800s): DOGEUSDT re-entry MUST succeed!
    let _ = push_long_tp_win(
        &mut run,
        t_emg + 1_800 * SEC,
        "DOGEUSDT",
        post_px,
        500 * E8_64,
    )?;

    let sum = run.finish(0)?;
    check(sum.global_max_abs_drift_e8 == 0, "Test 4 zero drift")?;

    for vdir in ["M1_Ref", "M3_Ref", "M4_Ref"] {
        let trs = read_vault_trades(&dir.0, vdir)?;
        let doge: Vec<&VaultTradeRecord> = trs.iter().filter(|x| x.symbol == "DOGEUSDT").collect();
        let uni: Vec<&VaultTradeRecord> = trs.iter().filter(|x| x.symbol == "UNIUSDT").collect();
        check(
            doge.len() == 2
                && doge[0].exit_reason == ExitReason::PruneEmergency
                && doge[1].exit_reason == ExitReason::TakeProfitSv
                && doge[1].first_fill_ts_ns >= t_emg + 1_800 * SEC
                && uni.len() == 1
                && uni[0].exit_reason == ExitReason::TakeProfitSv,
            &format!("{vdir}: DOGE expected 1 emergency + 1 post-1800s TP and UNI 1 TP, got doge={:?} uni={:?}", doge, uni),
        )?;
        let asum = read_arm_summary(&dir.0, vdir)?;
        check(
            asum.tiers[0].veto_breakdown.slot_cap >= 2,
            &format!(
                "{vdir}: expected cooldown slot_cap vetoes >= 2, got {}",
                asum.tiers[0].veto_breakdown.slot_cap
            ),
        )?;
    }
    // Cycle arms M1_CycleV1/M4_CycleV1 do NOT use L2A/L2B emergency pruning/cooldown (0 slot_cap vetoes and 0 PruneEmergency)
    for vdir in ["M1_CycleV1", "M4_CycleV1"] {
        let cyc_doge: Vec<_> = read_vault_trades(&dir.0, vdir)?
            .into_iter()
            .filter(|x| x.symbol == "DOGEUSDT")
            .collect();
        let cyc_sum = read_arm_summary(&dir.0, vdir)?;
        check(
            cyc_doge.len() == 1
                && cyc_doge[0].exit_reason == ExitReason::EndOfStreamMtm
                && cyc_sum.tiers[0].veto_breakdown.slot_cap == 0,
            &format!(
                "{vdir} must remain unaffected by L2A cooldown, got doge={:?} slot_cap={}",
                cyc_doge, cyc_sum.tiers[0].veto_breakdown.slot_cap
            ),
        )?;
    }
    Ok(())
}

#[test]
fn test_5_prune_antistub_bug_repro_and_genuine_stub_positive_control() -> TestResult {
    // Part A: Exact V1.3 pilot bug repro — 100%-fill Tier1000 ($328.10) & Tier2000 ($656.20),
    // held 35m, 92% partial TP exit fill at +18 bps leaving 8% (< 15%) in p.qty_e8 -> must NEVER trigger PruneAntiStub!
    let dir_a = TempDirGuard::new("va3_v131_t5a")?;
    let tiers_a = vec![CapitalTier::from_usd(1000), CapitalTier::tier2000()];
    let mut run_a =
        AblationRunner::with_policies_and_tiers(4.0, 0, vec![&M1_POLICY, &M3_POLICY], &tiers_a);
    run_a.enable_vaults(&dir_a.0)?;
    run_a.process_event(&ev_spec(1, "ZETAUSDT", 10_000, 10_000_000))?;
    run_a.process_event(&ev_spec(2, "DOGEUSDT", 10_000, 10_000_000))?;

    let mut t = open_long_dollar(&mut run_a, SEC, "DOGEUSDT", E8_64, 1_000 * E8_64, false)?;
    t += 35 * 60 * SEC; // > 30 min age
    let tp_px = 100_180_000_i64; // +18 bps
    run_a.process_event(&ev_obbo(t, "DOGEUSDT", tp_px, tp_px + 10_000))?;
    run_a.process_event(&ev_book(
        t,
        "DOGEUSDT",
        tp_px,
        tp_px + 10_000,
        10_000 * E8_64,
        10_000 * E8_64,
    ))?;
    // Partial TP fill: cross=true in FIFO consumes rem directly -> 301*E8 closes 91.7% of Tier1000 (328.1) leaving 8.3% < 15%!
    run_a.process_event(&ev_trade(
        t + 10 * MS,
        "DOGEUSDT",
        Side::Long,
        tp_px + 20_000,
        301 * E8_64,
    ))?;
    // Wait 90s across multiple BookL2 ticks with remaining 8.3% tail in Tier1000 and 54% in Tier2000
    for s in [10, 40, 70, 90] {
        run_a.process_event(&ev_book(
            t + s * SEC,
            "DOGEUSDT",
            tp_px,
            tp_px + 10_000,
            10_000 * E8_64,
            10_000 * E8_64,
        ))?;
    }
    // Close Tier1000 tail via TP and reduce Tier2000 (656.2) down to 52.2 (7.95% < 15%), then hold 90s more ticks!
    run_a.process_event(&ev_trade(
        t + 95 * SEC,
        "DOGEUSDT",
        Side::Long,
        tp_px + 20_000,
        303 * E8_64,
    ))?;
    for s in [105, 135, 165, 190] {
        run_a.process_event(&ev_book(
            t + s * SEC,
            "DOGEUSDT",
            tp_px,
            tp_px + 10_000,
            10_000 * E8_64,
            10_000 * E8_64,
        ))?;
    }
    // Finish closing Tier2000 tail via TP
    run_a.process_event(&ev_trade(
        t + 195 * SEC,
        "DOGEUSDT",
        Side::Long,
        tp_px + 20_000,
        200 * E8_64,
    ))?;

    let sum_a = run_a.finish(0)?;
    check(sum_a.global_max_abs_drift_e8 == 0, "Test 5A zero drift")?;
    for vdir in ["M1_Ref", "M3_Ref"] {
        let trs = read_vault_trades(&dir_a.0, vdir)?;
        let evs = read_vault_events(&dir_a.0, vdir)?;
        let anti_evs = evs
            .iter()
            .filter(|e| e["event_type"] == "prune_action" && e["rule"] == "AntiStub")
            .count();
        check(
            anti_evs == 0,
            &format!("{vdir}: expected 0 AntiStub events, got {anti_evs}"),
        )?;
        check(
            trs.len() == 2,
            &format!("{vdir}: expected 2 TP trades, got {}", trs.len()),
        )?;
        for tr in &trs {
            check(
                tr.exit_reason == ExitReason::TakeProfitSv
                    && tr.prune_rule == PruneRule::None.as_str()
                    && tr.fill_ratio >= 0.99
                    && tr.net_bps > 10.0,
                &format!(
                    "{vdir}/{}: partial TP tail must NEVER close as PruneAntiStub, got {:?}",
                    tr.tier, tr.exit_reason
                ),
            )?;
        }
    }

    // Part B + C: Genuine stub closes as PruneAntiStub, next 100%-fill trade on same symbol is clean,
    // and RTT entry-fill lifting total notional >= 15% disarms AntiStub cleanly.
    let dir_b = TempDirGuard::new("va3_v131_t5b")?;
    let mut run_b = AblationRunner::with_policies_and_tiers(
        50.0,
        0,
        vec![&M1_POLICY],
        &[CapitalTier::tier2000()],
    );
    run_b.enable_vaults(&dir_b.0)?;
    run_b.process_event(&ev_spec(1, "ZETAUSDT", 10_000, 10_000_000))?;

    // Trade 1 (Positive Control): genuine 3% stub ($20 on $656.25 clip) -> PruneAntiStub
    let mut tb = open_long_dollar(&mut run_b, SEC, "ZETAUSDT", E8_64, 20 * E8_64, true)?;
    tb += 31 * 60 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        99_990_000,
        100_000_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    tb += 65 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        99_990_000,
        100_000_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    tb += 60 * MS;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        99_990_000,
        100_000_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    // Trade 2 (Cross-trade state reset): immediately open 100%-fill position on ZETAUSDT, hold 35m, close TP -> must NOT inherit AntiStub
    tb += 5 * SEC;
    tb = open_long_dollar(&mut run_b, tb, "ZETAUSDT", E8_64, 1_000 * E8_64, false)?;
    tb += 35 * 60 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        100_200_000,
        100_210_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_trade(
        tb + 10 * MS,
        "ZETAUSDT",
        Side::Long,
        100_210_000,
        10_000 * E8_64,
    ))?;
    tb += 5 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;

    // Trade 3 (RTT entry-fill race): open 3% stub WITHOUT cancelling resting entry, let Level 0 arm at 31m,
    // then within the 50ms RTT cancel window fill the remaining entry -> AntiStub disarms cleanly and closes TP!
    tb += 5 * SEC;
    tb = open_long_dollar(&mut run_b, tb, "ZETAUSDT", E8_64, 20 * E8_64, false)?;
    tb += 31 * 60 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_trade(
        tb + 10 * MS,
        "ZETAUSDT",
        Side::Short,
        E8_64,
        10_000 * E8_64,
    ))?;
    // Allow TakeProfitSv placed on the entry fill (rtt=50ms) to settle on the book before TP rally
    tb += 100 * MS;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        E8_64,
        E8_64 + 10_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    tb += 70 * SEC;
    run_b.process_event(&ev_book(
        tb,
        "ZETAUSDT",
        100_200_000,
        100_210_000,
        5_000 * E8_64,
        5_000 * E8_64,
    ))?;
    run_b.process_event(&ev_trade(
        tb + 10 * MS,
        "ZETAUSDT",
        Side::Long,
        100_210_000,
        10_000 * E8_64,
    ))?;

    let sum_b = run_b.finish(0)?;
    check(sum_b.global_max_abs_drift_e8 == 0, "Test 5B zero drift")?;
    let trs_b = read_vault_trades(&dir_b.0, "M1_Ref")?;
    check(
        trs_b.len() == 3
            && trs_b[0].exit_reason == ExitReason::PruneAntiStub
            && trs_b[0].prune_rule == PruneRule::AntiStub.as_str()
            && trs_b[1].exit_reason == ExitReason::TakeProfitSv
            && trs_b[1].prune_rule == PruneRule::None.as_str()
            && trs_b[2].exit_reason == ExitReason::TakeProfitSv
            && trs_b[2].prune_rule == PruneRule::None.as_str()
            && trs_b[2].fill_ratio >= 0.99,
        &format!(
            "Test 5B: expected [PruneAntiStub, TakeProfitSv, TakeProfitSv], got {:?}",
            trs_b
        ),
    )?;
    Ok(())
}

#[test]
fn test_6_treasury_175_350_and_full_emergency_coverage_zero_drift() -> TestResult {
    check(
        SINKING_FUND_MID_BPS == 175 && SINKING_FUND_MAX_BPS == 350,
        "SF constants must be 175 bps (1.75%) and 350 bps (3.50%)",
    )?;
    for usd in [64_i128, 200, 500, 1000, 2000] {
        let w0 = usd * E8;
        let mut tr = TreasuryState::for_w0(w0, None);
        let mut op_w = w0;
        let mut net = 0_i128;

        check(tr.b_mid_e8() == (w0 * 175) / 10_000, "B_mid == 1.75% * W_0")?;
        check(tr.b_max_e8() == (w0 * 350) / 10_000, "B_max == 3.50% * W_0")?;

        // Fill SF past B_mid and up to B_max + overflow, then close dynamic W_op gap to hit exact Step3Overflow
        let big_gain = (w0 * 600) / 10_000;
        tr.on_realized_pnl(big_gain);
        op_w += big_gain;
        net += big_gain;
        for _ in 0..8 {
            let gap = tr.b_max_e8().saturating_sub(tr.sinking_fund_e8);
            if gap <= 0 {
                break;
            }
            let top = gap.saturating_mul(2);
            tr.on_realized_pnl(top);
            op_w += top;
            net += top;
        }
        check(
            tr.step() == TreasuryStep::Step3Overflow,
            "reached Step3Overflow",
        )?;
        check(
            tr.sinking_fund_e8 == tr.b_max_e8(),
            "SF capped at 3.50% W_op",
        )?;
        check(tr.assert_invariants(op_w, net) == 0, "drift==0 after fill")?;

        // Sweep vault_locked if avail >= 1% W_0
        if let Some(sw) = tr.try_sweep_vault(op_w, 0, SEC) {
            op_w -= sw.amount_e8;
        }
        check(
            tr.phase() == TreasuryPhase::Payback && tr.assert_invariants(op_w, net) == 0,
            "drift==0 after sweep",
        )?;

        // Single 100%-fill emergency loss (3.22% W_op < 3.50% B_max): SF covers 100% without touching VP/Comp/VL!
        let w_op_before = tr.w_op_e8();
        let emg_loss = (w_op_before * 322) / 10_000;
        let (sf0, vp0, comp0, vl0) = (
            tr.sinking_fund_e8,
            tr.vault_pending_e8,
            tr.compound_e8,
            tr.vault_locked_e8,
        );
        tr.on_realized_pnl(-emg_loss);
        op_w -= emg_loss;
        net -= emg_loss;
        check(
            tr.sinking_fund_e8 == sf0 - emg_loss
                && tr.sinking_fund_e8 > 0
                && tr.vault_pending_e8 == vp0
                && tr.compound_e8 == comp0
                && tr.vault_locked_e8 == vl0
                && tr.deficit_e8 == 0
                && tr.assert_invariants(op_w, net) == 0,
            "3.22% emergency must be 100% covered by 3.50% SF without touching VP/Comp/VL",
        )?;

        // Immediate second emergency overflows SF -> VP -> Comp -> Deficit while keeping VL intact
        let loss2 = (tr.w_op_e8() * 322) / 10_000;
        tr.on_realized_pnl(-loss2);
        op_w -= loss2;
        net -= loss2;
        check(
            tr.sinking_fund_e8 == 0
                && tr.vault_locked_e8 == vl0
                && tr.assert_invariants(op_w, net) == 0,
            "double emergency keeps vault_locked intact and zero drift",
        )?;
    }
    Ok(())
}
