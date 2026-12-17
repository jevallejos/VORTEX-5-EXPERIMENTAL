#![forbid(unsafe_code)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::collections::BTreeMap;
use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use vortex_alfa::application::ablation_hooks::{
    compute_funded_tp_px, ClosedTradeBundle, ClosedTradeForensics, EntryMicroContext,
};
use vortex_alfa::application::ablation_ledger::PortfolioLedger;
use vortex_alfa::application::ablation_market_1m::Market1mRecord;
use vortex_alfa::application::ablation_post_close::{
    write_post_close_slot, HitFirst, PostCloseSlot, PostCloseTracker, POST_CLOSE_RING_CAP,
};
use vortex_alfa::application::ablation_pruning_state::PruneRule;
use vortex_alfa::application::ablation_runner::{
    AblationRunner, AblationSummary, ClosedTradeRecord,
};
use vortex_alfa::application::ablation_vault::AblationVaultHub;
use vortex_alfa::application::ablation_vault_types::{
    VaultArmSummary, VaultEventRecord, VaultRegimeRecord, VaultTradeRecord,
};
use vortex_alfa::domain::arms::m1_cycle_variants::M1_V1_POLICY;
use vortex_alfa::domain::arms::m3_sprt_bounded::M3_POLICY;
use vortex_alfa::domain::arms::policy_for;
use vortex_alfa::domain::arms::universes::{all_v13_tradeable_union, ORACLE_SYMBOL, STANDARD_12};
use vortex_alfa::domain::signals::ablation_types::{
    operable_symbol_index, ArmId, CapitalTier, ExitReason, InstrumentSpecE8, LiveEvent,
    QueueAbortReason,
};
use vortex_alfa::domain::types::{Side, SCALE_E8};
use vortex_alfa::interfaces::cli_paper_live::run_paper_live_ablation;

type TestResult = Result<(), Box<dyn Error>>;

const E8: i64 = SCALE_E8 as i64;
const E8_128: i128 = SCALE_E8;
const SEC: i64 = 1_000_000_000;
const MS: i64 = 1_000_000;
const HOUR: i64 = 3_600 * SEC;
const HOUR_24: i64 = 24 * HOUR;

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let p = std::env::temp_dir().join(format!("{prefix}_{}_{}", std::process::id(), nanos));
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

fn ev_spec_mn(t: i64, sym: &str, tick: i64, step: i64, min_notional_e8: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: t,
        exch_ns: t,
        symbol: sym.into(),
        tick_size_e8: tick,
        qty_step_e8: step,
        min_order_qty_e8: step,
        min_notional_e8,
        funding_interval_mins: 480,
    }
}

fn ev_spec(t: i64, sym: &str, tick: i64, step: i64) -> LiveEvent {
    ev_spec_mn(t, sym, tick, step, 5 * E8)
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

fn open_long_pos(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    px: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 1_000 * E8;
    let bq1 = 10_000 * E8;
    let jump = (px / 1000).max(tick);
    let obump = (px / 250).max(tick);
    let seq = [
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
    ];
    for ev in &seq {
        run.process_event(ev)?;
    }
    Ok(t0 + 5 * SEC + 140 * MS)
}

fn open_short_pos(
    run: &mut AblationRunner,
    t0: i64,
    sym: &str,
    bid: i64,
    ask: i64,
    tick: i64,
    fill_qty: i64,
) -> Result<i64, Box<dyn Error>> {
    let bq0 = 1_000 * E8;
    let bq1 = 10_000 * E8;
    let jump = (ask / 1000).max(tick);
    let obump = (ask / 250).max(tick);
    let seq = [
        ev_obbo(t0, sym, bid, ask),
        ev_book(t0, sym, bid, ask, bq0, bq0),
        ev_book(t0 + SEC, sym, bid + jump, ask + jump, bq0, bq0),
        ev_book(t0 + 2 * SEC, sym, bid, ask, bq0, bq0),
        ev_obbo(t0 + 2 * SEC, sym, bid, ask),
        ev_obbo(
            t0 + 5 * SEC + 5 * MS,
            sym,
            bid.saturating_sub(obump),
            ask.saturating_sub(obump),
        ),
        ev_otrade(
            t0 + 5 * SEC + 10 * MS,
            sym,
            Side::Short,
            bid.saturating_sub(obump),
            500 * E8,
        ),
        ev_book(t0 + 5 * SEC + 20 * MS, sym, bid, ask, E8, bq1),
        ev_book(t0 + 5 * SEC + 75 * MS, sym, bid, ask, E8, bq1),
        ev_trade(t0 + 5 * SEC + 80 * MS, sym, Side::Long, ask, bq1 + fill_qty),
        ev_obbo(t0 + 5 * SEC + 140 * MS, sym, bid, ask),
        ev_book(t0 + 5 * SEC + 140 * MS, sym, bid, ask, bq0, bq0),
    ];
    for ev in &seq {
        run.process_event(ev)?;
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
    let mut t = open_long_pos(run, t0, sym, px, tick, fill_qty)?;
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

fn read_jsonl_events(path: &std::path::Path) -> Result<Vec<VaultEventRecord>, Box<dyn Error>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<VaultEventRecord>(l)?))
        .collect()
}

fn read_jsonl_trades(path: &std::path::Path) -> Result<Vec<VaultTradeRecord>, Box<dyn Error>> {
    fs::read_to_string(path)?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<VaultTradeRecord>(l)?))
        .collect()
}

#[test]
fn test_post_close_slot_size_le_96_and_zero_alloc_ring_wrap() -> TestResult {
    let slot_sz = std::mem::size_of::<PostCloseSlot>();
    check(
        slot_sz <= 96 && slot_sz == 96,
        &format!("PostCloseSlot size must be == 96, got {slot_sz}"),
    )?;

    let mut tracker = PostCloseTracker::new();
    let total_pushes = POST_CLOSE_RING_CAP + 512;
    let base_ts = 1_000 * SEC;
    let mut evicted_ids = Vec::new();

    for i in 1..=total_pushes {
        let ev = tracker.push_slot((0, 23, 2000), i as u64, Side::Long, base_ts, E8);
        if let Some(slot) = ev {
            evicted_ids.push(slot.trade_id);
        }
    }
    check(
        evicted_ids.len() == 512,
        &format!("expected 512 evicted slots, got {}", evicted_ids.len()),
    )?;
    for (idx, &tid) in evicted_ids.iter().enumerate() {
        check(
            tid == (idx + 1) as u64,
            &format!("evicted order mismatch at {idx}: got {tid}"),
        )?;
    }

    // Boundary sym_idx == 24 must safely return None / Ok(()) without panicking.
    check(
        tracker
            .push_slot((0, 24, 2000), 99_999, Side::Long, base_ts, E8)
            .is_none(),
        "sym_idx == 24 must return None safely",
    )?;
    let mut oob_emits = 0usize;
    tracker.on_book_mid(24, E8, base_ts + 300 * SEC, |_, _, _| {
        oob_emits += 1;
        Ok(())
    })?;
    check(
        oob_emits == 0,
        "sym_idx == 24 on_book_mid must emit 0 events",
    )?;

    let mut completed = Vec::new();
    tracker.on_book_mid(23, E8 + 150_000, base_ts + 300 * SEC, |s, ts, ok| {
        completed.push((s.trade_id, s.done_mask, ts, ok));
        Ok(())
    })?;
    check(
        completed.len() == POST_CLOSE_RING_CAP,
        &format!(
            "expected {POST_CLOSE_RING_CAP} completed slots, got {}",
            completed.len()
        ),
    )?;
    for (idx, &(tid, mask, ts, ok)) in completed.iter().enumerate() {
        let exp_tid = (513 + idx) as u64;
        check(
            tid == exp_tid && mask == 0x1F && ts == base_ts + 300 * SEC && ok,
            &format!("completed slot mismatch at {idx}: tid={tid} mask={mask:#x} ok={ok}"),
        )?;
    }

    let mut extra_emits = 0usize;
    tracker.on_book_mid(23, E8, base_ts + 600 * SEC, |_, _, _| {
        extra_emits += 1;
        Ok(())
    })?;
    tracker.drain_eof(base_ts + 600 * SEC, |_, _, _| {
        extra_emits += 1;
        Ok(())
    })?;
    check(
        extra_emits == 0,
        &format!("expected 0 extra emits after ring drained, got {extra_emits}"),
    )?;

    Ok(())
}

#[test]
fn test_post_close_tick_by_tick_barriers_exact_order() -> TestResult {
    // Case A: Long @ 1.00 (100_000_000 = E8) at t=0:
    // +400ms -> -5.1 bps (99_949_000) locks hit_corr_m5_p15 = Down; hit_corr_m8_p15 & hit_maker_p8 remain None.
    let mut snap_400 = PostCloseTracker::new();
    snap_400.push_slot((0, 0, 2000), 1, Side::Long, 0, E8);
    let mut cnt = 0usize;
    snap_400.on_book_mid(0, 99_949_000, 400 * MS, |_, _, _| {
        cnt += 1;
        Ok(())
    })?;
    check(cnt == 0, "400ms tick must not complete slot")?;
    let mut s400_out = Vec::new();
    snap_400.drain_eof(400 * MS, |s, _, ok| {
        s400_out.push((*s, ok));
        Ok(())
    })?;
    check(
        s400_out.len() == 1 && !s400_out[0].1,
        "expected 1 incomplete slot at 400ms",
    )?;
    let slot_400 = s400_out[0].0;
    check(
        slot_400.hit_opt(2) == Some(HitFirst::Down)
            && slot_400.hit_opt(4).is_none()
            && slot_400.hit_opt(0).is_none()
            && slot_400.p8_ts_ms_opt().is_none(),
        &format!(
            "Case A +400ms barriers mismatch: m5={:?} m8={:?} p8={:?}",
            slot_400.hit_opt(2),
            slot_400.hit_opt(4),
            slot_400.p8_ts_ms_opt()
        ),
    )?;

    // +1s -> +20.0 bps (100_200_000) locks hit_maker_p8 = Up (ts=1000) & hit_corr_m8_p15 = Up; m5 stays Down.
    let mut snap_1s = PostCloseTracker::new();
    snap_1s.push_slot((0, 0, 2000), 1, Side::Long, 0, E8);
    snap_1s.on_book_mid(0, 99_949_000, 400 * MS, |_, _, _| Ok(()))?;
    snap_1s.on_book_mid(0, 100_200_000, SEC, |_, _, _| Ok(()))?;
    let mut s1s_out = Vec::new();
    snap_1s.drain_eof(SEC, |s, _, ok| {
        s1s_out.push((*s, ok));
        Ok(())
    })?;
    let slot_1s = s1s_out[0].0;
    check(
        slot_1s.hit_opt(0) == Some(HitFirst::Up)
            && slot_1s.p8_ts_ms_opt() == Some(1_000)
            && slot_1s.hit_opt(2) == Some(HitFirst::Down)
            && slot_1s.hit_opt(4) == Some(HitFirst::Up),
        "Case A +1s barriers mismatch",
    )?;

    // Full completion of Case A across +15s, +30s, +60s, +180s, +300s
    let mut tracker_a = PostCloseTracker::new();
    tracker_a.push_slot((0, 0, 2000), 101, Side::Long, 0, E8);
    tracker_a.on_book_mid(0, 99_949_000, 400 * MS, |_, _, _| Ok(()))?;
    tracker_a.on_book_mid(0, 100_200_000, SEC, |_, _, _| Ok(()))?;
    let mut done_a = Vec::new();
    for h in [15, 30, 60, 180, 300] {
        tracker_a.on_book_mid(0, 100_200_000, h * SEC, |s, ts, ok| {
            done_a.push((*s, ts, ok));
            Ok(())
        })?;
    }
    check(
        done_a.len() == 1 && done_a[0].2,
        "Case A must complete at +300s",
    )?;
    let sa = done_a[0].0;
    check(
        sa.post_mae_bps <= -5.099
            && sa.post_mfe_bps >= 19.999
            && (0..5).all(|i| sa.mo_opt(i).is_some())
            && sa.hit_opt(2) == Some(HitFirst::Down)
            && sa.hit_opt(4) == Some(HitFirst::Up)
            && sa.hit_opt(0) == Some(HitFirst::Up)
            && sa.p8_ts_ms_opt() == Some(1_000),
        "Case A completed metrics/barriers mismatch",
    )?;

    // Case B: Short @ 1.00 (E8), close at t=0:
    // +500ms: mid rises +10.2 bps (100_102_000) -> Short return = -10.2 bps -> locks Down & p8_ts_ms=500.
    // +2s: mid drops -16.0 bps (99_840_000) -> Short return = +16.0 bps -> barriers MUST NOT flip!
    let mut tracker_b = PostCloseTracker::new();
    tracker_b.push_slot((0, 0, 2000), 102, Side::Short, 0, E8);
    tracker_b.on_book_mid(0, 100_102_000, 500 * MS, |_, _, _| Ok(()))?;
    tracker_b.on_book_mid(0, 99_840_000, 2 * SEC, |_, _, _| Ok(()))?;
    let mut done_b = Vec::new();
    for h in [15, 30, 60, 180, 300] {
        tracker_b.on_book_mid(0, 99_840_000, h * SEC, |s, ts, ok| {
            done_b.push((*s, ts, ok));
            Ok(())
        })?;
    }
    check(
        done_b.len() == 1 && done_b[0].2,
        "Case B must complete at +300s",
    )?;
    let sb = done_b[0].0;
    check(
        sb.hit_opt(0) == Some(HitFirst::Down)
            && sb.p8_ts_ms_opt() == Some(500)
            && sb.hit_opt(2) == Some(HitFirst::Down)
            && sb.hit_opt(4) == Some(HitFirst::Down),
        "Case B Short barriers flipped or wrong timestamp",
    )?;

    // Case C: 60s window cutoff (Long @ E8, flat at +15s,+30s,+60s, +20 bps at +61s,+180s,+300s).
    let mut tracker_c = PostCloseTracker::new();
    tracker_c.push_slot((0, 0, 2000), 103, Side::Long, 0, E8);
    for h in [15, 30, 60] {
        tracker_c.on_book_mid(0, E8, h * SEC, |_, _, _| Ok(()))?;
    }
    let mut done_c = Vec::new();
    for h in [61, 180, 300] {
        tracker_c.on_book_mid(0, 100_200_000, h * SEC, |s, ts, ok| {
            done_c.push((*s, ts, ok));
            Ok(())
        })?;
    }
    check(
        done_c.len() == 1 && done_c[0].2,
        "Case C must complete at +300s",
    )?;
    let sc = done_c[0].0;
    check(
        sc.hit_opt(2).is_none()
            && sc.hit_opt(4).is_none()
            && sc.hit_opt(0) == Some(HitFirst::Up)
            && sc.p8_ts_ms_opt() == Some(61_000),
        "Case C 60s corridor cutoff vs 300s maker barrier mismatch",
    )?;

    // Verify write_post_close_slot JSONL serialization + VaultEventRecord deserialization
    let dir = TempDirGuard::new("v41_post_close_ser")?;
    let jsonl_path = dir.0.join("slot.jsonl");
    {
        let mut bw = BufWriter::new(File::create(&jsonl_path)?);
        write_post_close_slot(&mut bw, ArmId::M3Ref, "SOLUSDT", &sa, 300 * SEC, true)?;
        use std::io::Write;
        bw.flush()?;
    }
    let line = fs::read_to_string(&jsonl_path)?;
    check(
        line.contains("\"event_type\":\"post_close_update\""),
        "serialized JSONL must contain event_type=post_close_update",
    )?;
    let parsed: VaultEventRecord = serde_json::from_str(line.trim())?;
    check(
        matches!(
            parsed,
            VaultEventRecord::PostCloseUpdate {
                trade_id: 101,
                hit_maker_p8: Some(HitFirst::Up),
                hit_p8_ts_ms: Some(1_000),
                hit_corr_m5_p15: Some(HitFirst::Down),
                hit_corr_m8_p15: Some(HitFirst::Up),
                completed: true,
                ..
            }
        ),
        "deserialized VaultEventRecord::PostCloseUpdate mismatch",
    )?;

    // Verify AblationVaultHub end-to-end post_close pipeline
    let hub_dir = dir.0.join("hub");
    let mut hub = AblationVaultHub::create(&hub_dir, &[&M3_POLICY])?;
    let sol_spec = InstrumentSpecE8 {
        symbol: "SOLUSDT".into(),
        tick_size_e8: 100_000,
        qty_step_e8: 10_000_000,
        min_order_qty_e8: 10_000_000,
        min_notional_e8: 5 * E8_128,
        funding_interval_mins: 480,
    };
    hub.sync_masks(&[sol_spec], &["SOLUSDT".into()], &[&M3_POLICY]);
    let bundle = ClosedTradeBundle {
        record: ClosedTradeRecord {
            ts_ns: 1_000 * SEC,
            arm: ArmId::M3Ref,
            tier: CapitalTier::tier2000(),
            symbol: "SOLUSDT".into(),
            side: Side::Long,
            qty_e8: 10 * E8,
            entry_px_e8: 100 * E8,
            exit_px_e8: 100 * E8 + 17_000_000,
            last_exit_px_e8: 100 * E8_128 + 17_000_000,
            gross_e8: 1_700_000,
            fees_e8: 400_000,
            funding_e8: 0,
            net_e8: 1_300_000,
            net_bps: 13.0,
            hold_secs: 2.0,
            exit_reason: ExitReason::TakeProfitSv,
            wallet_after_e8: 2_000 * E8_128 + 1_300_000,
            drift_e8: 0,
            reached_non_stub_ts_ns: None,
            fr_at_30m_bps: None,
            upnl_at_30m_bps: None,
            first_be_touch_ts_ns: None,
            open_slots_same_side_at_entry: 0,
            sec_to_mae_200_bp: None,
            sec_to_mae_500_bp: None,
            sec_to_mae_945_bp: None,
            sec_to_mae_1500_bp: None,
            best_recovery_after_500bp_bps: None,
        },
        forensics: ClosedTradeForensics {
            close_ts_ns: 1_000 * SEC,
            micro: EntryMicroContext::default(),
            ..Default::default()
        },
        treasury: None,
        prune_rule: PruneRule::None,
        vault_locked_e8: 0,
        compound_e8: 0,
        effective_clip_e8: CapitalTier::tier2000().target_clip_e8(),
    };
    hub.on_trade_closed(0, Some(0), &bundle, None)?;
    let ref_px = bundle.record.markout_ref_px_e8();
    hub.on_book_mid(0, ref_px - (ref_px * 6) / 10_000, 1_000 * SEC + 400 * MS)?;
    for h in [1, 15, 30, 60, 180, 300] {
        hub.on_book_mid(0, ref_px + (ref_px * 20) / 10_000, (1_000 + h) * SEC)?;
    }
    let summary = AblationSummary {
        classification: "TEST".into(),
        m_cum_ref: 329,
        rtt_ms: 0.0,
        events_total: 1,
        specs_loaded: 1,
        bybit_book_events: 1,
        bybit_trade_events: 0,
        bybit_funding_events: 0,
        binance_bbo_events: 0,
        binance_trade_events: 0,
        malformed_lines: 0,
        global_max_abs_drift_e8: 0,
        portfolios: Vec::new(),
        m1_v1_minus_m1_ref: Vec::new(),
        m1_v2_minus_m1_ref: Vec::new(),
        m1_fortress_v3_minus_m1_ref: Vec::new(),
        m1_fortress_v3_minus_m1_v1: Vec::new(),
        m3_v1_minus_m3_ref: Vec::new(),
        m3_v2_minus_m3_ref: Vec::new(),
        m4_v1_minus_m4_ref: Vec::new(),
        m4_v2_minus_m4_ref: Vec::new(),
        m4_fortress_v3_minus_m4_ref: Vec::new(),
        m4_fortress_v3_minus_m4_v1: Vec::new(),
        m1_ref_minus_m3_ref: Vec::new(),
        m4_ref_minus_m3_ref: Vec::new(),
    };
    hub.finish(&summary, 1_300 * SEC, &BTreeMap::new())?;
    let hub_evs = read_jsonl_events(&hub_dir.join("M3_Ref").join("events.jsonl"))?;
    let pc_ev = hub_evs
        .iter()
        .find(|e| matches!(e, VaultEventRecord::PostCloseUpdate { .. }));
    check(
        matches!(
            pc_ev,
            Some(VaultEventRecord::PostCloseUpdate {
                hit_corr_m5_p15: Some(HitFirst::Down),
                hit_corr_m8_p15: Some(HitFirst::Up),
                hit_maker_p8: Some(HitFirst::Up),
                completed: true,
                ..
            })
        ),
        "AblationVaultHub end-to-end PostCloseUpdate verification failed",
    )?;

    Ok(())
}

#[test]
fn test_post_close_eof_partial_horizons_none() -> TestResult {
    let dir = TempDirGuard::new("v41_post_close_eof")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        0.0,
        0,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;
    for sym in ["BTCUSDT", "SOLUSDT", "ADAUSDT"] {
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

    // Open ADAUSDT at t=10s and keep it open until EOF (price stays flat at 10 * E8).
    let t_ada = open_long_pos(&mut run, 10 * SEC, "ADAUSDT", 10 * E8, 100_000, 1_000 * E8)?;

    // Open and close SOLUSDT via TakeProfitSv.
    let mut t_sol = open_long_pos(
        &mut run,
        t_ada + 2 * SEC,
        "SOLUSDT",
        100 * E8,
        100_000,
        1_000 * E8,
    )?;
    t_sol += 2 * SEC;
    let tp_px = 100 * E8 + (100 * E8 * 17) / 10_000;
    run.process_event(&ev_book(
        t_sol,
        "SOLUSDT",
        tp_px,
        tp_px + 100_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(t_sol, "SOLUSDT", tp_px, tp_px + 100_000))?;
    let t_close = t_sol + 10 * MS;
    run.process_event(&ev_trade(
        t_close,
        "SOLUSDT",
        Side::Long,
        tp_px + 100_000,
        10_000 * E8,
    ))?;

    // Advance SOLUSDT BookL2 ticks up to close_ts + 45s (>= 15s, 30s; < 60s).
    for dt in [15 * SEC, 30 * SEC, 45 * SEC] {
        run.process_event(&ev_book(
            t_close + dt,
            "SOLUSDT",
            tp_px + 500_000,
            tp_px + 600_000,
            1_000 * E8,
            1_000 * E8,
        ))?;
    }
    let summary = run.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "EOF partial test drift must be 0",
    )?;

    let trades = read_jsonl_trades(&dir.0.join("M3_Ref").join("trades.jsonl"))?;
    check(
        trades
            .iter()
            .any(|t| t.symbol == "SOLUSDT" && t.exit_reason == ExitReason::TakeProfitSv)
            && trades
                .iter()
                .any(|t| t.symbol == "ADAUSDT" && t.exit_reason == ExitReason::EndOfStreamMtm),
        "expected SOLUSDT TakeProfitSv and ADAUSDT EndOfStreamMtm",
    )?;

    let evs = read_jsonl_events(&dir.0.join("M3_Ref").join("events.jsonl"))?;
    let pc_evs: Vec<&VaultEventRecord> = evs
        .iter()
        .filter(|e| matches!(e, VaultEventRecord::PostCloseUpdate { .. }))
        .collect();
    check(
        pc_evs.len() == 1,
        &format!(
            "expected exactly 1 PostCloseUpdate (SOLUSDT only), got {}",
            pc_evs.len()
        ),
    )?;
    let Some(VaultEventRecord::PostCloseUpdate {
        symbol,
        mo_15s_bps,
        mo_30s_bps,
        mo_60s_bps,
        mo_180s_bps,
        mo_300s_bps,
        completed,
        ..
    }) = pc_evs.first()
    else {
        return Err("missing PostCloseUpdate".into());
    };
    check(
        symbol == "SOLUSDT"
            && !*completed
            && mo_15s_bps.is_some()
            && mo_30s_bps.is_some()
            && mo_60s_bps.is_none()
            && mo_180s_bps.is_none()
            && mo_300s_bps.is_none(),
        "EOF partial PostCloseUpdate horizons/completed mismatch",
    )?;

    Ok(())
}

#[test]
fn test_last_exit_px_eliminates_vwap_partial_exit_artifact() -> TestResult {
    check(
        operable_symbol_index("EDENUSDT").is_none(),
        "EDENUSDT must be outside OPERABLE_SYMBOLS to validate Patch 1",
    )?;

    let dir = TempDirGuard::new("v41_last_exit_px")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        4.0,
        0,
        vec![&M1_V1_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;

    // Register BTCUSDT + STANDARD_12 first (13 specs) so EDENUSDT gets sym_idx >= 12!
    let mut ordered: Vec<&str> = Vec::with_capacity(24);
    ordered.push(ORACLE_SYMBOL);
    ordered.extend_from_slice(&STANDARD_12);
    for s in all_v13_tradeable_union() {
        if !ordered.contains(&s) {
            ordered.push(s);
        }
    }
    let eden_idx = ordered
        .iter()
        .position(|&s| s == "EDENUSDT")
        .ok_or("missing EDENUSDT")?;
    check(
        ordered.len() == 24 && eden_idx >= 12,
        &format!("expected 24 symbols with EDENUSDT idx >= 12, got {eden_idx}"),
    )?;
    for (idx, sym) in ordered.iter().enumerate() {
        let (tick, step) = if *sym == "EDENUSDT" {
            (1_000, 10_000_000)
        } else {
            (10_000, 10_000_000)
        };
        run.process_event(&ev_spec((idx + 1) as i64, sym, tick, step))?;
    }
    run.process_event(&ev_obbo(100, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        101,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // Open Short on EDENUSDT at entry_px = 7_906_000 (ask = 7_906_000, bid = 7_905_000).
    let entry_px = 7_906_000;
    let t_open = open_short_pos(
        &mut run,
        10 * SEC,
        "EDENUSDT",
        7_905_000,
        entry_px,
        1_000,
        20_000 * E8,
    )?;

    // Partial TakeProfitSv fill (~60% of 8300.6 EDEN -> 5000 EDEN) at resting TP (~7_893_000..7_898_000).
    let t_tp = t_open + 2 * SEC;
    run.process_event(&ev_book(
        t_tp,
        "EDENUSDT",
        7_889_000,
        7_890_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(t_tp, "EDENUSDT", 7_889_000, 7_890_000))?;
    run.process_event(&ev_trade(
        t_tp + 10 * MS,
        "EDENUSDT",
        Side::Short,
        7_889_000,
        5_000 * E8,
    ))?;

    // Crash upward to 9_450_000 (-1952.95 bps <= -1944.5) to trigger IsolatedLiquidation on remaining ~3300.6 EDEN!
    let t_liq = t_tp + 2 * SEC;
    run.process_event(&ev_obbo(t_liq, "EDENUSDT", 9_449_000, 9_451_000))?;
    run.process_event(&ev_book(
        t_liq,
        "EDENUSDT",
        9_449_000,
        9_451_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Advance BookL2 ticks at +1s, +5s, +15s, +60s around 9_450_000.
    for dt in [SEC, 5 * SEC, 15 * SEC, 60 * SEC] {
        run.process_event(&ev_book(
            t_liq + dt,
            "EDENUSDT",
            9_449_000,
            9_451_000,
            1_000 * E8,
            1_000 * E8,
        ))?;
    }
    let summary = run.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "Test 4 drift must be 0",
    )?;

    let trades = read_jsonl_trades(&dir.0.join("M1_CycleV1").join("trades.jsonl"))?;
    check(
        trades.len() == 1,
        &format!("expected 1 EDENUSDT trade, got {}", trades.len()),
    )?;
    let tr = &trades[0];
    check(
        tr.symbol == "EDENUSDT"
            && tr.entry_px_e8 == entry_px
            && tr.exit_reason == ExitReason::IsolatedLiquidation
            && tr.last_exit_px_e8 == 9_450_000
            && tr.exit_px_e8 < 9_450_000
            && tr.drift_e8 == 0
            && (tr.gross_e8 - tr.fee_in_e8 - tr.fee_out_e8 - tr.funding_e8 == tr.net_e8),
        &format!(
            "EDENUSDT trade accounting/last_exit_px mismatch: exit={} last_exit={} gross={} fi={} fo={} fund={} net={}",
            tr.exit_px_e8, tr.last_exit_px_e8, tr.gross_e8, tr.fee_in_e8, tr.fee_out_e8, tr.funding_e8, tr.net_e8
        ),
    )?;

    let evs = read_jsonl_events(&dir.0.join("M1_CycleV1").join("events.jsonl"))?;
    let mk_ev = evs.iter().find(|e| {
        matches!(
            e,
            VaultEventRecord::MarkoutUpdate { trade_id, symbol, .. }
                if *trade_id == tr.trade_id && symbol == "EDENUSDT"
        )
    });
    let Some(VaultEventRecord::MarkoutUpdate {
        ref_px_e8,
        markout_1s_bps,
        completed,
        ..
    }) = mk_ev
    else {
        return Err(
            "missing MarkoutUpdate for EDENUSDT (Patch 1 spec_syms resolution failed)".into(),
        );
    };
    let mk1 = markout_1s_bps.ok_or("missing markout_1s_bps")?;
    check(
        *ref_px_e8 == 9_450_000 && mk1.abs() < 2.0 && *completed,
        &format!(
            "EDENUSDT MarkoutUpdate mismatch: ref_px={ref_px_e8} mk1={mk1} completed={completed}"
        ),
    )?;

    // Direct PortfolioLedger + build_ledger_close verification for PruneEmergency after partial exit
    let mut ledger = PortfolioLedger::new(ArmId::M3Ref, CapitalTier::tier2000());
    ledger.apply_entry_fill("EDENUSDT", Side::Short, 7_906_000, 1_000 * E8, false, SEC)?;
    let part = ledger.apply_exit_fill(
        "EDENUSDT",
        7_890_000,
        600 * E8,
        false,
        2 * SEC,
        ExitReason::TakeProfitSv,
    )?;
    check(part.is_none(), "partial exit must keep position open")?;
    let final_prune_px = 9_100_000;
    let close = ledger
        .apply_exit_fill(
            "EDENUSDT",
            final_prune_px,
            400 * E8,
            true,
            3 * SEC,
            ExitReason::PruneEmergency,
        )?
        .ok_or("final PruneEmergency exit must close position")?;
    let exp_vwap = ((600_i128 * 7_890_000 + 400_i128 * i128::from(final_prune_px)) / 1_000) as i64;
    check(
        close.record.last_exit_px_e8 == i128::from(final_prune_px)
            && close.record.exit_px_e8 == exp_vwap
            && close.record.markout_ref_px_e8() == final_prune_px
            && close.record.drift_e8 == 0,
        "PruneEmergency after partial exit last_exit_px_e8 vs VWAP mismatch",
    )?;

    Ok(())
}

#[test]
fn test_echo_zero_queue_abort_suppressed_and_multitier_preserved() -> TestResult {
    let dir = TempDirGuard::new("v41_echo_zero")?;
    let micro = CapitalTier::from_usd(64);
    let tier500 = CapitalTier::from_usd(500);
    let mut run =
        AblationRunner::with_policies_and_tiers(50.0, 0, vec![&M3_POLICY], &[micro, tier500]);
    run.enable_vaults(&dir.0)?;

    // Register BTCUSDT, SOLUSDT (min_notional=$5 -> both tiers), and 6 symbols with min_notional=$150
    // (Tier64 max notional=$105 skips them; Tier500 clip=$164.06 enters them).
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    run.process_event(&ev_spec(2, "SOLUSDT", 10_000, 10_000_000))?;
    let hi_mn = [
        "XRPUSDT", "ADAUSDT", "AVAXUSDT", "DOGEUSDT", "DOTUSDT", "LINKUSDT",
    ];
    for (i, sym) in hi_mn.iter().enumerate() {
        run.process_event(&ev_spec_mn(
            (i + 3) as i64,
            sym,
            10_000,
            10_000_000,
            150 * E8,
        ))?;
    }
    run.process_event(&ev_obbo(20, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        21,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // Fill 1 Short (XRPUSDT) + 5 Longs (ADA, AVAX, DOGE, DOT, LINK) in Tier500 ONLY (Tier64 skipped by min_notional=$150).
    let mut t = 10 * SEC;
    t = open_short_pos(
        &mut run,
        t,
        "XRPUSDT",
        10 * E8 - 10_000,
        10 * E8,
        10_000,
        1_000 * E8,
    )?;
    for sym in ["ADAUSDT", "AVAXUSDT", "DOGEUSDT", "DOTUSDT", "LINKUSDT"] {
        t = open_long_pos(&mut run, t + 2 * SEC, sym, 10 * E8, 10_000, 1_000 * E8)?;
    }

    // Seed SOLUSDT sigma >= 12 bps while flat.
    let sol_px = 100 * E8;
    let sol_tk = 10_000;
    let sol_jump = sol_px / 500; // +20 bps -> sigma >= 20 bps
    let sol_obump = sol_px / 2500; // +4.0 bps -> passes Oracle (>=1.0), b_hat drift stays < 0.3 bps!
    let bq0 = 1_000 * E8;
    let bq1 = 10_000 * E8;
    let bq2 = 100_000 * E8;
    let t0 = t + 10 * SEC;
    run.process_event(&ev_obbo(t0, "SOLUSDT", sol_px, sol_px + sol_tk))?;
    run.process_event(&ev_book(t0, "SOLUSDT", sol_px, sol_px + sol_tk, bq0, bq0))?;
    run.process_event(&ev_book(
        t0 + SEC,
        "SOLUSDT",
        sol_px + sol_jump,
        sol_px + sol_jump + sol_tk,
        bq0,
        bq0,
    ))?;
    run.process_event(&ev_book(
        t0 + 2 * SEC,
        "SOLUSDT",
        sol_px,
        sol_px + sol_tk,
        bq0,
        bq0,
    ))?;
    run.process_event(&ev_obbo(t0 + 2 * SEC, "SOLUSDT", sol_px, sol_px + sol_tk))?;

    // At t_place1: Tier500 is at n_long == 5 (SlotCap vetoed!), while Tier64 places resting Long on SOLUSDT!
    let t_p1 = t0 + 5 * SEC;
    run.process_event(&ev_obbo(
        t_p1,
        "SOLUSDT",
        sol_px + sol_obump,
        sol_px + sol_obump + sol_tk,
    ))?;
    run.process_event(&ev_otrade(
        t_p1 + 5 * MS,
        "SOLUSDT",
        Side::Long,
        sol_px + sol_obump,
        500 * E8,
    ))?;
    run.process_event(&ev_book(
        t_p1 + 10 * MS,
        "SOLUSDT",
        sol_px,
        sol_px + sol_tk,
        bq1,
        E8,
    ))?;
    // Release Tier64 Place after 50ms RTT -> placed_ns = t_p1 + 65ms (keep bq1 so OFI has no negative dw).
    run.process_event(&ev_book(
        t_p1 + 65 * MS,
        "SOLUSDT",
        sol_px,
        sol_px + sol_tk,
        bq1,
        E8,
    ))?;
    run.process_event(&ev_obbo(t_p1 + 70 * MS, "SOLUSDT", sol_px, sol_px + sol_tk))?;

    // At t_p1 + 500ms: close ADAUSDT & AVAXUSDT Longs in Tier500 (Tier500 drops to n_long=3, n_short=1, imb=2).
    let t_rel = t_p1 + 500 * MS;
    let tp10 = 10 * E8 + (10 * E8 * 17) / 10_000;
    for sym in ["ADAUSDT", "AVAXUSDT"] {
        run.process_event(&ev_book(t_rel, sym, tp10, tp10 + 10_000, bq0, bq0))?;
        run.process_event(&ev_obbo(t_rel, sym, tp10, tp10 + 10_000))?;
        run.process_event(&ev_trade(
            t_rel + 10 * MS,
            sym,
            Side::Long,
            tp10 + 10_000,
            10_000 * E8,
        ))?;
    }

    // At t_p2 = t_p1 + 1000ms: trigger Long on SOLUSDT -> Tier64 already has entry, Tier500 PLACES resting Long!
    let t_p2 = t_p1 + 1_000 * MS;
    run.process_event(&ev_obbo(
        t_p2,
        "SOLUSDT",
        sol_px + sol_obump,
        sol_px + sol_obump + sol_tk,
    ))?;
    run.process_event(&ev_otrade(
        t_p2 + 5 * MS,
        "SOLUSDT",
        Side::Long,
        sol_px + sol_obump,
        500 * E8,
    ))?;
    run.process_event(&ev_book(
        t_p2 + 10 * MS,
        "SOLUSDT",
        sol_px,
        sol_px + sol_tk,
        bq2,
        E8,
    ))?;
    // Release Tier500 Place after 50ms RTT -> placed_ns = t_p2 + 65ms.
    run.process_event(&ev_book(
        t_p2 + 65 * MS,
        "SOLUSDT",
        sol_px,
        sol_px + sol_tk,
        bq2,
        E8,
    ))?;
    run.process_event(&ev_obbo(t_p2 + 70 * MS, "SOLUSDT", sol_px, sol_px + sol_tk))?;

    // At t_toxic = t_p1 + 2100ms:
    // - Tier64 age = 2035ms >= 2000ms (stale entry cancel fires first -> cancelled=0 in maybe_abort!)
    // - Tier500 age = 1035ms < 2000ms (no stale cancel -> u_bps ~ -3.2 < -0.5 -> cancelled=1 in maybe_abort!)
    let t_toxic = t_p1 + 2_100 * MS;
    run.process_event(&ev_book(
        t_toxic,
        "SOLUSDT",
        sol_px + 3_000_000,
        sol_px + 3_010_000,
        bq2,
        E8,
    ))?;

    // Feed 5 MORE toxic OracleBbo ticks inside the 50ms RTT window (echo_zero storm).
    for k in 1..=5_i64 {
        run.process_event(&ev_obbo(
            t_toxic + k * 5 * MS,
            "SOLUSDT",
            sol_px - 100_000_000,
            sol_px - 99_990_000,
        ))?;
    }
    // Release cancellations after RTT.
    run.process_event(&ev_book(
        t_toxic + 100 * MS,
        "SOLUSDT",
        sol_px + 3_000_000,
        sol_px + 3_010_000,
        bq0,
        bq0,
    ))?;

    let summary = run.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "Test 5 drift must be 0",
    )?;

    let evs = read_jsonl_events(&dir.0.join("M3_Ref").join("events.jsonl"))?;
    let qa_evs: Vec<&VaultEventRecord> = evs
        .iter()
        .filter(|e| matches!(e, VaultEventRecord::QueueAbort { .. }))
        .collect();
    let zero_qa = qa_evs
        .iter()
        .filter(|e| {
            matches!(
                e,
                VaultEventRecord::QueueAbort {
                    cancelled_orders: 0,
                    ..
                }
            )
        })
        .count();
    check(
        qa_evs.len() == 1 && zero_qa == 0,
        &format!(
            "expected exactly 1 QueueAbort and 0 echo_zero events, got total={} zero={zero_qa}",
            qa_evs.len()
        ),
    )?;
    let has_t500_qa = qa_evs.iter().any(|e| {
        matches!(
            e,
            VaultEventRecord::QueueAbort {
                tier,
                symbol,
                cancelled_orders: 1,
                ..
            } if *tier == tier500 && symbol == "SOLUSDT"
        )
    });
    check(
        has_t500_qa,
        &format!(
            "Tier64 returning None must NOT silence Tier500 QueueAbort on the same tick; qa_evs={qa_evs:?} m_snap_slots={} t_snap_slots={} m_vetos={:?} t_vetos={:?}",
            summary.portfolios.first().map_or(0, |p| p.active_slots),
            summary.portfolios.get(1).map_or(0, |p| p.active_slots),
            summary.portfolios.first().map(|p| p.veto_breakdown),
            summary.portfolios.get(1).map(|p| p.veto_breakdown),
        ),
    )?;

    let m_snap = summary
        .portfolios
        .iter()
        .find(|p| p.tier == micro)
        .ok_or("missing Tier64 snapshot")?;
    let t_snap = summary
        .portfolios
        .iter()
        .find(|p| p.tier == tier500)
        .ok_or("missing Tier500 snapshot")?;
    check(
        m_snap.queue_aborts_count == 0 && t_snap.queue_aborts_count == 1,
        &format!(
            "queue_aborts_count mismatch: micro={} tier500={}",
            m_snap.queue_aborts_count, t_snap.queue_aborts_count
        ),
    )?;

    // Direct AblationVaultHub::on_queue_abort(..., 0) guard verification
    let dir_u = TempDirGuard::new("v41_qa_unit")?;
    {
        let mut hub = AblationVaultHub::create(&dir_u.0, &[&M3_POLICY])?;
        hub.on_queue_abort(0, micro, "SOLUSDT", QueueAbortReason::OracleToxic, 0, SEC)?;
        hub.on_queue_abort(
            0,
            tier500,
            "SOLUSDT",
            QueueAbortReason::OracleToxic,
            1,
            2 * SEC,
        )?;
        let dummy_sum = AblationSummary {
            classification: "TEST".into(),
            m_cum_ref: 329,
            rtt_ms: 0.0,
            events_total: 0,
            specs_loaded: 0,
            bybit_book_events: 0,
            bybit_trade_events: 0,
            bybit_funding_events: 0,
            binance_bbo_events: 0,
            binance_trade_events: 0,
            malformed_lines: 0,
            global_max_abs_drift_e8: 0,
            portfolios: Vec::new(),
            m1_v1_minus_m1_ref: Vec::new(),
            m1_v2_minus_m1_ref: Vec::new(),
            m1_fortress_v3_minus_m1_ref: Vec::new(),
            m1_fortress_v3_minus_m1_v1: Vec::new(),
            m3_v1_minus_m3_ref: Vec::new(),
            m3_v2_minus_m3_ref: Vec::new(),
            m4_v1_minus_m4_ref: Vec::new(),
            m4_v2_minus_m4_ref: Vec::new(),
            m4_fortress_v3_minus_m4_ref: Vec::new(),
            m4_fortress_v3_minus_m4_v1: Vec::new(),
            m1_ref_minus_m3_ref: Vec::new(),
            m4_ref_minus_m3_ref: Vec::new(),
        };
        hub.finish(&dummy_sum, 2 * SEC, &BTreeMap::new())?;
    }
    let unit_qa = read_jsonl_events(&dir_u.0.join("M3_Ref").join("events.jsonl"))?;
    check(
        unit_qa.len() == 1
            && matches!(
                unit_qa[0],
                VaultEventRecord::QueueAbort {
                    tier,
                    cancelled_orders: 1,
                    ..
                } if tier == tier500
            ),
        "AblationVaultHub::on_queue_abort(0) must emit 0 lines",
    )?;

    Ok(())
}

#[test]
fn test_per_fill_bbo_isolation_cross_symbol_release() -> TestResult {
    let dir = TempDirGuard::new("v41_bbo_iso")?;
    let mut run = AblationRunner::with_policies_and_tiers(
        20.0,
        60,
        vec![&M3_POLICY],
        &[CapitalTier::tier2000()],
    );
    run.enable_vaults(&dir.0)?;
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    run.process_event(&ev_spec(2, "SOLUSDT", 10_000, 10_000))?;
    run.process_event(&ev_spec(3, "DOGEUSDT", 1_000, 100_000))?;
    run.process_event(&ev_obbo(4, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        5,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    // Seed DOGEUSDT at $0.15 (1000x smaller than SOLUSDT @ $150).
    let doge_bid = 15_000_000;
    let doge_ask = 15_010_000;
    run.process_event(&ev_obbo(6, "DOGEUSDT", doge_bid, doge_ask))?;
    run.process_event(&ev_book(
        6,
        "DOGEUSDT",
        doge_bid,
        doge_ask,
        1_000 * E8,
        1_000 * E8,
    ))?;

    // Part A: Partial TakeProfitSv on SOLUSDT while DOGEUSDT is active at $0.15 -> verify pulse open_positions tp_px_e8 > 100*E8.
    let sol_bid = 150 * E8 - 10_000;
    let sol_ask = 150 * E8;
    let t_open = open_short_pos(
        &mut run,
        10 * SEC,
        "SOLUSDT",
        sol_bid,
        sol_ask,
        10_000,
        400_000_000,
    )?;
    // Partial TP fill (1.0 SOL of ~4.375 SOL) so sync_unified_tp_after_partial_exit re-quotes remaining ~3.375 SOL TP!
    let t_part = t_open + 2 * SEC;
    run.process_event(&ev_book(
        t_part,
        "SOLUSDT",
        149 * E8 + 70_000_000,
        149 * E8 + 71_000_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(
        t_part,
        "SOLUSDT",
        149 * E8 + 70_000_000,
        149 * E8 + 71_000_000,
    ))?;
    run.process_event(&ev_trade(
        t_part + 10 * MS,
        "SOLUSDT",
        Side::Short,
        149 * E8 + 70_000_000,
        E8,
    ))?;
    // Advance to pulse at t=61s using DOGEUSDT tick; verify SOLUSDT tp_px_e8 > 100*E8.
    let pulse_a = run
        .process_event(&ev_book(
            62 * SEC,
            "DOGEUSDT",
            doge_bid,
            doge_ask,
            1_000 * E8,
            1_000 * E8,
        ))?
        .ok_or("expected pulse at 62s")?;
    let sol_op = pulse_a
        .open_positions
        .iter()
        .find(|p| p.symbol == "SOLUSDT")
        .ok_or("missing SOLUSDT in pulse open_positions")?;
    check(
        sol_op.tp_px_e8.is_some_and(|tp| tp > 100 * E8_128),
        &format!(
            "SOLUSDT tp_px_e8 must be > 100*E8, got {:?}",
            sol_op.tp_px_e8
        ),
    )?;
    // Close remaining SOLUSDT via TakeProfitSv cleanly before Part B.
    run.process_event(&ev_trade(
        63 * SEC,
        "SOLUSDT",
        Side::Short,
        149 * E8 + 70_000_000,
        10_000 * E8,
    ))?;

    // Part B: Cross-symbol release via release_eligible on a DOGEUSDT ($0.15) tick!
    // Open a stub Short on SOLUSDT (0.2 SOL < 15% of $656.25 clip), trigger AntiStub at +1801s -> TakerClose at +1862s.
    let t_b0 = 200 * SEC;
    let t_stub = open_short_pos(
        &mut run, t_b0, "SOLUSDT", sol_bid, sol_ask, 10_000, 20_000_000,
    )?;
    // Keep SOLUSDT book & oracle neutral so AntiStub starts cleanly.
    let t_evict = t_stub + 1_802 * SEC;
    run.process_event(&ev_book(
        t_evict,
        "SOLUSDT",
        sol_bid,
        sol_ask,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(t_evict, "SOLUSDT", sol_bid, sol_ask))?;
    // At +61s after t_evict, AntiStub submits WireAction::TakerClose(SOLUSDT) with release = t_tk + 20ms.
    let t_tk = t_evict + 61 * SEC;
    run.process_event(&ev_book(
        t_tk,
        "SOLUSDT",
        sol_bid,
        sol_ask,
        1_000 * E8,
        1_000 * E8,
    ))?;
    // At t_tk + 25ms, feed a BookL2 tick on DOGEUSDT ($0.15, 1000x smaller price!) -> release_eligible executes SOLUSDT TakerClose!
    run.process_event(&ev_book(
        t_tk + 25 * MS,
        "DOGEUSDT",
        doge_bid,
        doge_ask,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let summary = run.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "Test 6 drift must be 0",
    )?;
    let trades = read_jsonl_trades(&dir.0.join("M3_Ref").join("trades.jsonl"))?;
    let stub_tr = trades
        .iter()
        .find(|t| t.symbol == "SOLUSDT" && t.exit_reason == ExitReason::PruneAntiStub)
        .ok_or("missing cross-symbol released PruneAntiStub SOLUSDT trade")?;
    check(
        stub_tr.exit_px_e8 == sol_ask
            && stub_tr.last_exit_px_e8 == i128::from(sol_ask)
            && stub_tr.drift_e8 == 0,
        &format!(
            "cross-symbol release used wrong price: exit={} expected={sol_ask}",
            stub_tr.exit_px_e8
        ),
    )?;

    // Part C: Direct verification that DOGEUSDT BBO would clamp SOLUSDT Short TP to $0.15 whereas SOLUSDT BBO keeps > $149
    let sol_spec = InstrumentSpecE8 {
        symbol: "SOLUSDT".into(),
        tick_size_e8: 10_000,
        qty_step_e8: 10_000,
        min_order_qty_e8: 10_000,
        min_notional_e8: 5 * E8_128,
        funding_interval_mins: 480,
    };
    let tp_with_sol = compute_funded_tp_px(
        Side::Short,
        sol_ask,
        10.0,
        0,
        Some((sol_bid, sol_ask)),
        Some(&sol_spec),
    );
    let tp_with_doge = compute_funded_tp_px(
        Side::Short,
        sol_ask,
        10.0,
        0,
        Some((doge_bid, doge_ask)),
        Some(&sol_spec),
    );
    check(
        tp_with_sol > 149 * E8 && tp_with_doge <= E8,
        &format!(
            "BBO isolation invariant check failed: sol_tp={tp_with_sol} doge_tp={tp_with_doge}"
        ),
    )?;

    Ok(())
}

#[test]
fn test_regime_1m_emits_mid_e8_100pct_even_without_trades() -> TestResult {
    let dir = TempDirGuard::new("v41_regime_mid")?;
    let mut run = AblationRunner::new(0.0, 60);
    run.enable_vaults(&dir.0)?;

    let union = all_v13_tradeable_union();
    check(
        union.len() == 23
            && [
                "1000PEPEUSDT",
                "EDENUSDT",
                "RIVERUSDT",
                "ZETAUSDT",
                "NMRUSDT",
                "IOTXUSDT",
                "FILUSDT",
            ]
            .iter()
            .all(|s| union.contains(s)),
        "expected all 23 tradeable symbols including all HiVol symbols",
    )?;

    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    for (idx, sym) in union.iter().enumerate() {
        run.process_event(&ev_spec((idx + 2) as i64, sym, 10_000, 10_000_000))?;
    }

    let mut expected_mids = BTreeMap::new();
    for (idx, &sym) in union.iter().enumerate() {
        let mid = ((idx as i64) + 1) * E8;
        expected_mids.insert(sym, i128::from(mid));
    }

    // Zero Trade events: feed BookL2 across t=1s, t=61s, t=121s.
    for t in [SEC, 61 * SEC, 121 * SEC] {
        run.process_event(&ev_book(
            t,
            ORACLE_SYMBOL,
            50_000 * E8,
            50_001 * E8,
            100 * E8,
            100 * E8,
        ))?;
        for (idx, &sym) in union.iter().enumerate() {
            let mid = ((idx as i64) + 1) * E8;
            run.process_event(&ev_book(
                t,
                sym,
                mid - 10_000,
                mid + 10_000,
                100 * E8,
                100 * E8,
            ))?;
        }
    }

    let summary = run.finish(0)?;
    check(
        summary.bybit_trade_events == 0 && summary.global_max_abs_drift_e8 == 0,
        "must have 0 trades and 0 drift",
    )?;

    let mkt_lines: Vec<Market1mRecord> = fs::read_to_string(dir.0.join("market_1m.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<Market1mRecord>(l)?))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    check(
        mkt_lines.len() >= 2,
        &format!("expected >= 2 market_1m records, got {}", mkt_lines.len()),
    )?;
    for rec in &mkt_lines {
        check(
            rec.symbols.len() == 24,
            &format!(
                "expected 24 symbols in market_1m, got {}",
                rec.symbols.len()
            ),
        )?;
        for sr in &rec.symbols {
            if sr.symbol == ORACLE_SYMBOL {
                check(sr.mid_e8.is_some(), "BTCUSDT mid_e8 must be Some")?;
            } else {
                let exp = expected_mids
                    .get(sr.symbol.as_str())
                    .copied()
                    .ok_or("unexpected symbol in market_1m")?;
                check(
                    sr.mid_e8 == Some(exp),
                    &format!(
                        "market_1m {}: expected mid_e8=Some({exp}), got {:?}",
                        sr.symbol, sr.mid_e8
                    ),
                )?;
            }
        }
    }

    for arm in ArmId::ALL {
        let vdir = policy_for(arm).vault_dir_name();
        let raw_lines: Vec<String> = fs::read_to_string(dir.0.join(vdir).join("regime_1m.jsonl"))?
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(String::from)
            .collect();
        check(
            raw_lines.len() >= 2,
            &format!(
                "{vdir}: expected >= 2 regime_1m records, got {}",
                raw_lines.len()
            ),
        )?;
        for raw in &raw_lines {
            let val: serde_json::Value = serde_json::from_str(raw)?;
            check(
                val.get("symbols").is_none(),
                &format!("{vdir}/regime_1m.jsonl must not duplicate symbols[]"),
            )?;
            let _rec: VaultRegimeRecord = serde_json::from_str(raw)?;
        }
    }

    Ok(())
}

#[test]
fn test_feeder_status_wired_and_cycle_compound_e8_accurate() -> TestResult {
    // Part A: NDJSON FeederStatus through run_paper_live_ablation CLI entrypoint (+ legacy tape check)
    let dir_a = TempDirGuard::new("v41_feeder_cli")?;
    let tape_path = dir_a.0.join("tape.ndjson");
    let out_jsonl = dir_a.0.join("pulses.jsonl");
    let sum_json = dir_a.0.join("summary.json");
    let vault_dir = dir_a.0.join("vaults");

    let spec_btc = serde_json::to_string(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    let spec_sol = serde_json::to_string(&ev_spec(2, "SOLUSDT", 10_000, 10_000_000))?;
    let book_btc = serde_json::to_string(&ev_book(
        SEC,
        ORACLE_SYMBOL,
        50_000 * E8,
        50_001 * E8,
        100 * E8,
        100 * E8,
    ))?;
    let book_sol = serde_json::to_string(&ev_book(
        2 * SEC,
        "SOLUSDT",
        100 * E8,
        100 * E8 + 10_000,
        100 * E8,
        100 * E8,
    ))?;
    let fs_health = r#"{"type":"feeder_status","recv_ns":10000000000,"status":"HEALTH","detail":"elapsed=60s"}"#;
    let fs_reconn = r#"{"type":"feeder_status","recv_ns":20000000000,"status":"RECONNECT","detail":"bybit reconnect=1"}"#;
    let tape_content = [
        spec_btc.as_str(),
        spec_sol.as_str(),
        book_btc.as_str(),
        book_sol.as_str(),
        fs_health,
        fs_reconn,
    ]
    .join("\n")
        + "\n";
    fs::write(&tape_path, tape_content)?;

    let args: Vec<String> = [
        "--input",
        tape_path.to_str().ok_or("bad path")?,
        "--rtt-ms",
        "4.0",
        "--out-jsonl",
        out_jsonl.to_str().ok_or("bad path")?,
        "--summary-json",
        sum_json.to_str().ok_or("bad path")?,
        "--vault-dir",
        vault_dir.to_str().ok_or("bad path")?,
        "--pulse-secs",
        "30",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let _cli_out = run_paper_live_ablation(&args)?;
    let sum_a: AblationSummary = serde_json::from_str(&fs::read_to_string(&sum_json)?)?;
    check(
        sum_a.malformed_lines == 0 && sum_a.global_max_abs_drift_e8 == 0,
        "Part A CLI summary malformed/drift non-zero",
    )?;
    for arm in ArmId::ALL {
        let vdir = policy_for(arm).vault_dir_name();
        let evs = read_jsonl_events(&vault_dir.join(vdir).join("events.jsonl"))?;
        let has_h = evs.iter().any(|e| {
            matches!(
                e,
                VaultEventRecord::FeederStatus { arm: a, status, detail, .. }
                    if *a == arm && status == "HEALTH" && detail == "elapsed=60s"
            )
        });
        let has_r = evs.iter().any(|e| {
            matches!(
                e,
                VaultEventRecord::FeederStatus { arm: a, status, detail, .. }
                    if *a == arm && status == "RECONNECT" && detail == "bybit reconnect=1"
            )
        });
        check(
            has_h && has_r,
            &format!("{vdir}: missing HEALTH or RECONNECT FeederStatus event"),
        )?;
    }

    // Legacy NDJSON tape without feeder_status lines
    let legacy_tape = dir_a.0.join("legacy.ndjson");
    let legacy_out = dir_a.0.join("legacy_pulses.jsonl");
    let legacy_sum = dir_a.0.join("legacy_summary.json");
    let legacy_vault = dir_a.0.join("legacy_vaults");
    fs::write(
        &legacy_tape,
        format!("{spec_btc}\n{spec_sol}\n{book_btc}\n{book_sol}\n"),
    )?;
    let legacy_args: Vec<String> = [
        "--input",
        legacy_tape.to_str().ok_or("bad path")?,
        "--out-jsonl",
        legacy_out.to_str().ok_or("bad path")?,
        "--summary-json",
        legacy_sum.to_str().ok_or("bad path")?,
        "--vault-dir",
        legacy_vault.to_str().ok_or("bad path")?,
    ]
    .into_iter()
    .map(String::from)
    .collect();
    let _legacy_res = run_paper_live_ablation(&legacy_args)?;
    let sum_leg: AblationSummary = serde_json::from_str(&fs::read_to_string(&legacy_sum)?)?;
    check(
        sum_leg.malformed_lines == 0 && sum_leg.global_max_abs_drift_e8 == 0,
        "legacy tape without feeder_status must have 0 malformed_lines and 0 drift",
    )?;

    // Part B: Cycle 1 settlement -> Cycle 2 compound_e8 & effective_clip_e8 across trades, regime_1m, summary.json
    let dir_b = TempDirGuard::new("v41_cycle_compound")?;
    let micro = CapitalTier::from_usd(64);
    let mut run = AblationRunner::with_policies_and_tiers(0.0, 30, vec![&M1_V1_POLICY], &[micro]);
    run.enable_vaults(&dir_b.0)?;
    run.process_event(&ev_spec(1, ORACLE_SYMBOL, 100_000, 10_000_000))?;
    run.process_event(&ev_spec(2, "ZETAUSDT", 10_000, 10_000_000))?;
    run.process_event(&ev_obbo(3, ORACLE_SYMBOL, 50_000 * E8, 50_001 * E8))?;
    run.process_event(&ev_otrade(
        4,
        ORACLE_SYMBOL,
        Side::Long,
        50_000 * E8,
        10 * E8,
    ))?;

    let mut t = 10 * SEC;
    for _ in 0..60 {
        t = push_long_tp_win(&mut run, t, "ZETAUSDT", E8, 10_000, 5_000 * E8)?;
    }
    // Cross 24h unlock so Cycle 1 settles cleanly with 0 red positions.
    let t_flush = 10 * SEC + HOUR_24 + 300 * SEC;
    run.process_event(&ev_book(
        t_flush,
        "ZETAUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;
    run.process_event(&ev_obbo(t_flush, "ZETAUSDT", E8, E8 + 10_000))?;

    // Reset 120s and execute a Cycle 2 trade + emit a pulse (>= 30s).
    t = t_flush + 120 * SEC;
    t = push_long_tp_win(&mut run, t, "ZETAUSDT", E8, 10_000, 5_000 * E8)?;
    run.process_event(&ev_book(
        t + 35 * SEC,
        "ZETAUSDT",
        E8,
        E8 + 10_000,
        1_000 * E8,
        1_000 * E8,
    ))?;

    let summary = run.finish(0)?;
    check(
        summary.global_max_abs_drift_e8 == 0,
        "Part B drift must be 0",
    )?;

    let m1_dir = dir_b.0.join("M1_CycleV1");
    let cf_val = fs::read_to_string(m1_dir.join("events.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["event_type"] == "cycle_flush")
        .ok_or("missing CycleFlush event in Cycle 1")?;
    let expected_compound = i128::from(
        cf_val["capital_retained_e8"]
            .as_i64()
            .ok_or("capital_retained_e8")?,
    );
    let op_wallet_after = i128::from(
        cf_val["op_wallet_after_e8"]
            .as_i64()
            .ok_or("op_wallet_after_e8")?,
    );
    let cf_drift = i128::from(cf_val["drift_e8"].as_i64().ok_or("drift_e8")?);
    let exp_clip = (micro.initial_wallet_e8() + expected_compound).saturating_mul(21) / 64;
    check(
        expected_compound > 0
            && op_wallet_after == micro.initial_wallet_e8() + expected_compound
            && cf_drift == 0,
        &format!(
            "Cycle 1 retained/wallet mismatch: retained={expected_compound} op={op_wallet_after}"
        ),
    )?;

    let trades_b = read_jsonl_trades(&m1_dir.join("trades.jsonl"))?;
    let c2_trade = trades_b.last().ok_or("missing Cycle 2 trade")?;
    check(
        trades_b.len() == 61
            && c2_trade.compound_e8 == expected_compound
            && c2_trade.effective_clip_e8 == exp_clip
            && c2_trade.drift_e8 == 0,
        &format!(
            "Cycle 2 trade compound/clip mismatch: count={} comp={} (exp {expected_compound}) clip={} (exp {exp_clip})",
            trades_b.len(),
            c2_trade.compound_e8,
            c2_trade.effective_clip_e8
        ),
    )?;

    let regimes_b: Vec<VaultRegimeRecord> = fs::read_to_string(m1_dir.join("regime_1m.jsonl"))?
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| Ok(serde_json::from_str::<VaultRegimeRecord>(l)?))
        .collect::<Result<Vec<_>, Box<dyn Error>>>()?;
    let last_reg = regimes_b.last().ok_or("missing regime_1m record")?;
    let reg_tier = last_reg.tiers.first().ok_or("missing regime tier")?;
    check(
        reg_tier.compound_e8 == expected_compound && reg_tier.effective_clip_e8 == exp_clip,
        &format!(
            "regime_1m compound/clip mismatch: comp={} clip={}",
            reg_tier.compound_e8, reg_tier.effective_clip_e8
        ),
    )?;

    let arm_sum: VaultArmSummary =
        serde_json::from_str(&fs::read_to_string(m1_dir.join("summary.json"))?)?;
    let tr_sum = arm_sum
        .treasury_tiers
        .first()
        .ok_or("missing treasury_tiers")?;
    check(
        tr_sum.compound_e8 == expected_compound
            && tr_sum.effective_clip_e8 == exp_clip
            && arm_sum.max_abs_drift_e8 == 0,
        &format!(
            "summary.json compound/clip mismatch: comp={} clip={}",
            tr_sum.compound_e8, tr_sum.effective_clip_e8
        ),
    )?;

    Ok(())
}
