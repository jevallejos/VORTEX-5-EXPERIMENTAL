use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{json, Value};

use vortex_alfa::application::ablation_pruning::{
    compute_max_stub_cost_e8, HYPER_WOP_CAP_DENOM, STUB_MAKER_EVICT_TIMEOUT_NS, STUB_MIN_AGE_NS,
};
use vortex_alfa::domain::arms::m2_steroids_core::HYPER1200_CAP_WOP_SCALED;
use vortex_alfa::domain::arms::{active_arm_registry, policy_for, ACTIVE_ARMS};
use vortex_alfa::domain::cycle_flush_types::BABY_IMMUNITY_MAX_AGE_NS;
use vortex_alfa::domain::signals::ablation_types::ArmId;

const E8: i128 = 100_000_000;
const E8_I64: i64 = 100_000_000;
static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(tag: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("va4_hyper1200_{tag}_{}_{seq}", std::process::id()));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        assert!(
            fs::create_dir_all(&dir).is_ok(),
            "failed to create temp dir"
        );
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn arm_policy_matrix_11_arms_hyper1200_parity() {
    assert_eq!(HYPER1200_CAP_WOP_SCALED, 120_000);
    assert_eq!(ACTIVE_ARMS.len(), 11);
    assert_eq!(active_arm_registry().len(), 11);

    let ref_arms = [ArmId::M1Ref, ArmId::M3Ref, ArmId::M4Ref];
    for arm in ref_arms {
        assert_eq!(
            policy_for(arm).stub_hyper_cap_wop_scaled(),
            None,
            "{arm:?} must keep None"
        );
    }

    let cycle_arms = [
        ArmId::M1CycleV1,
        ArmId::M1CycleV2,
        ArmId::M1FortressV3,
        ArmId::M3CycleV1,
        ArmId::M3CycleV2,
        ArmId::M4CycleV1,
        ArmId::M4CycleV2,
        ArmId::M4FortressV3,
    ];
    for arm in cycle_arms {
        assert_eq!(
            policy_for(arm).stub_hyper_cap_wop_scaled(),
            Some(120_000),
            "{arm:?} must enable Some(120_000)"
        );
        assert_eq!(
            policy_for(arm).stub_hyper_cap_wop_scaled(),
            Some(HYPER1200_CAP_WOP_SCALED)
        );
    }

    let mut seen_ref = 0usize;
    let mut seen_cycle = 0usize;
    for pol in active_arm_registry() {
        match pol.spec().id {
            ArmId::M1Ref | ArmId::M3Ref | ArmId::M4Ref => {
                assert_eq!(pol.stub_hyper_cap_wop_scaled(), None);
                seen_ref += 1;
            }
            ArmId::M1CycleV1
            | ArmId::M1CycleV2
            | ArmId::M1FortressV3
            | ArmId::M3CycleV1
            | ArmId::M3CycleV2
            | ArmId::M4CycleV1
            | ArmId::M4CycleV2
            | ArmId::M4FortressV3 => {
                assert_eq!(
                    pol.stub_hyper_cap_wop_scaled(),
                    Some(HYPER1200_CAP_WOP_SCALED)
                );
                seen_cycle += 1;
            }
        }
    }
    assert_eq!(seen_ref, 3);
    assert_eq!(seen_cycle, 8);
}

#[test]
fn dimensional_e8_exactness_four_tiers() {
    assert_eq!(HYPER_WOP_CAP_DENOM, 100_000_000);
    let tiers: [(i128, i128, i128); 4] = [
        (100 * E8, 12_000_000, 1_200_000),
        (200 * E8, 24_000_000, 2_400_000),
        (1_000 * E8, 120_000_000, 12_000_000),
        (2_000 * E8, 240_000_000, 24_000_000),
    ];
    for (w_op_e8, expected_hyper_e8, expected_base_e8) in tiers {
        let cold_avg_win_e8 = w_op_e8.saturating_mul(8) / 10_000;
        assert_eq!(
            compute_max_stub_cost_e8(0, w_op_e8, Some(HYPER1200_CAP_WOP_SCALED)),
            expected_hyper_e8
        );
        assert_eq!(
            compute_max_stub_cost_e8(cold_avg_win_e8, w_op_e8, Some(HYPER1200_CAP_WOP_SCALED)),
            expected_hyper_e8
        );
        assert_eq!(
            compute_max_stub_cost_e8(cold_avg_win_e8, w_op_e8, None),
            expected_base_e8
        );
    }
}

#[test]
fn compute_max_stub_cost_e8_edge_cases_and_no_overflow() {
    // W_op < W_0 ($80 -> $0.096)
    assert_eq!(
        compute_max_stub_cost_e8(0, 80 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        9_600_000
    );
    // W_op == 0 and W_op < 0
    assert_eq!(
        compute_max_stub_cost_e8(0, 0, Some(HYPER1200_CAP_WOP_SCALED)),
        0
    );
    assert_eq!(
        compute_max_stub_cost_e8(0, -10 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        0
    );
    assert_eq!(
        compute_max_stub_cost_e8(8_000_000, -10 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        1_200_000
    );

    // avg_win <= 0 with Some(120_000) vs None
    assert_eq!(
        compute_max_stub_cost_e8(0, 100 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        12_000_000
    );
    assert_eq!(
        compute_max_stub_cost_e8(-50_000_000, 100 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        12_000_000
    );
    assert_eq!(compute_max_stub_cost_e8(0, 100 * E8, None), 0);
    assert_eq!(compute_max_stub_cost_e8(-50_000_000, 100 * E8, None), 0);

    // Domain where base_cap > hyper_cap
    assert_eq!(
        compute_max_stub_cost_e8(100_000_000, 100 * E8, Some(HYPER1200_CAP_WOP_SCALED)),
        15_000_000
    );

    // Some(0) and Some(-10) fall back to base_cap
    assert_eq!(
        compute_max_stub_cost_e8(8_000_000, 100 * E8, Some(0)),
        1_200_000
    );
    assert_eq!(
        compute_max_stub_cost_e8(8_000_000, 100 * E8, Some(-10)),
        1_200_000
    );

    // Integer floor truncation on non-multiples
    assert_eq!(compute_max_stub_cost_e8(7, 0, None), 1);
    assert_eq!(
        compute_max_stub_cost_e8(0, 999, Some(HYPER1200_CAP_WOP_SCALED)),
        1
    );

    // Large i128 non-overflow and no panic
    let max_res = compute_max_stub_cost_e8(i128::MAX, i128::MAX, Some(i128::MAX));
    assert_eq!(max_res, i128::MAX / 100);
    assert_eq!(
        compute_max_stub_cost_e8(i128::MIN, i128::MIN, Some(i128::MIN)),
        0
    );
    assert_eq!(
        compute_max_stub_cost_e8(i128::MIN, i128::MAX, Some(120_000)),
        i128::MAX / HYPER_WOP_CAP_DENOM
    );
}

fn spec_ev(sym: &str, ts_ns: i64, tick: i64, step: i64) -> Value {
    json!({
        "type": "Spec",
        "recv_ns": ts_ns,
        "exch_ns": ts_ns,
        "symbol": sym,
        "tick_size_e8": tick,
        "qty_step_e8": step,
        "min_order_qty_e8": step,
        "min_notional_e8": E8_I64,
        "funding_interval_mins": 480
    })
}

fn book_ev(sym: &str, ts_ns: i64, bid: i64, ask: i64, bq: i64, aq: i64) -> Value {
    json!({
        "type": "BookL2",
        "recv_ns": ts_ns,
        "exch_ns": ts_ns,
        "symbol": sym,
        "bids": [[bid, bq]],
        "asks": [[ask, aq]]
    })
}

fn bbo_ev(sym: &str, ts_ns: i64, bid: i64, ask: i64, q: i64) -> Value {
    json!({
        "type": "OracleBbo",
        "recv_ns": ts_ns,
        "exch_ns": ts_ns,
        "symbol": sym,
        "bid_e8": bid,
        "ask_e8": ask,
        "bid_qty_e8": q,
        "ask_qty_e8": q
    })
}

fn otrade_ev(sym: &str, ts_ns: i64, side: &str, px: i64, qty: i64) -> Value {
    json!({
        "type": "OracleTrade",
        "recv_ns": ts_ns,
        "exch_ns": ts_ns,
        "symbol": sym,
        "side": side,
        "price_e8": px,
        "qty_e8": qty
    })
}

fn trade_ev(sym: &str, ts_ns: i64, side: &str, px: i64, qty: i64) -> Value {
    json!({
        "type": "Trade",
        "recv_ns": ts_ns,
        "exch_ns": ts_ns,
        "symbol": sym,
        "side": side,
        "price_e8": px,
        "qty_e8": qty
    })
}

fn build_stub_open_and_abort(sym: &str, px: i64, tick: i64, t0: i64, fill_qty: i64) -> Vec<Value> {
    let delta = (px / 500).max(tick);
    let q_base = 100 * E8_I64;
    let q_ahead = 2 * q_base;
    let abort_px = px - (px / 500).max(tick);
    vec![
        bbo_ev(sym, t0, px, px + tick, q_base),
        book_ev(sym, t0, px, px + tick, q_base, q_base),
        book_ev(
            sym,
            t0 + 1_000_000_000,
            px + delta,
            px + delta + tick,
            q_base,
            q_base,
        ),
        book_ev(sym, t0 + 2_000_000_000, px, px + tick, q_base, q_base),
        bbo_ev(sym, t0 + 2_000_000_000, px, px + tick, q_base),
        bbo_ev(
            sym,
            t0 + 4_005_000_000,
            px + delta,
            px + delta + tick,
            q_base,
        ),
        otrade_ev(sym, t0 + 4_010_000_000, "Long", px + delta, q_base / 2),
        book_ev(sym, t0 + 4_020_000_000, px, px + tick, q_ahead, 100_000),
        trade_ev(sym, t0 + 4_030_000_000, "Short", px, q_ahead + fill_qty),
        // Immediately abort remaining resting entry via OracleToxic while keeping book at px
        bbo_ev(sym, t0 + 4_040_000_000, abort_px, abort_px + tick, q_base),
        otrade_ev(sym, t0 + 4_045_000_000, "Short", abort_px, q_base),
        book_ev(sym, t0 + 4_050_000_000, px, px + tick, q_base, 100_000),
    ]
}

struct StubCaseResult {
    summary_all: Value,
    arm_summaries: Vec<(String, Value)>,
    arm_trades: Vec<(String, Vec<Value>)>,
    arm_events: Vec<(String, Vec<Value>)>,
}

fn run_e2e_tape(tag: &str, events: &[Value]) -> StubCaseResult {
    let dir = TempDirGuard::new(tag);
    let tape_path = dir.path().join("tape.ndjson");
    let vault_dir = dir.path().join("vault");
    let out_jsonl = dir.path().join("out.jsonl");
    let sum_json = dir.path().join("summary.json");

    let mut ndjson = String::new();
    for ev in events {
        ndjson.push_str(&ev.to_string());
        ndjson.push('\n');
    }
    assert!(fs::write(&tape_path, ndjson).is_ok());

    let bin = env!("CARGO_BIN_EXE_vortex-alfa");
    let output = Command::new(bin)
        .args([
            "paper-live-ablation",
            "--input",
            &tape_path.to_string_lossy(),
            "--rtt-ms",
            "0.0",
            "--pulse-secs",
            "60",
            "--tiers",
            "100",
            "--vault-dir",
            &vault_dir.to_string_lossy(),
            "--out-jsonl",
            &out_jsonl.to_string_lossy(),
            "--summary-json",
            &sum_json.to_string_lossy(),
        ])
        .output();
    let out = match output {
        Ok(o) => o,
        Err(e) => panic!("spawn binary failed: {e}"),
    };
    assert!(
        out.status.success(),
        "binary failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );

    let summary_all: Value = serde_json::from_str(
        &fs::read_to_string(vault_dir.join("summary_all.json")).expect("read summary_all"),
    )
    .expect("parse summary_all");

    let mut arm_summaries = Vec::new();
    let mut arm_trades = Vec::new();
    let mut arm_events = Vec::new();
    for pol in active_arm_registry() {
        let vdir = pol.vault_dir_name().to_string();
        let vp = vault_dir.join(&vdir);
        let s: Value =
            serde_json::from_str(&fs::read_to_string(vp.join("summary.json")).expect("summary"))
                .expect("parse summary");
        let trades: Vec<Value> = fs::read_to_string(vp.join("trades.jsonl"))
            .expect("trades")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("parse trade"))
            .collect();
        let evs: Vec<Value> = fs::read_to_string(vp.join("events.jsonl"))
            .expect("events")
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("parse event"))
            .collect();
        arm_summaries.push((vdir.clone(), s));
        arm_trades.push((vdir.clone(), trades));
        arm_events.push((vdir, evs));
    }

    StubCaseResult {
        summary_all,
        arm_summaries,
        arm_trades,
        arm_events,
    }
}

fn find_non_overlapping_hivol_sym() -> &'static str {
    let m4_syms = policy_for(ArmId::M4Ref).allowed_symbols();
    let m1_syms = policy_for(ArmId::M1Ref).allowed_symbols();
    for &s in m1_syms {
        if !m4_syms.contains(&s) {
            return s;
        }
    }
    "ZETAUSDT"
}

#[test]
fn e2e_evaluate_surgical_pruning_hyper1200_vs_ref_guards() {
    let m1_sym = find_non_overlapping_hivol_sym();
    let m34_sym = "SOLUSDT";
    let entry_px = 100 * E8_I64;
    let tick = 10_000;
    let step = 1_000_000; // 0.01
    let t0 = 1_000_000_000i64;
    let entry_ts = t0 + 4_030_000_000;

    let build_events = |fill_qty: i64,
                        partial_tp_ts_qty: Option<(i64, i64)>,
                        drop_ts: i64,
                        drop_px: i64,
                        extra_after_drop: Vec<Value>| {
        let mut evs = vec![
            spec_ev("BTCUSDT", 1, 10_000_000, 100_000),
            spec_ev(m34_sym, 2, tick, step),
            spec_ev(m1_sym, 3, tick, step),
            bbo_ev(
                "BTCUSDT",
                500_000_000,
                50_000 * E8_I64,
                50_001 * E8_I64,
                E8_I64,
            ),
            book_ev(
                "BTCUSDT",
                500_000_000,
                50_000 * E8_I64,
                50_001 * E8_I64,
                E8_I64,
                E8_I64,
            ),
        ];
        evs.extend(build_stub_open_and_abort(
            m34_sym, entry_px, tick, t0, fill_qty,
        ));
        evs.extend(build_stub_open_and_abort(
            m1_sym, entry_px, tick, t0, fill_qty,
        ));
        if let Some((tp_ts, tp_qty)) = partial_tp_ts_qty {
            let tp_cross_px = entry_px + 50_000_000; // $100.50 (+50 bps > 16 bps max TP)
            let pre_tp_ts = tp_ts - 100_000_000;
            let tp_ask = entry_px + 16_000_000; // $100.16
            evs.push(book_ev(
                m34_sym,
                pre_tp_ts,
                entry_px + 15_000_000,
                tp_ask,
                100 * E8_I64,
                100_000,
            ));
            evs.push(book_ev(
                m1_sym,
                pre_tp_ts,
                entry_px + 15_000_000,
                tp_ask,
                100 * E8_I64,
                100_000,
            ));
            evs.push(trade_ev(m34_sym, tp_ts, "Long", tp_cross_px, tp_qty));
            evs.push(trade_ev(m1_sym, tp_ts, "Long", tp_cross_px, tp_qty));
        }
        evs.push(book_ev(
            m34_sym,
            drop_ts,
            drop_px,
            drop_px + tick,
            100 * E8_I64,
            100 * E8_I64,
        ));
        evs.push(book_ev(
            m1_sym,
            drop_ts,
            drop_px,
            drop_px + tick,
            100 * E8_I64,
            100 * E8_I64,
        ));
        evs.extend(extra_after_drop);
        evs.sort_by_key(|v| v["recv_ns"].as_i64().unwrap_or(0));
        evs
    };

    // 4a: FR=0.1219 < 0.15 (0.04 @ $100 = $4 / $32.8125), closed_qty==0, age=30m+1ns, cost=$0.1101 <= $0.12 => Cycle evicts, Ref holds
    let t_30m_plus_1 = entry_ts + STUB_MIN_AGE_NS + 1;
    let t_fallback = t_30m_plus_1 + STUB_MAKER_EVICT_TIMEOUT_NS;
    let t_exec = t_fallback + 1_000_000_000;
    let px_4a = 9_730_000_000i64; // $97.30 -> gross=-$0.108, mtm_cost=$0.11014 <= $0.12
    let evs_4a = build_events(
        4_000_000, // 0.04 ($4 -> FR=0.1219 < 0.15)
        None,
        t_30m_plus_1,
        px_4a,
        vec![
            book_ev(
                m34_sym,
                t_fallback,
                px_4a,
                px_4a + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_fallback,
                px_4a,
                px_4a + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m34_sym,
                t_exec,
                px_4a,
                px_4a + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_exec,
                px_4a,
                px_4a + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
        ],
    );
    let res_4a = run_e2e_tape("4a", &evs_4a);
    assert_eq!(
        res_4a.summary_all["global_max_abs_drift_e8"].as_i64(),
        Some(0)
    );

    let is_cycle = |name: &str| name.contains("CycleV") || name.contains("FortressV3");
    for (vdir, trades) in &res_4a.arm_trades {
        assert!(
            !trades.is_empty(),
            "{vdir}: expected opened position to produce trade"
        );
        for tr in trades {
            assert_eq!(tr["drift_e8"].as_i64(), Some(0));
        }
        let prune_cnt = trades
            .iter()
            .filter(|t| t["exit_reason"].as_str() == Some("PruneAntiStub"))
            .count();
        let eof_cnt = trades
            .iter()
            .filter(|t| t["exit_reason"].as_str() == Some("EndOfStreamMtm"))
            .count();
        if is_cycle(vdir) {
            let evs_dbg = res_4a
                .arm_events
                .iter()
                .find(|(n, _)| n == vdir)
                .map(|(_, e)| e);
            assert!(prune_cnt >= 1, "{vdir}: Cycle arm must close via PruneAntiStub; trades={trades:?}; evs={evs_dbg:?}");
            assert_eq!(eof_cnt, 0, "{vdir}: Cycle arm must not hold stub to EOF");
        } else {
            assert_eq!(
                prune_cnt, 0,
                "{vdir}: Ref arm must NOT evict $0.11 stub; trades={trades:?}"
            );
            assert!(
                eof_cnt >= 1,
                "{vdir}: Ref arm must hold stub until EndOfStreamMtm"
            );
        }
    }

    for (vdir, evs) in &res_4a.arm_events {
        let anti_stub_cnt = evs
            .iter()
            .filter(|e| e["rule"].as_str() == Some("AntiStub"))
            .count();
        if is_cycle(vdir) {
            let has_maker = evs.iter().any(|e| {
                e["rule"].as_str() == Some("AntiStub")
                    && e["action"].as_str() == Some("maker_bbo_evict")
            });
            let has_taker = evs.iter().any(|e| {
                e["rule"].as_str() == Some("AntiStub")
                    && e["action"].as_str() == Some("taker_fallback_close")
            });
            assert!(
                has_maker,
                "{vdir}: missing maker_bbo_evict event; evs={evs:?}"
            );
            assert!(
                has_taker,
                "{vdir}: missing taker_fallback_close event; evs={evs:?}"
            );
        } else {
            assert_eq!(
                anti_stub_cnt, 0,
                "{vdir}: Ref arm must emit 0 AntiStub events; evs={evs:?}"
            );
        }
    }

    // 4b: cost=$0.132 > $0.12 => 0/11 evict
    let evs_4b = build_events(
        4_000_000,
        None,
        t_30m_plus_1,
        9_675_000_000, // $96.75 -> -$3.25 * 0.04 = -$0.13 (+fee ~$0.132 > $0.12)
        vec![
            book_ev(
                m34_sym,
                t_fallback,
                9_675_000_000,
                9_675_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_fallback,
                9_675_000_000,
                9_675_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m34_sym,
                t_exec,
                9_675_000_000,
                9_675_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_exec,
                9_675_000_000,
                9_675_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
        ],
    );
    let res_4b = run_e2e_tape("4b", &evs_4b);
    for (vdir, trades) in &res_4b.arm_trades {
        assert!(!trades.is_empty(), "{vdir}: expected non-vacuous position");
        assert!(
            trades
                .iter()
                .all(|t| t["exit_reason"].as_str() == Some("EndOfStreamMtm")),
            "{vdir}: $0.13 stub must NOT evict; trades={trades:?}"
        );
    }
    for (vdir, evs) in &res_4b.arm_events {
        assert!(
            !evs.iter().any(|e| e["rule"].as_str() == Some("AntiStub")),
            "{vdir}: $0.13 stub must emit 0 AntiStub events; evs={evs:?}"
        );
    }

    // 4c: FR==0.15 exact (qty=0.75 @ $6.5625 -> $4.921875 / $32.8125 = 0.15 exact), cost=$0.1125 <= $0.12 => 0/11 evict
    let px_4c = 656_250_000i64;
    let drop_4c = 641_250_000i64; // -$0.15 * 0.75 = -$0.1125 <= $0.12
    let mut evs_4c = vec![
        spec_ev("BTCUSDT", 1, 10_000_000, 100_000),
        spec_ev(m34_sym, 2, tick, step),
        spec_ev(m1_sym, 3, tick, step),
        bbo_ev(
            "BTCUSDT",
            500_000_000,
            50_000 * E8_I64,
            50_001 * E8_I64,
            E8_I64,
        ),
        book_ev(
            "BTCUSDT",
            500_000_000,
            50_000 * E8_I64,
            50_001 * E8_I64,
            E8_I64,
            E8_I64,
        ),
    ];
    evs_4c.extend(build_stub_open_and_abort(
        m34_sym, px_4c, tick, t0, 75_000_000,
    ));
    evs_4c.extend(build_stub_open_and_abort(
        m1_sym, px_4c, tick, t0, 75_000_000,
    ));
    evs_4c.push(book_ev(
        m34_sym,
        t_30m_plus_1,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.push(book_ev(
        m1_sym,
        t_30m_plus_1,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.push(book_ev(
        m34_sym,
        t_fallback,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.push(book_ev(
        m1_sym,
        t_fallback,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.push(book_ev(
        m34_sym,
        t_exec,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.push(book_ev(
        m1_sym,
        t_exec,
        drop_4c,
        drop_4c + tick,
        100 * E8_I64,
        100 * E8_I64,
    ));
    evs_4c.sort_by_key(|v| v["recv_ns"].as_i64().unwrap_or(0));
    let res_4c = run_e2e_tape("4c", &evs_4c);
    for (vdir, trades) in &res_4c.arm_trades {
        assert!(!trades.is_empty(), "{vdir}: expected non-vacuous position");
        assert!(
            trades
                .iter()
                .all(|t| t["exit_reason"].as_str() == Some("EndOfStreamMtm")
                    && (t["fill_ratio"].as_f64().unwrap_or(0.0) - 0.15).abs() < 1e-12),
            "{vdir}: FR==0.15 must NOT evict; trades={trades:?}"
        );
    }
    for (vdir, evs) in &res_4c.arm_events {
        assert!(
            !evs.iter().any(|e| e["rule"].as_str() == Some("AntiStub")),
            "{vdir}: FR==0.15 must emit 0 AntiStub events; evs={evs:?}"
        );
    }

    // 4d: closed_qty_e8 > 0 (0.02 closed via partial TP, 0.02 open, total FR=0.1219<0.15, cost=$0.11) => 0/11 evict
    let evs_4d = build_events(
        4_000_000,
        Some((t0 + 5_000_000_000, 2_000_000)),
        t_30m_plus_1,
        9_450_000_000, // -$5.50 * 0.02 = -$0.11 <= $0.12
        vec![
            book_ev(
                m34_sym,
                t_fallback,
                9_450_000_000,
                9_450_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_fallback,
                9_450_000_000,
                9_450_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m34_sym,
                t_exec,
                9_450_000_000,
                9_450_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
            book_ev(
                m1_sym,
                t_exec,
                9_450_000_000,
                9_450_000_000 + tick,
                100 * E8_I64,
                100 * E8_I64,
            ),
        ],
    );
    let res_4d = run_e2e_tape("4d", &evs_4d);
    for (vdir, trades) in &res_4d.arm_trades {
        assert!(!trades.is_empty(), "{vdir}: expected non-vacuous position");
        let has_antistub = trades
            .iter()
            .any(|t| t["exit_reason"].as_str() == Some("PruneAntiStub"));
        assert!(
            !has_antistub,
            "{vdir}: closed_qty_e8 > 0 must NOT trigger PruneAntiStub; trades={trades:?}"
        );
        let partial_tp_verified = trades.iter().any(|t| {
            t["exit_reason"].as_str() == Some("EndOfStreamMtm")
                && t["last_exit_px_e8"].as_i64() == Some(9_450_000_000)
                && t["exit_px_e8"].as_i64().unwrap_or(0) > 9_700_000_000
                && t["tp_placed_ts_ns"].as_i64().unwrap_or(0) > entry_ts
        });
        assert!(
            partial_tp_verified,
            "{vdir}: expected partial TP closed_qty > 0 (exit_px_e8 VWAP > last_exit_px_e8); trades={trades:?}"
        );
    }
    for (vdir, evs) in &res_4d.arm_events {
        assert!(
            !evs.iter().any(|e| e["rule"].as_str() == Some("AntiStub")),
            "{vdir}: closed_qty_e8 > 0 must emit 0 AntiStub events; evs={evs:?}"
        );
    }

    // 4e: age == 30m exact (entry_ts + STUB_MIN_AGE_NS) => 0/11 evict
    let t_30m_exact = entry_ts + STUB_MIN_AGE_NS;
    let evs_4e = build_events(4_000_000, None, t_30m_exact, 9_725_000_000, vec![]);
    let res_4e = run_e2e_tape("4e", &evs_4e);
    for (vdir, trades) in &res_4e.arm_trades {
        assert!(!trades.is_empty(), "{vdir}: expected non-vacuous position");
        assert!(
            trades
                .iter()
                .all(|t| t["exit_reason"].as_str() == Some("EndOfStreamMtm")),
            "{vdir}: exact age == 30m must NOT evict; trades={trades:?}"
        );
    }
    for (vdir, evs) in &res_4e.arm_events {
        assert!(
            !evs.iter().any(|e| e["rule"].as_str() == Some("AntiStub")),
            "{vdir}: exact age == 30m must emit 0 AntiStub events; evs={evs:?}"
        );
    }
}

#[test]
fn non_regression_baby_immunity_stub_age_and_prune_antistub_to_gc() {
    assert_eq!(BABY_IMMUNITY_MAX_AGE_NS, 30 * 60 * 1_000_000_000);
    assert_eq!(STUB_MIN_AGE_NS, 30 * 60 * 1_000_000_000);

    let m1_sym = find_non_overlapping_hivol_sym();
    let m34_sym = "SOLUSDT";
    let entry_px = 100 * E8_I64;
    let tick = 10_000;
    let step = 1_000_000;
    let t0 = 1_000_000_000i64;
    let entry_ts = t0 + 4_030_000_000;
    let t_30m_plus_1 = entry_ts + STUB_MIN_AGE_NS + 1;
    let t_fallback = t_30m_plus_1 + STUB_MAKER_EVICT_TIMEOUT_NS;
    let t_exec = t_fallback + 1_000_000_000;
    let px = 9_730_000_000i64;

    let mut evs = vec![
        spec_ev("BTCUSDT", 1, 10_000_000, 100_000),
        spec_ev(m34_sym, 2, tick, step),
        spec_ev(m1_sym, 3, tick, step),
        bbo_ev(
            "BTCUSDT",
            500_000_000,
            50_000 * E8_I64,
            50_001 * E8_I64,
            E8_I64,
        ),
        book_ev(
            "BTCUSDT",
            500_000_000,
            50_000 * E8_I64,
            50_001 * E8_I64,
            E8_I64,
            E8_I64,
        ),
    ];
    evs.extend(build_stub_open_and_abort(
        m34_sym, entry_px, tick, t0, 4_000_000,
    ));
    evs.extend(build_stub_open_and_abort(
        m1_sym, entry_px, tick, t0, 4_000_000,
    ));
    for ts in [t_30m_plus_1, t_fallback, t_exec] {
        evs.push(book_ev(
            m34_sym,
            ts,
            px,
            px + tick,
            100 * E8_I64,
            100 * E8_I64,
        ));
        evs.push(book_ev(
            m1_sym,
            ts,
            px,
            px + tick,
            100 * E8_I64,
            100 * E8_I64,
        ));
    }
    evs.sort_by_key(|v| v["recv_ns"].as_i64().unwrap_or(0));

    let res = run_e2e_tape("nr_gc", &evs);
    assert_eq!(res.summary_all["global_max_abs_drift_e8"].as_i64(), Some(0));

    for (vdir, sum) in &res.arm_summaries {
        assert_eq!(sum["max_abs_drift_e8"].as_i64(), Some(0));
        if vdir.contains("CycleV") || vdir.contains("FortressV3") {
            let t0_cf = &sum["tiers"][0]["cycle_flush"];
            assert_eq!(
                t0_cf["liq_debt_e8"].as_i64(),
                Some(0),
                "{vdir}: PruneAntiStub must never go to liq_debt_e8; cf={t0_cf}"
            );
            let g_c = t0_cf["cycle_op_gain_e8"].as_i64().unwrap_or(0);
            let trade_net_sum: i64 = res
                .arm_trades
                .iter()
                .find(|(n, _)| n == vdir)
                .map(|(_, ts)| {
                    assert!(ts
                        .iter()
                        .all(|t| t["exit_reason"].as_str() == Some("PruneAntiStub")
                            && t["drift_e8"].as_i64() == Some(0)));
                    ts.iter().filter_map(|t| t["net_e8"].as_i64()).sum()
                })
                .unwrap_or(0);
            assert!(
                g_c < 0,
                "{vdir}: PruneAntiStub loss must accrue to G_c; cf={t0_cf}"
            );
            assert_eq!(
                g_c, trade_net_sum,
                "{vdir}: cycle_op_gain_e8 must conserve exact PruneAntiStub net_e8; cf={t0_cf}"
            );
        }
    }
}
