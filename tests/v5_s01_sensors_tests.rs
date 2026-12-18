use std::collections::BTreeMap;
use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::application::ablation_flight_recorder::{FlightTrigger, FAST_DD_500BP_MAX_SECS};
use vortex_alfa::application::ablation_market_1m::{
    Market1mRecord, Market1mSymbol, MarketBar1mTracker,
};
use vortex_alfa::application::ablation_metrics::build_ablation_summary;
use vortex_alfa::application::ablation_runner::AblationRunner;
use vortex_alfa::application::ablation_telemetry::OpenPosition;
use vortex_alfa::application::ablation_vault::AblationVaultHub;
use vortex_alfa::application::ablation_vault_events::VaultEventRecord;
use vortex_alfa::application::ablation_vault_types::VaultTradeRecord;
use vortex_alfa::application::v5_s01_sensors::{
    apply_entry_fill_sensors, capture_entry_micro_snap, compute_l1_ratio_at_fill,
    parse_statm_resident_kib, read_engine_rss_kib, EntryMicroSnap, QueueFillRealism,
};
use vortex_alfa::domain::arms::active_arm_registry;
use vortex_alfa::domain::arms::universes::{ORACLE_SYMBOL, UNIVERSE_18};
use vortex_alfa::domain::signals::ablation_signals::{SignalEngine, SymbolMicroState};
use vortex_alfa::domain::signals::ablation_types::{CapitalTier, InstrumentSpecE8, LiveEvent};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type TestResult = Result<(), Box<dyn Error>>;
const SEC_NS: i64 = 1_000_000_000;
const BASE_TS: i64 = 1_760_000_000 * SEC_NS;
const E8: i64 = SCALE_E8 as i64;
const PX0: i64 = 100 * E8;
const SPREAD_E8: i64 = 2_000_000;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vortex_v5_sensors_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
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

fn spec_ev(sym: &str, ts: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        tick_size_e8: 1_000_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * E8,
        funding_interval_mins: 480,
    }
}

fn book_ev(sym: &str, ts: i64, bid: i64, bq: i64, aq: i64, l5: (i128, i128)) -> LiveEvent {
    LiveEvent::BookL2 {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        bids: vec![[bid, bq]],
        asks: vec![[bid + SPREAD_E8, aq]],
        bid_l5_e8: l5.0,
        ask_l5_e8: l5.1,
    }
}

fn run_single_entry_trade(rtt_ms: f64, wait_ns: i64, vault: &std::path::Path) -> TestResult {
    let mut runner = AblationRunner::with_tiers(rtt_ms, 600, &[CapitalTier::tier2000()]);
    runner.enable_vaults_with_options(vault, false)?;
    let mut ts = BASE_TS;
    let sym = UNIVERSE_18[0];
    runner.process_event(&spec_ev(ORACLE_SYMBOL, ts))?;
    runner.process_event(&spec_ev(sym, ts))?;
    ts += SEC_NS;
    runner.process_event(&LiveEvent::OracleBbo {
        recv_ns: ts,
        exch_ns: ts,
        symbol: ORACLE_SYMBOL.into(),
        bid_e8: PX0,
        ask_e8: PX0 + SPREAD_E8,
        bid_qty_e8: 5 * E8,
        ask_qty_e8: 5 * E8,
    })?;
    runner.process_event(&LiveEvent::FundingTick {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        funding_rate: 0.0001,
        next_funding_ns: ts + 3_600 * SEC_NS,
        mark_price_e8: PX0 + 10_000_000,
        index_price_e8: PX0,
        is_settlement: false,
    })?;
    runner.process_event(&book_ev(
        sym,
        ts,
        PX0,
        100_000,
        100_000,
        (100 * SCALE_E8, 100 * SCALE_E8),
    ))?;
    ts += 2 * SEC_NS;
    runner.process_event(&book_ev(
        sym,
        ts,
        PX0 - 4_000_000,
        100_000,
        100_000,
        (100 * SCALE_E8, 100 * SCALE_E8),
    ))?;
    ts += 2 * SEC_NS;
    runner.process_event(&LiveEvent::OracleBbo {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        bid_e8: PX0 + 6_000_000,
        ask_e8: PX0 + 8_000_000,
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
    })?;
    runner.process_event(&LiveEvent::OracleTrade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        side: Side::Long,
        price_e8: PX0,
        qty_e8: 20 * E8,
    })?;
    runner.process_event(&book_ev(
        sym,
        ts,
        PX0,
        10 * E8,
        100_000,
        (500 * SCALE_E8, 300 * SCALE_E8),
    ))?;
    runner.process_event(&LiveEvent::Trade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        side: Side::Long,
        price_e8: PX0,
        qty_e8: 20 * E8,
    })?;
    ts += 30_000_000;
    runner.process_event(&LiveEvent::Trade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        side: Side::Long,
        price_e8: PX0 + SPREAD_E8,
        qty_e8: 100_000,
    })?;
    ts += wait_ns;
    runner.process_event(&LiveEvent::Trade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.into(),
        side: Side::Short,
        price_e8: PX0,
        qty_e8: 200 * E8,
    })?;
    let _ = runner.finish(0)?;
    Ok(())
}

#[test]
fn test_bv01_market_1m_l5_depth_and_serde_retrocompat() -> TestResult {
    let mut tracker = MarketBar1mTracker::new();
    tracker.on_book_l2_with_l5(
        0,
        (PX0, E8),
        (PX0 + SPREAD_E8, E8),
        (500 * SCALE_E8, 700 * SCALE_E8),
    );
    tracker.on_book_l2_with_l5(
        0,
        (PX0, E8),
        (PX0 + SPREAD_E8, E8),
        (350 * SCALE_E8, 450 * SCALE_E8),
    );
    let syms = vec!["SOLUSDT".to_owned()];
    let se = SignalEngine::new();
    let rec1 = tracker.build_pulse_record((1, BASE_TS, 0.0), &syms, &se, &BTreeMap::new());
    assert_eq!(rec1.symbols[0].min_bid_l5_e8, Some(350 * SCALE_E8));
    assert_eq!(rec1.symbols[0].min_ask_l5_e8, Some(450 * SCALE_E8));
    let rec2 = tracker.build_pulse_record(
        (2, BASE_TS + 60 * SEC_NS, 0.0),
        &syms,
        &se,
        &BTreeMap::new(),
    );
    assert_eq!(rec2.symbols[0].min_bid_l5_e8, None);
    assert_eq!(rec2.symbols[0].min_ask_l5_e8, None);

    let legacy_ev: LiveEvent = serde_json::from_str(
        r#"{"type":"BookL2","recv_ns":1,"exch_ns":1,"symbol":"SOLUSDT","bids":[[100,1]],"asks":[[101,1]]}"#,
    )?;
    assert!(matches!(
        legacy_ev,
        LiveEvent::BookL2 {
            bid_l5_e8: 0,
            ask_l5_e8: 0,
            ..
        }
    ));
    let legacy_m1m: Market1mSymbol = serde_json::from_str(
        r#"{"symbol":"SOLUSDT","mid_e8":100,"open_mid_e8":100,"high_mid_e8":100,"low_mid_e8":100,"close_mid_e8":100,"min_l1_depth_e8":10,"spread_bps":1.0,"spread_max_1m_bps":1.0,"spread_bin_bps":0.0,"sigma_60s_bps":15.0,"ticks_1m":1}"#,
    )?;
    assert_eq!(legacy_m1m.min_bid_l5_e8, None);
    assert_eq!(legacy_m1m.min_ask_l5_e8, None);

    let guard = TempDirGuard::new("bv01")?;
    let mut runner = AblationRunner::with_tiers(0.0, 60, &[CapitalTier::tier100()]);
    runner.enable_vaults_with_options(&guard.path, false)?;
    let mut ts = BASE_TS;
    runner.process_event(&spec_ev("SOLUSDT", ts))?;
    ts += SEC_NS;
    runner.process_event(&book_ev(
        "SOLUSDT",
        ts,
        PX0,
        E8,
        E8,
        (420 * SCALE_E8, 510 * SCALE_E8),
    ))?;
    ts += 65 * SEC_NS;
    let p = runner.process_event(&book_ev(
        "SOLUSDT",
        ts,
        PX0,
        E8,
        E8,
        (600 * SCALE_E8, 650 * SCALE_E8),
    ))?;
    assert!(p.is_some());
    let _ = runner.finish(0)?;
    let lines = fs::read_to_string(guard.path.join("market_1m.jsonl"))?;
    let parsed: Market1mRecord =
        serde_json::from_str(lines.lines().next().ok_or("missing market_1m line")?)?;
    assert_eq!(parsed.symbols[0].min_bid_l5_e8, Some(420 * SCALE_E8));
    assert_eq!(parsed.symbols[0].min_ask_l5_e8, Some(510 * SCALE_E8));
    Ok(())
}

#[test]
fn test_bv03_entry_micro_snap_size_and_trades_jsonl() -> TestResult {
    assert!(std::mem::size_of::<EntryMicroSnap>() <= 48);
    let mut st = SymbolMicroState::default();
    st.on_bybit_book(BASE_TS, &[[PX0, 2 * E8]], &[[PX0 + SPREAD_E8, 3 * E8]]);
    st.on_bybit_book(
        BASE_TS + SEC_NS,
        &[[PX0 + 1_000_000, 4 * E8]],
        &[[PX0 + 3_000_000, 2 * E8]],
    );
    st.on_bybit_trade(BASE_TS + SEC_NS, Side::Long, 5 * E8);
    st.on_funding(PX0 + 10_000_000, PX0);
    let snap = capture_entry_micro_snap(Some(&st), BASE_TS + SEC_NS);
    assert!(snap.entry_bid_l1_e8 > 0 && snap.entry_ask_l1_e8 > 0);
    assert!(
        snap.entry_basis_bps > 0.0 && snap.entry_spread_bps > 0.0 && snap.entry_hawkes_rho > 0.0
    );

    let guard = TempDirGuard::new("bv03")?;
    run_single_entry_trade(0.0, 20_000_000, &guard.path)?;
    let raw = fs::read_to_string(guard.path.join("EXP_00_CTRL").join("trades.jsonl"))?;
    let line = raw.lines().next().ok_or("expected closed trade in bv03")?;
    let val: serde_json::Value = serde_json::from_str(line)?;
    for key in [
        "entry_bid_l1_e8",
        "entry_ask_l1_e8",
        "entry_basis_bps",
        "entry_ofi_10s",
        "entry_hawkes_rho",
        "entry_spread_bps",
    ] {
        assert!(
            val.get(key).is_some_and(serde_json::Value::is_number),
            "missing flattened {key}"
        );
    }
    let rec: VaultTradeRecord = serde_json::from_str(line)?;
    assert!(rec.entry_snap.entry_bid_l1_e8 > 0 && rec.entry_snap.entry_spread_bps > 0.0);
    Ok(())
}

#[test]
fn test_bv04_fast_dd_500bp_dedup_and_causal_ring() -> TestResult {
    let guard = TempDirGuard::new("bv04")?;
    let mut hub = AblationVaultHub::create_with_options(&guard.path, active_arm_registry(), false)?;
    let spec = InstrumentSpecE8 {
        symbol: "SOLUSDT".into(),
        tick_size_e8: 1_000_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * SCALE_E8,
        funding_interval_mins: 480,
    };
    hub.sync_masks(&[spec], &["SOLUSDT".into()], active_arm_registry());

    let t0 = BASE_TS;
    for sec in 0..15i64 {
        let ts = t0 + (736 + sec) * SEC_NS;
        hub.on_book_l2_sensor_l5(
            0,
            ts,
            (PX0, 2 * E8),
            (PX0 + SPREAD_E8, 2 * E8),
            (100 * SCALE_E8, 100 * SCALE_E8),
            20.0,
            0.2,
        );
    }
    let drop_px = 94 * E8;
    let mut slow = OpenPosition::new("SOLUSDT", Side::Long, PX0, E8, 20 * SCALE_E8, 0, t0);
    slow.traj.on_ladder_tick(
        t0 + (i64::from(FAST_DD_500BP_MAX_SECS) + 50) * SEC_NS,
        t0,
        Side::Long,
        PX0,
        drop_px,
    );
    hub.on_fast_dd_500bp_check(
        0,
        CapitalTier::tier100(),
        0,
        &mut slow,
        drop_px,
        t0 + 650 * SEC_NS,
    )?;

    let mut fast = OpenPosition::new(
        "SOLUSDT",
        Side::Long,
        PX0,
        E8,
        20 * SCALE_E8,
        0,
        t0 + 700 * SEC_NS,
    );
    let trig_ts = t0 + 745 * SEC_NS;
    fast.traj
        .on_ladder_tick(trig_ts, fast.entry_ts_ns, Side::Long, PX0, drop_px);
    hub.on_fast_dd_500bp_check(0, CapitalTier::tier100(), 0, &mut fast, drop_px, trig_ts)?;
    let mut dedup = OpenPosition::new(
        "SOLUSDT",
        Side::Long,
        PX0,
        E8,
        20 * SCALE_E8,
        0,
        t0 + 760 * SEC_NS,
    );
    dedup.traj.on_ladder_tick(
        t0 + 800 * SEC_NS,
        dedup.entry_ts_ns,
        Side::Long,
        PX0,
        drop_px,
    );
    hub.on_fast_dd_500bp_check(
        0,
        CapitalTier::tier100(),
        0,
        &mut dedup,
        drop_px,
        t0 + 800 * SEC_NS,
    )?;
    for sec in 0..15i64 {
        let ts = t0 + (1_048 + sec) * SEC_NS;
        hub.on_book_l2_sensor_l5(
            0,
            ts,
            (PX0, 2 * E8),
            (PX0 + SPREAD_E8, 2 * E8),
            (100 * SCALE_E8, 100 * SCALE_E8),
            20.0,
            0.2,
        );
    }
    let mut after = OpenPosition::new(
        "SOLUSDT",
        Side::Long,
        PX0,
        E8,
        20 * SCALE_E8,
        0,
        t0 + 1_040 * SEC_NS,
    );
    after.traj.on_ladder_tick(
        t0 + 1_060 * SEC_NS,
        after.entry_ts_ns,
        Side::Long,
        PX0,
        drop_px,
    );
    hub.on_fast_dd_500bp_check(
        0,
        CapitalTier::tier100(),
        0,
        &mut after,
        drop_px,
        t0 + 1_060 * SEC_NS,
    )?;
    hub.finish(
        &build_ablation_summary(0.0, 6, (0, 1, [0; 5], 0), 0, Vec::new()),
        t0 + 1_060 * SEC_NS,
        &BTreeMap::new(),
    )?;

    let ev_txt = fs::read_to_string(guard.path.join("EXP_00_CTRL").join("events.jsonl"))?;
    let mut hits = Vec::new();
    for line in ev_txt.lines() {
        let v: serde_json::Value = serde_json::from_str(line)?;
        if v.get("event_type").and_then(|x| x.as_str()) == Some("flight_blackbox_60s") {
            let rec: VaultEventRecord = serde_json::from_str(line)?;
            if let VaultEventRecord::FlightBlackbox60s(bb) = rec {
                assert_eq!(bb.trigger, FlightTrigger::FastDd500bp);
                let trig_sec = bb.ts_ns / SEC_NS;
                assert!(!bb.samples.is_empty());
                assert!(
                    bb.samples.iter().all(|s| s.sec_epoch <= trig_sec),
                    "future leak in flight_blackbox_60s"
                );
                hits.push(bb);
            }
        }
    }
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].ts_ns, trig_ts);
    Ok(())
}

#[test]
fn test_bv05_queue_fill_realism_size_and_trades_jsonl() -> TestResult {
    assert_eq!(std::mem::size_of::<QueueFillRealism>(), 12);
    assert_eq!(compute_l1_ratio_at_fill(Side::Long, E8, None), 0.0);
    assert!(
        (compute_l1_ratio_at_fill(Side::Long, E8, Some((PX0, PX0 + SPREAD_E8, 4 * E8, 2 * E8)))
            - 0.25)
            .abs()
            < 1e-6
    );
    let mut st = SymbolMicroState::default();
    st.on_bybit_book(BASE_TS, &[[PX0, 4 * E8]], &[[PX0 + SPREAD_E8, 4 * E8]]);
    let mut pos = OpenPosition::new("SOLUSDT", Side::Long, PX0, E8, 20 * SCALE_E8, 0, BASE_TS);
    apply_entry_fill_sensors(&mut pos, true, Side::Long, E8, 42, Some(&st), BASE_TS);
    apply_entry_fill_sensors(&mut pos, false, Side::Long, E8, 80, Some(&st), BASE_TS);
    assert_eq!(pos.queue_realism.queue_wait_ms, 42);
    assert_eq!(pos.queue_realism.partial_fills, 2);

    let guard = TempDirGuard::new("bv05")?;
    run_single_entry_trade(25.0, 60_000_000, &guard.path)?;
    let raw = fs::read_to_string(guard.path.join("EXP_00_CTRL").join("trades.jsonl"))?;
    let line = raw.lines().next().ok_or("expected closed trade in bv05")?;
    let val: serde_json::Value = serde_json::from_str(line)?;
    for key in ["queue_wait_ms", "partial_fills", "l1_ratio_at_fill"] {
        assert!(
            val.get(key).is_some_and(serde_json::Value::is_number),
            "missing flattened {key}"
        );
    }
    let rec: VaultTradeRecord = serde_json::from_str(line)?;
    assert!(
        rec.queue_realism.queue_wait_ms >= 25
            && rec.queue_realism.partial_fills >= 1
            && rec.queue_realism.l1_ratio_at_fill > 0.0
    );
    Ok(())
}

#[test]
fn test_bv06_feeder_and_engine_rss_kib() -> TestResult {
    assert_eq!(
        parse_statm_resident_kib(b"12345 2500 800 1 0 900 0\n"),
        10_000
    );
    assert_eq!(parse_statm_resident_kib(b""), 0);
    assert_eq!(parse_statm_resident_kib(b"100 abc"), 0);
    let _ = read_engine_rss_kib();

    let guard = TempDirGuard::new("bv06")?;
    let mut runner = AblationRunner::with_tiers(0.0, 600, &[CapitalTier::tier100()]);
    runner.enable_vaults_with_options(&guard.path, false)?;
    runner.process_event(&spec_ev("SOLUSDT", BASE_TS))?;
    runner.process_event(&LiveEvent::FeederStatus {
        recv_ns: BASE_TS + SEC_NS,
        exch_ns: BASE_TS + SEC_NS,
        status: "HEARTBEAT".into(),
        detail: "ok".into(),
        feeder_rss_kib: 18_500,
    })?;
    runner.record_feeder_status_rss(BASE_TS + 2 * SEC_NS, "HEARTBEAT", "ok2", 19_250)?;
    let _ = runner.finish(0)?;

    let raw = fs::read_to_string(guard.path.join("EXP_00_CTRL").join("events.jsonl"))?;
    let mut rss_events = Vec::new();
    for line in raw.lines() {
        let v: serde_json::Value = serde_json::from_str(line)?;
        if v.get("event_type").and_then(|x| x.as_str()) == Some("feeder_status") {
            assert!(v
                .get("engine_rss_kib")
                .is_some_and(serde_json::Value::is_u64));
            assert!(v
                .get("feeder_rss_kib")
                .is_some_and(serde_json::Value::is_u64));
            if let VaultEventRecord::FeederStatus { feeder_rss_kib, .. } =
                serde_json::from_str(line)?
            {
                rss_events.push(feeder_rss_kib);
            }
        }
    }
    assert_eq!(rss_events, vec![18_500, 19_250]);
    Ok(())
}
