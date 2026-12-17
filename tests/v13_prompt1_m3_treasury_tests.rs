use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::json;
use vortex_alfa::application::ablation_hooks::funding_tp_shift_e8;
use vortex_alfa::application::ablation_pruning::PruneRule;
use vortex_alfa::application::ablation_runner::{
    AblationRunner, AblationSummary, ClosedTradeRecord,
};
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultLatestState, VaultSummaryAll, VaultTradeRecord,
};
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::{ArmPolicy, EntryVeto};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, LiveEvent, VetoLayer,
};
use vortex_alfa::domain::treasury::{TreasuryConfig, TreasuryPhase, TreasuryState, TreasuryStep};
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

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

fn check_inv(tr: &TreasuryState, op_w: i128, net: i128, label: &str) -> TestResult {
    let d = tr.assert_invariants(op_w, net);
    check(d == 0, &format!("{label}: expected drift==0, got {d}"))
}

fn clean_sig(side: Side, score_3f: f64) -> EntrySignal {
    EntrySignal {
        symbol: "SOLUSDT".to_string(),
        side,
        score_3f,
        ofi_l1: side.sign_f64() * 0.5,
        tfi_5s: side.sign_f64() * 0.5,
        l2_geom: side.sign_f64() * 0.5,
        u_bps: 2.0 * side.sign_f64(),
        binance_tfi_5s: 0.25 * side.sign_f64(),
        eta_t: 0.2,
        deta_dt: 0.0,
        r_signed: 0.0,
        spread_bps: 1.0,
        sigma_60s_bps: 15.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 100 * E8_64,
        ask_e8: 100 * E8_64 + 100_000,
        bid_qty_e8: 10 * E8_64,
        ask_qty_e8: 10 * E8_64,
    }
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
        bid_qty_e8: 10 * E8_64,
        ask_qty_e8: 10 * E8_64,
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

fn open_long_pos(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    fill_qty: i64,
    is_full: bool,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 100 * E8_64;
    let bq1 = 200 * E8_64;
    let delta_up = px / 500;
    let mut seq = vec![
        ev_obbo(t0, sym, px, px + 100_000),
        ev_book(t0, sym, px, px + 100_000, bq0, bq0),
        ev_book(
            t0 + SEC,
            sym,
            px + delta_up,
            px + delta_up + 100_000,
            bq0,
            bq0,
        ),
        ev_book(t0 + 2 * SEC, sym, px, px + 100_000, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, px, px + 100_000),
        ev_obbo(t0 + 5 * SEC + 5 * MS, sym, px + 5_000_000, px + 6_000_000),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            Side::Long,
            px + 5_500_000,
            50 * E8_64,
        ),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, px, px + 100_000, bq1, E8_64),
        ev_trade(t0 + 5 * SEC + 30 * MS, sym, Side::Short, px, bq1 + fill_qty),
    ];
    if !is_full {
        seq.push(ev_obbo(
            t0 + 5 * SEC + 40 * MS,
            sym,
            px - 5_000_000,
            px - 4_000_000,
        ));
        seq.push(ev_book(
            t0 + 5 * SEC + 50 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8_64,
        ));
        seq.push(ev_obbo(t0 + 5 * SEC + 60 * MS, sym, px, px + 100_000));
        seq.push(ev_book(
            t0 + 5 * SEC + 60 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8_64,
        ));
    } else {
        seq.push(ev_book(
            t0 + 5 * SEC + 40 * MS,
            sym,
            px,
            px + 100_000,
            bq1,
            E8_64,
        ));
    }
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t0 + 5 * SEC + 60 * MS)
}

#[test]
fn treasury_option_a_plus_exact_waterfall_and_hwm() -> TestResult {
    for usd in [64_i128, 200, 500, 1000, 2000] {
        let w0 = usd * E8;
        let tr = TreasuryState::for_w0(w0, None);
        check(
            tr.config.min_sweep_lot_e8 == w0 / 100,
            "1% proportional lot",
        )?;
        check(tr.b_mid_e8() == w0 * 175 / 10_000, "b_mid 1.75%")?;
        check(tr.b_max_e8() == w0 * 350 / 10_000, "b_max 3.50%")?;
        check(
            tr.effective_clip_e8() == w0 * 21 / 64,
            "effective clip 21/64",
        )?;
        check(tr.phase() == TreasuryPhase::Payback, "initial Payback")?;
        check(tr.step() == TreasuryStep::Step1Arming, "initial Step1")?;
        check_inv(&tr, w0, 0, "init")?;
    }

    // Exact waterfall across Step 1 -> Step 2 (including odd E8) -> Step 3 Phase 1 on $64
    let w0 = 64 * E8;
    let mut tr = TreasuryState::for_w0(w0, None);
    let mut op_w = w0;
    let mut net = 0_i128;

    let g1 = 132_000_000_i128; // +$1.32: $1.12 Step 1 -> $0.20 Step 2 (0.10 SF, 0.07 VP, 0.03 Comp)
    tr.on_realized_pnl(g1);
    op_w += g1;
    net += g1;
    check(
        tr.sinking_fund_e8 == 122_000_000
            && tr.vault_pending_e8 == 7_000_000
            && tr.compound_e8 == 3_000_000
            && tr.step() == TreasuryStep::Step2Consolidation,
        "Step 1 -> Step 2 exact partition on $64",
    )?;
    check_inv(&tr, op_w, net, "step1_to_step2")?;

    for odd in [3_i128, 7, 11, 1] {
        tr.on_realized_pnl(odd);
        op_w += odd;
        net += odd;
        check_inv(&tr, op_w, net, "odd_satoshi_step2")?;
    }

    // Cross initial B_max via Step 2 (50/35/15) then spill exact `extra` into Step 3 Phase 1 (50/50)
    let (vp0, comp0, b_max_0) = (tr.vault_pending_e8, tr.compound_e8, tr.b_max_e8());
    let need_sf = b_max_0 - tr.sinking_fund_e8;
    let tranche = need_sf * 2;
    let extra = 200_000_000_i128;
    let g2 = tranche + extra;
    tr.on_realized_pnl(g2);
    op_w += g2;
    net += g2;
    let d_vp_s2_raw = (tranche * 35) / 100;
    let d_comp_s2 = (tranche * 15) / 100;
    let d_sf_ex = ((tranche - d_vp_s2_raw - d_comp_s2) - need_sf).max(0);
    let exp_vp = vp0 + d_vp_s2_raw + d_sf_ex + (extra - extra / 2);
    let exp_comp = comp0 + d_comp_s2 + extra / 2;
    check(
        tr.sinking_fund_e8 == b_max_0
            && tr.vault_pending_e8 == exp_vp
            && tr.compound_e8 == exp_comp
            && tr.phase() == TreasuryPhase::Payback,
        "exact Step 2 + Step 3 Phase 1 (50/50) allocation across B_max_0",
    )?;
    check(
        tr.effective_clip_e8() > w0 * 21 / 64,
        "compound increased effective_clip_e8",
    )?;
    check_inv(&tr, op_w, net, "step2_to_step3")?;

    // Proportional lot $0.64 on $64 + MTM safety gate
    let mut tr_lot = TreasuryState::new(TreasuryConfig::option_a_plus(w0, None));
    tr_lot.sinking_fund_e8 = 224_000_000;
    tr_lot.vault_pending_e8 = 97_550_000; // $0.9755 (< $1.00, >= $0.64)
    let mut op_lot = w0 + tr_lot.sinking_fund_e8 + tr_lot.vault_pending_e8;
    let net_lot = tr_lot.sinking_fund_e8 + tr_lot.vault_pending_e8;
    check(
        tr_lot
            .try_sweep_vault(op_lot, -(tr_lot.sinking_fund_e8 + 50_000_000), 10)
            .is_none(),
        "MTM safety gate must block sweep when open uPnL shrinks avail < $0.64",
    )?;
    let sw = tr_lot
        .try_sweep_vault(op_lot, 0, 20)
        .ok_or("proportional $0.64 lot must sweep $0.9755 when MTM safe")?;
    op_lot -= sw.amount_e8;
    check(
        sw.amount_e8 == 97_550_000
            && tr_lot.vault_locked_e8 == 97_550_000
            && tr_lot.vault_pending_e8 == 0,
        "sweep moved $0.9755 from vault_pending to vault_locked",
    )?;
    check_inv(&tr_lot, op_lot, net_lot, "proportional_lot_sweep")?;

    // Phase 2 (HouseMoney 35/65) and Phase 3 (FifoCap 100/0) with w_cap_e8 = Some($70)
    let mut tr_cap = TreasuryState::for_w0(w0, Some(70 * E8));
    let mut op_cap = w0;
    let mut net_cap = 0_i128;
    for k in 1..=20_i64 {
        let g = 12 * E8;
        tr_cap.on_realized_pnl(g);
        op_cap += g;
        net_cap += g;
        if let Some(ev) = tr_cap.try_sweep_vault(op_cap, 0, k * SEC) {
            op_cap -= ev.amount_e8;
        }
        check_inv(&tr_cap, op_cap, net_cap, "phase_progression")?;
    }
    check(
        tr_cap.vault_locked_e8 >= w0 && tr_cap.phase() == TreasuryPhase::FifoCap,
        "reached FifoCap phase with vault_locked >= W_0",
    )?;
    check(
        tr_cap.w_op_e8() == 70 * E8 && tr_cap.effective_clip_e8() == (70 * E8) * 21 / 64,
        "w_op capped at w_cap_e8",
    )?;
    let (vp_before, comp_before) = (tr_cap.vault_pending_e8, tr_cap.compound_e8);
    tr_cap.on_realized_pnl(5 * E8);
    op_cap += 5 * E8;
    net_cap += 5 * E8;
    check(
        tr_cap.vault_pending_e8 == vp_before + 5 * E8
            && tr_cap.compound_e8 == comp_before
            && tr_cap.step() == TreasuryStep::Step3Overflow,
        "FifoCap sends 100% to vault_pending, 0% to compound, and holds Step3Overflow",
    )?;
    check_inv(&tr_cap, op_cap, net_cap, "fifo_cap_overflow")?;

    // HouseMoney 35/65 check (without cap hit)
    let mut tr_hm = TreasuryState::for_w0(w0, None);
    let mut op_hm = w0;
    let mut net_hm = 0_i128;
    tr_hm.on_realized_pnl(200 * E8);
    op_hm += 200 * E8;
    net_hm += 200 * E8;
    let sw_hm = tr_hm.try_sweep_vault(op_hm, 0, 100).ok_or("hm sweep")?;
    op_hm -= sw_hm.amount_e8;
    check(
        tr_hm.phase() == TreasuryPhase::HouseMoney,
        "HouseMoney phase active",
    )?;
    let sf_hm = tr_hm.sinking_fund_e8;
    let need_hm = tr_hm.b_max_e8() - sf_hm;
    check(
        need_hm > 0 || tr_hm.step() == TreasuryStep::Step3Overflow,
        "valid step",
    )?;
    tr_hm.sinking_fund_e8 = tr_hm.b_max_e8();
    let d_sf = tr_hm.sinking_fund_e8 - sf_hm;
    op_hm += d_sf;
    net_hm += d_sf;
    let (vp0, cp0) = (tr_hm.vault_pending_e8, tr_hm.compound_e8);
    tr_hm.on_realized_pnl(10 * E8);
    op_hm += 10 * E8;
    net_hm += 10 * E8;
    check(
        tr_hm.vault_pending_e8 == vp0 + (35 * E8) / 10 && tr_hm.compound_e8 == cp0 + (65 * E8) / 10,
        "HouseMoney Step 3 splits 35% vault_pending / 65% compound",
    )?;
    check_inv(&tr_hm, op_hm, net_hm, "house_money_35_65")?;

    // Cascade loss absorption + HWM lockout
    let vl_locked = tr_cap.vault_locked_e8;
    let loss_total = tr_cap.sinking_fund_e8 + tr_cap.vault_pending_e8 + tr_cap.compound_e8 + 5 * E8;
    tr_cap.on_realized_pnl(-loss_total);
    op_cap -= loss_total;
    net_cap -= loss_total;
    check(
        tr_cap.sinking_fund_e8 == 0
            && tr_cap.vault_pending_e8 == 0
            && tr_cap.compound_e8 == 0
            && tr_cap.deficit_e8 == 5 * E8
            && tr_cap.vault_locked_e8 == vl_locked
            && op_cap == w0 - 5 * E8,
        "cascade loss cleared SF->VP->Comp->Deficit and never touched vault_locked",
    )?;
    check(
        tr_cap.try_sweep_vault(op_cap, 0, 999).is_none(),
        "sweep blocked under W_0",
    )?;
    check_inv(&tr_cap, op_cap, net_cap, "hwm_deficit")?;

    tr_cap.on_realized_pnl(2 * E8);
    op_cap += 2 * E8;
    net_cap += 2 * E8;
    check(
        tr_cap.deficit_e8 == 3 * E8
            && tr_cap.sinking_fund_e8 == 0
            && tr_cap.vault_pending_e8 == 0
            && tr_cap.compound_e8 == 0,
        "HWM sends 100% of gain under W_0 to deficit repayment",
    )?;
    check_inv(&tr_cap, op_cap, net_cap, "hwm_partial_repay")?;

    tr_cap.on_realized_pnl(432_000_000);
    op_cap += 432_000_000;
    net_cap += 432_000_000;
    // Pays remaining 3*E8 deficit; leftover 1.32*E8 fills Step 1 (1.12*E8) and splits 0.20*E8 across Step 2 (50/35/15)
    check(
        tr_cap.deficit_e8 == 0
            && tr_cap.sinking_fund_e8 == 122_000_000
            && tr_cap.vault_pending_e8 == 7_000_000
            && tr_cap.compound_e8 == 3_000_000,
        "HWM overflow resumes Step 1 sinking fund then spills to Step 2",
    )?;
    check_inv(&tr_cap, op_cap, net_cap, "hwm_recovered")?;
    Ok(())
}

#[test]
fn surgical_pruning_levels_0_1_2_exact_rules() -> TestResult {
    // Part A: Level 0 Anti-Stub (cost guard + Maker BBO 60s -> Taker PruneAntiStub)
    let dir0 = TempDirGuard::new("va3_p1_prune0")?;
    let mut r0 = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    r0.enable_vaults(dir0.0.as_path())?;
    r0.process_event(&ev_spec(1, "SOLUSDT", 100_000, 10_000_000))?;
    let mut t = open_long_pos(&mut r0, SEC, "SOLUSDT", 100 * E8_64, 20_000_000, false)?; // 0.2 SOL ($20 = 3.05% stub)
    t += 31 * 60 * SEC;
    // Cost too high: -$0.50 (> 0.15 * $0.525 = $0.07875) -> must NOT trigger Level 0
    r0.process_event(&ev_book(
        t,
        "SOLUSDT",
        97 * E8_64,
        97 * E8_64 + 100_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // Small cost: ~$0.015 <= $0.07875 -> Level 0 Maker BBO evict -> 60s later Taker close
    t += 5 * SEC;
    r0.process_event(&ev_book(
        t,
        "SOLUSDT",
        99 * E8_64 + 98_000_000,
        99 * E8_64 + 99_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    t += 60 * SEC;
    r0.process_event(&ev_book(
        t,
        "SOLUSDT",
        99 * E8_64 + 98_000_000,
        99 * E8_64 + 99_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    t += 5 * MS;
    r0.process_event(&ev_book(
        t,
        "SOLUSDT",
        99 * E8_64 + 98_000_000,
        99 * E8_64 + 99_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    let sum0 = r0.finish(0)?;
    check(
        sum0.global_max_abs_drift_e8 == 0 && sum0.portfolios[0].trades_closed == 1,
        "Level 0 closed 1 stub",
    )?;
    let tr0: VaultTradeRecord = serde_json::from_str(
        fs::read_to_string(dir0.0.join("M3_Ref/trades.jsonl"))?
            .lines()
            .next()
            .ok_or("missing tr0")?,
    )?;
    check(
        tr0.exit_reason == ExitReason::PruneAntiStub
            && tr0.prune_rule == PruneRule::AntiStub.as_str(),
        "Level 0 recorded ExitReason::PruneAntiStub and PruneRule::AntiStub",
    )?;
    let ev0 = fs::read_to_string(dir0.0.join("M3_Ref/events.jsonl"))?;
    check(
        ev0.contains("\"maker_bbo_evict\"") && ev0.contains("\"taker_fallback_close\""),
        "Level 0 emitted both maker_bbo_evict and taker_fallback_close",
    )?;

    // Part B: Level 1 Breakeven-Decay (> 8h & MAE > 120 bps -> +4.0 bps + funding, NO -10 bps @ 24h)
    let dir1 = TempDirGuard::new("va3_p1_prune1")?;
    let mut r1 = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    r1.enable_vaults(dir1.0.as_path())?;
    r1.process_event(&ev_spec(1, "SOLUSDT", 100_000, 10_000_000))?;
    let mut t1 = open_long_pos(&mut r1, SEC, "SOLUSDT", 100 * E8_64, 650_000_000, true)?;
    t1 += SEC;
    // Accrue +2.0 bps funding cost
    r1.process_event(&ev_fund(t1, "SOLUSDT", 0.0002, 100 * E8_64))?;
    // Dip to -150 bps at 2h (before 8h -> must NOT decay)
    t1 += 2 * HOUR;
    r1.process_event(&ev_book(
        t1,
        "SOLUSDT",
        98 * E8_64 + 50_000_000,
        98 * E8_64 + 51_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // At 8h+1min, still at -150 bps -> Level 1 requotes TP to +4.0 bps + accrued funding
    t1 += 6 * HOUR + 60 * SEC;
    r1.process_event(&ev_book(
        t1,
        "SOLUSDT",
        98 * E8_64 + 50_000_000,
        98 * E8_64 + 51_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // At 25h, price at -10 bps ($99.90) -> must NOT drop TP to -10 bps!
    t1 += 17 * HOUR;
    r1.process_event(&ev_book(
        t1,
        "SOLUSDT",
        99 * E8_64 + 90_000_000,
        99 * E8_64 + 91_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    r1.process_event(&ev_trade(
        t1 + 10 * MS,
        "SOLUSDT",
        Side::Long,
        99 * E8_64 + 91_000_000,
        1_000 * E8_64,
    ))?;
    // Recover to +7.0 bps ($100.07) -> fills the +4.0 bps + 2.0 bps funding Maker TP!
    let expected_shift = funding_tp_shift_e8((650_000_000_i128 * 100 * 2) / 10_000, 650_000_000);
    let expected_tp = 100 * E8_64 + 4_000_000 + expected_shift;
    t1 += 10 * SEC;
    r1.process_event(&ev_book(
        t1,
        "SOLUSDT",
        expected_tp + 100_000,
        expected_tp + 200_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    r1.process_event(&ev_trade(
        t1 + 10 * MS,
        "SOLUSDT",
        Side::Long,
        expected_tp + 200_000,
        1_000 * E8_64,
    ))?;
    let sum1 = r1.finish(0)?;
    check(
        sum1.global_max_abs_drift_e8 == 0 && sum1.portfolios[0].trades_closed == 1,
        "Level 1 closed 1 trade",
    )?;
    let tr1: VaultTradeRecord = serde_json::from_str(
        fs::read_to_string(dir1.0.join("M3_Ref/trades.jsonl"))?
            .lines()
            .next()
            .ok_or("missing tr1")?,
    )?;
    check(
        tr1.exit_reason == ExitReason::TakeProfitSv
            && tr1.prune_rule == PruneRule::BreakevenDecay.as_str()
            && tr1.exit_px_e8 == expected_tp
            && tr1.net_e8 > -100_000,
        &format!(
            "Level 1 must close via TakeProfitSv/BreakevenDecay at exact breakeven+funding px={}, got px={} net={}",
            expected_tp, tr1.exit_px_e8, tr1.net_e8
        ),
    )?;

    // Part C: Level 2 Emergency 1-to-1 (anti-regression 6h/350 vs DistLiq<=10% & 24h/600bps + cooldown 15m)
    let dir2 = TempDirGuard::new("va3_p1_prune2")?;
    let mut r2 = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    r2.enable_vaults(dir2.0.as_path())?;
    r2.process_event(&ev_spec(1, "SOLUSDT", 100_000, 10_000_000))?;
    r2.process_event(&ev_spec(2, "AVAXUSDT", 100_000, 10_000_000))?;
    let mut t2 = SEC;
    // Build > $25 sinking fund via 45 profitable +16 bps TakeProfitSv trades on SOLUSDT
    for _ in 0..45 {
        t2 = open_long_pos(&mut r2, t2, "SOLUSDT", 100 * E8_64, 1_000_000_000, true)?;
        t2 += 2 * SEC;
        r2.process_event(&ev_obbo(
            t2,
            "SOLUSDT",
            100 * E8_64 + 17_000_000,
            100 * E8_64 + 18_000_000,
        ))?;
        r2.process_event(&ev_book(
            t2,
            "SOLUSDT",
            100 * E8_64 + 17_000_000,
            100 * E8_64 + 18_000_000,
            20 * E8_64,
            20 * E8_64,
        ))?;
        r2.process_event(&ev_trade(
            t2 + 10 * MS,
            "SOLUSDT",
            Side::Long,
            100 * E8_64 + 18_000_000,
            1_000 * E8_64,
        ))?;
        t2 += 70 * SEC;
    }
    // Open two non-stub positions (fill_ratio ~ 18.3% >= 15%): SOLUSDT and AVAXUSDT
    t2 = open_long_pos(&mut r2, t2, "SOLUSDT", 100 * E8_64, 120_000_000, false)?;
    t2 += 10 * SEC;
    t2 = open_long_pos(&mut r2, t2, "AVAXUSDT", 100 * E8_64, 120_000_000, false)?;
    // Anti-regression: 6h / 350 bps (Dist.Liq ~ 15.95%) -> must NOT prune!
    t2 += 6 * HOUR;
    r2.process_event(&ev_book(
        t2,
        "SOLUSDT",
        96 * E8_64 + 50_000_000,
        96 * E8_64 + 51_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    r2.process_event(&ev_book(
        t2 + SEC,
        "AVAXUSDT",
        96 * E8_64 + 50_000_000,
        96 * E8_64 + 51_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // At 23h (< 24h): AVAX hits -700 bps (Dist.Liq=12.45% > 10%, age < 24h -> waits for 24h mark)
    t2 += 17 * HOUR;
    r2.process_event(&ev_book(
        t2,
        "AVAXUSDT",
        93 * E8_64,
        93 * E8_64 + 100_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // At 25h (>= 24h): SOL drops to -995 bps (Dist.Liq=9.50%) -> BOTH qualify; 1-to-1 picks SOL
    t2 += 2 * HOUR;
    r2.process_event(&ev_book(
        t2,
        "SOLUSDT",
        90 * E8_64 + 5_000_000,
        90 * E8_64 + 6_000_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    // Release SOL TakerClose (+5ms) and try AVAX within 15m cooldown (+10s -> must be blocked!)
    let mut mid_prunes: Vec<String> = Vec::new();
    let mut rec_mid = |tr: &ClosedTradeRecord| {
        if tr.exit_reason == ExitReason::PruneEmergency {
            mid_prunes.push(tr.symbol.clone());
        }
        Ok(())
    };
    r2.process_event_with(
        &ev_book(
            t2 + 5 * MS,
            "SOLUSDT",
            90 * E8_64 + 5_000_000,
            90 * E8_64 + 6_000_000,
            20 * E8_64,
            20 * E8_64,
        ),
        &mut rec_mid,
    )?;
    r2.process_event_with(
        &ev_book(
            t2 + 10 * SEC,
            "AVAXUSDT",
            93 * E8_64,
            93 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        ),
        &mut rec_mid,
    )?;
    check(
        mid_prunes == vec!["SOLUSDT".to_string()],
        &format!(
            "Before cooldown expires, only lowest Dist.Liq (SOLUSDT) must be pruned, got {:?}",
            mid_prunes
        ),
    )?;
    // After 15m cooldown (+910s), AVAX now prunes
    t2 += 910 * SEC;
    r2.process_event(&ev_book(
        t2,
        "AVAXUSDT",
        93 * E8_64,
        93 * E8_64 + 100_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    r2.process_event(&ev_book(
        t2 + 5 * MS,
        "AVAXUSDT",
        93 * E8_64,
        93 * E8_64 + 100_000,
        20 * E8_64,
        20 * E8_64,
    ))?;
    let sum2 = r2.finish(0)?;
    check(sum2.global_max_abs_drift_e8 == 0, "Level 2 drift must be 0")?;
    let trades2: Vec<VaultTradeRecord> = fs::read_to_string(dir2.0.join("M3_Ref/trades.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let emg: Vec<&VaultTradeRecord> = trades2
        .iter()
        .filter(|tr| tr.exit_reason == ExitReason::PruneEmergency)
        .collect();
    check(
        emg.len() == 2
            && emg[0].symbol == "SOLUSDT"
            && emg[1].symbol == "AVAXUSDT"
            && emg.iter().all(|t| t.prune_rule == PruneRule::Emergency.as_str()),
        &format!(
            "Level 2 must prune SOLUSDT first (lowest Dist.Liq) and AVAXUSDT only after 15m cooldown, got {:?}",
            emg
        ),
    )?;
    Ok(())
}

#[test]
fn m3_c01_imbalance_and_loose_cap() -> TestResult {
    // 3L allowed at base score 0.48
    check(
        M3_POLICY
            .check_entry(&clean_sig(Side::Long, 0.48), 2, 0, false)
            .is_ok(),
        "3L allowed",
    )?;
    // 4L requires 0.48 * (1 + 0.20 * (3 - 2)) = 0.576 (closes C01!)
    check(
        M3_POLICY.check_entry(&clean_sig(Side::Long, 0.55), 3, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::SlotCap,
                is_imbalance_penalty: true,
            }),
        "C01: 4L at 0.55 < 0.576 must veto as imbalance_penalty",
    )?;
    check(
        M3_POLICY
            .check_entry(&clean_sig(Side::Long, 0.60), 3, 0, false)
            .is_ok(),
        "4L at 0.60 passes",
    )?;
    // Loose directional cap: |N_L - N_S| > 4 or same_side >= 5 vetoes even with score 0.95
    check(
        M3_POLICY.check_entry(&clean_sig(Side::Long, 0.95), 4, 0, false)
            == Err(EntryVeto {
                layer: VetoLayer::SlotCap,
                is_imbalance_penalty: false,
            }),
        "|N_L - N_S| > 4 vetoed",
    )?;
    check(
        M3_POLICY.check_entry(&clean_sig(Side::Long, 0.95), 5, 2, false)
            == Err(EntryVeto {
                layer: VetoLayer::SlotCap,
                is_imbalance_penalty: false,
            }),
        "same_side >= 5 vetoed",
    )?;
    // Hedging opposite side always allowed
    check(
        M3_POLICY
            .check_entry(&clean_sig(Side::Short, -0.48), 4, 0, false)
            .is_ok(),
        "hedging Short allowed",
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
        evs.push(serde_json::to_string(&ev_spec(i as i64 + 1, s, *tk, *st)).unwrap_or_default());
    }
    let j = |e: LiveEvent| serde_json::to_string(&e).unwrap_or_default();
    evs.push(j(ev_spec(13, "BTCUSDT", 10_000_000, 100_000)));
    evs.push("{malformed_golden_line_1".into());
    evs.push(j(ev_obbo(SEC, "BTCUSDT", 50_000 * E8_64, 50_001 * E8_64)));
    evs.push(j(ev_otrade(
        SEC + 10 * MS,
        "BTCUSDT",
        Side::Long,
        50_000 * E8_64,
        5 * E8_64,
    )));
    evs.extend([
        j(ev_book(
            2 * SEC,
            "SOLUSDT",
            150 * E8_64,
            150 * E8_64 + 1_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_book(
            3 * SEC,
            "SOLUSDT",
            150 * E8_64 + 30_000_000,
            150 * E8_64 + 31_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_book(
            4 * SEC,
            "SOLUSDT",
            150 * E8_64,
            150 * E8_64 + 1_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_obbo(
            4 * SEC + 5 * MS,
            "SOLUSDT",
            150 * E8_64 + 4_500_000,
            150 * E8_64 + 5_500_000,
        )),
        j(ev_otrade(
            4 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8_64 + 5_000_000,
            50 * E8_64,
        )),
        j(ev_book(
            4 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8_64,
            150 * E8_64 + 1_000_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            4 * SEC + 25 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8_64 + 1_000_000,
            60 * E8_64,
        )),
        j(ev_book(
            4 * SEC + 40 * MS,
            "SOLUSDT",
            150 * E8_64,
            150 * E8_64 + 1_000_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            4 * SEC + 50 * MS,
            "SOLUSDT",
            Side::Short,
            150 * E8_64,
            100 * E8_64 + 10_000_000,
        )),
        j(ev_book(
            4 * SEC + 70 * MS,
            "SOLUSDT",
            150 * E8_64,
            150 * E8_64 + 1_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_trade(
            4 * SEC + 80 * MS,
            "SOLUSDT",
            Side::Short,
            150 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            4 * SEC + 100 * MS,
            "SOLUSDT",
            150 * E8_64 + 2_000_000,
            150 * E8_64 + 3_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_book(
            6 * SEC,
            "SOLUSDT",
            150 * E8_64 + 11_000_000,
            150 * E8_64 + 12_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_trade(
            6 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8_64 + 12_000_000,
            50 * E8_64,
        )),
        j(ev_book(
            8 * SEC,
            "SOLUSDT",
            150 * E8_64 + 26_000_000,
            150 * E8_64 + 27_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_trade(
            8 * SEC + 10 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8_64 + 27_000_000,
            50 * E8_64,
        )),
        j(ev_book(
            10 * SEC,
            "SOLUSDT",
            150 * E8_64 + 14_000_000,
            150 * E8_64 + 15_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_book(
            10 * SEC + 20 * MS,
            "SOLUSDT",
            150 * E8_64 + 14_000_000,
            150 * E8_64 + 15_000_000,
            10 * E8_64,
            10 * E8_64,
        )),
        j(ev_trade(
            10 * SEC + 30 * MS,
            "SOLUSDT",
            Side::Long,
            150 * E8_64 + 16_000_000,
            50 * E8_64,
        )),
        j(ev_book(
            20 * SEC,
            "SUIUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            21 * SEC,
            "SUIUSDT",
            2 * E8_64 + 70_000,
            2 * E8_64 + 80_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            22 * SEC,
            "SUIUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_obbo(
            22 * SEC + 5 * MS,
            "SUIUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
        )),
        j(ev_book(
            22 * SEC + 20 * MS,
            "SUIUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            200 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            22 * SEC + 25 * MS,
            "SUIUSDT",
            Side::Long,
            2 * E8_64 + 10_000,
            200 * E8_64,
        )),
        j(ev_book(
            22 * SEC + 40 * MS,
            "SUIUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            200 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            22 * SEC + 50 * MS,
            "SUIUSDT",
            Side::Short,
            2 * E8_64,
            500 * E8_64,
        )),
        j(ev_fund(23 * SEC, "SUIUSDT", 0.0001, 2 * E8_64)),
        j(ev_book(
            24 * SEC,
            "SUIUSDT",
            2 * E8_64 - 940_000,
            2 * E8_64 - 930_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            26 * SEC,
            "SUIUSDT",
            2 * E8_64 - 940_000,
            2 * E8_64 - 930_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            26 * SEC + 50 * MS,
            "SUIUSDT",
            2 * E8_64 - 940_000,
            2 * E8_64 - 930_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            30 * SEC,
            "SUIUSDT",
            2 * E8_64 + 180_000,
            2 * E8_64 + 190_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_trade(
            30 * SEC + 10 * MS,
            "SUIUSDT",
            Side::Long,
            2 * E8_64 + 200_000,
            500 * E8_64,
        )),
        j(ev_book(
            40 * SEC,
            "AVAXUSDT",
            30 * E8_64,
            30 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            41 * SEC,
            "AVAXUSDT",
            30 * E8_64 + 6_000_000,
            30 * E8_64 + 6_100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            42 * SEC,
            "AVAXUSDT",
            30 * E8_64,
            30 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_obbo(
            42 * SEC + 5 * MS,
            "AVAXUSDT",
            29 * E8_64 + 90_000_000,
            29 * E8_64 + 90_100_000,
        )),
        j(ev_otrade(
            42 * SEC + 10 * MS,
            "AVAXUSDT",
            Side::Short,
            29 * E8_64 + 90_000_000,
            100 * E8_64,
        )),
        j(ev_book(
            42 * SEC + 20 * MS,
            "AVAXUSDT",
            30 * E8_64,
            30 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            42 * SEC + 25 * MS,
            "AVAXUSDT",
            Side::Long,
            30 * E8_64 + 100_000,
            100 * E8_64,
        )),
        j(ev_book(
            42 * SEC + 40 * MS,
            "AVAXUSDT",
            30 * E8_64,
            30 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            42 * SEC + 50 * MS,
            "AVAXUSDT",
            Side::Short,
            30 * E8_64,
            200 * E8_64,
        )),
        j(ev_book(
            46 * SEC,
            "AVAXUSDT",
            23 * E8_64 + 90_000_000,
            24 * E8_64,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            50 * SEC,
            "XRPUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            51 * SEC,
            "XRPUSDT",
            2 * E8_64 + 400_000,
            2 * E8_64 + 410_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            52 * SEC,
            "XRPUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_obbo(
            52 * SEC + 5 * MS,
            "XRPUSDT",
            2 * E8_64 + 60_000,
            2 * E8_64 + 70_000,
        )),
        j(ev_otrade(
            52 * SEC + 10 * MS,
            "XRPUSDT",
            Side::Long,
            2 * E8_64 + 65_000,
            200 * E8_64,
        )),
        j(ev_book(
            52 * SEC + 20 * MS,
            "XRPUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            200 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            52 * SEC + 25 * MS,
            "XRPUSDT",
            Side::Long,
            2 * E8_64 + 10_000,
            200 * E8_64,
        )),
        j(ev_book(
            52 * SEC + 40 * MS,
            "XRPUSDT",
            2 * E8_64,
            2 * E8_64 + 10_000,
            200 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            52 * SEC + 50 * MS,
            "XRPUSDT",
            Side::Short,
            2 * E8_64,
            500 * E8_64,
        )),
        j(ev_book(
            53 * SEC,
            "XRPUSDT",
            2 * E8_64 - 1_400_000,
            2 * E8_64 - 1_390_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            55 * SEC,
            "XRPUSDT",
            2 * E8_64 - 1_400_000,
            2 * E8_64 - 1_390_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            55 * SEC + 50 * MS,
            "XRPUSDT",
            2 * E8_64 - 1_400_000,
            2 * E8_64 - 1_390_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            60 * SEC,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            61 * SEC,
            "LINKUSDT",
            15 * E8_64 + 3_000_000,
            15 * E8_64 + 3_100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            62 * SEC,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_obbo(
            62 * SEC + 5 * MS,
            "LINKUSDT",
            15 * E8_64 + 400_000,
            15 * E8_64 + 500_000,
        )),
        j(ev_otrade(
            62 * SEC + 10 * MS,
            "LINKUSDT",
            Side::Long,
            15 * E8_64 + 450_000,
            80 * E8_64,
        )),
        j(ev_book(
            62 * SEC + 20 * MS,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            62 * SEC + 25 * MS,
            "LINKUSDT",
            Side::Long,
            15 * E8_64 + 100_000,
            100 * E8_64,
        )),
        j(ev_book(
            62 * SEC + 40 * MS,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_obbo(
            63 * SEC,
            "LINKUSDT",
            14 * E8_64 + 99_800_000,
            14 * E8_64 + 99_900_000,
        )),
        j(ev_otrade(
            63 * SEC + 5 * MS,
            "LINKUSDT",
            Side::Short,
            14 * E8_64 + 99_800_000,
            200 * E8_64,
        )),
        j(ev_book(
            63 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_obbo(
            64 * SEC,
            "LINKUSDT",
            14 * E8_64 + 95_000_000,
            14 * E8_64 + 95_100_000,
        )),
        j(ev_book(
            64 * SEC + 10 * MS,
            "LINKUSDT",
            15 * E8_64,
            15 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_book(
            65 * SEC + 500 * MS,
            "LINKUSDT",
            15 * E8_64 + 500_000,
            15 * E8_64 + 600_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            80 * SEC,
            "NEARUSDT",
            5 * E8_64,
            5 * E8_64 + 1_000_000,
            50 * E8_64,
            E8_64,
        )),
        j(ev_trade(
            80 * SEC + 10 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8_64 + 1_000_000,
            50 * E8_64,
        )),
        j(ev_obbo(82 * SEC, "BTCUSDT", 50_000 * E8_64, 50_001 * E8_64)),
        j(ev_obbo(83 * SEC, "BTCUSDT", 49_900 * E8_64, 49_901 * E8_64)),
        j(ev_otrade(
            83 * SEC + 5 * MS,
            "BTCUSDT",
            Side::Short,
            49_900 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            83 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8_64,
            5 * E8_64 + 100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            84 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8_64 + 1_000_000,
            5 * E8_64 + 1_100_000,
            20 * E8_64,
            20 * E8_64,
        )),
        j(ev_book(
            85 * SEC + 20 * MS,
            "NEARUSDT",
            5 * E8_64,
            5 * E8_64 + 100_000,
            100 * E8_64,
            E8_64,
        )),
        j(ev_obbo(
            85 * SEC + 25 * MS,
            "NEARUSDT",
            5 * E8_64 + 200_000,
            5 * E8_64 + 300_000,
        )),
        j(ev_otrade(
            85 * SEC + 30 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8_64 + 250_000,
            50 * E8_64,
        )),
        j(ev_trade(
            85 * SEC + 35 * MS,
            "NEARUSDT",
            Side::Long,
            5 * E8_64 + 100_000,
            100 * E8_64,
        )),
        j(ev_obbo(98 * SEC, "BTCUSDT", 50_000 * E8_64, 50_001 * E8_64)),
        j(ev_otrade(
            98 * SEC + 5 * MS,
            "BTCUSDT",
            Side::Long,
            50_000 * E8_64,
            100 * E8_64,
        )),
        j(ev_book(
            100 * SEC,
            "DOGEUSDT",
            E8_64,
            E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            101 * SEC,
            "DOGEUSDT",
            E8_64 + 200_000,
            E8_64 + 210_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_book(
            102 * SEC,
            "DOGEUSDT",
            E8_64,
            E8_64 + 10_000,
            50 * E8_64,
            50 * E8_64,
        )),
        j(ev_obbo(
            102 * SEC + 5 * MS,
            "DOGEUSDT",
            E8_64 + 30_000,
            E8_64 + 40_000,
        )),
        j(ev_otrade(
            102 * SEC + 10 * MS,
            "DOGEUSDT",
            Side::Long,
            E8_64 + 35_000,
            200 * E8_64,
        )),
        j(ev_book(
            102 * SEC + 20 * MS,
            "DOGEUSDT",
            E8_64,
            E8_64 + 10_000,
            300 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            102 * SEC + 25 * MS,
            "DOGEUSDT",
            Side::Long,
            E8_64 + 10_000,
            300 * E8_64,
        )),
        j(ev_book(
            102 * SEC + 40 * MS,
            "DOGEUSDT",
            E8_64,
            E8_64 + 10_000,
            300 * E8_64,
            5 * E8_64,
        )),
        j(ev_trade(
            102 * SEC + 50 * MS,
            "DOGEUSDT",
            Side::Short,
            E8_64,
            600 * E8_64,
        )),
    ]);
    for sec in [135, 170, 210, 250, 283, 285] {
        evs.push(j(ev_book(
            sec * SEC,
            "DOGEUSDT",
            E8_64 + 10_000,
            E8_64 + 20_000,
            50 * E8_64,
            50 * E8_64,
        )));
    }
    evs.push("not_json_golden_line_2".into());
    evs.push(j(ev_book(
        286 * SEC,
        "DOGEUSDT",
        E8_64 + 20_000,
        E8_64 + 30_000,
        50 * E8_64,
        50 * E8_64,
    )));
    evs.join("\n") + "\n"
}

#[test]
fn golden_parity_frozen_m0_m1_m2_and_m3_5tiers_vaults() -> TestResult {
    let dir = TempDirGuard::new("va3_p1_golden")?;
    let tape_p = dir.0.join("golden.ndjson");
    fs::write(&tape_p, build_golden_tape())?;

    // 1. Default mode (100,200,1000,2000, no --vault-dir) -> V4.1 36 portfolios (9x4) & M3_Ref parity
    let p_def = dir.0.join("pulses_def.jsonl");
    let s_def = dir.0.join("summary_def.json");
    let t_def = dir.0.join("trades_def.jsonl");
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
        p_def.to_str().ok_or("p")?,
        "--summary-json",
        s_def.to_str().ok_or("s")?,
        "--trades-jsonl",
        t_def.to_str().ok_or("t")?,
    ])?;
    let sum_def: AblationSummary = serde_json::from_str(&fs::read_to_string(&s_def)?)?;
    check(
        sum_def.global_max_abs_drift_e8 == 0
            && sum_def.portfolios.len() == 44
            && sum_def.m_cum_ref == 329,
        "default 44 portfolios (11 arms x 4 tiers), m_cum_ref=329, zero drift",
    )?;
    for arm in ArmId::ALL {
        for tier in CapitalTier::ALL {
            check(
                sum_def
                    .portfolios
                    .iter()
                    .any(|x| x.arm == arm && x.tier == tier),
                &format!("missing default portfolio for {:?} {:?}", arm, tier),
            )?;
        }
    }
    let m3_trade_lines = fs::read_to_string(&t_def)?
        .lines()
        .filter(|l| l.contains("\"M3Ref\""))
        .count();
    check(
        m3_trade_lines == 12,
        &format!(
            "M3Ref must have 12 trades (3 x 4 tiers) in trades_def.jsonl, got {}",
            m3_trade_lines
        ),
    )?;
    for arm in [ArmId::M3Ref, ArmId::M4Ref] {
        for tier in CapitalTier::ALL {
            let p = sum_def
                .portfolios
                .iter()
                .find(|x| x.arm == arm && x.tier == tier)
                .ok_or("missing V4.1 ref default portfolio")?;
            check(
                p.trades_closed == 3
                    && p.liquidations_count == 0
                    && p.funding_e8 == 0
                    && p.max_abs_drift_e8 == 0,
                &format!("default Ref check mismatch for {:?} {:?}", arm, tier),
            )?;
        }
        let p2k = sum_def
            .portfolios
            .iter()
            .find(|x| x.arm == arm && x.tier == CapitalTier::tier2000())
            .ok_or("missing tier2000 ref portfolio")?;
        check(
            p2k.wallet_e8 == 199_596_107_060
                && p2k.equity_mtm_e8 == 199_596_107_060
                && p2k.realized_net_e8 == -403_892_940
                && p2k.fees_e8 == 93_092_940
                && p2k.funding_e8 == 0
                && p2k.trades_closed == 3
                && p2k.liquidations_count == 0
                && p2k.queue_aborts_count == 2
                && p2k.max_abs_drift_e8 == 0,
            &format!("default Tier2000 parity mismatch for {:?}", arm),
        )?;
    }
    for p in &sum_def.portfolios {
        check(p.max_abs_drift_e8 == 0, "all V4.1 portfolios zero drift")?;
        let is_cycle = !matches!(p.arm, ArmId::M3Ref | ArmId::M1Ref | ArmId::M4Ref);
        check(
            p.cycle_flush.is_some() == is_cycle,
            "CycleFlush telemetry attached iff Cycle arm",
        )?;
    }

    // 1b. Explicit 2-tier (64,2000) -> 18 portfolios & exact frozen Tier64/Tier2000 golden parity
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
    let sum_64: AblationSummary = serde_json::from_str(&fs::read_to_string(&s_64)?)?;
    check(
        sum_64.global_max_abs_drift_e8 == 0
            && sum_64.portfolios.len() == 22
            && sum_64.m_cum_ref == 329,
        "explicit 2-tier 22 portfolios, m_cum_ref=329, zero drift",
    )?;
    let m3_trade_lines_64 = fs::read_to_string(&t_64)?
        .lines()
        .filter(|l| l.contains("\"M3Ref\""))
        .count();
    check(
        m3_trade_lines_64 == 6,
        &format!(
            "M3Ref must have 6 trades in trades_64.jsonl, got {}",
            m3_trade_lines_64
        ),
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
        ),
    ];
    for (arm, tier, w, net, fee, fund, tr_c, liq, qa) in expected {
        let p = sum_64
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
                && p.max_abs_drift_e8 == 0,
            &format!("V4.1 Ref parity mismatch for {:?} {:?}", arm, tier),
        )?;
    }

    // 2. 5 tiers + isolated --vault-dir -> 45 portfolios, 9 vaults, M3_Ref isolated & exact accounting identity
    let v_dir = dir.0.join("vaults");
    let p_v = dir.0.join("pulses_5.jsonl");
    let s_v = dir.0.join("summary_5.json");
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
        p_v.to_str().ok_or("pv")?,
        "--summary-json",
        s_v.to_str().ok_or("sv")?,
    ])?;
    let sum_all: VaultSummaryAll =
        serde_json::from_str(&fs::read_to_string(v_dir.join("summary_all.json"))?)?;
    check(
        sum_all.global_max_abs_drift_e8 == 0
            && sum_all.summary.m_cum_ref == 329
            && sum_all.summary.portfolios.len() == 55
            && sum_all.arm_vaults.len() == 11,
        "5-tier summary_all must hold 55 portfolios, 11 vaults, m_cum_ref=329, 0 drift",
    )?;
    let latest: VaultLatestState =
        serde_json::from_str(&fs::read_to_string(v_dir.join("latest_state.json"))?)?;
    check(
        latest.snapshots.len() == 55 && latest.global_max_abs_drift_e8 == 0,
        "latest_state 55 snaps",
    )?;

    let m3_dir = v_dir.join("M3_Ref");
    let m3_sum: VaultArmSummary =
        serde_json::from_str(&fs::read_to_string(m3_dir.join("summary.json"))?)?;
    check(
        m3_sum.tiers.len() == 5 && m3_sum.treasury_tiers.len() == 5 && m3_sum.max_abs_drift_e8 == 0,
        "M3_Ref 5 tiers",
    )?;
    let mut tt_map: BTreeMap<CapitalTier, i128> = BTreeMap::new();
    for tt in &m3_sum.treasury_tiers {
        tt_map.insert(tt.tier, tt.vault_locked_e8);
    }
    for t in &m3_sum.tiers {
        let vl = *tt_map.get(&t.tier).ok_or("missing tt")?;
        check(
            t.wallet_e8 + vl - t.tier.initial_wallet_e8() == t.realized_net_e8
                && t.max_abs_drift_e8 == 0,
            "M3_Ref accounting identity op_wallet + vault_locked - w0 == realized_net",
        )?;
    }
    for fn_name in ["trades.jsonl", "events.jsonl", "regime_1m.jsonl"] {
        for line in fs::read_to_string(m3_dir.join(fn_name))?
            .lines()
            .filter(|l| !l.trim().is_empty())
        {
            let v: serde_json::Value = serde_json::from_str(line)?;
            check(
                v["arm"] == "M3Ref",
                "zero cross-contamination in M3_Ref vault",
            )?;
        }
    }
    let _: Vec<VaultTradeRecord> = fs::read_to_string(m3_dir.join("trades.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let _: Vec<VaultEventRecord> = fs::read_to_string(m3_dir.join("events.jsonl"))?
        .lines()
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let _ = json!({"verified": true});
    Ok(())
}
