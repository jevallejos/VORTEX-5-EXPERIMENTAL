use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::application::ablation_fifo::{
    FifoDualClockEngine, OrderIntent, OrderRequest, WireAction,
};
use vortex_alfa::application::ablation_ledger::PortfolioLedger;
use vortex_alfa::application::ablation_metrics::{
    build_arm_snapshot, AblationPulse, AblationSummary, MarkoutTracker, RingQuantileBuffer,
};
use vortex_alfa::application::ablation_runner::AblationRunner;
use vortex_alfa::application::ablation_telemetry::{calc_liq_px_e8, ClosedTradeRecord};
use vortex_alfa::domain::arms::common_layers::check_anti_loss_layers;
use vortex_alfa::domain::arms::{policy_for, ArmPolicy, ArmSpec, EntryVeto, ExitMode, SymbolMask};
use vortex_alfa::domain::fees::{leg_fee_e8, FeeSchedule};
use vortex_alfa::domain::signals::ablation_exits::{
    can_amend_resting_order, green_opt_entry_passes, green_opt_tp_bps,
    should_abort_green_opt_queue, should_abort_resting_queue, SprtTracker, ESCAPE_MAKER_TIMEOUT_NS,
    K_PERSIST_NS, TAU_MAX_NS,
};
use vortex_alfa::domain::signals::ablation_signals::{CausalHawkesState, SignalEngine};
use vortex_alfa::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, ExitReason, InstrumentSpecE8, LiveEvent, QueueAbortReason,
    VetoLayer, MAX_LONG_SLOTS, MAX_SHORT_SLOTS, MAX_TOTAL_SLOTS,
};
use vortex_alfa::domain::types::{NotionalE8, Side, SCALE_E8};
use vortex_alfa::interfaces::cli::run_cli;

type TestResult = Result<(), Box<dyn Error>>;
const E8: i64 = SCALE_E8 as i64;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}
impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("va3_{prefix}_{}_{id}", std::process::id()));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}
impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn check(cond: bool, msg: &str) -> TestResult {
    if !cond {
        return Err(msg.into());
    }
    Ok(())
}

fn check_close(actual: f64, expected: f64, tol: f64, label: &str) -> TestResult {
    if !actual.is_finite() || (actual - expected).abs() > tol {
        return Err(format!("{label}: actual={actual}, expected={expected}, tol={tol}").into());
    }
    Ok(())
}

fn clean_sig(side: Side, score_3f: f64) -> EntrySignal {
    EntrySignal {
        symbol: "SOLUSDT".to_string(),
        side,
        score_3f,
        ofi_l1: side.sign_f64() * 0.5,
        tfi_5s: side.sign_f64() * 0.5,
        l2_geom: side.sign_f64() * 0.5,
        u_bps: 0.0,
        binance_tfi_5s: 0.0,
        eta_t: 0.2,
        deta_dt: 0.0,
        r_signed: 0.0,
        spread_bps: 1.0,
        sigma_60s_bps: 15.0,
        u_btc_10s_bps: 0.0,
        tfi_btc_5s: 0.0,
        bid_e8: 100 * E8,
        ask_e8: 100 * E8 + 1_000_000,
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
    }
}

fn place_req(sym: &str, side: Side, px_e8: i64, qty_e8: i64, post_only: bool) -> WireAction {
    WireAction::Place(OrderRequest {
        symbol: sym.to_string(),
        side,
        price_e8: px_e8,
        qty_e8,
        post_only,
        intent: OrderIntent::Entry,
    })
}

#[test]
fn t1_dual_clock_causality_and_inflight_vulnerability() -> TestResult {
    let mut eng = FifoDualClockEngine::new(4.0);
    let b = [[100 * E8, 10 * E8]];
    let a = [[101 * E8, 10 * E8]];
    eng.on_book("SOLUSDT", 0, 0, &b, &a);

    let oid1 = eng.submit(place_req("SOLUSDT", Side::Long, 100 * E8, E8, true), 0, 0);
    eng.on_book("SOLUSDT", 5_000_000, 3_999_999, &b, &a);
    check(
        eng.resting_entry_count() == 0 && eng.in_flight_len() == 1,
        "must wait for exch_ns",
    )?;

    let f0 = eng.on_trade("SOLUSDT", 3_999_999, 5_000_000, Side::Short, 99 * E8, E8);
    check(
        f0.is_empty() && eng.resting_entry_count() == 0,
        "must wait for recv_ns",
    )?;

    eng.on_book("SOLUSDT", 4_000_000, 4_000_000, &b, &a);
    check(
        eng.resting_entry_count() == 1 && eng.in_flight_len() == 0,
        "released at (4ms, 4ms)",
    )?;

    eng.submit(WireAction::Cancel { order_id: oid1 }, 4_000_000, 4_000_000);
    let f1 = eng.on_trade(
        "SOLUSDT",
        6_000_000,
        6_000_000,
        Side::Short,
        100 * E8,
        11 * E8,
    );
    check(
        f1.len() == 1 && f1[0].order_id == oid1 && f1[0].qty_e8 == E8,
        "filled in cancel flight",
    )?;

    let oid2 = eng.submit(
        place_req("SOLUSDT", Side::Long, 100 * E8, 2 * E8, true),
        10_000_000,
        10_000_000,
    );
    eng.on_book("SOLUSDT", 14_000_000, 14_000_000, &b, &a);
    eng.submit(
        WireAction::Cancel { order_id: oid2 },
        14_000_000,
        14_000_000,
    );
    eng.on_book("SOLUSDT", 18_000_000, 17_999_999, &b, &a);
    check(
        eng.resting_entry_count() == 1,
        "cancel held until both clocks >= 18ms",
    )?;
    eng.on_book("SOLUSDT", 18_000_000, 18_000_000, &b, &a);
    check(
        eng.resting_entry_count() == 0,
        "cancel completed at (18ms, 18ms)",
    )?;
    Ok(())
}

#[test]
fn t2_conservative_fifo_l1_queue_partial_postonly_and_price() -> TestResult {
    let mut eng = FifoDualClockEngine::new(4.0);
    let b0 = [[100 * E8, 10 * E8]];
    let a0 = [[101 * E8, 10 * E8]];
    eng.on_book("SOLUSDT", 0, 0, &b0, &a0);

    eng.submit(place_req("SOLUSDT", Side::Long, 101 * E8, E8, true), 0, 0);
    eng.submit(place_req("SOLUSDT", Side::Short, 100 * E8, E8, true), 0, 0);
    eng.on_book("SOLUSDT", 4_000_000, 4_000_000, &b0, &a0);
    check(
        eng.resting_entry_count() == 0,
        "post-only crossing book rejected",
    )?;

    eng.submit(
        place_req("SOLUSDT", Side::Long, 100 * E8, 5 * E8, true),
        4_000_000,
        4_000_000,
    );
    eng.on_book("SOLUSDT", 8_000_000, 8_000_000, &b0, &a0);
    let r0 = eng.resting_for_symbol("SOLUSDT");
    check(
        r0.len() == 1 && r0[0].q_ahead_e8 == 10 * E8,
        "joined with q_ahead=10",
    )?;

    eng.on_book("SOLUSDT", 9_000_000, 9_000_000, &[[100 * E8, 4 * E8]], &a0);
    check(
        eng.resting_for_symbol("SOLUSDT")[0].q_ahead_e8 == 4 * E8,
        "shrink -> 4",
    )?;
    eng.on_book(
        "SOLUSDT",
        10_000_000,
        10_000_000,
        &[[100 * E8, 9 * E8]],
        &a0,
    );
    check(
        eng.resting_for_symbol("SOLUSDT")[0].q_ahead_e8 == 4 * E8,
        "replenish stays 4",
    )?;

    let fills = eng.on_trade(
        "SOLUSDT",
        11_000_000,
        11_000_000,
        Side::Short,
        100 * E8,
        6 * E8,
    );
    check(fills.len() == 1, "partial fill expected")?;
    check(
        fills[0].qty_e8 == 2 * E8 && fills[0].price_e8 == 100 * E8 && !fills[0].is_taker,
        "fill 2.0 at P_q",
    )?;
    let rem = eng.resting_for_symbol("SOLUSDT");
    check(
        rem.len() == 1 && rem[0].rem_qty_e8 == 3 * E8 && rem[0].q_ahead_e8 == 0,
        "rem=3, q_ahead=0",
    )?;

    let fills2 = eng.on_trade(
        "SOLUSDT",
        12_000_000,
        12_000_000,
        Side::Short,
        99 * E8,
        5 * E8,
    );
    check(
        fills2.len() == 1 && fills2[0].qty_e8 == 3 * E8 && fills2[0].price_e8 == 100 * E8,
        "cross fill at P_q",
    )?;
    Ok(())
}

#[test]
fn t3_i128_accounting_1000_fills_funding_isolated_liq_eof_zero_drift() -> TestResult {
    let mut l = PortfolioLedger::new(ArmId::M1Ref, CapitalTier::tier2000());
    let sched = FeeSchedule::bybit_vip0();
    let mut exp_fees = 0i128;

    for i in 0..1000_u64 {
        let side = if i % 2 == 0 { Side::Long } else { Side::Short };
        let taker_in = i % 5 == 0;
        let taker_out = i % 3 == 0;
        let epx = (100 + (i as i64 % 7)) * E8;
        let delta = if i % 4 == 0 { -50_000_000 } else { 80_000_000 };
        let xpx = epx + side.sign_i128() as i64 * delta;
        let qty = 2 * E8;

        let n_in = NotionalE8::new(InstrumentSpecE8::notional_e8(epx, qty))?;
        let n_out = NotionalE8::new(InstrumentSpecE8::notional_e8(xpx, qty))?;
        exp_fees += leg_fee_e8(n_in, sched.leg_bps(taker_in))?;
        exp_fees += leg_fee_e8(n_out, sched.leg_bps(taker_out))?;

        l.apply_entry_fill("SOLUSDT", side, epx, qty, taker_in, (i as i64) * 1_000_000)?;
        check(l.drift_e8()? == 0, "drift after entry")?;
        l.apply_exit_fill(
            "SOLUSDT",
            xpx,
            qty,
            taker_out,
            (i as i64) * 1_000_000 + 500,
            ExitReason::TakeProfitSv,
        )?;
        check(l.drift_e8()? == 0, "drift after exit")?;
    }
    check(
        l.trades_closed == 1000 && l.cumulative_fees_e8 == exp_fees,
        "1000 trades + exact fees",
    )?;

    l.apply_entry_fill(
        "AVAXUSDT",
        Side::Long,
        10 * E8,
        10 * E8,
        false,
        2_000_000_000,
    )?;
    l.apply_entry_fill(
        "LINKUSDT",
        Side::Short,
        10 * E8,
        10 * E8,
        false,
        2_000_000_000,
    )?;
    let w_before_fund = l.wallet_e8;
    l.apply_funding_settlement("AVAXUSDT", 0.001, 10 * E8)?;
    l.apply_funding_settlement("AVAXUSDT", -0.0005, 10 * E8)?;
    check(
        l.wallet_e8 == w_before_fund - 5_000_000 && l.drift_e8()? == 0,
        "exact net funding",
    )?;

    let pos_b_before = l
        .positions
        .get("LINKUSDT")
        .cloned()
        .ok_or("missing LINKUSDT")?;
    let w_before_liq = l.wallet_e8;
    let avax_margin = l
        .positions
        .get("AVAXUSDT")
        .map(|p| p.margin_e8)
        .ok_or("missing AVAXUSDT")?;
    let liq = l.check_isolated_liquidation("AVAXUSDT", 805_550_000, 3_000_000_000)?;
    check(
        liq.is_some_and(|r| r.reason == ExitReason::IsolatedLiquidation),
        "AVAX liquidated",
    )?;
    check(
        l.liquidations_count == 1 && l.wallet_e8 == w_before_liq - avax_margin,
        "isolated margin only",
    )?;
    check(
        l.positions.get("LINKUSDT") == Some(&pos_b_before),
        "slot B zero contagion",
    )?;

    let mut books = BTreeMap::new();
    books.insert("LINKUSDT".to_string(), (990_000_000, 10 * E8));
    let eof = l.close_all_eof_mtm(&books, 4_000_000_000)?;
    check(
        eof.len() == 1 && l.positions.is_empty() && l.max_abs_drift_e8 == 0,
        "EOF zero drift",
    )?;
    check(
        l.sum_wins_e8 + l.sum_losses_e8 == l.wallet_e8 - l.initial_wallet_e8,
        "post-EOF exact sum_wins + sum_losses == realized_net_e8",
    )?;
    Ok(())
}

#[test]
fn t4_multi_slot_governance_caps_convex_imbalance_and_btc_shield() -> TestResult {
    let eng = SignalEngine::new();
    check(
        eng.check_anti_loss_entry(&clean_sig(Side::Long, 0.36), 5, 5, false)
            == Err(VetoLayer::SlotCap),
        "total=10 cap",
    )?;
    check(
        eng.check_anti_loss_entry(&clean_sig(Side::Long, 0.60), MAX_LONG_SLOTS, 0, false)
            == Err(VetoLayer::SlotCap),
        "long=6 cap",
    )?;
    check(
        eng.check_anti_loss_entry(&clean_sig(Side::Short, -0.36), MAX_LONG_SLOTS, 0, false)
            .is_ok(),
        "short balances 6L/0S",
    )?;
    check(
        eng.check_anti_loss_entry(&clean_sig(Side::Short, -0.60), 0, MAX_SHORT_SLOTS, false)
            == Err(VetoLayer::SlotCap),
        "short=6 cap",
    )?;
    check(
        eng.check_anti_loss_entry(&clean_sig(Side::Long, 0.60), 0, 0, true)
            == Err(VetoLayer::SlotCap),
        "busy 1 slot/sym",
    )?;

    let sig_low = clean_sig(Side::Long, 0.40);
    let sig_hi = clean_sig(Side::Long, 0.45);
    let sig_bal = clean_sig(Side::Short, -0.36);
    check(
        SignalEngine::is_imbalance_penalty_veto(&sig_low, 3, 0),
        "0.40 < 0.4375 penalty",
    )?;
    check(
        eng.check_anti_loss_entry(&sig_low, 3, 0, false) == Err(VetoLayer::SlotCap),
        "3L/0S 0.40 veto",
    )?;
    check(
        !SignalEngine::is_imbalance_penalty_veto(&sig_hi, 3, 0),
        "0.45 >= 0.4375 passes",
    )?;
    check(
        eng.check_anti_loss_entry(&sig_hi, 3, 0, false).is_ok(),
        "3L/0S 0.45 passes",
    )?;
    check(
        !SignalEngine::is_imbalance_penalty_veto(&sig_bal, 3, 0)
            && eng.check_anti_loss_entry(&sig_bal, 3, 0, false).is_ok(),
        "balancing short passes",
    )?;

    let mut l_btc = clean_sig(Side::Long, 0.50);
    l_btc.u_btc_10s_bps = -10.5;
    check(
        eng.check_anti_loss_entry(&l_btc, 0, 0, false) == Err(VetoLayer::BtcGuard),
        "counter-BTC drop veto",
    )?;
    let mut s_btc = clean_sig(Side::Short, -0.50);
    s_btc.u_btc_10s_bps = -10.5;
    check(
        eng.check_anti_loss_entry(&s_btc, 0, 0, false).is_ok(),
        "aligned Short allowed",
    )?;
    s_btc.u_btc_10s_bps = 0.0;
    s_btc.tfi_btc_5s = 0.72;
    check(
        eng.check_anti_loss_entry(&s_btc, 0, 0, false) == Err(VetoLayer::BtcGuard),
        "counter-BTC TFI veto",
    )?;
    check(
        MAX_TOTAL_SLOTS == 10 && MAX_LONG_SLOTS == 6 && MAX_SHORT_SLOTS == 6,
        "cap constants",
    )?;
    Ok(())
}

#[test]
fn t5_m2_green_opt_sv_closed_form() -> TestResult {
    check(ArmId::M3Ref.as_str() == "M3_REF", "M3Ref display string")?;
    check_close(green_opt_tp_bps(10.0), 10.0, 1e-12, "tp floor 10.0")?;
    check_close(green_opt_tp_bps(20.0), 12.0, 1e-12, "tp mid 12.0")?;
    check_close(green_opt_tp_bps(40.0), 16.0, 1e-12, "tp cap 16.0")?;
    check_close(green_opt_tp_bps(f64::NAN), 10.0, 1e-12, "tp NaN fallback")?;

    check(
        green_opt_entry_passes(Side::Long, 0.50, 0.5, 0.15) == Err(VetoLayer::Oracle),
        "reject u_bps=0.5",
    )?;
    check(
        green_opt_entry_passes(Side::Long, 0.50, 1.2, 0.05) == Err(VetoLayer::Oracle),
        "reject bin_tfi=0.05",
    )?;
    check(
        green_opt_entry_passes(Side::Long, 0.40, 1.2, 0.15) == Err(VetoLayer::Friction),
        "reject score=0.40",
    )?;
    check(
        green_opt_entry_passes(Side::Long, 0.50, f64::NAN, 0.15) == Err(VetoLayer::Oracle),
        "reject non-finite u_bps",
    )?;
    check(
        green_opt_entry_passes(Side::Long, 0.50, 1.2, 0.15).is_ok(),
        "approve Long (+1.2, +0.15, 0.50)",
    )?;
    check(
        green_opt_entry_passes(Side::Short, -0.50, -1.2, -0.15).is_ok(),
        "approve Short (-1.2, -0.15, -0.50)",
    )?;

    check(
        should_abort_green_opt_queue(Side::Long, 80, 100, 0.0, -0.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "strict abort OracleToxic u_bps=-0.6",
    )?;
    check(
        should_abort_green_opt_queue(Side::Long, 80, 100, 0.0, 0.0, -0.11)
            == Some(QueueAbortReason::OracleToxic),
        "strict abort OracleToxic bin_tfi=-0.11",
    )?;
    check(
        should_abort_green_opt_queue(Side::Long, 35, 100, -0.20, 0.2, 0.1)
            == Some(QueueAbortReason::AdverseQueueDepletion),
        "strict abort AdverseQueueDepletion ratio=0.35 ofi=-0.20",
    )?;
    check(
        should_abort_green_opt_queue(Side::Long, 35, 100, 0.0, -0.1, 0.1)
            == Some(QueueAbortReason::AdverseQueueDepletion),
        "strict abort AdverseQueueDepletion ratio=0.35 u=-0.1",
    )?;
    check(
        should_abort_green_opt_queue(Side::Long, 40, 100, -0.20, -0.1, 0.1).is_none(),
        "no depletion abort at ratio=0.40",
    )?;
    check(
        should_abort_green_opt_queue(Side::Long, 35, 100, -0.10, 0.1, 0.1).is_none(),
        "no depletion abort when ofi/u benign",
    )?;
    Ok(())
}

#[test]
fn t6_hawkes_causal_o1_adaptive_baseline_non_saturation_and_relaxation() -> TestResult {
    let mut hk = CausalHawkesState::new();
    let mut t = 1_000_000_000i64;
    for _ in 0..12_000 {
        t += 20_000_000;
        hk.on_trade(t, Side::Long);
    }
    check(
        hk.eta_t < 0.40,
        "50Hz steady arrival converges near 1/3 < 0.65",
    )?;

    for _ in 0..160 {
        t += 2_000_000;
        hk.on_trade(t, Side::Long);
    }
    let (eta_b, de_b, rs_b) = hk.snapshot_at(t);
    check(
        eta_b >= 0.65 && de_b > 0.0 && rs_b > 0.0,
        "burst hits eta>=0.65, deta_dt>0",
    )?;

    let eng = SignalEngine::new();
    let mut sig = clean_sig(Side::Short, -0.45);
    (sig.eta_t, sig.deta_dt, sig.r_signed) = (eta_b, de_b, rs_b);
    check(
        eng.check_anti_loss_entry(&sig, 0, 0, false) == Err(VetoLayer::Hawkes),
        "counter-flow vetoed",
    )?;

    let (eta_r, de_r, rs_r) = hk.snapshot_at(t + 60_000_000);
    check(de_r < 0.0, "after 60ms relaxation deta_dt < 0")?;
    (sig.eta_t, sig.deta_dt, sig.r_signed) = (eta_r, de_r, rs_r);
    check(
        eng.check_anti_loss_entry(&sig, 0, 0, false).is_ok(),
        "rebound permitted after relaxation",
    )?;
    Ok(())
}

#[test]
fn t7_binance_fair_value_ewma60_early_queue_abort_and_pfqi_2s() -> TestResult {
    let mut eng = SignalEngine::new();
    let b = [[100 * E8, 10 * E8], [99 * E8, 10 * E8]];
    let a = [[100 * E8 + 2_000_000, 10 * E8], [101 * E8, 10 * E8]];
    eng.on_event(&LiveEvent::BookL2 {
        recv_ns: 0,
        exch_ns: 0,
        symbol: "SOLUSDT".into(),
        bids: b.to_vec(),
        asks: a.to_vec(),
    });
    eng.on_event(&LiveEvent::OracleBbo {
        recv_ns: 0,
        exch_ns: 0,
        symbol: "SOLUSDT".into(),
        bid_e8: 100 * E8 + 10_000_000,
        ask_e8: 100 * E8 + 12_000_000,
        bid_qty_e8: E8,
        ask_qty_e8: E8,
    });
    let u0 = eng.symbol_state("SOLUSDT").ok_or("missing st")?.u_bps();
    let exp_u0 = 10_000.0 * (100.11_f64 / 100.01_f64).ln();
    check_close(u0, exp_u0, 1e-4, "causal u_bps before b_hat")?;

    eng.on_event(&LiveEvent::OracleBbo {
        recv_ns: 60_000_000_000,
        exch_ns: 60_000_000_000,
        symbol: "SOLUSDT".into(),
        bid_e8: 100 * E8 + 10_000_000,
        ask_e8: 100 * E8 + 12_000_000,
        bid_qty_e8: E8,
        ask_qty_e8: E8,
    });
    eng.on_event(&LiveEvent::OracleBbo {
        recv_ns: 60_001_000_000,
        exch_ns: 60_001_000_000,
        symbol: "SOLUSDT".into(),
        bid_e8: 100 * E8 + 10_000_000,
        ask_e8: 100 * E8 + 12_000_000,
        bid_qty_e8: E8,
        ask_qty_e8: E8,
    });
    let u1 = eng.symbol_state("SOLUSDT").ok_or("missing st")?.u_bps();
    let exp_u1 = exp_u0 * (-1.0_f64).exp() * (-0.001_f64 / 60.0).exp();
    check_close(u1, exp_u1, 1e-2, "ewma60 updated after prior u_bps")?;

    check(
        should_abort_resting_queue(Side::Long, 80, 100, 0.0, -2.6, 0.0)
            == Some(QueueAbortReason::OracleToxic),
        "abort OracleToxic u",
    )?;
    check(
        should_abort_resting_queue(Side::Long, 80, 100, 0.0, 0.0, -0.26)
            == Some(QueueAbortReason::OracleToxic),
        "abort OracleToxic tfi",
    )?;
    check(
        should_abort_resting_queue(Side::Long, 20, 100, -0.36, 0.0, 0.0)
            == Some(QueueAbortReason::AdverseQueueDepletion),
        "abort Depletion ofi",
    )?;
    check(
        should_abort_resting_queue(Side::Long, 20, 100, 0.0, -1.6, 0.0)
            == Some(QueueAbortReason::AdverseQueueDepletion),
        "abort Depletion u",
    )?;
    check(
        should_abort_resting_queue(Side::Long, 25, 100, -0.2, -1.6, -0.2).is_none(),
        "no abort at ratio=0.25",
    )?;

    let mut bad_o = clean_sig(Side::Long, 0.50);
    bad_o.u_bps = -2.6;
    check(
        eng.check_anti_loss_entry(&bad_o, 0, 0, false) == Err(VetoLayer::Oracle),
        "Oracle u_bps veto",
    )?;
    bad_o.u_bps = 0.0;
    bad_o.binance_tfi_5s = -0.26;
    check(
        eng.check_anti_loss_entry(&bad_o, 0, 0, false) == Err(VetoLayer::Oracle),
        "Oracle binance_tfi_5s veto",
    )?;

    check(
        !can_amend_resting_order(1_000_000_000, 1_000_000_000 + K_PERSIST_NS - 1),
        "PFQI < 2s blocked",
    )?;
    check(
        can_amend_resting_order(1_000_000_000, 1_000_000_000 + K_PERSIST_NS),
        "PFQI >= 2s allowed",
    )?;
    let mut ff = FifoDualClockEngine::new(0.0);
    ff.on_book(
        "SOLUSDT",
        0,
        0,
        &[[100 * E8, 5 * E8]],
        &[[101 * E8, 5 * E8]],
    );
    let oid = ff.submit(
        place_req("SOLUSDT", Side::Long, 100 * E8, E8, true),
        1_000_000_000,
        1_000_000_000,
    );
    ff.on_book(
        "SOLUSDT",
        1_000_000_000,
        1_000_000_000,
        &[[100 * E8, 5 * E8]],
        &[[101 * E8, 5 * E8]],
    );
    ff.submit(
        WireAction::Amend {
            order_id: oid,
            new_price_e8: 99 * E8,
            new_qty_e8: E8,
        },
        1_000_000_000 + K_PERSIST_NS - 1,
        1_000_000_000 + K_PERSIST_NS - 1,
    );
    ff.on_book(
        "SOLUSDT",
        1_000_000_000 + K_PERSIST_NS - 1,
        1_000_000_000 + K_PERSIST_NS - 1,
        &[[100 * E8, 5 * E8]],
        &[[101 * E8, 5 * E8]],
    );
    check(
        ff.resting_for_symbol("SOLUSDT")[0].price_e8 == 100 * E8,
        "FIFO Amend < 2s ignored",
    )?;
    ff.submit(
        WireAction::Amend {
            order_id: oid,
            new_price_e8: 99 * E8,
            new_qty_e8: E8,
        },
        1_000_000_000 + K_PERSIST_NS,
        1_000_000_000 + K_PERSIST_NS,
    );
    ff.on_book(
        "SOLUSDT",
        1_000_000_000 + K_PERSIST_NS,
        1_000_000_000 + K_PERSIST_NS,
        &[[100 * E8, 5 * E8]],
        &[[101 * E8, 5 * E8]],
    );
    check(
        ff.resting_for_symbol("SOLUSDT")[0].price_e8 == 99 * E8,
        "FIFO Amend >= 2s applied",
    )?;
    Ok(())
}

#[test]
fn t8_m3_sprt_sl_dyn_timeout180_trailing_and_escape() -> TestResult {
    check_close(SprtTracker::sl_dyn_bps(5.0), 18.0, 1e-12, "sl_dyn floor")?;
    check_close(SprtTracker::sl_dyn_bps(10.0), 25.0, 1e-12, "sl_dyn mid")?;
    check_close(SprtTracker::sl_dyn_bps(25.0), 45.0, 1e-12, "sl_dyn cap")?;
    check(
        SprtTracker::trail_stop_bps(4.5).is_none(),
        "no trail at +4.5",
    )?;
    let tr24 = SprtTracker::trail_stop_bps(24.5).ok_or("trail expected at 24.5")?;
    check_close(
        tr24,
        24.5 - (2.0 + 0.5 * 20.0_f64.sqrt()),
        1e-12,
        "convex trail",
    )?;

    let mut s1 = SprtTracker::new();
    check(
        s1.evaluate(-15.5, 15.0, 1_000_000, 1_000_000) == Some(ExitReason::SprtAbort),
        "SPRT abort <= -2.20",
    )?;

    let mut s2 = SprtTracker::new();
    check(
        s2.evaluate(10.0, 15.0, 1_000_000, 1_000_000).is_none(),
        "mfe=10",
    )?;
    check(
        s2.evaluate(-5.0, 15.0, 2_000_000, 2_000_000) == Some(ExitReason::TrailingMfe),
        "trail overrides SPRT",
    )?;

    let mut s3 = SprtTracker::new();
    check(
        s3.evaluate(4.0, 10.0, 100_000_000, 100_000_000).is_none(),
        "warm lambda at low sigma",
    )?;
    check(
        s3.evaluate(-45.0, 45.0, 1_000_000_000, 1_000_000_000)
            .is_none(),
        "1st breach of -sl_dyn does not fire yet",
    )?;
    check(
        s3.evaluate(-45.0, 45.0, 1_100_000_000, 1_100_000_000) == Some(ExitReason::DynamicStop),
        "2nd breach triggers DynamicStop",
    )?;
    let mut s4 = SprtTracker::new();
    check(
        s4.evaluate(-31.3, 10.0, 1_000_000, 1_000_000) == Some(ExitReason::DynamicStop),
        "-1.25*sl immediate",
    )?;
    check(
        SprtTracker::new().evaluate(1.0, 15.0, TAU_MAX_NS, TAU_MAX_NS)
            == Some(ExitReason::Timeout180s),
        "timeout 180s",
    )?;

    struct TestSprtPolicy;
    impl ArmPolicy for TestSprtPolicy {
        fn spec(&self) -> ArmSpec {
            ArmSpec {
                id: ArmId::M3Ref,
                name: "TEST_SPRT_BOUNDED",
                symbol_mask: SymbolMask::ALL_12,
                exit_mode: ExitMode::ActiveSprtEscape,
                uses_anti_loss_entry: true,
                uses_green_opt: false,
                uses_sprt_exit: true,
            }
        }
        fn check_entry(
            &self,
            sig: &EntrySignal,
            nl: usize,
            ns: usize,
            busy: bool,
        ) -> Result<(), EntryVeto> {
            check_anti_loss_layers(sig, nl, ns, busy)
        }
        fn should_abort_queue(
            &self,
            side: Side,
            qa: i64,
            qi: i64,
            ofi: f64,
            u: f64,
            bt: f64,
        ) -> Option<QueueAbortReason> {
            should_abort_resting_queue(side, qa, qi, ofi, u, bt)
        }
        fn resolve_tp_bps(&self, _sg: f64, _ex: Option<f64>) -> Option<f64> {
            None
        }
        fn evaluate_active_exit(
            &self,
            sprt: &mut SprtTracker,
            ret: f64,
            sg: f64,
            held: i64,
            now: i64,
        ) -> Option<ExitReason> {
            sprt.evaluate(ret, sg, held, now)
        }
        fn telemetry_sl_bps(&self, sprt: &SprtTracker, sg: f64) -> Option<f64> {
            Some(
                SprtTracker::trail_stop_bps(sprt.mfe_bps)
                    .unwrap_or_else(|| -SprtTracker::sl_dyn_bps(sg)),
            )
        }
    }
    static TEST_SPRT_POLICY: TestSprtPolicy = TestSprtPolicy;

    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        30,
        vec![&TEST_SPRT_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.process_event(&LiveEvent::Spec {
        recv_ns: 0,
        exch_ns: 0,
        symbol: "SOLUSDT".into(),
        tick_size_e8: 1_000_000,
        qty_step_e8: 10_000_000,
        min_order_qty_e8: 10_000_000,
        min_notional_e8: 500_000_000,
        funding_interval_mins: 480,
    })?;
    let b0 = [[100 * E8, 10 * E8]];
    let a0 = [[100 * E8 + 1_000_000, E8]];
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: 0,
        exch_ns: 0,
        symbol: "SOLUSDT".into(),
        bids: b0.to_vec(),
        asks: a0.to_vec(),
    })?;
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: 59_000_000_000,
        exch_ns: 59_000_000_000,
        symbol: "SOLUSDT".into(),
        bids: b0.to_vec(),
        asks: a0.to_vec(),
    })?;
    let b1 = [[100 * E8 + 15_000_000, 10 * E8]];
    let a1 = [[100 * E8 + 16_000_000, E8]];
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: 60_000_000_000,
        exch_ns: 60_000_000_000,
        symbol: "SOLUSDT".into(),
        bids: b1.to_vec(),
        asks: a1.to_vec(),
    })?;
    run.process_event(&LiveEvent::Trade {
        recv_ns: 60_010_000_000,
        exch_ns: 60_010_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Long,
        price_e8: 100 * E8 + 15_000_000,
        qty_e8: 20 * E8,
    })?;
    run.process_event(&LiveEvent::Trade {
        recv_ns: 60_020_000_000,
        exch_ns: 60_020_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Short,
        price_e8: 100 * E8 + 15_000_000,
        qty_e8: 25 * E8,
    })?;
    let b_drop = [[9_960_000_000, 10 * E8]];
    let a_drop = [[9_961_000_000, E8]];
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: 60_030_000_000,
        exch_ns: 60_030_000_000,
        symbol: "SOLUSDT".into(),
        bids: b_drop.to_vec(),
        asks: a_drop.to_vec(),
    })?;
    let esc_t = 60_030_000_000 + ESCAPE_MAKER_TIMEOUT_NS;
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: esc_t,
        exch_ns: esc_t,
        symbol: "SOLUSDT".into(),
        bids: b_drop.to_vec(),
        asks: a_drop.to_vec(),
    })?;
    run.process_event(&LiveEvent::BookL2 {
        recv_ns: esc_t + 1_000_000,
        exch_ns: esc_t + 1_000_000,
        symbol: "SOLUSDT".into(),
        bids: b_drop.to_vec(),
        asks: a_drop.to_vec(),
    })?;
    let sum = run.finish(0)?;
    let m3_2k = sum
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M3Ref && p.tier == CapitalTier::tier2000())
        .ok_or("missing m3")?;
    check(
        m3_2k.trades_closed == 1 && m3_2k.zombies_open == 0,
        "M3 escaped to taker close before finish()",
    )?;
    Ok(())
}

#[test]
fn t9_bit_for_bit_zero_lookahead() -> TestResult {
    let prefix = vec![
        LiveEvent::Spec {
            recv_ns: 1,
            exch_ns: 1,
            symbol: "SOLUSDT".into(),
            tick_size_e8: 1_000_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        },
        LiveEvent::BookL2 {
            recv_ns: 1_000_000_000,
            exch_ns: 1_000_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[100 * E8, 10 * E8]],
            asks: vec![[100 * E8 + 1_000_000, 10 * E8]],
        },
        LiveEvent::Trade {
            recv_ns: 2_000_000_000,
            exch_ns: 2_000_000_000,
            symbol: "SOLUSDT".into(),
            side: Side::Long,
            price_e8: 100 * E8,
            qty_e8: 15 * E8,
        },
        LiveEvent::Trade {
            recv_ns: 3_000_000_000,
            exch_ns: 3_000_000_000,
            symbol: "SOLUSDT".into(),
            side: Side::Short,
            price_e8: 100 * E8,
            qty_e8: 20 * E8,
        },
    ];
    let mut seq_b = prefix.clone();
    seq_b.push(LiveEvent::BookL2 {
        recv_ns: 5_000_000_000,
        exch_ns: 5_000_000_000,
        symbol: "SOLUSDT".into(),
        bids: vec![[50 * E8, E8]],
        asks: vec![[51 * E8, E8]],
    });

    let (mut ra, mut rb) = (AblationRunner::new(4.0, 1), AblationRunner::new(4.0, 1));
    let (mut pa, mut pb) = (Vec::<AblationPulse>::new(), Vec::<AblationPulse>::new());
    for ev in &prefix {
        if let Some(p) = ra.process_event(ev)? {
            pa.push(p);
        }
    }
    for ev in seq_b.iter().take(prefix.len()) {
        if let Some(p) = rb.process_event(ev)? {
            pb.push(p);
        }
    }
    check(
        !pa.is_empty() && serde_json::to_string(&pa)? == serde_json::to_string(&pb)?,
        "non-empty pulses up to T_split must match bit-for-bit",
    )?;
    let (mut sa, mut sb) = (SignalEngine::new(), SignalEngine::new());
    for i in 0..prefix.len() {
        check(
            sa.on_event(&prefix[i]) == sb.on_event(&seq_b[i]),
            "signals up to T_split match bit-for-bit",
        )?;
    }
    Ok(())
}

#[test]
fn t10_cli_paper_live_ablation_end_to_end() -> TestResult {
    let dir = TempDirGuard::new("t10_e2e")?;
    let tape_p = dir.path.join("tape.ndjson");
    let pulses_p = dir.path.join("pulses.jsonl");
    let sum_p = dir.path.join("summary.json");

    let evs = [
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 1,
            exch_ns: 1,
            symbol: "SOLUSDT".into(),
            tick_size_e8: 1_000_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 2,
            exch_ns: 2,
            symbol: "SUIUSDT".into(),
            tick_size_e8: 10_000,
            qty_step_e8: 100_000_000,
            min_order_qty_e8: 100_000_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 3,
            exch_ns: 3,
            symbol: "BTCUSDT".into(),
            tick_size_e8: 10_000_000,
            qty_step_e8: 100_000,
            min_order_qty_e8: 100_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        "{malformed_json".to_string(),
        serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 1_000_000_000,
            exch_ns: 1_000_000_000,
            symbol: "BTCUSDT".into(),
            bid_e8: 50_000 * E8,
            ask_e8: 50_001 * E8,
            bid_qty_e8: E8,
            ask_qty_e8: E8,
        })?,
        serde_json::to_string(&LiveEvent::OracleTrade {
            recv_ns: 1_010_000_000,
            exch_ns: 1_010_000_000,
            symbol: "BTCUSDT".into(),
            side: Side::Long,
            price_e8: 50_000 * E8,
            qty_e8: E8,
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 1_020_000_000,
            exch_ns: 1_020_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[150 * E8, 10 * E8]],
            asks: vec![[150 * E8 + 1_000_000, 10 * E8]],
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 2_020_000_000,
            exch_ns: 2_020_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[150 * E8 + 25_000_000, 10 * E8]],
            asks: vec![[150 * E8 + 26_000_000, 10 * E8]],
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 3_020_000_000,
            exch_ns: 3_020_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[150 * E8, 10 * E8]],
            asks: vec![[150 * E8 + 1_000_000, 10 * E8]],
        })?,
        serde_json::to_string(&LiveEvent::Trade {
            recv_ns: 3_030_000_000,
            exch_ns: 3_030_000_000,
            symbol: "SOLUSDT".into(),
            side: Side::Long,
            price_e8: 150 * E8,
            qty_e8: 50 * E8,
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 3_040_000_000,
            exch_ns: 3_040_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[150 * E8, 100 * E8]],
            asks: vec![[150 * E8 + 1_000_000, E8]],
        })?,
        serde_json::to_string(&LiveEvent::Trade {
            recv_ns: 3_050_000_000,
            exch_ns: 3_050_000_000,
            symbol: "SOLUSDT".into(),
            side: Side::Short,
            price_e8: 150 * E8,
            qty_e8: 120 * E8,
        })?,
        serde_json::to_string(&LiveEvent::FundingTick {
            recv_ns: 3_100_000_000,
            exch_ns: 3_100_000_000,
            symbol: "SOLUSDT".into(),
            funding_rate: 0.0001,
            next_funding_ns: 28_800_000_000_000,
            mark_price_e8: 150 * E8,
            index_price_e8: 0,
            is_settlement: true,
        })?,
        serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 3_150_000_000,
            exch_ns: 3_150_000_000,
            symbol: "SUIUSDT".into(),
            bid_e8: 99_800_000,
            ask_e8: 99_900_000,
            bid_qty_e8: 100 * E8,
            ask_qty_e8: 100 * E8,
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 3_200_000_000,
            exch_ns: 3_200_000_000,
            symbol: "SUIUSDT".into(),
            bids: vec![[100_000_000, 50 * E8]],
            asks: vec![[100_100_000, E8]],
        })?,
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 4_200_000_000,
            exch_ns: 4_200_000_000,
            symbol: "SUIUSDT".into(),
            bids: vec![[100_200_000, 50 * E8]],
            asks: vec![[100_300_000, E8]],
        })?,
        serde_json::to_string(&LiveEvent::Trade {
            recv_ns: 4_250_000_000,
            exch_ns: 4_250_000_000,
            symbol: "SUIUSDT".into(),
            side: Side::Long,
            price_e8: 100_200_000,
            qty_e8: 100 * E8,
        })?,
        "not-json-at-all".to_string(),
        serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 4_500_000_000,
            exch_ns: 4_500_000_000,
            symbol: "SOLUSDT".into(),
            bids: vec![[150 * E8 + 2_000_000, 10 * E8]],
            asks: vec![[150 * E8 + 3_000_000, 10 * E8]],
        })?,
    ];
    fs::write(&tape_p, format!("{}\n", evs.join("\n")))?;

    run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        tape_p.to_str().ok_or("tape path")?,
        "--rtt-ms",
        "4.0",
        "--pulse-secs",
        "1",
        "--out-jsonl",
        pulses_p.to_str().ok_or("pulses path")?,
        "--summary-json",
        sum_p.to_str().ok_or("summary path")?,
    ])?;

    let summary: AblationSummary = serde_json::from_str(&fs::read_to_string(&sum_p)?)?;
    check(
        summary.classification == "DIAGNOSTIC_ABLATION_ONLY",
        "classification",
    )?;
    check(
        summary.m_cum_ref == 329 && summary.malformed_lines == 2 && summary.specs_loaded == 3,
        "counts",
    )?;
    check(
        summary.portfolios.len() == 44 && summary.global_max_abs_drift_e8 == 0,
        "44 portfolios & zero drift",
    )?;
    check(
        summary.m1_v1_minus_m1_ref.len() == 4
            && summary.m1_v2_minus_m1_ref.len() == 4
            && summary.m1_fortress_v3_minus_m1_ref.len() == 4
            && summary.m1_fortress_v3_minus_m1_v1.len() == 4
            && summary.m3_v1_minus_m3_ref.len() == 4
            && summary.m3_v2_minus_m3_ref.len() == 4
            && summary.m4_v1_minus_m4_ref.len() == 4
            && summary.m4_v2_minus_m4_ref.len() == 4
            && summary.m4_fortress_v3_minus_m4_ref.len() == 4
            && summary.m4_fortress_v3_minus_m4_v1.len() == 4
            && summary.m1_ref_minus_m3_ref.len() == 4
            && summary.m4_ref_minus_m3_ref.len() == 4,
        "12 diff pairs x 4 tiers",
    )?;

    let m1_2k = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M1Ref && p.tier == CapitalTier::tier2000())
        .ok_or("missing m1_2k")?;
    let m3_100 = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M3Ref && p.tier == CapitalTier::tier100())
        .ok_or("missing m3_100")?;
    let m3_2k = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M3Ref && p.tier == CapitalTier::tier2000())
        .ok_or("missing m3_2k")?;
    let m4_2k = summary
        .portfolios
        .iter()
        .find(|p| p.arm == ArmId::M4Ref && p.tier == CapitalTier::tier2000())
        .ok_or("missing m4_2k")?;
    check(
        m3_2k.veto_breakdown.oracle >= 1 && m4_2k.veto_breakdown.oracle >= 1,
        "M3Ref and M4Ref enforce Oracle veto on toxic SOLUSDT/SUIUSDT tape",
    )?;
    check(
        m1_2k.trades_closed == 0
            && m1_2k.tranche_collapse_count == 0
            && m1_2k.max_abs_drift_e8 == 0,
        "M1 HiVol stays isolated from SOLUSDT/SUIUSDT standard-only tape",
    )?;
    check(
        m3_100.tranche_collapse_count == 0 && m3_2k.tranche_collapse_count == 0,
        "M3Ref has zero tranche collapses",
    )?;
    for p in &summary.portfolios {
        check_close(
            (p.wins as f64) * p.avg_win_usd + (p.losses as f64) * p.avg_loss_usd,
            (p.realized_net_e8 as f64) / (SCALE_E8 as f64),
            1e-9,
            "portfolio avg_win/avg_loss reconciliation",
        )?;
    }

    let pulse_raw = fs::read_to_string(&pulses_p)?;
    let pulses: Vec<AblationPulse> = pulse_raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    check(
        !pulses.is_empty() && pulses[0].snapshots.len() == 44,
        "pulses.jsonl non-empty with 44 snapshots",
    )?;
    Ok(())
}

#[test]
fn t11_full_position_closed_trade_counting_anti_wr_inflation() -> TestResult {
    let mut l = PortfolioLedger::new(ArmId::M3Ref, CapitalTier::tier2000());
    l.apply_entry_fill(
        "SOLUSDT",
        Side::Long,
        100 * E8,
        10 * E8,
        false,
        1_000_000_000,
    )?;
    check(l.drift_e8()? == 0, "drift after entry")?;

    for i in 0..4_i64 {
        let res = l.apply_exit_fill(
            "SOLUSDT",
            101 * E8,
            2 * E8,
            false,
            2_000_000_000 + i * 1_000_000,
            ExitReason::TakeProfitSv,
        )?;
        check(
            res.is_none()
                && l.trades_closed == 0
                && l.wins == 0
                && l.losses == 0
                && l.drift_e8()? == 0,
            "partial exit fill must not increment trades_closed/wins/losses",
        )?;
    }

    let final_rec = l
        .apply_exit_fill(
            "SOLUSDT",
            101 * E8,
            2 * E8,
            false,
            2_010_000_000,
            ExitReason::TakeProfitSv,
        )?
        .ok_or("final partial exit must emit ClosedTradeRecord")?;
    let expected_net_e8: i128 = 959_800_000;
    check(
        final_rec.net_pnl_e8 == expected_net_e8
            && l.trades_closed == 1
            && l.wins == 1
            && l.losses == 0
            && l.drift_e8()? == 0,
        "5 partial fills count as exactly 1 closed winning position",
    )?;

    let snap = build_arm_snapshot(
        &l,
        0,
        &RingQuantileBuffer::new(),
        &RingQuantileBuffer::new(),
        &MarkoutTracker::new(),
        &BTreeMap::new(),
        None,
    )?;
    check_close(snap.avg_win_usd, 9.598, 1e-12, "avg_win_usd full position")?;
    check_close(
        (snap.wins as f64) * snap.avg_win_usd + (snap.losses as f64) * snap.avg_loss_usd,
        (snap.realized_net_e8 as f64) / (SCALE_E8 as f64),
        1e-12,
        "single-pos wins*avg_win reconciliation",
    )?;

    l.apply_entry_fill(
        "AVAXUSDT",
        Side::Short,
        20 * E8,
        10 * E8,
        false,
        3_000_000_000,
    )?;
    l.apply_funding_settlement("AVAXUSDT", -0.001, 20 * E8)?;
    let part = l.apply_exit_fill(
        "AVAXUSDT",
        20 * E8 + 50_000_000,
        4 * E8,
        false,
        4_000_000_000,
        ExitReason::TakeProfitSv,
    )?;
    check(
        part.is_none() && l.trades_closed == 1 && l.drift_e8()? == 0,
        "partial exit on funded position keeps trades_closed == 1",
    )?;

    let mut books = BTreeMap::new();
    books.insert(
        "AVAXUSDT".to_string(),
        (20 * E8 + 50_000_000, 20 * E8 + 60_000_000),
    );
    let eof = l.close_all_eof_mtm(&books, 5_000_000_000)?;
    check(
        eof.len() == 1
            && l.trades_closed == 2
            && l.positions.is_empty()
            && l.max_abs_drift_e8 == 0
            && l.sum_wins_e8 + l.sum_losses_e8 == l.wallet_e8 - l.initial_wallet_e8,
        "EOF closes funded position cleanly with exact reconciliation",
    )?;
    Ok(())
}

#[test]
fn t12_v12_open_positions_and_closed_trades_jsonl() -> TestResult {
    let dir = TempDirGuard::new("t12_v12")?;
    let tape_p = dir.path.join("tape.ndjson");
    let pulses_p = dir.path.join("pulses.jsonl");
    let sum_p = dir.path.join("summary.json");
    let trades_p = dir.path.join("trades.jsonl");

    let mut evs = vec![
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 0,
            exch_ns: 0,
            symbol: "SOLUSDT".into(),
            tick_size_e8: 1_000_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 0,
            exch_ns: 0,
            symbol: "AVAXUSDT".into(),
            tick_size_e8: 100_000,
            qty_step_e8: 10_000_000,
            min_order_qty_e8: 10_000_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        serde_json::to_string(&LiveEvent::Spec {
            recv_ns: 0,
            exch_ns: 0,
            symbol: "BTCUSDT".into(),
            tick_size_e8: 10_000_000,
            qty_step_e8: 100_000,
            min_order_qty_e8: 100_000,
            min_notional_e8: 500_000_000,
            funding_interval_mins: 480,
        })?,
        serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 1_000_000_000,
            exch_ns: 1_000_000_000,
            symbol: "BTCUSDT".into(),
            bid_e8: 50_000 * E8,
            ask_e8: 50_001 * E8,
            bid_qty_e8: E8,
            ask_qty_e8: E8,
        })?,
    ];
    for &(sym, px, tick) in &[
        ("SOLUSDT", 100 * E8, 1_000_000_i64),
        ("AVAXUSDT", 10 * E8, 100_000_i64),
    ] {
        let ora_delta = px / 500;
        let bq0 = 100 * E8;
        let bq1 = 200 * E8;
        evs.push(serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 1_000_000_000,
            exch_ns: 1_000_000_000,
            symbol: sym.into(),
            bid_e8: px,
            ask_e8: px + tick,
            bid_qty_e8: bq0,
            ask_qty_e8: bq0,
        })?);
        evs.push(serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 1_000_000_000,
            exch_ns: 1_000_000_000,
            symbol: sym.into(),
            bids: vec![[px, bq0]],
            asks: vec![[px + tick, bq0]],
        })?);
        evs.push(serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 2_000_000_000,
            exch_ns: 2_000_000_000,
            symbol: sym.into(),
            bids: vec![[px + ora_delta, bq0]],
            asks: vec![[px + ora_delta + tick, bq0]],
        })?);
        evs.push(serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 3_000_000_000,
            exch_ns: 3_000_000_000,
            symbol: sym.into(),
            bids: vec![[px, bq0]],
            asks: vec![[px + tick, bq0]],
        })?);
        evs.push(serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 3_000_000_000,
            exch_ns: 3_000_000_000,
            symbol: sym.into(),
            bid_e8: px,
            ask_e8: px + tick,
            bid_qty_e8: bq0,
            ask_qty_e8: bq0,
        })?);
        evs.push(serde_json::to_string(&LiveEvent::OracleBbo {
            recv_ns: 5_005_000_000,
            exch_ns: 5_005_000_000,
            symbol: sym.into(),
            bid_e8: px + ora_delta,
            ask_e8: px + ora_delta + tick,
            bid_qty_e8: bq0,
            ask_qty_e8: bq0,
        })?);
        evs.push(serde_json::to_string(&LiveEvent::OracleTrade {
            recv_ns: 5_010_000_000,
            exch_ns: 5_010_000_000,
            symbol: sym.into(),
            side: Side::Long,
            price_e8: px + ora_delta,
            qty_e8: 50 * E8,
        })?);
        evs.push(serde_json::to_string(&LiveEvent::BookL2 {
            recv_ns: 5_020_000_000,
            exch_ns: 5_020_000_000,
            symbol: sym.into(),
            bids: vec![[px, bq1]],
            asks: vec![[px + tick, E8]],
        })?);
        evs.push(serde_json::to_string(&LiveEvent::Trade {
            recv_ns: 5_030_000_000,
            exch_ns: 5_030_000_000,
            symbol: sym.into(),
            side: Side::Short,
            price_e8: px,
            qty_e8: bq1 + 50 * E8,
        })?);
    }
    // Emit Pulse #1 at t = 7.0s while SOLUSDT and AVAXUSDT positions are open.
    evs.push(serde_json::to_string(&LiveEvent::BookL2 {
        recv_ns: 7_000_000_000,
        exch_ns: 7_000_000_000,
        symbol: "SOLUSDT".into(),
        bids: vec![[100 * E8 + 2_000_000, 10 * E8]],
        asks: vec![[100 * E8 + 3_000_000, 10 * E8]],
    })?);
    // Partial fill #1 then full completion fill #2 on SOLUSDT TP (clears 10-16 bps UnifiedReplace TP).
    evs.push(serde_json::to_string(&LiveEvent::Trade {
        recv_ns: 7_500_000_000,
        exch_ns: 7_500_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Long,
        price_e8: 100 * E8 + 20_000_000,
        qty_e8: 10_000_000,
    })?);
    evs.push(serde_json::to_string(&LiveEvent::Trade {
        recv_ns: 7_600_000_000,
        exch_ns: 7_600_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Long,
        price_e8: 100 * E8 + 20_000_000,
        qty_e8: 80 * E8,
    })?);
    // Drop AVAXUSDT > 20% to trigger IsolatedLiquidation, leaving any remaining open for EOF.
    evs.push(serde_json::to_string(&LiveEvent::BookL2 {
        recv_ns: 8_100_000_000,
        exch_ns: 8_100_000_000,
        symbol: "AVAXUSDT".into(),
        bids: vec![[8 * E8, 10 * E8]],
        asks: vec![[8 * E8 + 100_000, 10 * E8]],
    })?);
    // Re-open SOLUSDT before EOF (>5s after prior trades so TFI_5S window is clean) so EOF MTM close also emits a ClosedTradeRecord.
    evs.push(serde_json::to_string(&LiveEvent::BookL2 {
        recv_ns: 10_500_000_000,
        exch_ns: 10_500_000_000,
        symbol: "SOLUSDT".into(),
        bids: vec![[100 * E8, 100 * E8]],
        asks: vec![[100 * E8 + 1_000_000, 100 * E8]],
    })?);
    evs.push(serde_json::to_string(&LiveEvent::BookL2 {
        recv_ns: 13_170_000_000,
        exch_ns: 13_170_000_000,
        symbol: "SOLUSDT".into(),
        bids: vec![[100 * E8, 100 * E8]],
        asks: vec![[100 * E8 + 1_000_000, 100 * E8]],
    })?);
    evs.push(serde_json::to_string(&LiveEvent::OracleBbo {
        recv_ns: 13_180_000_000,
        exch_ns: 13_180_000_000,
        symbol: "SOLUSDT".into(),
        bid_e8: 100 * E8 + 20_000_000,
        ask_e8: 100 * E8 + 21_000_000,
        bid_qty_e8: 100 * E8,
        ask_qty_e8: 20 * E8,
    })?);
    evs.push(serde_json::to_string(&LiveEvent::OracleTrade {
        recv_ns: 13_190_000_000,
        exch_ns: 13_190_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Long,
        price_e8: 100 * E8 + 20_000_000,
        qty_e8: 50 * E8,
    })?);
    evs.push(serde_json::to_string(&LiveEvent::BookL2 {
        recv_ns: 13_200_000_000,
        exch_ns: 13_200_000_000,
        symbol: "SOLUSDT".into(),
        bids: vec![[100 * E8, 200 * E8]],
        asks: vec![[100 * E8 + 1_000_000, E8]],
    })?);
    evs.push(serde_json::to_string(&LiveEvent::Trade {
        recv_ns: 13_220_000_000,
        exch_ns: 13_220_000_000,
        symbol: "SOLUSDT".into(),
        side: Side::Short,
        price_e8: 100 * E8,
        qty_e8: 250 * E8,
    })?);
    fs::write(&tape_p, format!("{}\n", evs.join("\n")))?;

    run_cli([
        "vortex-alfa",
        "paper-live-ablation",
        "--input",
        tape_p.to_str().ok_or("tape")?,
        "--rtt-ms",
        "0.0",
        "--pulse-secs",
        "6",
        "--out-jsonl",
        pulses_p.to_str().ok_or("pulses")?,
        "--summary-json",
        sum_p.to_str().ok_or("sum")?,
        "--trades-jsonl",
        trades_p.to_str().ok_or("trades")?,
    ])?;

    let pulses: Vec<AblationPulse> = fs::read_to_string(&pulses_p)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    check(!pulses.is_empty(), "expected pulses in t12")?;
    let p0 = &pulses[0];
    check(!p0.open_positions.is_empty(), "open_positions populated")?;
    for op in &p0.open_positions {
        check(
            op.entry_px_e8 > 0
                && op.mark_px_e8 > 0
                && op.liq_px_e8 == calc_liq_px_e8(op.side, op.entry_px_e8),
            "open_position entry/mark/liq valid",
        )?;
        if !policy_for(op.arm).spec().uses_sprt_exit {
            check(
                op.tp_px_e8.is_some(),
                "V4 UnifiedReplace open pos has tp_px_e8",
            )?;
        }
    }
    for snap in &p0.snapshots {
        let sum_upnl: i128 = p0
            .open_positions
            .iter()
            .filter(|op| op.arm == snap.arm && op.tier == snap.tier)
            .map(|op| op.upnl_e8)
            .sum();
        check(
            sum_upnl == snap.unrealized_pnl_e8,
            "open_positions upnl_e8 sums exactly to snapshot unrealized_pnl_e8",
        )?;
    }

    let summary: AblationSummary = serde_json::from_str(&fs::read_to_string(&sum_p)?)?;
    let trades: Vec<ClosedTradeRecord> = fs::read_to_string(&trades_p)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(serde_json::from_str)
        .collect::<Result<Vec<_>, _>>()?;
    let total_closed: u64 = summary.portfolios.iter().map(|p| p.trades_closed).sum();
    check(
        trades.len() as u64 == total_closed && total_closed >= 4,
        "trades.jsonl count matches sum(trades_closed)",
    )?;
    check(
        trades
            .iter()
            .any(|t| t.exit_reason == ExitReason::TakeProfitSv)
            && trades
                .iter()
                .any(|t| t.exit_reason == ExitReason::IsolatedLiquidation)
            && trades
                .iter()
                .any(|t| t.exit_reason == ExitReason::EndOfStreamMtm),
        "TP partial-completion, IsolatedLiquidation, and EndOfStreamMtm all recorded",
    )?;
    for tr in &trades {
        check(
            tr.drift_e8 == 0 && tr.gross_e8 - tr.fees_e8 - tr.funding_e8 == tr.net_e8,
            "ClosedTradeRecord zero drift & exact gross - fees - funding == net",
        )?;
    }
    for p in &summary.portfolios {
        let arm_recs: Vec<&ClosedTradeRecord> = trades
            .iter()
            .filter(|t| t.arm == p.arm && t.tier == p.tier)
            .collect();
        let sum_net: i128 = arm_recs.iter().map(|t| t.net_e8).sum();
        check(
            arm_recs.len() as u64 == p.trades_closed && sum_net == p.realized_net_e8,
            "per-portfolio trade count & sum(net_e8) == realized_net_e8",
        )?;
    }
    let v11_json = serde_json::json!({
        "ts_ns": 1000,
        "events_processed": 1,
        "snapshots": []
    });
    let compat: AblationPulse = serde_json::from_value(v11_json)?;
    check(
        compat.open_positions.is_empty(),
        "V1.1 pulse JSON without open_positions deserializes compatibly",
    )?;
    Ok(())
}
