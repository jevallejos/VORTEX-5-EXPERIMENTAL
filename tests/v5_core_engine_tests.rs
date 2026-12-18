use std::{collections::BTreeSet, env, fs, path::PathBuf};

use vortex_alfa::application::ablation_runner::{AblationRunner, M_CUM_V5};
use vortex_alfa::application::ablation_telemetry::ClosedTradeRecord;
use vortex_alfa::domain::arms::{
    active_arm_registry,
    universes::{EXTRA_6, ORACLE_SYMBOL, STANDARD_12, UNIVERSE_18},
};
use vortex_alfa::domain::signals::ablation_types::{CapitalTier, LiveEvent};
use vortex_alfa::domain::types::{Side, SCALE_E8};

type Res = Result<(), Box<dyn std::error::Error>>;

const E8: i64 = SCALE_E8 as i64;
const PX0: i64 = 100 * E8;
const SPREAD_E8: i64 = 100_000;
const BASE_TS: i64 = 1_750_000_000_000_000_000;

fn spec_ev(sym: &str, ts: i64) -> LiveEvent {
    LiveEvent::Spec {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        tick_size_e8: 10_000,
        qty_step_e8: 100_000,
        min_order_qty_e8: 100_000,
        min_notional_e8: 5 * E8,
        funding_interval_mins: 480,
    }
}

fn book_ev(sym: &str, ts: i64, bid: i64, bq: i64, aq: i64) -> LiveEvent {
    LiveEvent::BookL2 {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        bids: vec![[bid, bq]],
        asks: vec![[bid + SPREAD_E8, aq]],
        bid_l5_e8: i128::from(bid) * 10,
        ask_l5_e8: i128::from(bid + SPREAD_E8) * 10,
    }
}

fn trade_ev(sym: &str, ts: i64, side: Side, px: i64, q: i64) -> LiveEvent {
    LiveEvent::Trade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: sym.to_owned(),
        side,
        price_e8: px,
        qty_e8: q,
    }
}

fn oracle_bbo_ev(ts: i64, bid: i64) -> LiveEvent {
    LiveEvent::OracleBbo {
        recv_ns: ts,
        exch_ns: ts,
        symbol: ORACLE_SYMBOL.to_owned(),
        bid_e8: bid,
        ask_e8: bid + SPREAD_E8,
        bid_qty_e8: 10 * E8,
        ask_qty_e8: 10 * E8,
    }
}

fn oracle_trade_ev(ts: i64, side: Side, px: i64, q: i64) -> LiveEvent {
    LiveEvent::OracleTrade {
        recv_ns: ts,
        exch_ns: ts,
        symbol: ORACLE_SYMBOL.to_owned(),
        side,
        price_e8: px,
        qty_e8: q,
    }
}

fn temp_vault_dir(tag: &str) -> PathBuf {
    env::temp_dir().join(format!("vortex_v5_core_{tag}_{}", std::process::id()))
}

fn run_core_feed(
    runner: &mut AblationRunner,
) -> Result<Vec<ClosedTradeRecord>, Box<dyn std::error::Error>> {
    let mut closed = Vec::new();
    let sym = UNIVERSE_18[0];
    let mut events = vec![
        spec_ev(ORACLE_SYMBOL, BASE_TS),
        spec_ev(sym, BASE_TS),
        spec_ev(UNIVERSE_18[1], BASE_TS),
        oracle_bbo_ev(BASE_TS + 10_000_000, PX0),
        oracle_trade_ev(BASE_TS + 20_000_000, Side::Long, PX0, 50 * E8),
        book_ev(ORACLE_SYMBOL, BASE_TS + 30_000_000, PX0, 50 * E8, 1_000_000),
        trade_ev(
            ORACLE_SYMBOL,
            BASE_TS + 40_000_000,
            Side::Long,
            PX0 + SPREAD_E8,
            100 * E8,
        ),
    ];
    for step in 0..8 {
        let ts = BASE_TS + (step + 1) * 5_000_000_000;
        let px = PX0 + step * 500_000;
        events.push(book_ev(sym, ts, px, 20 * E8, 200_000));
        events.push(trade_ev(
            sym,
            ts + 20_000_000,
            Side::Long,
            px + SPREAD_E8,
            150 * E8,
        ));
        events.push(book_ev(
            sym,
            ts + 200_000_000,
            px + 200_000,
            15 * E8,
            15 * E8,
        ));
        events.push(trade_ev(
            sym,
            ts + 250_000_000,
            Side::Short,
            px + 200_000,
            100 * E8,
        ));
    }
    events.push(book_ev(
        sym,
        BASE_TS + 65_000_000_000,
        PX0 + 4_000_000,
        20 * E8,
        20 * E8,
    ));
    for ev in &events {
        let _ = runner.process_event_with(ev, &mut |tr| {
            closed.push(tr.clone());
            Ok(())
        })?;
    }
    Ok(closed)
}

#[test]
fn test_v5_universe_contracts_and_registry() {
    assert_eq!(M_CUM_V5, 6);
    assert_eq!(ORACLE_SYMBOL, "BTCUSDT");
    assert_eq!(STANDARD_12.len(), 12);
    assert_eq!(EXTRA_6.len(), 6);
    assert_eq!(UNIVERSE_18.len(), 18);
    assert_eq!(CapitalTier::ALL.len(), 4);
    assert_eq!(active_arm_registry().len(), 7);

    let s12: BTreeSet<&str> = STANDARD_12.iter().copied().collect();
    let e6: BTreeSet<&str> = EXTRA_6.iter().copied().collect();
    let u18: BTreeSet<&str> = UNIVERSE_18.iter().copied().collect();
    assert_eq!(s12.len(), 12);
    assert_eq!(e6.len(), 6);
    assert_eq!(u18.len(), 18);
    assert_eq!(s12.intersection(&e6).count(), 0);
    assert!(!u18.contains(ORACLE_SYMBOL));
}

#[test]
fn test_oracle_isolation_and_no_post_close_default() -> Res {
    let dir = temp_vault_dir("oracle_iso");
    let _ = fs::remove_dir_all(&dir);
    let mut runner = AblationRunner::new(0.0, 60);
    runner.enable_vaults(&dir)?;
    assert!(!runner.has_post_close_telemetry());

    let mut closed = run_core_feed(&mut runner)?;
    let summary = runner.finish_with(0, &mut |tr| {
        closed.push(tr.clone());
        Ok(())
    })?;

    assert_eq!(summary.m_cum_v5, 6);
    assert_eq!(summary.portfolios.len(), 28);
    assert_eq!(summary.global_max_abs_drift_e8, 0);
    assert!(closed.iter().all(|tr| tr.symbol != ORACLE_SYMBOL));
    for p in &summary.portfolios {
        assert_eq!(p.max_abs_drift_e8, 0);
        assert_eq!(p.wallet_e8, p.equity_mtm_e8);
    }

    let _ = fs::remove_dir_all(&dir);
    Ok(())
}

#[test]
fn test_zero_and_positive_rtt_determinism() -> Res {
    let mut r1 = AblationRunner::new(0.0, 60);
    let _ = run_core_feed(&mut r1)?;
    let s1 = r1.finish(0)?;

    let mut r2 = AblationRunner::new(0.0, 60);
    let _ = run_core_feed(&mut r2)?;
    let s2 = r2.finish(0)?;

    assert_eq!(s1.global_max_abs_drift_e8, 0);
    assert_eq!(s1.portfolios.len(), 28);
    for (a, b) in s1.portfolios.iter().zip(s2.portfolios.iter()) {
        assert_eq!(a.arm, b.arm);
        assert_eq!(a.tier, b.tier);
        assert_eq!(a.wallet_e8, b.wallet_e8);
        assert_eq!(a.realized_net_e8, b.realized_net_e8);
        assert_eq!(a.equity_mtm_e8, b.equity_mtm_e8);
        assert_eq!(a.trades_closed, b.trades_closed);
        assert_eq!(a.max_abs_drift_e8, 0);
    }

    let mut r3 = AblationRunner::new(15.0, 60);
    let _ = run_core_feed(&mut r3)?;
    let s3 = r3.finish(2)?;
    assert_eq!(s3.malformed_lines, 2);
    assert_eq!(s3.global_max_abs_drift_e8, 0);
    assert_eq!(s3.portfolios.len(), 28);
    Ok(())
}

#[test]
fn test_book_l2_json_with_and_without_l5_roundtrip() -> Res {
    let with_l5 = r#"{"type":"BookL2","recv_ns":1760000000000000000,"exch_ns":1760000000000000000,"symbol":"SOLUSDT","bids":[[10000000000,100000000]],"asks":[[10001000000,100000000]],"bid_l5_e8":25000000000,"ask_l5_e8":26000000000}"#;
    let ev1: LiveEvent = serde_json::from_str(with_l5)?;
    match ev1 {
        LiveEvent::BookL2 {
            bid_l5_e8,
            ask_l5_e8,
            ..
        } => {
            assert_eq!(bid_l5_e8, 25_000_000_000);
            assert_eq!(ask_l5_e8, 26_000_000_000);
        }
        _ => return Err("expected BookL2".into()),
    }
    let without_l5 = r#"{"type":"BookL2","recv_ns":1760000000000000000,"exch_ns":1760000000000000000,"symbol":"SOLUSDT","bids":[[10000000000,100000000]],"asks":[[10001000000,100000000]]}"#;
    let ev2: LiveEvent = serde_json::from_str(without_l5)?;
    match ev2 {
        LiveEvent::BookL2 {
            bid_l5_e8,
            ask_l5_e8,
            ..
        } => {
            assert_eq!(bid_l5_e8, 0);
            assert_eq!(ask_l5_e8, 0);
        }
        _ => return Err("expected BookL2 without L5".into()),
    }
    Ok(())
}
