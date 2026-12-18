#!/usr/bin/env python3
"""Adversarial QA suite for V5 Sprint #01 Web Observatory (:8795)."""
from __future__ import annotations

from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import threading
import tracemalloc
import unittest
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

from vortex_paper_ablation_web import PilotStateStore, TARGET_HOURS, parse_args
from web_observatory import (
    CAUSAL_DIFF_PAIRS, E8, M_CUM_V5, T_CRIT_V5, V5_ARMS, V5_TIERS,
    resolve_arm_strict, resolve_tier_strict,
)
from web_observatory.http_server import make_observatory_handler
from web_observatory.klines_cache import KlinesCache
from web_observatory.vault_store import VaultObservatoryStore


@contextmanager
def _serve_store(store: VaultObservatoryStore):
    handler = make_observatory_handler(store, KlinesCache(store=store), status_cache_ttl_s=0.5)
    srv = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    srv.daemon_threads = True
    thread = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
    thread.start()
    try:
        yield f"http://127.0.0.1:{srv.server_port}"
    finally:
        srv.shutdown()
        srv.server_close()
        thread.join(timeout=2.0)

V4_FORBIDDEN_TOKENS = (
    ":" + "8794",
    "52.194." + "189.19",
    "deploy/" + "v4",
    "M1" + "Ref",
    "M3" + "Ref",
    "M4" + "Ref",
    "M4" + "FortressV3",
    "44" + "p",
    "vortex-" + "alfa4",
    "VORTEX-" + "ALFA-4",
)
EXPECTED_BANNER = "VORTEX-5-EXPERIMENTAL | Sprint #01 (120h / Guillotina 72h) | M_cum_v5=6"


def _http_get(url: str) -> tuple[int, bytes, str]:
    req = urllib.request.Request(url, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=5.0) as resp:
            return resp.status, resp.read(), resp.headers.get("Content-Type", "")
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read(), exc.headers.get("Content-Type", "")


def _write_json(path: Path, obj: object) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj, separators=(",", ":")), encoding="utf-8", newline="\n")


def _write_jsonl(path: Path, rows: list[dict[str, object]]) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    txt = "\n".join(json.dumps(r, separators=(",", ":")) for r in rows) + ("\n" if rows else "")
    path.write_text(txt, encoding="utf-8", newline="\n")


def _build_rich_28p_vault(vault_dir: Path, extra_noise: int = 0) -> None:
    ts0 = 1_760_000_000_000_000_000
    ts1 = ts0 + 3_600_000_000_000
    portfolios: list[dict[str, object]] = []
    open_positions: list[dict[str, object]] = []
    arm_summaries: list[dict[str, object]] = []

    for ai, (arm, vdir, *_rest) in enumerate(V5_ARMS):
        tiers_summary: list[dict[str, object]] = []
        reg_tiers: list[dict[str, object]] = []
        trades: list[dict[str, object]] = []
        events: list[dict[str, object]] = []
        fifo_rows: list[dict[str, object]] = []

        for ti, (tier, _lbl, w0_usd) in enumerate(V5_TIERS):
            w0_e8 = w0_usd * E8
            net_e8 = (ai + 1) * (ti + 2) * E8 // 2
            vl_e8 = (250 * E8) if (arm == "EXP_03_FIFOCAP_1K" and tier == "Tier1000") else (20 * E8)
            wallet_e8 = w0_e8 + net_e8 - vl_e8
            upnl_e8 = (20 * E8) if (arm == "EXP_03_FIFOCAP_1K" and tier == "Tier1000") else (5 * E8)
            equity_mtm_e8 = wallet_e8 + vl_e8 + upnl_e8
            active_l = 1 if (ai == 0 and ti == 0) else 0
            snap = {
                "arm": arm,
                "tier": tier,
                "wallet_e8": wallet_e8,
                "equity_mtm_e8": equity_mtm_e8,
                "unrealized_pnl_e8": upnl_e8,
                "realized_net_e8": net_e8,
                "fees_e8": 5_000_000,
                "funding_e8": 1_000_000,
                "max_abs_drift_e8": 0,
                "trades_closed": 4 + ai,
                "wins": 3 + (ai % 2),
                "losses": 1,
                "win_rate": 0.75,
                "avg_win_usd": 4.2,
                "avg_loss_usd": -1.5,
                "active_slots": active_l,
                "active_longs": active_l,
                "active_shorts": 0,
                "resting_entries": 0,
                "zombies_open": 0,
                "liquidations_count": 0,
                "queue_aborts_count": 1,
                "tranche_collapse_count": 0,
                "skipped_min_notional_count": 0,
                "mae_p95_bps": 18.5 + ai,
                "mae_p99_bps": 31.0 + ai,
                "hold_median_secs": 42.0,
                "hold_p95_secs": 115.0,
                "markout_1s_bps": 0.8,
                "markout_5s_bps": 1.4,
                "markout_15s_bps": 2.1,
                "veto_breakdown": {
                    "oracle": 2, "hawkes": 1, "friction": 1, "btc_guard": 0,
                    "slot_cap": 3 if arm in ("EXP_01_SLOTS_12", "EXP_02_E6_CAP4") else 0,
                    "vol_cap": 2, "storm_shield": 1, "imbalance_penalty": 0,
                    "dir_drift": 5 if arm == "EXP_05_DIR_DRIFT" else 0,
                },
                "cycle_flush": {
                    "variant": "V1",
                    "cycle_state": "WATCHING",
                    "cycle_start_ts_ns": ts0,
                    "cycle_elapsed_secs": 3600.0,
                    "cycle_elapsed_h": 1.0,
                    "cycle_op_gain_e8": net_e8,
                    "liq_debt_e8": 0,
                    "debt_paid_e8": 0,
                    "g_min_e8": w0_e8 // 10,
                    "red_positions_count": 0,
                    "babies_spared": 0,
                    "red_close_cost_e8": 0,
                    "ratio_bps": 0,
                    "ratio_pct": 0.0,
                    "theta_bps": 1500,
                    "theta_pct": 15.0,
                    "cycles_completed": 1,
                    "limbo_secs": 0.0,
                    "limbo_hours": 0.0,
                    "vault_locked_e8": vl_e8,
                    "w_op_e8": wallet_e8,
                    "w_cap_e8": (1000 * E8) if arm == "EXP_03_FIFOCAP_1K" else None,
                },
            }
            portfolios.append(snap)
            tiers_summary.append({
                "tier": tier,
                "wallet_e8": wallet_e8,
                "equity_mtm_e8": equity_mtm_e8,
                "vault_locked_e8": vl_e8,
                "compound_e8": max(0, wallet_e8 - w0_e8),
                "effective_clip_e8": (min(wallet_e8, 1000 * E8) if arm == "EXP_03_FIFOCAP_1K" else wallet_e8) * 21 // 64,
                "treasury_phase": "WATCHING",
                "trades_closed": 4 + ai,
            })
            reg_tiers.append({
                "tier": tier,
                "wallet_e8": wallet_e8,
                "equity_mtm_e8": equity_mtm_e8,
                "upnl_e8": upnl_e8,
                "upnl_pct_cap": round((upnl_e8 / w0_e8) * 100.0, 2),
                "trades_closed": 4 + ai,
                "zombies_open": 0,
                "max_abs_drift_e8": 0,
                "sinking_fund_e8": 0,
                "vault_pending_e8": 0,
                "vault_locked_e8": vl_e8,
                "compound_e8": max(0, wallet_e8 - w0_e8),
                "effective_clip_e8": w0_e8 * 21 // 64,
                "treasury_phase": "WATCHING",
                "vol_cap_vetoes": 2,
                "storm_shield_vetoes": 1,
                "cycle_flush": snap["cycle_flush"],
            })
            fifo_rows.append({
                "tier": tier, "trades": 4 + ai, "mean_fill_ratio": 0.94,
                "p10_fill_ratio": 0.72, "p50_fill_ratio": 0.98, "p90_fill_ratio": 1.0,
                "stub_fills_lt_15pct": 0, "full_fills_ge_99pct": 3,
            })
            trades.append({
                "run_id": f"v5_run_{ts0}", "trade_id": ti + 1, "arm": arm, "tier": tier,
                "symbol": "SOLUSDT", "side": "Long", "qty_e8": 100_000_000,
                "entry_px_e8": 100 * E8, "exit_px_e8": 101 * E8, "last_exit_px_e8": 101 * E8,
                "signal_ts_ns": ts0 + 10_000_000, "order_sent_ts_ns": ts0 + 10_000_000,
                "first_fill_ts_ns": ts0 + 50_000_000, "last_fill_ts_ns": ts0 + 60_000_000,
                "tp_placed_ts_ns": ts0 + 65_000_000, "close_ts_ns": ts1 - 60_000_000_000,
                "hold_ns": 60_000_000_000, "dual_clock_gap_ns": 1_000_000,
                "score_3f": 0.71, "u_bin_bps": 3.1, "spread_bin_bps": 1.2, "spread_byb_bps": 1.4,
                "sigma_60s_bps": 24.0, "tick_bps": 0.5, "imbalance_nl_ns": 0, "open_slots_before": 0,
                "target_notional_e8": 32 * E8, "filled_notional_e8": 32 * E8, "fill_ratio": 1.0,
                "partial_fills_count": 1, "is_stub_fill": False, "mfe_bps": 14.0, "mae_bps": -4.0,
                "min_dist_liq_pct": 19.0, "gross_e8": 100_000_000, "fee_in_e8": 0, "fee_out_e8": 0,
                "funding_e8": 0, "funding_cuts_count": 0, "net_e8": 100_000_000, "net_bps": 10.0,
                "exit_reason": "CpeCombo1Hz" if arm == "EXP_04_CPE_1HZ" else "TakeProfitSv",
                "wallet_after_e8": wallet_e8, "drift_e8": 0, "sinking_fund_after_e8": 0,
                "vault_pending_e8": 0, "vault_locked_e8": vl_e8, "compound_e8": max(0, wallet_e8 - w0_e8),
                "effective_clip_e8": w0_e8 * 21 // 64, "treasury_phase": "WATCHING", "prune_rule": "None",
                "entry_bid_l1_e8": 500 * E8, "entry_ask_l1_e8": 480 * E8,
                "entry_basis_bps": 2.4, "entry_ofi_10s": 0.62, "entry_hawkes_rho": 0.19,
                "entry_spread_bps": 1.4, "queue_wait_ms": 40, "partial_fills": 1, "l1_ratio_at_fill": 0.15,
            })

        open_positions.append({
            "arm": arm, "tier": "Tier100", "symbol": "SOLUSDT", "side": "Long",
            "qty_e8": 100_000_000, "entry_px_e8": 100 * E8, "mark_px_e8": 100_500_000_00,
            "tp_px_e8": 101_000_000_00, "sl_px_e8": None, "liq_px_e8": 80_555_000_00,
            "upnl_e8": 5 * E8, "hold_secs": 120.0, "entry_ts_ns": ts1 - 120_000_000_000,
        })

        events.extend([
            {
                "event_type": "feeder_status", "ts_ns": ts1, "arm": arm,
                "status": "HEARTBEAT", "detail": "ok", "engine_rss_kib": 48_000, "feeder_rss_kib": 22_000,
            },
            {
                "event_type": "cycle_flush", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "variant": "V1", "cycle_num": 1, "cycle_elapsed_secs": 3600.0,
                "g_cycle_e8": 10 * E8, "cycle_op_gain_e8": 10 * E8, "actual_red_cost_e8": 0,
                "net_post_e8": 10 * E8, "liq_debt_e8": 0, "debt_paid_e8": 0,
                "vault_transfer_e8": 5 * E8, "capital_retained_e8": 5 * E8,
                "op_wallet_after_e8": 105 * E8, "vault_locked_after_e8": 5 * E8,
                "reds_closed": 0, "babies_spared": 0, "taker_fills": 0, "theta_pct": 15.0,
                "ratio_pct": 0.0, "drift_e8": 0,
            },
            {
                "event_type": "flight_blackbox_60s", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "symbol": "SOLUSDT", "side": "Long", "trigger": "fast_dd_500bp",
                "entry_px_e8": 100 * E8, "mark_px_e8": 94 * E8, "mae_bps": 600.0,
                "dist_liq_pct": 13.4, "samples": [],
            },
            {
                "event_type": "queue_abort", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "symbol": "ADAUSDT", "reason": "OracleToxic", "cancelled_orders": 1,
            },
            {
                "event_type": "slot_veto_signal", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "symbol": "SOLUSDT", "side": "Long", "layer": "DirDrift",
            },
            {
                "event_type": "shield_veto_signal", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "symbol": "SOLUSDT", "side": "Long", "layer": "StormShield",
            },
            {
                "event_type": "markout_update", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "trade_id": 1, "symbol": "SOLUSDT", "side": "Long", "ref_ts_ns": ts1,
                "ref_px_e8": 101 * E8, "markout_1s_bps": 0.8, "markout_5s_bps": 1.2,
                "markout_15s_bps": 1.5, "markout_60s_bps": 2.0, "completed": True,
            },
            {
                "event_type": "post_close_update", "ts_ns": ts1, "arm": arm, "tier": "Tier100",
                "trade_id": 1, "symbol": "SOLUSDT", "side": "Long", "ref_ts_ns": ts1,
                "ref_px_e8": 101 * E8, "post_mfe_bps": 12.0, "post_mae_bps": -2.0,
                "hit_corr_m8_p15": "HitP8", "completed": True,
            },
        ])
        for n in range(extra_noise):
            events.append({
                "event_type": "queue_abort", "ts_ns": ts1 + n * 1_000_000,
                "arm": arm, "tier": "Tier100", "symbol": "ADAUSDT",
                "reason": "OracleToxic", "cancelled_orders": 1,
            })

        arm_root = vault_dir / vdir
        _write_jsonl(arm_root / "trades.jsonl", trades)
        _write_jsonl(arm_root / "events.jsonl", events)
        _write_jsonl(arm_root / "regime_1m.jsonl", [
            {"pulse_seq": 1, "ts_ns": ts0, "arm": arm, "tiers": reg_tiers, "btc_u_bps": 0.5},
            {"pulse_seq": 2, "ts_ns": ts1, "arm": arm, "tiers": reg_tiers, "btc_u_bps": 1.1},
        ])
        _write_jsonl(arm_root / "open_snap_15m.jsonl", [])
        arm_sum = {
            "run_id": f"v5_run_{ts0}", "arm": arm, "vault_dir": vdir,
            "tiers": tiers_summary, "fill_ratio_curve": fifo_rows, "by_symbol": [],
        }
        _write_json(arm_root / "summary.json", arm_sum)
        arm_summaries.append(arm_sum)

    diffs = [
        [tier, {"net_usd_diff": float(idx + 1), "equity_mtm_usd_diff": float(idx + 1), "mae_p95_diff_bps": -1.0, "mae_p99_diff_bps": -2.0, "liquidations_diff": 0, "win_rate_diff": 0.02}]
        for idx, (tier, _, _) in enumerate(V5_TIERS)
    ]
    summary = {
        "classification": "DIAGNOSTIC_ABLATION_ONLY",
        "m_cum_v5": M_CUM_V5,
        "rtt_ms": 4.0,
        "events_total": 12_500,
        "specs_loaded": 19,
        "bybit_book_events": 8000,
        "bybit_trade_events": 3000,
        "bybit_funding_events": 500,
        "binance_bbo_events": 600,
        "binance_trade_events": 400,
        "malformed_lines": 0,
        "global_max_abs_drift_e8": 0,
        "portfolios": portfolios,
        "exp01_slots12_minus_ctrl": diffs,
        "exp02_e6cap4_minus_ctrl": diffs,
        "exp03_fifocap1k_minus_ctrl": diffs,
        "exp04_cpe1hz_minus_ctrl": diffs,
        "exp05_dirdrift_minus_ctrl": diffs,
        "exp06_heat_minus_ctrl": diffs,
    }
    _write_json(vault_dir / "latest_state.json", {
        "run_id": f"v5_run_{ts0}", "pulse_seq": 2, "ts_ns": ts1,
        "events_processed": 12_500, "global_max_abs_drift_e8": 0,
        "snapshots": portfolios, "open_positions": open_positions,
    })
    _write_json(vault_dir / "summary_all.json", {
        "run_id": f"v5_run_{ts0}", "global_max_abs_drift_e8": 0,
        "arm_vaults": arm_summaries, "summary": summary,
    })
    _write_jsonl(vault_dir / "market_1m.jsonl", [{
        "pulse_seq": 2, "ts_ns": ts1, "btc_u_bps": 1.1,
        "symbols": [{
            "symbol": "SOLUSDT", "mid_e8": 100 * E8, "open_mid_e8": 99 * E8,
            "high_mid_e8": 101 * E8, "low_mid_e8": 99 * E8, "close_mid_e8": 100 * E8,
            "min_l1_depth_e8": 200 * E8, "spread_bps": 1.4, "spread_max_1m_bps": 2.0,
            "spread_bin_bps": 1.2, "sigma_60s_bps": 24.0, "ticks_1m": 15,
            "min_bid_l5_e8": 1200 * E8, "min_ask_l5_e8": 1350 * E8,
        }],
    }])


def _extract_scripts(html: str) -> list[str]:
    return re.findall(r"<script\b[^>]*>(.*?)</script>", html, flags=re.IGNORECASE | re.DOTALL)


class TestV5WebObservatory(unittest.TestCase):
    def test_cli_defaults_and_constants(self) -> None:
        args = parse_args([])
        self.assertEqual(args.port, 8795)
        self.assertEqual(args.host, "127.0.0.1")
        self.assertEqual(TARGET_HOURS, 120.0)
        self.assertEqual(M_CUM_V5, 6)
        self.assertEqual(T_CRIT_V5, 3.5)
        self.assertEqual(len(V5_ARMS), 7)
        self.assertEqual(len(V5_TIERS), 4)
        self.assertEqual(len(CAUSAL_DIFF_PAIRS), 6)
        for arm, vdir, *_ in V5_ARMS:
            self.assertEqual(arm, vdir)
        self.assertEqual(resolve_arm_strict("Exp06HeatHalfclip"), "EXP_06_HEAT_HALFCLIP")
        self.assertEqual(resolve_tier_strict("1000"), "Tier1000")
        for bad in ("", "ALL", "*", "TODOS"):
            with self.assertRaises(ValueError):
                resolve_arm_strict(bad)
            with self.assertRaises(ValueError):
                resolve_tier_strict(bad)

    def test_rich_28p_http_endpoints_anti_double_count_and_html_js(self) -> None:
        with tempfile.TemporaryDirectory(prefix="v5_web_obs_") as tmp:
            vdir = Path(tmp) / "vault_v5_s01_120h"
            _build_rich_28p_vault(vdir)
            store = VaultObservatoryStore(vdir)
            with _serve_store(store) as base:
                code, raw_health, _ = _http_get(f"{base}/health")
                self.assertEqual(code, 200)
                self.assertTrue(json.loads(raw_health)["ok"])

                code, raw_status, _ = _http_get(f"{base}/api/status")
                self.assertEqual(code, 200)
                st = json.loads(raw_status)
                self.assertEqual(st["mode"], "vault_v5")
                self.assertEqual(st["status"], "FINAL_SUMMARY")
                self.assertEqual(st["m_cum"], 6)
                self.assertEqual(st["m_cum_v5"], 6)
                self.assertEqual(st["m_cum_ref"], 6)
                self.assertEqual(st["t_crit"], 3.5)
                self.assertEqual(st["target_h"], 120.0)
                self.assertEqual(st["banner"], EXPECTED_BANNER)
                self.assertEqual(st["matrix_dims"], {"arms": 7, "tiers": 4, "portfolios": 28})
                self.assertEqual(len(st["portfolios"]), 28)
                self.assertEqual(len(st["differentials"]), 24)
                self.assertEqual(len(st["goal_100_to_150"]["arms"]), 7)
                self.assertEqual(len(st["vaults_health"]), 7)
                self.assertGreater(st["mid_e8_coverage"]["l5_present"], 0)
                self.assertEqual(st["feeder_health"]["engine_rss_kib"], 48_000)
                self.assertEqual(st["feeder_health"]["feeder_rss_kib"], 22_000)

                for row in st["portfolios"]:
                    expected_mtm = row["op_wallet_usd"] + row["upnl_usd"] + row["vault_locked_usd"]
                    self.assertLess(abs(row["e_total_mtm_usd"] - expected_mtm), 0.005)
                    if row["arm"] == "EXP_03_FIFOCAP_1K" and row["tier"] == "Tier1000":
                        self.assertEqual(row["vault_locked_usd"], 250.0)
                        self.assertLess(abs(row["e_total_mtm_usd"] - (row["op_wallet_usd"] + 270.0)), 0.005)

                code, raw_audit, _ = _http_get(f"{base}/api/audit")
                self.assertEqual(code, 200)
                aud = json.loads(raw_audit)
                self.assertEqual(set(aud["health"]["services"].keys()), {"vortex-v5-sprint.service", "vortex-v5-web.service"})

                code, raw_txt, ctype = _http_get(f"{base}/api/audit?format=text")
                self.assertEqual(code, 200)
                self.assertIn("text/plain", ctype)
                txt = raw_txt.decode("utf-8")
                for marker in (
                    "=== VORTEX-5-EXPERIMENTAL FORENSIC AUDIT (DIAGNOSTIC_ABLATION_ONLY) ===",
                    "M_cum_v5=6 | t_crit=3.5000",
                    "MATRIZ 28 PORTAFOLIOS (7 BRAZOS x 4 TIERS)",
                    "=== [3/4] DIFERENCIALES CAUSALES V5 SPRINT #01 ===",
                    "DirDrift=",
                    "L5_BV01=",
                    "rss_kib(",
                ):
                    self.assertIn(marker, txt)

                for route in (
                    "/api/vault/EXP_00_CTRL/trades?tier=Tier100",
                    "/api/vault/EXP_00_CTRL/events?tier=Tier100",
                    "/api/vault/EXP_00_CTRL/fifo",
                    "/api/klines?arm=EXP_00_CTRL&tier=Tier100&symbol=SOLUSDT",
                    "/api/trades?arm=EXP_00_CTRL&tier=Tier100",
                ):
                    c, body, _ = _http_get(f"{base}{route}")
                    self.assertEqual(c, 200, route)
                    payload = json.loads(body)
                    if "trades" in route and "items" in payload:
                        it = payload["items"][0]
                        for k in ("entry_bid_l1_e8", "queue_wait_ms", "partial_fills", "l1_ratio_at_fill"):
                            self.assertIn(k, it)

                for bad_route in (
                    "/api/vault/ALL/trades",
                    "/api/vault/EXP_00_CTRL/trades?tier=ALL",
                    "/api/trades?arm=*",
                    "/api/klines?arm=EXP_00_CTRL&tier=ALL&symbol=SOLUSDT",
                    "/api/klines?arm=EXP_00_CTRL&tier=Tier100&symbol=ALL",
                    "/api/trades?arm=EXP_00_CTRL&limit=notanint",
                ):
                    c, _, _ = _http_get(f"{base}{bad_route}")
                    self.assertEqual(c, 400, bad_route)

                node = shutil.which("node")
                self.assertIsNotNone(node, "node required for JS syntax verification")
                for page in ("/", "/matrix", "/legacy"):
                    c, html_b, _ = _http_get(f"{base}{page}")
                    self.assertEqual(c, 200)
                    html = html_b.decode("utf-8")
                    for tok in V4_FORBIDDEN_TOKENS:
                        self.assertNotIn(tok, html, f"forbidden token {tok} on {page}")
                    self.assertNotRegex(html, r"https?://")
                    if page in ("/", "/matrix"):
                        self.assertIn("AVANCE SPRINT #01 (120H / GUILLOTINA 72H)", html)
                        for tick in (">24h<", ">36h<", ">56h<", ">72h Guillotina<", ">120h EOF<"):
                            self.assertIn(tick, html)
                    if page == "/matrix":
                        self.assertIn("7&times;4", html)
                        for req_css in (".mx-wal-top", "font-size:14px", ">OpW<", ">Vault<", "100vw", "100vh", "requestFullscreen", "exitFullscreen"):
                            compact = html.replace(": ", ":")
                            self.assertIn(req_css, compact)
                        self.assertNotRegex(html, r"max-width:\s*\d+px")
                    scripts = _extract_scripts(html)
                    self.assertTrue(scripts)
                    for idx, js in enumerate(scripts):
                        with tempfile.NamedTemporaryFile("w", suffix=".js", encoding="utf-8", delete=False) as tf:
                            tf.write(js)
                            tf_path = tf.name
                        try:
                            res = subprocess.run([node, "--check", tf_path], capture_output=True, text=True)
                            self.assertEqual(res.returncode, 0, f"{page} script[{idx}]: {res.stderr}")
                        finally:
                            os.unlink(tf_path)

    def test_fast_skip_heavy_events_and_tracemalloc_under_25_mib(self) -> None:
        with tempfile.TemporaryDirectory(prefix="v5_web_mem_") as tmp:
            vdir = Path(tmp) / "vault_mem"
            _build_rich_28p_vault(vdir, extra_noise=700)
            tracemalloc.start()
            try:
                store = VaultObservatoryStore(vdir)
                aud = store.get_audit_payload()
                _ = store.get_arm_events("EXP_00_CTRL", "Tier100", limit=50)
                _, peak = tracemalloc.get_traced_memory()
            finally:
                tracemalloc.stop()
            peak_mib = peak / (1024.0 * 1024.0)
            self.assertLess(peak_mib, 25.0, f"tracemalloc peak {peak_mib:.2f} MiB >= 25 MiB")
            self.assertEqual(len(aud["vaults_health"]), 7)
            vh0 = aud["vaults_health"][0]
            self.assertGreaterEqual(vh0["queue_abort_count"], 700)
            self.assertEqual(vh0["fast_dd_500bp_count"], 1)

    def test_pilot_state_store_legacy_v5_mode(self) -> None:
        with tempfile.TemporaryDirectory(prefix="v5_web_legacy_") as tmp:
            dd = Path(tmp)
            ts0 = 1_760_000_000_000_000_000
            ports = []
            for arm, *_ in V5_ARMS:
                for tier, _, w0 in V5_TIERS:
                    ports.append({
                        "arm": arm, "tier": tier, "wallet_e8": w0 * E8, "equity_mtm_e8": w0 * E8,
                        "unrealized_pnl_e8": 0, "realized_net_e8": 0, "fees_e8": 0, "funding_e8": 0,
                        "max_abs_drift_e8": 0, "trades_closed": 1, "wins": 1, "losses": 0, "win_rate": 1.0,
                        "active_slots": 0, "active_longs": 0, "active_shorts": 0,
                        "zombies_open": 0, "liquidations_count": 0, "queue_aborts_count": 0,
                        "veto_breakdown": {"vol_cap": 0, "storm_shield": 0, "dir_drift": 0},
                    })
            diffs = [[t, {"net_usd_diff": 0.0, "equity_mtm_usd_diff": 0.0, "mae_p95_diff_bps": 0.0, "mae_p99_diff_bps": 0.0, "liquidations_diff": 0, "win_rate_diff": 0.0}] for t, _, _ in V5_TIERS]
            _write_jsonl(dd / "events.jsonl", [{"ts_ns": ts0, "events_processed": 100, "snapshots": ports, "open_positions": []}])
            _write_jsonl(dd / "trades.jsonl", [])
            _write_json(dd / "summary.json", {
                "m_cum_v5": 6, "events_total": 100, "global_max_abs_drift_e8": 0, "portfolios": ports,
                "exp01_slots12_minus_ctrl": diffs, "exp02_e6cap4_minus_ctrl": diffs,
                "exp03_fifocap1k_minus_ctrl": diffs, "exp04_cpe1hz_minus_ctrl": diffs,
                "exp05_dirdrift_minus_ctrl": diffs, "exp06_heat_minus_ctrl": diffs,
            })
            ps = PilotStateStore(dd / "summary.json", dd / "events.jsonl", dd / "trades.jsonl")
            snap = ps.snapshot()
            self.assertEqual(snap["m_cum"], 6)
            self.assertEqual(snap["t_crit"], 3.5)
            self.assertEqual(len(snap["portfolios"]), 28)
            self.assertEqual(len(snap["differentials"]), 24)
            raw_snap = json.dumps(snap)
            for tok in V4_FORBIDDEN_TOKENS:
                self.assertNotIn(tok, raw_snap)


if __name__ == "__main__":
    unittest.main()
