#!/usr/bin/env python3
"""Offline unit & Rust contract verification suite for V4.1 PilotStateStore & C03 fixes.

Pure Python 3 stdlib (`unittest` + `unittest.mock`). Zero network calls.
"""

from __future__ import annotations

import asyncio
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = REPO_ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import live_feeder_bybit as feeder  # noqa: E402
import vortex_paper_ablation_web as web  # noqa: E402

E8 = 100_000_000
BASE_T0_MS = 1_700_000_000_000


class CapturingStdout:
    """In-memory replacement for NdjsonStdout (zero real stdout/network I/O)."""

    def __init__(self) -> None:
        self.broken_pipe = False
        self.events: list[dict] = []
        self.lines: list[str] = []

    def emit(self, obj: dict, flush: bool = True) -> bool:
        self.events.append(obj)
        self.lines.append(json.dumps(obj, separators=(",", ":"), ensure_ascii=True))
        return True

    def flush(self) -> None:
        return None


def make_snapshot_row(arm: str, tier: str, wallet_e8: int, net_e8: int, funding_e8: int = 0) -> dict:
    return {
        "arm": arm,
        "tier": tier,
        "wallet_e8": wallet_e8,
        "equity_mtm_e8": wallet_e8,
        "unrealized_pnl_e8": 0,
        "realized_net_e8": net_e8,
        "fees_e8": 100_000,
        "funding_e8": funding_e8,
        "max_abs_drift_e8": 0,
        "trades_closed": 3,
        "wins": 2,
        "losses": 1,
        "win_rate": 2.0 / 3.0,
        "avg_win_usd": 0.05,
        "avg_loss_usd": -0.02,
        "active_slots": 0,
        "active_longs": 0,
        "active_shorts": 0,
        "resting_entries": 0,
        "zombies_open": 0,
        "liquidations_count": 0,
        "queue_aborts_count": 1,
        "tranche_collapse_count": 0,
        "skipped_min_notional_count": 0,
        "mae_p95_bps": 4.2,
        "mae_p99_bps": 5.1,
        "hold_median_secs": 12.0,
        "hold_p95_secs": 24.0,
        "markout_1s_bps": 0.5,
        "markout_5s_bps": 0.8,
        "markout_15s_bps": 1.1,
        "veto_breakdown": {
            "oracle": 10,
            "hawkes": 0,
            "friction": 2,
            "vol_cap": 3,
            "btc_guard": 1,
            "slot_cap": 0,
            "imbalance_penalty": 0,
        },
    }


def make_all_arm_rows() -> list[dict]:
    rows = []
    for arm in (
        "M3Ref",
        "M3CycleV1",
        "M3CycleV2",
        "M1Ref",
        "M1CycleV1",
        "M1CycleV2",
        "M4Ref",
        "M4CycleV1",
        "M4CycleV2",
    ):
        rows.append(make_snapshot_row(arm, "Tier100", 10_050_000_000, 50_000_000, 100_000))
        rows.append(make_snapshot_row(arm, "Tier200", 20_100_000_000, 100_000_000, 200_000))
        rows.append(make_snapshot_row(arm, "Tier1000", 100_250_000_000, 250_000_000, 1_500_000))
        rows.append(make_snapshot_row(arm, "Tier2000", 200_500_000_000, 500_000_000, 6_000_000))
    return rows


def ticker_msg(
    sym: str,
    ts_ms: int,
    funding_rate: str | None = None,
    next_funding_ms: int | None = None,
    mark_price: str | None = None,
) -> dict:
    data: dict[str, object] = {"symbol": sym}
    if funding_rate is not None:
        data["fundingRate"] = funding_rate
    if next_funding_ms is not None:
        data["nextFundingTime"] = str(next_funding_ms)
    if mark_price is not None:
        data["markPrice"] = mark_price
    return {"topic": f"tickers.{sym}", "ts": ts_ms, "data": data}


class TestPyC02AndC03Fixes(unittest.TestCase):
    def test_c02_final_summary_reads_ref_portfolios_and_excludes_cycle_arms(self) -> None:
        with tempfile.TemporaryDirectory(prefix="va4_c02_port_") as tmp:
            tdir = Path(tmp)
            sum_p = tdir / "summary.json"
            ev_p = tdir / "events.jsonl"
            tr_p = tdir / "trades.jsonl"
            ev_p.write_text("", encoding="utf-8")
            tr_p.write_text("", encoding="utf-8")
            summary_payload = {
                "classification": "DIAGNOSTIC_ABLATION_ONLY",
                "m_cum_ref": 327,
                "rtt_ms": 4.0,
                "events_total": 12345,
                "specs_loaded": 24,
                "global_max_abs_drift_e8": 0,
                "portfolios": make_all_arm_rows(),
            }
            sum_p.write_text(json.dumps(summary_payload), encoding="utf-8")

            store = web.PilotStateStore(sum_p, ev_p, tr_p)
            snap = store.snapshot(force_health=True)
            self.assertEqual(snap["status"], "FINAL_SUMMARY")
            self.assertEqual(snap["m_cum_ref"], 327)
            self.assertAlmostEqual(snap["t_crit_ref"], 4.1691, places=4)
            self.assertEqual(snap["events_processed"], 12345)
            self.assertEqual(len(snap["portfolios"]), 12)
            self.assertEqual({p["tier"] for p in snap["portfolios"]}, {"Tier100", "Tier200", "Tier1000", "Tier2000"})
            arms_seen = {p["arm"] for p in snap["portfolios"]}
            self.assertEqual(arms_seen, {"M3Ref", "M1Ref", "M4Ref"})
            for cyc_arm in ("M3CycleV1", "M3CycleV2", "M1CycleV1", "M1CycleV2", "M4CycleV1", "M4CycleV2"):
                self.assertNotIn(cyc_arm, arms_seen)
            self.assertEqual(len(snap["differentials"]), 8)
            self.assertIn("vol_cap", snap["portfolios"][0]["vetoes"])
            self.assertEqual(snap["portfolios"][0]["vetoes"]["vol_cap"], 3)

            audit_txt = store.build_audit_text()
            for arm in ("M3Ref", "M1Ref", "M4Ref"):
                self.assertIn(arm, audit_txt)
            self.assertIn("Tier100", audit_txt)
            self.assertNotIn("M1CycleV1", audit_txt)
            self.assertNotIn("M3CycleV1", audit_txt)

    def test_c02_final_summary_retrocompat_snapshots_key(self) -> None:
        with tempfile.TemporaryDirectory(prefix="va4_c02_snap_") as tmp:
            tdir = Path(tmp)
            sum_p = tdir / "summary.json"
            ev_p = tdir / "events.jsonl"
            ev_p.write_text("", encoding="utf-8")
            legacy_payload = {
                "events_processed": 777,
                "snapshots": make_all_arm_rows(),
            }
            sum_p.write_text(json.dumps(legacy_payload), encoding="utf-8")

            store = web.PilotStateStore(sum_p, ev_p, None)
            snap = store.snapshot(force_health=True)
            self.assertEqual(snap["status"], "FINAL_SUMMARY")
            self.assertEqual(snap["events_processed"], 777)
            self.assertEqual(len(snap["portfolios"]), 12)
            self.assertEqual(len(snap["differentials"]), 8)
            audit_txt = store.build_audit_text()
            self.assertIn("M4Ref", audit_txt)

    def test_c03_cold_start_establishes_baseline_without_settlement(self) -> None:
        tickers = {sym: feeder.TickerState() for sym in feeder.ALL_SYMBOLS}
        out = CapturingStdout()
        health = feeder.FeederHealth()

        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 1000, mark_price="100.00"),
            1_000_000_000,
            tickers,
            out,
            health,
        )
        self.assertEqual(len(out.events), 0)

        feeder.handle_bybit_ticker(
            ticker_msg(
                "SOLUSDT",
                2000,
                funding_rate="0.00010",
                next_funding_ms=BASE_T0_MS,
                mark_price="100.00",
            ),
            2_000_000_000,
            tickers,
            out,
            health,
        )
        self.assertEqual(len(out.events), 1)
        ev = out.events[0]
        self.assertFalse(ev["is_settlement"])
        self.assertAlmostEqual(ev["funding_rate"], 0.00010, places=12)
        self.assertEqual(ev["next_funding_ns"], BASE_T0_MS * 1_000_000)
        self.assertEqual(health.bybit_funding, 1)

    def test_c03_rollover_8h_4h_1h_preserves_outgoing_rate_and_partial_deltas(self) -> None:
        for hours in (8, 4, 1):
            interval_ms = hours * 3600 * 1000
            t0_ms = BASE_T0_MS
            t1_ms = t0_ms + interval_ms
            with self.subTest(interval_hours=hours):
                tickers = {sym: feeder.TickerState() for sym in feeder.ALL_SYMBOLS}
                out = CapturingStdout()
                health = feeder.FeederHealth()

                # t1: initial window rate +0.00010 @ t0_ms
                feeder.handle_bybit_ticker(
                    ticker_msg("SOLUSDT", 1000, "0.00010", t0_ms, "100.00"),
                    1_000_000_000,
                    tickers,
                    out,
                    health,
                )
                # t2: partial delta omitting fundingRate and nextFundingTime
                feeder.handle_bybit_ticker(
                    ticker_msg("SOLUSDT", 1200, mark_price="100.05"),
                    1_200_000_000,
                    tickers,
                    out,
                    health,
                )
                # t2b: empty/missing fundingRate string must not overwrite cached +0.00010
                feeder.handle_bybit_ticker(
                    ticker_msg("SOLUSDT", 1300, funding_rate="", mark_price="100.06"),
                    1_300_000_000,
                    tickers,
                    out,
                    health,
                )
                # t3: rollover frame carries incoming -0.00025 and t1_ms; settlement MUST emit +0.00010 @ t0_ms
                feeder.handle_bybit_ticker(
                    ticker_msg("SOLUSDT", 2000, "-0.00025", t1_ms, "100.10"),
                    2_000_000_000,
                    tickers,
                    out,
                    health,
                )
                # t4: immediate next tick in new period emits -0.00025 @ t1_ms with is_settlement=False
                feeder.handle_bybit_ticker(
                    ticker_msg("SOLUSDT", 2100, "-0.00025", t1_ms, "100.10"),
                    2_100_000_000,
                    tickers,
                    out,
                    health,
                )

                settlements = [e for e in out.events if e["is_settlement"]]
                self.assertEqual(len(settlements), 1)
                settle = settlements[0]
                self.assertAlmostEqual(settle["funding_rate"], 0.00010, places=12)
                self.assertEqual(settle["next_funding_ns"], t0_ms * 1_000_000)

                last_ev = out.events[-1]
                self.assertFalse(last_ev["is_settlement"])
                self.assertAlmostEqual(last_ev["funding_rate"], -0.00025, places=12)
                self.assertEqual(last_ev["next_funding_ns"], t1_ms * 1_000_000)

        # Verify exact 0.0 outgoing funding rate also settles cleanly without falsy skip
        tickers0 = {sym: feeder.TickerState() for sym in feeder.ALL_SYMBOLS}
        out0 = CapturingStdout()
        health0 = feeder.FeederHealth()
        feeder.handle_bybit_ticker(
            ticker_msg("AVAXUSDT", 1000, "0.0", BASE_T0_MS, "25.00"),
            1_000_000_000,
            tickers0,
            out0,
            health0,
        )
        feeder.handle_bybit_ticker(
            ticker_msg("AVAXUSDT", 2000, "0.00015", BASE_T0_MS + 28_800_000, "25.10"),
            2_000_000_000,
            tickers0,
            out0,
            health0,
        )
        settle0 = [e for e in out0.events if e["is_settlement"]]
        self.assertEqual(len(settle0), 1)
        self.assertEqual(settle0[0]["funding_rate"], 0.0)

    def test_c03_idempotency_and_out_of_order_protection(self) -> None:
        t0_ms = BASE_T0_MS
        t1_ms = t0_ms + 28_800_000
        tickers = {sym: feeder.TickerState() for sym in feeder.ALL_SYMBOLS}
        out = CapturingStdout()
        health = feeder.FeederHealth()

        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 1000, "0.00010", t0_ms, "100.00"),
            1_000_000_000,
            tickers,
            out,
            health,
        )
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2000, "-0.00025", t1_ms, "100.00"),
            2_000_000_000,
            tickers,
            out,
            health,
        )
        # Duplicate rollover frame at t1_ms
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2005, "-0.00025", t1_ms, "100.00"),
            2_005_000_000,
            tickers,
            out,
            health,
        )
        # Stale / out-of-order frame from already settled t0_ms
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2010, "0.00099", t0_ms, "99.50"),
            2_010_000_000,
            tickers,
            out,
            health,
        )
        # Normal tick at t1_ms
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2100, "-0.00025", t1_ms, "100.00"),
            2_100_000_000,
            tickers,
            out,
            health,
        )

        settlements = [e for e in out.events if e["is_settlement"]]
        self.assertEqual(len(settlements), 1)
        self.assertEqual(tickers["SOLUSDT"].next_funding_ms, t1_ms)
        self.assertAlmostEqual(tickers["SOLUSDT"].funding_rate or 0.0, -0.00025, places=12)
        self.assertEqual(tickers["SOLUSDT"].last_settled_next_ms, t0_ms)

    def test_c03_ws_reconnect_across_funding_boundary_recovers_once(self) -> None:
        t0_ms = BASE_T0_MS
        t1_ms = t0_ms + 28_800_000
        stop_event = asyncio.Event()
        out = CapturingStdout()
        health = feeder.FeederHealth()

        frame1 = json.dumps(ticker_msg("SOLUSDT", 1000, "0.00030", t0_ms, "100.00"))
        frame2 = json.dumps(ticker_msg("SOLUSDT", 2000, "0.00005", t1_ms, "100.20"))
        frame3 = json.dumps(ticker_msg("SOLUSDT", 2100, "0.00005", t1_ms, "100.20"))

        class FakeWebSocket:
            conn_idx = 0

            def __init__(self, *_args: object, **_kwargs: object) -> None:
                FakeWebSocket.conn_idx += 1
                self.my_idx = FakeWebSocket.conn_idx
                self.step = 0

            async def connect(self) -> None:
                return None

            async def send_text(self, _text: str) -> None:
                return None

            async def recv_message(self, timeout: float = 60.0) -> str | None:
                self.step += 1
                if self.my_idx == 1:
                    if self.step == 1:
                        return frame1
                    raise ConnectionError("simulated socket drop before rollover")
                if self.step == 1:
                    return frame2
                if self.step == 2:
                    stop_event.set()
                    return frame3
                return None

            async def close(self) -> None:
                return None

        async def fast_backoff(_ev: asyncio.Event, _delay: float) -> bool:
            return stop_event.is_set()

        ssl_ctx = feeder.ssl.create_default_context()
        with (
            patch.object(feeder, "StdlibWebSocket", FakeWebSocket),
            patch.object(feeder, "wait_stop_or_backoff", side_effect=fast_backoff),
        ):
            asyncio.run(feeder.run_bybit_feed(ssl_ctx, stop_event, out, health, False))

        self.assertEqual(health.reconnect_bybit, 1)
        settlements = [e for e in out.events if e["is_settlement"]]
        self.assertEqual(len(settlements), 1)
        self.assertAlmostEqual(settlements[0]["funding_rate"], 0.00030, places=12)
        self.assertEqual(settlements[0]["next_funding_ns"], t0_ms * 1_000_000)

        normal_after = [e for e in out.events if not e["is_settlement"] and e["next_funding_ns"] == t1_ms * 1_000_000]
        self.assertEqual(len(normal_after), 1)
        self.assertAlmostEqual(normal_after[0]["funding_rate"], 0.00005, places=12)

    def test_e2e_feeder_ndjson_rollover_rust_binary_and_web_summary(self) -> None:
        t0_ms = BASE_T0_MS
        t1_ms = t0_ms + 28_800_000
        tickers = {sym: feeder.TickerState() for sym in feeder.ALL_SYMBOLS}
        feeder_out = CapturingStdout()
        health = feeder.FeederHealth()

        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2_000, "0.00010", t0_ms, "100.00"),
            2_000_000_000,
            tickers,
            feeder_out,
            health,
        )
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 2_500, mark_price="100.01"),
            2_500_000_000,
            tickers,
            feeder_out,
            health,
        )
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 6_000, "-0.00025", t1_ms, "100.00"),
            6_000_000_000,
            tickers,
            feeder_out,
            health,
        )
        feeder.handle_bybit_ticker(
            ticker_msg("SOLUSDT", 6_100, "-0.00025", t1_ms, "100.00"),
            6_100_000_000,
            tickers,
            feeder_out,
            health,
        )
        self.assertGreaterEqual(len(feeder_out.lines), 3)

        px = 100 * E8
        tick = 1_000_000
        ora_delta = px // 500
        bq0 = 100 * E8
        bq1 = 200 * E8
        preamble = [
            {
                "type": "Spec",
                "recv_ns": 1,
                "exch_ns": 1,
                "symbol": "SOLUSDT",
                "tick_size_e8": tick,
                "qty_step_e8": 10_000_000,
                "min_order_qty_e8": 10_000_000,
                "min_notional_e8": 500_000_000,
                "funding_interval_mins": 480,
            },
            {
                "type": "Spec",
                "recv_ns": 2,
                "exch_ns": 2,
                "symbol": "BTCUSDT",
                "tick_size_e8": 10_000_000,
                "qty_step_e8": 100_000,
                "min_order_qty_e8": 100_000,
                "min_notional_e8": 500_000_000,
                "funding_interval_mins": 480,
            },
            {
                "type": "OracleBbo",
                "recv_ns": 1_000_000_000,
                "exch_ns": 1_000_000_000,
                "symbol": "BTCUSDT",
                "bid_e8": 50_000 * E8,
                "ask_e8": 50_001 * E8,
                "bid_qty_e8": E8,
                "ask_qty_e8": E8,
            },
            {
                "type": "OracleBbo",
                "recv_ns": 1_000_000_000,
                "exch_ns": 1_000_000_000,
                "symbol": "SOLUSDT",
                "bid_e8": px,
                "ask_e8": px + tick,
                "bid_qty_e8": bq0,
                "ask_qty_e8": bq0,
            },
            {
                "type": "BookL2",
                "recv_ns": 1_000_000_000,
                "exch_ns": 1_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[px, bq0]],
                "asks": [[px + tick, bq0]],
            },
            {
                "type": "BookL2",
                "recv_ns": 2_000_000_000,
                "exch_ns": 2_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[px + ora_delta, bq0]],
                "asks": [[px + ora_delta + tick, bq0]],
            },
            {
                "type": "BookL2",
                "recv_ns": 3_000_000_000,
                "exch_ns": 3_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[px, bq0]],
                "asks": [[px + tick, bq0]],
            },
            {
                "type": "OracleBbo",
                "recv_ns": 3_000_000_000,
                "exch_ns": 3_000_000_000,
                "symbol": "SOLUSDT",
                "bid_e8": px,
                "ask_e8": px + tick,
                "bid_qty_e8": bq0,
                "ask_qty_e8": bq0,
            },
            {
                "type": "OracleBbo",
                "recv_ns": 5_005_000_000,
                "exch_ns": 5_005_000_000,
                "symbol": "SOLUSDT",
                "bid_e8": px + ora_delta,
                "ask_e8": px + ora_delta + tick,
                "bid_qty_e8": bq0,
                "ask_qty_e8": bq0,
            },
            {
                "type": "OracleTrade",
                "recv_ns": 5_010_000_000,
                "exch_ns": 5_010_000_000,
                "symbol": "SOLUSDT",
                "side": "Long",
                "price_e8": px + ora_delta,
                "qty_e8": 50 * E8,
            },
            {
                "type": "BookL2",
                "recv_ns": 5_020_000_000,
                "exch_ns": 5_020_000_000,
                "symbol": "SOLUSDT",
                "bids": [[px, bq1]],
                "asks": [[px + tick, E8]],
            },
            {
                "type": "Trade",
                "recv_ns": 5_030_000_000,
                "exch_ns": 5_030_000_000,
                "symbol": "SOLUSDT",
                "side": "Short",
                "price_e8": px,
                "qty_e8": bq1 + 50 * E8,
            },
        ]
        all_events = sorted(preamble + feeder_out.events, key=lambda ev: int(ev["recv_ns"]))

        with tempfile.TemporaryDirectory(prefix="va4_e2e_c02_c03_") as tmp:
            tdir = Path(tmp)
            tape_p = tdir / "tape.ndjson"
            pulses_p = tdir / "pulses.jsonl"
            summary_p = tdir / "summary.json"
            trades_p = tdir / "trades.jsonl"

            lines = [json.dumps(ev, separators=(",", ":"), ensure_ascii=True) for ev in all_events]
            tape_p.write_text("\n".join(lines) + "\n", encoding="utf-8")

            proc = subprocess.run(
                [
                    "cargo",
                    "run",
                    "--quiet",
                    "--",
                    "paper-live-ablation",
                    "--input",
                    str(tape_p),
                    "--rtt-ms",
                    "0.0",
                    "--pulse-secs",
                    "30",
                    "--out-jsonl",
                    str(pulses_p),
                    "--summary-json",
                    str(summary_p),
                    "--trades-jsonl",
                    str(trades_p),
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=f"stderr={proc.stderr}")

            summary = json.loads(summary_p.read_text(encoding="utf-8"))
            self.assertEqual(summary["malformed_lines"], 0)
            self.assertEqual(summary["m_cum_ref"], 327)
            self.assertEqual(summary["global_max_abs_drift_e8"], 0)
            self.assertEqual(summary["bybit_funding_events"], len(feeder_out.lines))

            m3_rows = [p for p in summary["portfolios"] if p["arm"] == "M3Ref"]
            self.assertEqual(len(m3_rows), 4)
            for row in m3_rows:
                self.assertGreater(
                    row["funding_e8"],
                    0,
                    msg=f"expected positive pre-rollover funding debit (+0.00010), got {row['funding_e8']}",
                )

            self.assertEqual(len(summary["portfolios"]), 36)
            arms_in_summary = {p["arm"] for p in summary["portfolios"]}
            self.assertEqual(
                arms_in_summary,
                {
                    "M3Ref",
                    "M3CycleV1",
                    "M3CycleV2",
                    "M1Ref",
                    "M1CycleV1",
                    "M1CycleV2",
                    "M4Ref",
                    "M4CycleV1",
                    "M4CycleV2",
                },
            )
            self.assertEqual(
                {p["tier"] for p in summary["portfolios"]},
                {"Tier100", "Tier200", "Tier1000", "Tier2000"},
            )
            store = web.PilotStateStore(summary_p, pulses_p, trades_p)
            snap = store.snapshot(force_health=True)
            self.assertEqual(snap["status"], "FINAL_SUMMARY")
            self.assertEqual(snap["m_cum_ref"], 327)
            self.assertEqual(len(snap["portfolios"]), 12)
            self.assertEqual(len(snap["differentials"]), 8)
            self.assertEqual({p["arm"] for p in snap["portfolios"]}, {"M3Ref", "M1Ref", "M4Ref"})
            self.assertIn("vol_cap", snap["portfolios"][0]["vetoes"])
            self.assertIn("M3Ref", store.build_audit_text())


if __name__ == "__main__":
    unittest.main(verbosity=2)
