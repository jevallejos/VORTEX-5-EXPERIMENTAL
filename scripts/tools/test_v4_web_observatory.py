#!/usr/bin/env python3
"""Offline HTTP, HTML & bounded-RAM integration suite for the VORTEX-ALFA-4.2 Web Observatory.

Verifies:
- CLI --port 8794 default, --vault-dir, and --offline-klines flags
- Rich 11-vault x 4-tier (Tier100..Tier2000 = 44 portfolios) live ThreadingHTTPServer endpoints:
  /, /matrix, /legacy, /health, /api/status, /api/audit, /api/audit?format=text,
  /api/vault/<arm>/{trades,events,fifo}, /api/klines, /api/trades
- V4.2 contracts: M1->M3->M4 ordering, M_cum=329, t_crit=4.1705, goal_100_to_150 (11 arms),
  48 differentials (12 pairs x 4 tiers), market_1m.jsonl native OHLC reader + V4.1 retrocompat,
  storm_shield_vetoes, slot_veto_signal discard, % Cap on open positions and /matrix cells,
  anti-double-count E_total_MTM = OpWallet + uPnL + VaultLocked, strict HTTP 400 on ALL/Todos
- HTML audit on /, /matrix (100vw x 100vh, requestFullscreen, inline-flex pairs, deep-link), /legacy
- Bounded RAM & streaming ingestion (tracemalloc cur < 25 MiB & peak < 25 MiB on 11x4=44)
- Release binary 24-symbol --tiers 100,200,1000,2000 E2E -> live Web Observatory + PilotStateStore

Pure Python 3 stdlib (`unittest`). Zero network calls.
"""

from __future__ import annotations

from http.server import ThreadingHTTPServer
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import threading
import time
import tracemalloc
import unittest
import urllib.error
import urllib.request

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parents[2]
TOOLS_DIR = Path(__file__).resolve().parent
SCRIPTS_DIR = REPO_ROOT / "scripts"
for _d in (SCRIPTS_DIR, TOOLS_DIR):
    if str(_d) not in sys.path:
        sys.path.insert(0, str(_d))

import live_feeder_bybit as feeder  # noqa: E402
import vortex_paper_ablation_web as web  # noqa: E402
from web_observatory import (  # noqa: E402
    CAUSAL_DIFF_PAIRS, E8, FORTRESS_ARMS, GOAL_START_USD, GOAL_TARGET_USD,
    M_CUM_V4, T_CRIT_V4, V4_ARMS, V4_DEFAULT_TIERS, is_fortress_arm,
)
from web_observatory.klines_cache import _iter_jsonl_tail  # noqa: E402
from test_v4_integration import _make_24_symbol_tape, _release_binary  # noqa: E402


_DIRECT_OPENER = urllib.request.build_opener(urllib.request.ProxyHandler({}))
_LEGACY_V40_REGEXES = tuple(
    re.compile(r"\b" + tok + r"\b")
    for tok in (
        "Micro" + "64",
        "Tier" + "500",
        "Control" + "2000",
        "M1Cycle" + "V3",
        "M4Cycle" + "V3",
        "CycleFlush" + "V3",
        "AR" + "MED",
        "DIS" + "AR" + "MED",
        "Execu" + "tingMaker",
        "EXECUTING_" + "MAKER",
        "THETA_V3_" + "UNIT_PER_BPS",
        "entry_" + "freeze",
        "r_min_" + "pct",
        "M2" + "GreenOptSv",
        "M0" + "Gen2Sv",
    )
)


def _http_get(base_url: str, path: str) -> tuple[int, str, bytes]:
    req = urllib.request.Request(f"{base_url}{path}", method="GET")
    try:
        with _DIRECT_OPENER.open(req, timeout=5.0) as resp:
            return resp.status, str(resp.headers.get("Content-Type") or ""), resp.read()
    except urllib.error.HTTPError as err:
        return err.code, str(err.headers.get("Content-Type") or ""), err.read()


def _tier_w0_usd(tier: str) -> int:
    return {"Tier100": 100, "Tier200": 200, "Tier1000": 1000, "Tier2000": 2000}[tier]


def _seed_rich_11_vault_fixture(vault_dir: Path) -> None:
    """Populate realistic 11-vault x 4-tier V4.2 JSONL (with root market_1m.jsonl) + latest_state."""
    base_ns = 1_770_000_000_000_000_000
    snapshots: list[dict] = []
    open_positions: list[dict] = []

    for arm_idx, (arm, vdir, _short, _label, tr_on, _univ, cyc_var) in enumerate(V4_ARMS):
        ap = vault_dir / vdir
        ap.mkdir(parents=True, exist_ok=True)
        is_fort = is_fortress_arm(arm)
        tier_regimes: list[dict] = []
        tr_lines: list[str] = []
        ev_lines: list[str] = [
            json.dumps(
                {
                    "event_type": "feeder_status",
                    "ts_ns": base_ns + 50_000_000_000 + arm_idx,
                    "arm": arm,
                    "status": "RECONNECT" if arm_idx == 0 else "HEALTH",
                    "detail": "bybit_linear=ok binance_bbo=ok",
                }
            )
        ]

        for t_idx, tier in enumerate(V4_DEFAULT_TIERS):
            w0_e8 = _tier_w0_usd(tier) * E8
            if arm == "M1CycleV1" and tier == "Tier100":
                op_w_e8 = 120 * E8
                upnl_e8 = 10 * E8
                vl_e8 = 20 * E8
                raw_eq_snap_e8 = 999 * E8
                w_op_e8 = 125 * E8
            else:
                op_w_e8 = w0_e8 + (arm_idx + 1) * 50_000_000
                upnl_e8 = (t_idx + 1) * 25_000_000
                vl_e8 = (arm_idx + 1) * 30_000_000 if (tr_on or cyc_var) else 0
                raw_eq_snap_e8 = op_w_e8 + upnl_e8 + vl_e8
                w_op_e8 = w0_e8 + (vl_e8 // 2)

            cyc_obj = None
            if cyc_var:
                cf_var = "V1" if is_fort else cyc_var
                cyc_obj = {
                    "variant": cf_var,
                    "cycle_state": "WATCHING" if arm in ("M1CycleV1", "M1FortressV3") else "LOCKED_24H",
                    "cycle_elapsed_h": 26.5 + arm_idx * 0.25,
                    "cycle_op_gain_e8": 450_000_000,
                    "liq_debt_e8": 50_000_000 if (arm == "M1CycleV1" and tier == "Tier100") else 0,
                    "debt_paid_e8": 25_000_000 if (arm == "M1CycleV1" and tier == "Tier100") else 0,
                    "babies_spared": 3 if tier == "Tier100" else 0,
                    "g_min_e8": (w0_e8 * 10) // 100,
                    "red_positions_count": 1 if tier == "Tier100" else 0,
                    "red_close_cost_e8": 40_000_000 if tier == "Tier100" else 0,
                    "ratio_pct": 8.88 if tier == "Tier100" else 0.0,
                    "theta_pct": 12.50,
                    "cycles_completed": 2 if tier == "Tier100" else 1,
                    "limbo_hours": 0.75 if arm == "M1CycleV1" else 0.0,
                    "w_op_e8": w_op_e8,
                    "vault_locked_e8": vl_e8,
                }

            ss_cnt = 3 if is_fort else 0
            snap_row = {
                "arm": arm,
                "tier": tier,
                "wallet_e8": op_w_e8,
                "equity_mtm_e8": raw_eq_snap_e8,
                "unrealized_pnl_e8": upnl_e8,
                "realized_net_e8": op_w_e8 - w0_e8 + vl_e8,
                "fees_e8": 15_000_000,
                "funding_e8": -2_000_000,
                "max_abs_drift_e8": 0,
                "trades_closed": 4 + arm_idx,
                "wins": 3,
                "losses": 1 + arm_idx,
                "win_rate": 3.0 / float(4 + arm_idx),
                "avg_win_usd": 0.45,
                "avg_loss_usd": -0.12,
                "active_slots": 1 if tier == "Tier100" else 0,
                "active_longs": 1 if tier == "Tier100" else 0,
                "active_shorts": 0,
                "resting_entries": 0,
                "zombies_open": 0,
                "liquidations_count": 1 if arm == "M1Ref" and tier == "Tier200" else 0,
                "queue_aborts_count": 2,
                "tranche_collapse_count": 0,
                "skipped_min_notional_count": 0,
                "mae_p95_bps": 12.5 + arm_idx,
                "mae_p99_bps": 18.0 + arm_idx,
                "hold_median_secs": 35.0,
                "hold_p95_secs": 120.0,
                "markout_1s_bps": 0.75,
                "markout_5s_bps": 1.25,
                "markout_15s_bps": 2.10,
                "vault_locked_e8": vl_e8,
                "compound_e8": max(0, w_op_e8 - w0_e8),
                "effective_clip_e8": (w_op_e8 * 21) // 64,
                "treasury_phase": "HouseMoney" if tr_on else ("None" if not cyc_var else cyc_obj["cycle_state"]),
                "sinking_fund_e8": 25_000_000 if tr_on else 0,
                "vault_pending_e8": 5_000_000 if tr_on else 0,
                "sweeps_count": 2 if tr_on else 0,
                "veto_breakdown": {
                    "oracle": 4,
                    "hawkes": 1,
                    "friction": 2,
                    "vol_cap": 7,
                    "storm_shield": ss_cnt,
                    "btc_guard": 0,
                    "slot_cap": 0,
                    "imbalance_penalty": 0,
                },
            }
            if cyc_obj is not None:
                snap_row["cycle_flush"] = cyc_obj
            snapshots.append(snap_row)

            reg_tier = {
                "tier": tier,
                "wallet_e8": op_w_e8,
                "equity_mtm_e8": op_w_e8 + upnl_e8 + vl_e8,
                "unrealized_pnl_e8": upnl_e8,
                "realized_net_e8": op_w_e8 - w0_e8 + vl_e8,
                "vault_locked_e8": vl_e8,
                "compound_e8": max(0, w_op_e8 - w0_e8),
                "effective_clip_e8": (w_op_e8 * 21) // 64,
                "sinking_fund_e8": 25_000_000 if tr_on else 0,
                "vault_pending_e8": 5_000_000 if tr_on else 0,
                "treasury_phase": snap_row["treasury_phase"],
                "vol_cap_vetoes": 7,
                "storm_shield_vetoes": ss_cnt,
                "sweeps_count": 2 if tr_on else 0,
            }
            if cyc_obj is not None:
                reg_tier["cycle_flush"] = cyc_obj
            tier_regimes.append(reg_tier)

            tid = (arm_idx + 1) * 100 + t_idx + 1
            close_ts = base_ns + (t_idx + 1) * 300_000_000_000
            tr_lines.append(
                json.dumps(
                    {
                        "run_id": "v42_test_run",
                        "trade_id": tid,
                        "arm": arm,
                        "tier": tier,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "qty_e8": 100_000_000,
                        "entry_px_e8": 100 * E8,
                        "exit_px_e8": 100 * E8 + 20_000_000,
                        "first_fill_ts_ns": close_ts - 45_000_000_000,
                        "close_ts_ns": close_ts,
                        "hold_ns": 45_000_000_000,
                        "fill_ratio": 0.85 if tier != "Tier100" else 1.0,
                        "is_stub_fill": False,
                        "gross_e8": 20_000_000,
                        "fee_in_e8": -200_000,
                        "fee_out_e8": -200_000,
                        "funding_e8": 0,
                        "net_e8": 20_400_000,
                        "net_bps": 20.4,
                        "exit_reason": "TakeProfitSv",
                        "wallet_after_e8": op_w_e8,
                        "drift_e8": 0,
                        "vault_locked_e8": vl_e8,
                        "prune_rule": "None",
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "markout_update",
                        "ts_ns": close_ts + 60_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "trade_id": tid,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "ref_ts_ns": close_ts,
                        "ref_px_e8": 100 * E8 + 20_000_000,
                        "markout_1s_bps": 0.8,
                        "markout_5s_bps": 1.4,
                        "markout_15s_bps": 2.2,
                        "markout_60s_bps": 3.1,
                        "completed": True,
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "post_close_update",
                        "ts_ns": close_ts + 300_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "trade_id": tid,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "ref_ts_ns": close_ts,
                        "ref_px_e8": 100 * E8 + 20_000_000,
                        "post_mfe_bps": 11.5,
                        "post_mae_bps": -2.5,
                        "hit_maker_p8": "up",
                        "completed": True,
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "queue_abort",
                        "ts_ns": close_ts - 10_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "symbol": "SOLUSDT",
                        "reason": "PriceDrift",
                        "cancelled_orders": 2,
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "slot_veto_signal",
                        "ts_ns": close_ts - 5_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "veto_kind": "slot_cap",
                        "open_slots": 6,
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "flight_blackbox_60s",
                        "ts_ns": close_ts - 2_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "trigger": "near_liq_10pct",
                        "entry_px_e8": 100 * E8,
                        "mark_px_e8": 90_555_000_00,
                        "mae_bps": 944.5,
                        "dist_liq_pct": 10.0,
                        "samples": [
                            {
                                "sec_epoch": 1_770_000_000 + s_idx,
                                "mid_e8": 100 * E8 - s_idx * 1_000_000,
                                "mark_e8": 100_050_000_00 - s_idx * 1_000_000,
                                "bid_l1_e8": 500 * E8,
                                "ask_l1_e8": 480 * E8,
                                "buy_vol_1s_e8": 20 * E8,
                                "sell_vol_1s_e8": 15 * E8,
                                "spread_bps": 1.2,
                                "sigma_60s_bps": 12.0 + s_idx * 0.1,
                                "hawkes_rho": 0.42,
                            }
                            for s_idx in range(60)
                        ],
                    }
                )
            )
            ev_lines.append(
                json.dumps(
                    {
                        "event_type": "shield_veto_signal",
                        "ts_ns": close_ts - 1_000_000_000,
                        "arm": arm,
                        "tier": tier,
                        "symbol": "SOLUSDT",
                        "side": "Long",
                        "layer": "storm_shield" if is_fort else "vol_cap",
                        "mid_e8": 100 * E8,
                        "mark_e8": 100_050_000_00,
                        "sigma_60s_bps": 85.0,
                        "med_4h_bps": 75.0,
                        "med_2h_bps": 45.0,
                        "spread_bps": 1.2,
                        "min_bid_l1_e8": 500 * E8,
                        "min_ask_l1_e8": 480 * E8,
                    }
                )
            )
            if cyc_var:
                ev_lines.append(
                    json.dumps(
                        {
                            "event_type": "cycle_flush",
                            "ts_ns": close_ts + 1_000_000_000,
                            "arm": arm,
                            "tier": tier,
                            "variant": "V1" if is_fort else cyc_var,
                            "cycle_num": 1,
                            "cycle_elapsed_secs": 93_600.0,
                            "g_cycle_e8": 450_000_000,
                            "cycle_op_gain_e8": 450_000_000,
                            "actual_red_cost_e8": 40_000_000,
                            "net_post_e8": 410_000_000,
                            "liq_debt_e8": 50_000_000 if tier == "Tier100" else 0,
                            "debt_paid_e8": 25_000_000 if tier == "Tier100" else 0,
                            "vault_transfer_e8": 192_500_000,
                            "capital_retained_e8": 192_500_000,
                            "op_wallet_after_e8": op_w_e8,
                            "vault_locked_after_e8": vl_e8,
                            "reds_closed": 1,
                            "babies_spared": 3 if tier == "Tier100" else 0,
                            "taker_fills": 0,
                            "theta_pct": 12.5,
                            "ratio_pct": 8.88,
                            "drift_e8": 0,
                        }
                    )
                )
            elif tr_on:
                ev_lines.append(
                    json.dumps(
                        {
                            "event_type": "vault_sweep",
                            "ts_ns": close_ts + 1_000_000_000,
                            "arm": arm,
                            "tier": tier,
                            "amount_e8": 100_000_000,
                            "op_wallet_after_e8": op_w_e8,
                            "vault_pending_after_e8": 5_000_000,
                            "vault_locked_after_e8": vl_e8,
                            "phase_after": "HouseMoney",
                        }
                    )
                )

        open_positions.append(
            {
                "arm": arm,
                "tier": "Tier100",
                "symbol": "SOLUSDT",
                "side": "Long",
                "qty_e8": 200_000_000,
                "entry_px_e8": 100 * E8,
                "mark_px_e8": 105 * E8 if arm != "M1FortressV3" else 97_920_000_00,
                "tp_px_e8": 106 * E8,
                "sl_px_e8": None,
                "liq_px_e8": 80_500_000_00,
                "upnl_e8": -416_000_000 if arm == "M1FortressV3" else 10_00_000_000,
                "hold_secs": 120.0,
                "entry_ts_ns": base_ns + 10_000_000_000,
            }
        )

        # V4.2 stripped regime_1m.jsonl (NO symbols key!)
        reg_records = [
            json.dumps(
                {
                    "pulse_seq": pseq + 1,
                    "ts_ns": base_ns + pseq * 300_000_000_000,
                    "arm": arm,
                    "tiers": tier_regimes,
                    "btc_u_bps": 0.4,
                }
            )
            for pseq in range(4)
        ]
        (ap / "trades.jsonl").write_text("\n".join(tr_lines) + "\n", encoding="utf-8")
        (ap / "events.jsonl").write_text("\n".join(ev_lines) + "\n", encoding="utf-8")
        (ap / "regime_1m.jsonl").write_text("\n".join(reg_records) + "\n", encoding="utf-8")
        (ap / "open_snap_15m.jsonl").write_text(
            json.dumps({"pulse_seq": 15, "ts_ns": base_ns + 900_000_000_000, "arm": arm, "positions": []}) + "\n",
            encoding="utf-8",
        )

    # V4.2 unified root market_1m.jsonl with distinct OHLC 1m wicks
    mkt_records = []
    for pseq in range(4):
        sol_o = (100 + pseq * 2) * E8
        sol_h = sol_o + 2_000_000
        sol_l = sol_o - 1_500_000
        sol_c = sol_o + 500_000
        pepe_o = 1_234 + pseq * 10
        mkt_records.append(
            json.dumps(
                {
                    "pulse_seq": pseq + 1,
                    "ts_ns": base_ns + pseq * 60_000_000_000,
                    "btc_u_bps": 0.4,
                    "symbols": [
                        {
                            "symbol": "SOLUSDT",
                            "mid_e8": sol_c,
                            "open_mid_e8": sol_o,
                            "high_mid_e8": sol_h,
                            "low_mid_e8": sol_l,
                            "close_mid_e8": sol_c,
                            "close_mark_e8": sol_c + 5_000_000,
                            "close_index_e8": sol_c,
                            "max_abs_basis_1m_bps": 5.0,
                            "funding_rate_e8": 10_000,
                            "min_bid_l1_e8": 500 * E8,
                            "min_ask_l1_e8": 480 * E8,
                            "buy_vol_1m_e8": 1_200 * E8,
                            "sell_vol_1m_e8": 900 * E8,
                            "max_hawkes_rho_1m": 0.42,
                            "min_l1_depth_e8": 500 * E8,
                            "spread_bps": 1.0,
                            "spread_max_1m_bps": 2.5,
                            "spread_bin_bps": 1.0,
                            "sigma_60s_bps": 12.0,
                            "ticks_1m": 10 + pseq,
                        },
                        {
                            "symbol": "1000PEPEUSDT",
                            "mid_e8": pepe_o + 2,
                            "open_mid_e8": pepe_o,
                            "high_mid_e8": pepe_o + 5,
                            "low_mid_e8": pepe_o - 3,
                            "close_mid_e8": pepe_o + 2,
                            "close_mark_e8": pepe_o + 3,
                            "close_index_e8": pepe_o + 1,
                            "max_abs_basis_1m_bps": 4.0,
                            "funding_rate_e8": 10_000,
                            "min_bid_l1_e8": 200 * E8,
                            "min_ask_l1_e8": 190 * E8,
                            "buy_vol_1m_e8": 600 * E8,
                            "sell_vol_1m_e8": 450 * E8,
                            "max_hawkes_rho_1m": 0.35,
                            "min_l1_depth_e8": 200 * E8,
                            "spread_bps": 2.0,
                            "spread_max_1m_bps": 3.0,
                            "spread_bin_bps": 2.0,
                            "sigma_60s_bps": 18.0,
                            "ticks_1m": 8 + pseq,
                        },
                    ],
                }
            )
        )
    (vault_dir / "market_1m.jsonl").write_text("\n".join(mkt_records) + "\n", encoding="utf-8")

    (vault_dir / "latest_state.json").write_text(
        json.dumps(
            {
                "run_id": f"v4_run_{base_ns}",
                "pulse_seq": 4,
                "ts_ns": base_ns + 960_000_000_000,
                "events_processed": 54321,
                "global_max_abs_drift_e8": 0,
                "snapshots": snapshots,
                "open_positions": open_positions,
            }
        ),
        encoding="utf-8",
    )


class TestV4WebObservatory(unittest.TestCase):
    def test_cli_defaults_port_8794_and_flags(self) -> None:
        args_def = web.parse_args([])
        self.assertEqual(args_def.host, "127.0.0.1")
        self.assertEqual(args_def.port, 8794)
        self.assertEqual(args_def.vault_dir, "")
        self.assertFalse(args_def.offline_klines)

        args_v4 = web.parse_args(["--vault-dir", "/tmp/v4_vault", "--offline-klines"])
        self.assertEqual(args_v4.vault_dir, "/tmp/v4_vault")
        self.assertTrue(args_v4.offline_klines)
        self.assertEqual(args_v4.port, 8794)

    def test_live_11_vault_4_tier_http_endpoints_and_html_audit(self) -> None:
        with tempfile.TemporaryDirectory(prefix="va4_web_obs_") as tmp:
            vdir = Path(tmp) / "vault_v4"
            _seed_rich_11_vault_fixture(vdir)

            store = web.VaultObservatoryStore(vault_dir=vdir)
            kcache = web.KlinesCache(vault_dir=vdir, store=store, offline=True)
            srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_observatory_handler(store, kcache))
            port = int(srv.server_address[1])
            base_url = f"http://127.0.0.1:{port}"
            th = threading.Thread(target=srv.serve_forever, daemon=True)
            th.start()
            try:
                # 1. /health
                code, _ct, body = _http_get(base_url, "/health")
                self.assertEqual(code, 200)
                self.assertEqual(json.loads(body), {"ok": True})

                # 2. /api/status (11x4=44 portfolios, 12x4=48 diffs, M1->M3->M4 order, market_1m.jsonl, storm_shield)
                code, _ct, body = _http_get(base_url, "/api/status")
                self.assertEqual(code, 200)
                st = json.loads(body)
                self.assertEqual(st["status"], "PULSE")
                self.assertEqual(st["m_cum"], 329)
                self.assertEqual(st["m_cum_ref"], 329)
                self.assertAlmostEqual(st["t_crit"], 4.1705, places=4)
                expected_order = [a for a, *_ in V4_ARMS]
                self.assertEqual(st["active_arms"], expected_order)
                self.assertEqual(st["active_tiers"], ["Tier100", "Tier200", "Tier1000", "Tier2000"])
                self.assertEqual(st["matrix_dims"], {"arms": 11, "tiers": 4, "portfolios": 44})
                self.assertEqual(st["global_max_abs_drift_e8"], 0)
                self.assertEqual(len(st["portfolios"]), 44)
                self.assertEqual([r["arm"] for r in st["heatmap"]], expected_order)
                self.assertNotIn("heatmap_9x3", st)
                for row in st["heatmap"]:
                    self.assertEqual(len(row["cells"]), 4)
                    for cell in row["cells"]:
                        self.assertIn("upnl_pct_cap", cell)
                        self.assertIn("storm_shield_vetoes", cell)
                self.assertEqual(len(st["differentials"]), len(CAUSAL_DIFF_PAIRS) * 4)
                self.assertEqual(len(st["differentials"]), 48)

                goal = st["goal_100_to_150"]
                self.assertEqual(goal["start_usd"], GOAL_START_USD)
                self.assertEqual(goal["target_usd"], GOAL_TARGET_USD)
                self.assertEqual(goal["tier"], "Tier100")
                self.assertEqual([a["arm"] for a in goal["arms"]], expected_order)
                m1_goal = next(a for a in goal["arms"] if a["arm"] == "M1CycleV1")
                self.assertAlmostEqual(m1_goal["current_e_mtm_usd"], 150.0, places=4)
                self.assertTrue(m1_goal["hit_150"])

                self.assertGreaterEqual(st["feeder_health"]["events_count"], 1)
                self.assertEqual(st["feeder_health"]["reconnects_count"], 1)
                self.assertEqual(st["post_close_summary"]["total"], 44)
                self.assertEqual(st["post_close_summary"]["completed"], 44)
                self.assertEqual(st["mid_e8_coverage"]["source"], "market_1m.jsonl")
                self.assertEqual(st["mid_e8_coverage"]["market_1m_pulses"], 4)
                self.assertEqual(st["mid_e8_coverage"]["coverage_pct"], 100.0)
                self.assertEqual([v["arm"] for v in st["vaults_health"]], expected_order)
                for vh in st["vaults_health"]:
                    for req_k in (
                        "post_close_count", "queue_abort_count", "slot_veto_count",
                        "storm_shield_vetoes", "feeder_status_count", "feeder_reconnects",
                    ):
                        self.assertIn(req_k, vh)
                    self.assertEqual(vh["post_close_count"], 4)
                    self.assertEqual(vh["queue_abort_count"], 4)
                    self.assertEqual(vh["slot_veto_count"], 4)
                    self.assertEqual(vh["feeder_status_count"], 1)
                    self.assertIn("open_snap_15m_jsonl", vh["files_mb"])

                # Anti-double-count, Fortress A2.4 vetoes, % Cap on open positions
                by_key = {(p["arm"], p["tier"]): p for p in st["portfolios"]}
                for p in st["portfolios"]:
                    for req_k in (
                        "cycle_op_gain_e8", "cycle_op_gain_usd", "liq_debt_e8", "liq_debt_usd",
                        "debt_paid_e8", "debt_paid_usd", "babies_spared", "ratio_pct", "theta_pct",
                        "cycles_completed", "vault_locked_e8", "limbo_hours",
                        "vol_cap_vetoes", "storm_shield_vetoes", "is_fortress", "arm_badge",
                    ):
                        self.assertIn(req_k, p)
                    self.assertIn("vol_cap", p["vetoes"])
                    self.assertIn("storm_shield", p["vetoes"])
                    self.assertEqual(p["vetoes"]["vol_cap"], 7)
                    expected_ss = 3 if p["arm"] in FORTRESS_ARMS else 0
                    self.assertEqual(p["storm_shield_vetoes"], expected_ss)
                    self.assertEqual(p["vetoes"]["storm_shield"], expected_ss)
                    self.assertNotIn("entry_" + "freeze", p)
                    self.assertNotIn("r_min_" + "pct", p)

                f3_op = next(op for op in st["open_positions"] if op["arm"] == "M1FortressV3" and op["tier"] == "Tier100")
                self.assertIn("upnl_pct_cap", f3_op)
                self.assertLess(f3_op["upnl_pct_cap"], 0.0)

                m1_v1_100 = by_key[("M1CycleV1", "Tier100")]
                self.assertAlmostEqual(m1_v1_100["op_wallet_usd"], 120.0, places=4)
                self.assertAlmostEqual(m1_v1_100["upnl_usd"], 10.0, places=4)
                self.assertAlmostEqual(m1_v1_100["vault_locked_usd"], 20.0, places=4)
                self.assertAlmostEqual(m1_v1_100["e_total_mtm_usd"], 150.0, places=4)
                self.assertEqual(m1_v1_100["cycle_state"], "WATCHING")
                self.assertAlmostEqual(m1_v1_100["cycle_op_gain_usd"], 4.5, places=4)
                self.assertAlmostEqual(m1_v1_100["liq_debt_usd"], 0.5, places=4)
                self.assertAlmostEqual(m1_v1_100["debt_paid_usd"], 0.25, places=4)
                self.assertEqual(m1_v1_100["babies_spared"], 3)
                self.assertAlmostEqual(m1_v1_100["theta_pct"], 12.50, places=2)
                self.assertAlmostEqual(m1_v1_100["ratio_pct"], 8.88, places=2)
                self.assertAlmostEqual(m1_v1_100["limbo_hours"], 0.75, places=2)

                m1_ref_100 = by_key[("M1Ref", "Tier100")]
                self.assertEqual(m1_ref_100["b_mid_e8"], (m1_ref_100["w_op_e8"] * 175) // 10_000)
                self.assertEqual(m1_ref_100["b_max_e8"], (m1_ref_100["w_op_e8"] * 350) // 10_000)

                # 3. /api/audit (JSON + text)
                code, _ct, body = _http_get(base_url, "/api/audit")
                self.assertEqual(code, 200)
                aud = json.loads(body)
                self.assertEqual(aud["classification"], "DIAGNOSTIC_ABLATION_ONLY")
                self.assertEqual(aud["m_cum"], 329)
                self.assertAlmostEqual(aud["t_crit"], 4.1705, places=4)
                self.assertEqual(aud["active_arms"], expected_order)
                self.assertEqual(len(aud["differentials"]), 48)
                self.assertEqual(len(aud["vaults_health"]), 11)
                self.assertEqual(aud["mid_e8_coverage"]["source"], "market_1m.jsonl")
                self.assertEqual(
                    set(aud["server_health"]["services"].keys()),
                    {"vortex-alfa4-168h.service", "vortex-alfa4-web.service", "vortex-alfa4-tg.service"},
                )

                code, _ct, body = _http_get(base_url, "/api/audit?format=text")
                self.assertEqual(code, 200)
                aud_txt = body.decode("utf-8")
                self.assertIn("=== VORTEX-ALFA-4.2 FORENSIC AUDIT (DIAGNOSTIC_ABLATION_ONLY) ===", aud_txt)
                self.assertIn("M_cum=329 | t_crit=4.1705", aud_txt)
                self.assertIn("vortex-alfa4-tg.service", aud_txt)
                self.assertIn("MATRIZ 44 PORTAFOLIOS (11 BRAZOS x 4 TIERS)", aud_txt)
                self.assertIn("VolCap=", aud_txt)
                self.assertIn("StormShield=", aud_txt)
                for arm, *_ in V4_ARMS:
                    self.assertIn(arm, aud_txt)
                sec1 = aud_txt.split("=== [1/4]")[1].split("=== [2/4]")[0]
                sec2 = aud_txt.split("=== [2/4]")[1].split("=== [3/4]")[0]
                sec3 = aud_txt.split("=== [3/4]")[1].split("=== [4/4]")[0]
                pos1 = [sec1.index(a) for a in expected_order]
                self.assertEqual(pos1, sorted(pos1))
                pos2 = [sec2.index(f"{sh:5s} Tier100") for _, _, sh, *_ in V4_ARMS]
                self.assertEqual(pos2, sorted(pos2))
                pos3 = [sec3.index(f"Tier100    | {lbl:24s}") for lbl, _, _ in CAUSAL_DIFF_PAIRS]
                self.assertEqual(pos3, sorted(pos3))

                # 4. /api/vault/<arm>/{trades,events,fifo} & native OHLC /api/klines & /api/trades
                code, _ct, body = _http_get(base_url, "/api/vault/M1FortressV3/trades?tier=Tier100")
                self.assertEqual(code, 200)
                tr_res = json.loads(body)
                self.assertEqual(tr_res["arm"], "M1FortressV3")
                self.assertEqual(tr_res["tier"], "Tier100")
                self.assertEqual(tr_res["total_matched"], 1)
                self.assertAlmostEqual(tr_res["items"][0]["markout_15s_bps"], 2.2, places=2)

                code, _ct, body = _http_get(base_url, "/api/vault/M1FortressV3/events?tier=Tier100&event_type=cycle_flush")
                self.assertEqual(code, 200)
                ev_res = json.loads(body)
                self.assertEqual(ev_res["arm"], "M1FortressV3")
                self.assertEqual(ev_res["total_matched"], 1)
                self.assertEqual(ev_res["items"][0]["event_type"], "cycle_flush")
                self.assertEqual(ev_res["items"][0]["variant"], "V1")

                # Discarded queue_abort / slot_veto_signal / flight_blackbox_60s / shield_veto_signal keep counts while returning empty items
                for d_et in ("queue_abort", "slot_veto_signal", "flight_blackbox_60s", "shield_veto_signal"):
                    code, _ct, body = _http_get(base_url, f"/api/vault/M1FortressV3/events?tier=Tier100&event_type={d_et}")
                    self.assertEqual(code, 200)
                    d_res = json.loads(body)
                    self.assertEqual(d_res["total_matched"], 1)
                    self.assertEqual(d_res["items"], [])

                code, _ct, body = _http_get(base_url, "/api/vault/M4FortressV3/fifo")
                self.assertEqual(code, 200)
                fifo_res = json.loads(body)
                self.assertEqual(fifo_res["arm"], "M4FortressV3")
                self.assertEqual([t["tier"] for t in fifo_res["tiers"]], ["Tier100", "Tier200", "Tier1000", "Tier2000"])

                # 1m klines from market_1m.jsonl MUST preserve distinct OHLC wicks (h > c > l)
                code, _ct, body = _http_get(base_url, "/api/klines?symbol=SOLUSDT&interval=1m&arm=M1FortressV3&tier=Tier100")
                self.assertEqual(code, 200)
                kl = json.loads(body)
                self.assertEqual(kl["source"], "vault_offline_fallback")
                self.assertEqual(len(kl["candles"]), 4)
                c0 = kl["candles"][0]
                self.assertAlmostEqual(c0["o"], 100.0, places=4)
                self.assertAlmostEqual(c0["h"], 100.02, places=4)
                self.assertAlmostEqual(c0["l"], 99.985, places=4)
                self.assertAlmostEqual(c0["c"], 100.005, places=4)
                self.assertIsNotNone(kl["overlays"]["open_position"])
                self.assertAlmostEqual(kl["overlays"]["entry_px"], 100.0, places=4)

                code, _ct, body = _http_get(base_url, "/api/trades?arm=M4CycleV1&tier=Tier200")
                self.assertEqual(code, 200)
                g_tr = json.loads(body)
                self.assertEqual(g_tr["arm"], "M4CycleV1")
                self.assertEqual(g_tr["tier"], "Tier200")
                self.assertEqual(g_tr["total_matched"], 1)

                # 5. Strict HTTP 400 on ALL/Todos and purged V4.0 arm/tier tokens
                purged_arm1 = "M1Cycle" + "V3"
                purged_arm2 = "M4Cycle" + "V3"
                purged_tier1 = "Micro" + "64"
                purged_tier2 = "Tier" + "500"
                purged_tier3 = "Control" + "2000"
                bad_urls = (
                    "/api/vault/ALL/trades?tier=Tier100",
                    "/api/vault/Todos/trades?tier=Tier100",
                    "/api/vault/M1CycleV1/trades?tier=ALL",
                    "/api/vault/M1CycleV1/trades?tier=Todos",
                    "/api/vault/M1CycleV1/trades?tier=Tier100&symbol=ALL",
                    "/api/vault/M1CycleV1/trades?tier=Tier100&reason=Todos",
                    "/api/vault/M1CycleV1/events?tier=ALL",
                    "/api/vault/M1CycleV1/events?tier=Tier100&event_type=Todos",
                    "/api/vault/Todos/fifo",
                    "/api/klines?symbol=ALL&interval=5m&arm=M1CycleV1&tier=Tier100",
                    "/api/klines?symbol=SOLUSDT&interval=ALL&arm=M1CycleV1&tier=Tier100",
                    "/api/klines?symbol=SOLUSDT&interval=5m&arm=ALL&tier=Tier100",
                    "/api/klines?symbol=SOLUSDT&interval=5m&arm=M1CycleV1&tier=Todos",
                    "/api/trades?arm=ALL&tier=Tier100",
                    "/api/trades?arm=M1CycleV1&tier=Todos",
                    f"/api/vault/{purged_arm1}/trades?tier=Tier100",
                    f"/api/vault/{purged_arm2}/fifo",
                    f"/api/vault/M1CycleV1/trades?tier={purged_tier1}",
                    f"/api/vault/M1CycleV1/events?tier={purged_tier2}",
                    f"/api/trades?arm=M3Ref&tier={purged_tier3}",
                )
                for bad in bad_urls:
                    b_code, _ct, _b = _http_get(base_url, bad)
                    self.assertEqual(b_code, 400, msg=f"expected HTTP 400 for {bad}, got {b_code}")

                # 6. HTML audit on /, /matrix, and /legacy
                legacy_tg_unit = "vortex-ablation-" + "tg"
                for route in ("/", "/matrix", "/legacy"):
                    h_code, h_ct, h_bytes = _http_get(base_url, route)
                    self.assertEqual(h_code, 200)
                    self.assertIn("text/html", h_ct)
                    html = h_bytes.decode("utf-8")

                    ext_tags = re.findall(r'<(?:script|link)\b[^>]*(?:src|href)\s*=\s*["\']https?://', html, re.I)
                    self.assertEqual(ext_tags, [], msg=f"external CDN tags found in {route}: {ext_tags}")
                    self.assertNotIn("1.25%", html)
                    self.assertNotIn("2.50%", html)
                    self.assertNotIn(legacy_tg_unit, html)
                    for hc_pat in (r"9\s*[x×]\s*4", r"9&times;4", r"\b9\s+(?:arms|brazos)\b", r"\b36\s+(?:portfolios|portafolios)\b"):
                        self.assertIsNone(re.search(hc_pat, html, re.I), msg=f"hardcode {hc_pat} in {route}")
                    for rx in _LEGACY_V40_REGEXES:
                        self.assertIsNone(rx.search(html), msg=f"purged V4.0 token {rx.pattern} found in {route}")
                    for req_tok in (
                        'id="timeMilestone"',
                        'id="timeBarTxt"',
                        'id="timeBarTrack"',
                        'id="timeBarFill"',
                        'role="progressbar"',
                        "AVANCE PILOTO 168H",
                        "VORTEX-ALFA-4.2 | M_cum=329 | t_crit=4.1705",
                        "V1/V3 Fortress",
                        "upnlVsNetInfo",
                        "14.29%",
                        "21.43%",
                        "29.17%",
                        "33.33%",
                        "42.86%",
                        "100%",
                        ">24h<",
                        ">36h<",
                        ">49h<",
                        ">56h<",
                        ">72h<",
                        ">168h<",
                    ):
                        self.assertIn(req_tok, html, msg=f"missing {req_tok} in {route}")
                    self.assertGreater(
                        html.index('id="timeBarTrack"'),
                        html.index("</header>"),
                        msg=f"168h bar must appear below </header> in {route}",
                    )
                    # M1 -> M3 -> M4 order in ARMS_ORDER across all pages
                    m1_pos = html.index('"M1Ref"')
                    m1f_pos = html.index('"M1FortressV3"')
                    m3_pos = html.index('"M3Ref"')
                    m4_pos = html.index('"M4Ref"')
                    m4f_pos = html.index('"M4FortressV3"')
                    self.assertLess(m1_pos, m1f_pos)
                    self.assertLess(m1f_pos, m3_pos)
                    self.assertLess(m3_pos, m4_pos)
                    self.assertLess(m4_pos, m4f_pos)

                for route in ("/", "/legacy"):
                    _, _, h_bytes = _http_get(base_url, route)
                    html = h_bytes.decode("utf-8")
                    for arm, *_ in V4_ARMS:
                        self.assertIn(f'<option value="{arm}"', html, msg=f"missing {arm} option in {route}")
                    for tier in V4_DEFAULT_TIERS:
                        self.assertIn(f'<option value="{tier}"', html, msg=f"missing {tier} option in {route}")
                    for bad_opt in ('value="ALL"', 'value="Todos"', 'value="todas"', 'value="*"'):
                        self.assertNotIn(bad_opt, html, msg=f"forbidden aggregate option {bad_opt} in {route}")
                    self.assertIn("Matriz de Mando ↗", html, msg=f"missing matrix button in {route}")
                    self.assertIn("openMatrixWindow()", html)
                    self.assertIn('Posiciones Abiertas (<span id="openCnt">0/10</span>)', html, msg=f"missing 0/10 slot cap in {route}")
                    self.assertIn("MAX_TOTAL_SLOTS = 10", html, msg=f"missing MAX_TOTAL_SLOTS in {route}")
                    self.assertIn(">% Cap</th>", html, msg=f"missing % Cap column in {route}")
                    # Verify M1 -> M3 -> M4 order in <select> options
                    self.assertLess(html.index('<option value="M1FortressV3"'), html.index('<option value="M3Ref"'))
                    self.assertLess(html.index('<option value="M3CycleV2"'), html.index('<option value="M4Ref"'))

                code_dash, _ct, dash_bytes = _http_get(base_url, "/")
                self.assertEqual(code_dash, 200)
                dash_html = dash_bytes.decode("utf-8")
                for canvas_id in ("ohlcCanvas", "fifoCanvas", "goalCanvas"):
                    self.assertIn(f'id="{canvas_id}"', dash_html)
                self.assertIn("1.75%", dash_html)
                self.assertIn("3.50%", dash_html)
                self.assertIn("URLSearchParams", dash_html)
                self.assertNotIn('id="hmBody"', dash_html, msg="old inline matrix table must be moved out of Tab 1 to /matrix")

                # /matrix fullscreen audit
                m_code, _ct, m_bytes = _http_get(base_url, "/matrix")
                self.assertEqual(m_code, 200)
                mx_html = m_bytes.decode("utf-8")
                for tok in (
                    "width: 100vw", "min-height: 100vh", "requestFullscreen", "exitFullscreen",
                    "Pantalla Completa (F11)", "DRIFT_E8", 'id="mxClock"', 'id="mxDim"',
                    "upnl_pct_cap", "A2.4", "storm_shield_vetoes", "V3 Fortress", "V1+", "V2+",
                    "openDetail(", "display: inline-flex; align-items: baseline; gap: 5px;",
                    "mx-hd-l", "mx-hd-r", "mx-wal-top", "font-size: 14px",
                    "justify-content: space-between; align-items: baseline;", ">OpW<", ">Vault<",
                    "font-variant-numeric: tabular-nums", "#070c17", "#0f172a", "#34d399", "#fbbf24", "#f87171", "#38bdf8",
                ):
                    self.assertIn(tok, mx_html, msg=f"missing {tok} in /matrix")
                for bad_mw in ("max-width: 18", "max-width: 14", "max-width: 12", "max-width: 960px"):
                    self.assertNotIn(bad_mw, mx_html)
                self.assertNotRegex(mx_html, r"max-width:\s*\d+px")
            finally:
                srv.shutdown()
                srv.server_close()

    def test_v41_9_vault_retrocompat_without_market_1m(self) -> None:
        """Verify automatic V4.1 fallback when market_1m.jsonl does not exist and regime_1m.jsonl has symbols[]."""
        base_ns = 1_770_000_000_000_000_000
        v41_arms = [row for row in V4_ARMS if row[0] not in FORTRESS_ARMS]
        self.assertEqual(len(v41_arms), 9)
        with tempfile.TemporaryDirectory(prefix="va41_retro_") as tmp:
            vdir = Path(tmp) / "vault_v41"
            snapshots = []
            for arm, vd, *_ in v41_arms:
                ap = vdir / vd
                ap.mkdir(parents=True, exist_ok=True)
                tier_regs = []
                for tier in V4_DEFAULT_TIERS:
                    w0_e8 = _tier_w0_usd(tier) * E8
                    snapshots.append({
                        "arm": arm, "tier": tier, "wallet_e8": w0_e8, "equity_mtm_e8": w0_e8,
                        "unrealized_pnl_e8": 0, "realized_net_e8": 0, "max_abs_drift_e8": 0,
                    })
                    tier_regs.append({"tier": tier, "wallet_e8": w0_e8, "upnl_e8": 0, "vault_locked_e8": 0})
                (ap / "regime_1m.jsonl").write_text(
                    json.dumps({
                        "pulse_seq": 1, "ts_ns": base_ns + 60_000_000_000, "arm": arm, "btc_u_bps": 0.2,
                        "tiers": tier_regs,
                        "symbols": [{"symbol": "SOLUSDT", "mid_e8": 100 * E8}, {"symbol": "DOGEUSDT", "mid_e8": 20_000_000}],
                    }) + "\n",
                    encoding="utf-8",
                )
            (vdir / "latest_state.json").write_text(
                json.dumps({"run_id": "v41_retro", "pulse_seq": 1, "ts_ns": base_ns + 60_000_000_000, "events_processed": 100, "global_max_abs_drift_e8": 0, "snapshots": snapshots}),
                encoding="utf-8",
            )

            store = web.VaultObservatoryStore(vault_dir=vdir)
            kcache = web.KlinesCache(vault_dir=vdir, store=store, offline=True)
            srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_observatory_handler(store, kcache))
            base_url = f"http://127.0.0.1:{srv.server_address[1]}"
            th = threading.Thread(target=srv.serve_forever, daemon=True)
            th.start()
            try:
                st = json.loads(_http_get(base_url, "/api/status")[2])
                self.assertEqual(len(st["portfolios"]), 36)
                self.assertEqual(len(st["heatmap"]), 9)
                self.assertEqual(len(st["differentials"]), 32)
                self.assertEqual(len(st["vaults_health"]), 9)
                self.assertEqual(st["active_arms"], [a for a, *_ in v41_arms])
                self.assertEqual(st["mid_e8_coverage"]["source"], "regime_1m.jsonl")
                self.assertEqual(st["mid_e8_coverage"]["coverage_pct"], 100.0)
                kl = json.loads(_http_get(base_url, "/api/klines?symbol=SOLUSDT&interval=1m&arm=M1Ref&tier=Tier100")[2])
                self.assertEqual(len(kl["candles"]), 1)
                self.assertAlmostEqual(kl["candles"][0]["c"], 100.0, places=4)
            finally:
                srv.shutdown()
                srv.server_close()

    def test_ram_bounds_streaming_and_status_cache_ttl(self) -> None:
        syms_24 = list(feeder.resolve_symbols("v4"))
        self.assertEqual(len(syms_24), 24)
        base_ns = 1_770_000_000_000_000_000

        with tempfile.TemporaryDirectory(prefix="va42_ram_bounds_") as tmp:
            vdir = Path(tmp) / "vault_ram"
            for _, vd, *_ in V4_ARMS:
                (vdir / vd).mkdir(parents=True, exist_ok=True)
            ap = vdir / "M1_CycleV1"

            # 1. Generate heavy synthetic load: 5,000 trades, 25,000 queue_abort, 5,000 post_close_update,
            #    2,500 markout_update, 1,500 cycle_flush, and 2,500 regime_1m pulses x 24 symbols with mid_e8.
            with (ap / "trades.jsonl").open("w", encoding="utf-8", newline="\n") as fh:
                for i in range(1, 5001):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    sym = syms_24[i % 24]
                    ts = base_ns + i * 1_000_000_000
                    fh.write(
                        json.dumps(
                            {
                                "trade_id": i,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "symbol": sym,
                                "side": "Long" if i % 2 == 0 else "Short",
                                "qty_e8": 100_000_000,
                                "entry_px_e8": 100 * E8,
                                "exit_px_e8": 100_100_000_00,
                                "first_fill_ts_ns": ts - 10_000_000_000,
                                "close_ts_ns": ts,
                                "hold_ns": 10_000_000_000,
                                "fill_ratio": 0.9,
                                "gross_e8": 10_000_000,
                                "fee_in_e8": -100_000,
                                "fee_out_e8": -100_000,
                                "funding_e8": 0,
                                "net_e8": 10_200_000,
                                "net_bps": 10.2,
                                "exit_reason": "TakeProfitSv",
                                "wallet_after_e8": _tier_w0_usd(tier) * E8 + 10_200_000,
                                "drift_e8": 0,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )

            with (ap / "events.jsonl").open("w", encoding="utf-8", newline="\n") as fh:
                for i in range(25_000):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "queue_abort",
                                "ts_ns": base_ns + i * 1_000_000,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "symbol": syms_24[i % 24],
                                "reason": "PriceDrift",
                                "cancelled_orders": 1,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                for i in range(5_000):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "post_close_update",
                                "ts_ns": base_ns + i * 10_000_000,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "trade_id": (i % 5000) + 1,
                                "symbol": syms_24[i % 24],
                                "side": "Long",
                                "post_mfe_bps": 9.0,
                                "post_mae_bps": -1.5,
                                "hit_maker_p8": "up",
                                "completed": True,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                for i in range(10_000):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "slot_veto_signal",
                                "ts_ns": base_ns + i * 5_000_000,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "symbol": syms_24[i % 24],
                                "side": "Long",
                                "veto_kind": "slot_cap",
                                "open_slots": 6,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                for i in range(1, 2_501):
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "markout_update",
                                "ts_ns": base_ns + i * 20_000_000,
                                "arm": "M1CycleV1",
                                "tier": "Tier100",
                                "trade_id": i,
                                "symbol": syms_24[i % 24],
                                "markout_1s_bps": 0.5,
                                "markout_5s_bps": 1.0,
                                "markout_15s_bps": 1.5,
                                "markout_60s_bps": 2.0,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                for i in range(1, 1_501):
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "cycle_flush",
                                "ts_ns": base_ns + i * 1_000_000_000,
                                "arm": "M1CycleV1",
                                "tier": "Tier100",
                                "variant": "V1",
                                "cycle_num": i,
                                "cycle_op_gain_e8": 500_000_000,
                                "actual_red_cost_e8": 50_000_000,
                                "net_post_e8": 450_000_000,
                                "vault_transfer_e8": 225_000_000,
                                "capital_retained_e8": 225_000_000,
                                "op_wallet_after_e8": 10_225_000_000,
                                "vault_locked_after_e8": 225_000_000,
                                "reds_closed": 1,
                                "babies_spared": 1,
                                "taker_fills": 0,
                                "theta_pct": 15.0,
                                "ratio_pct": 10.0,
                                "drift_e8": 0,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                bb_samples = [
                    {
                        "sec_epoch": 1_770_000_000 + s_idx,
                        "mid_e8": 100 * E8 + s_idx * 100_000,
                        "mark_e8": 100_050_000_00 + s_idx * 100_000,
                        "bid_l1_e8": 500 * E8,
                        "ask_l1_e8": 480 * E8,
                        "buy_vol_1s_e8": 20 * E8,
                        "sell_vol_1s_e8": 15 * E8,
                        "spread_bps": 1.2,
                        "sigma_60s_bps": 12.0,
                        "hawkes_rho": 0.42,
                    }
                    for s_idx in range(60)
                ]
                for i in range(500):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "flight_blackbox_60s",
                                "ts_ns": base_ns + i * 25_000_000,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "symbol": syms_24[i % 24],
                                "side": "Long",
                                "trigger": "near_liq_10pct",
                                "entry_px_e8": 100 * E8,
                                "mark_px_e8": 90_555_000_00,
                                "mae_bps": 944.5,
                                "dist_liq_pct": 10.0,
                                "samples": bb_samples,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )
                for i in range(5_000):
                    tier = V4_DEFAULT_TIERS[i % 4]
                    fh.write(
                        json.dumps(
                            {
                                "event_type": "shield_veto_signal",
                                "ts_ns": base_ns + i * 5_000_000,
                                "arm": "M1CycleV1",
                                "tier": tier,
                                "symbol": syms_24[i % 24],
                                "side": "Long",
                                "layer": "storm_shield" if i % 2 == 0 else "vol_cap",
                                "mid_e8": 100 * E8,
                                "mark_e8": 100_050_000_00,
                                "sigma_60s_bps": 85.0,
                                "med_4h_bps": 75.0,
                                "med_2h_bps": 45.0,
                                "spread_bps": 1.2,
                                "min_bid_l1_e8": 500 * E8,
                                "min_ask_l1_e8": 480 * E8,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )

            with (ap / "regime_1m.jsonl").open("w", encoding="utf-8", newline="\n") as fh:
                for p in range(1, 2_501):
                    ts_ns = base_ns + p * 60_000_000_000
                    fh.write(
                        json.dumps(
                            {
                                "pulse_seq": p,
                                "ts_ns": ts_ns,
                                "arm": "M1CycleV1",
                                "btc_u_bps": 0.5,
                                "tiers": [
                                    {
                                        "tier": "Tier100",
                                        "wallet_e8": 10_000_000_000 + p * 100_000,
                                        "upnl_e8": 0,
                                        "vault_locked_e8": 50_000_000,
                                    }
                                ],
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )

            with (vdir / "market_1m.jsonl").open("w", encoding="utf-8", newline="\n") as fh:
                sym_payload = [
                    {
                        "symbol": s,
                        "mid_e8": (100 + idx) * E8,
                        "open_mid_e8": (100 + idx) * E8,
                        "high_mid_e8": (100 + idx) * E8 + 500_000,
                        "low_mid_e8": (100 + idx) * E8 - 500_000,
                        "close_mid_e8": (100 + idx) * E8,
                        "close_mark_e8": (100 + idx) * E8 + 5_000_000,
                        "close_index_e8": (100 + idx) * E8 + 1_000_000,
                        "max_abs_basis_1m_bps": 5.0,
                        "funding_rate_e8": 10_000,
                        "min_bid_l1_e8": 500 * E8,
                        "min_ask_l1_e8": 480 * E8,
                        "buy_vol_1m_e8": 1_200 * E8,
                        "sell_vol_1m_e8": 900 * E8,
                        "max_hawkes_rho_1m": 0.42,
                        "ticks_1m": 5,
                    }
                    for idx, s in enumerate(syms_24)
                ]
                for p in range(1, 2_501):
                    ts_ns = base_ns + p * 60_000_000_000
                    fh.write(
                        json.dumps(
                            {
                                "pulse_seq": p,
                                "ts_ns": ts_ns,
                                "btc_u_bps": 0.5,
                                "symbols": sym_payload,
                            },
                            separators=(",", ":"),
                        )
                        + "\n"
                    )

            snaps = [
                {
                    "arm": arm,
                    "tier": tier,
                    "wallet_e8": _tier_w0_usd(tier) * E8,
                    "equity_mtm_e8": _tier_w0_usd(tier) * E8,
                    "unrealized_pnl_e8": 0,
                    "realized_net_e8": 0,
                    "max_abs_drift_e8": 0,
                }
                for arm, *_ in V4_ARMS
                for tier in V4_DEFAULT_TIERS
            ]
            (vdir / "latest_state.json").write_text(
                json.dumps(
                    {
                        "run_id": "v42_ram",
                        "pulse_seq": 2500,
                        "ts_ns": base_ns + 2500 * 60_000_000_000,
                        "events_processed": 44_000,
                        "global_max_abs_drift_e8": 0,
                        "snapshots": snaps,
                    }
                ),
                encoding="utf-8",
            )

            # 2. Measure RAM under tracemalloc during massive streaming ingestion (11x4=44)
            tracemalloc.start()
            try:
                store = web.VaultObservatoryStore(vault_dir=vdir)
                payload = store.get_audit_payload(force_health=True)
                cur_bytes, peak_bytes = tracemalloc.get_traced_memory()
            finally:
                tracemalloc.stop()

            cur_mib = cur_bytes / (1024.0 * 1024.0)
            peak_mib = peak_bytes / (1024.0 * 1024.0)
            print(f"[RAM_BOUNDS] cur_mib={cur_mib:.3f} MiB peak_mib={peak_mib:.3f} MiB")
            self.assertLess(cur_mib, 25.0, msg=f"tracemalloc current heap too high: {cur_mib:.3f} MiB")
            self.assertLess(peak_mib, 25.0, msg=f"tracemalloc peak heap too high: {peak_mib:.3f} MiB")

            c = store._arms["M1CycleV1"]
            self.assertEqual(c.trades_total, 5_000)
            self.assertLessEqual(len(c.trades), 2_000)
            self.assertEqual(len(c.trades), 2_000)
            self.assertLessEqual(len(c.events), 1_000)
            self.assertEqual(len(c.events), 1_000)
            self.assertLessEqual(len(c.regime_history), 1_500)
            self.assertEqual(len(c.regime_history), 1_500)
            self.assertLessEqual(len(c.tier100_series), 600)
            m1_goal = next(a for a in payload["goal_100_to_150"]["arms"] if a["arm"] == "M1CycleV1")
            self.assertLessEqual(len(m1_goal["mtm_series"]), 300)
            self.assertLessEqual(len(c.markouts_by_tid), 2_000)
            self.assertEqual(len(c.markouts_by_tid), 2_000)
            self.assertEqual(
                [
                    e
                    for e in c.events
                    if e.event_type
                    in (
                        "queue_abort",
                        "post_close_update",
                        "markout_update",
                        "slot_veto_signal",
                        "flight_blackbox_60s",
                        "shield_veto_signal",
                    )
                ],
                [],
            )
            self.assertEqual(sum(cnt for (_, et), cnt in c.event_counts.items() if et == "queue_abort"), 25_000)
            self.assertEqual(sum(cnt for (_, et), cnt in c.event_counts.items() if et == "post_close_update"), 5_000)
            self.assertEqual(sum(cnt for (_, et), cnt in c.event_counts.items() if et == "slot_veto_signal"), 10_000)
            self.assertEqual(sum(cnt for (_, et), cnt in c.event_counts.items() if et == "flight_blackbox_60s"), 500)
            self.assertEqual(sum(cnt for (_, et), cnt in c.event_counts.items() if et == "shield_veto_signal"), 5_000)
            self.assertEqual(payload["post_close_summary"]["total"], 5_000)
            self.assertEqual(payload["mid_e8_coverage"]["source"], "market_1m.jsonl")
            self.assertEqual(payload["mid_e8_coverage"]["present"], 60_000)
            self.assertEqual(payload["mid_e8_coverage"]["total"], 60_000)

            # Verify KlinesCache 1 MiB tail reader on market_1m.jsonl & 128 LRU cap
            mkt_size = (vdir / "market_1m.jsonl").stat().st_size
            self.assertGreater(mkt_size, 1024 * 1024)
            tail_rows = list(_iter_jsonl_tail(vdir / "market_1m.jsonl"))
            self.assertGreater(len(tail_rows), 0)
            self.assertLess(len(tail_rows), 2_500)

            kcache = web.KlinesCache(vault_dir=vdir, store=store, offline=True, max_entries=128)
            for idx_k in range(150):
                sym = syms_24[idx_k % 24]
                iv = ("1m", "5m", "15m", "1h")[(idx_k // 24) % 4]
                tier = V4_DEFAULT_TIERS[(idx_k // 96) % 4]
                kcache.get_klines(sym, iv, "M1CycleV1", tier, limit=30)
            self.assertLessEqual(len(kcache._cache), 128)

            # 3. Verify /api/status 2.0s TTL cache + immediate invalidation on summary_all.json appearance
            spy_calls = {"n": 0}
            orig_get_audit = store.get_audit_payload

            def _wrapped_get_audit(force_health: bool = False):
                spy_calls["n"] += 1
                return orig_get_audit(force_health=force_health)

            store.get_audit_payload = _wrapped_get_audit  # type: ignore[method-assign]
            srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_observatory_handler(store, kcache, status_cache_ttl_s=2.0))
            base_url = f"http://127.0.0.1:{srv.server_address[1]}"
            th = threading.Thread(target=srv.serve_forever, daemon=True)
            th.start()
            try:
                t0 = time.monotonic()
                c1, _, b1 = _http_get(base_url, "/api/status")
                c2, _, b2 = _http_get(base_url, "/api/status")
                dt = time.monotonic() - t0
                self.assertEqual(c1, 200)
                self.assertEqual(c2, 200)
                self.assertLess(dt, 0.5)
                self.assertEqual(b1, b2)
                self.assertEqual(spy_calls["n"], 1, msg="expected /api/status TTL cache hit on second call")

                # Write summary_all.json immediately -> stat invalidation must bypass 2.0s TTL
                (vdir / "summary_all.json").write_text(
                    json.dumps(
                        {
                            "run_id": "v42_ram",
                            "global_max_abs_drift_e8": 0,
                            "arm_vaults": [],
                            "summary": {
                                "classification": "DIAGNOSTIC_ABLATION_ONLY",
                                "m_cum_ref": 329,
                                "events_total": 44_000,
                                "global_max_abs_drift_e8": 0,
                                "portfolios": snaps,
                            },
                        }
                    ),
                    encoding="utf-8",
                )
                c3, _, b3 = _http_get(base_url, "/api/status")
                self.assertEqual(c3, 200)
                self.assertEqual(spy_calls["n"], 2, msg="expected immediate cache invalidation when summary_all.json appeared")
                fin_st = json.loads(b3)
                self.assertEqual(fin_st["status"], "FINAL_SUMMARY")
                self.assertEqual(len(fin_st["portfolios"]), 44)
            finally:
                srv.shutdown()
                srv.server_close()

    def test_release_binary_24_sym_e2e_feeds_live_observatory_and_pilot_store(self) -> None:
        bin_path = _release_binary()
        tape_events = _make_24_symbol_tape()

        with tempfile.TemporaryDirectory(prefix="va4_e2e_obs_") as tmp:
            tdir = Path(tmp)
            tape_p = tdir / "tape24.ndjson"
            vault_dir = tdir / "vault_v4"
            sum_p = tdir / "summary.json"
            out_p = tdir / "events.jsonl"
            tape_p.write_text(
                "\n".join(json.dumps(ev, separators=(",", ":"), ensure_ascii=True) for ev in tape_events) + "\n",
                encoding="utf-8",
            )

            proc = subprocess.run(
                [
                    str(bin_path),
                    "paper-live-ablation",
                    "--input",
                    str(tape_p),
                    "--rtt-ms",
                    "0.0",
                    "--pulse-secs",
                    "30",
                    "--tiers",
                    "100,200,1000,2000",
                    "--vault-dir",
                    str(vault_dir),
                    "--out-jsonl",
                    str(out_p),
                    "--summary-json",
                    str(sum_p),
                    "--no-post-close-telemetry",
                ],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                timeout=120,
                check=False,
            )
            self.assertEqual(proc.returncode, 0, msg=f"stderr={proc.stderr}")

            store = web.VaultObservatoryStore(vault_dir=vault_dir)
            kcache = web.KlinesCache(vault_dir=vault_dir, store=store, offline=True)
            srv = ThreadingHTTPServer(("127.0.0.1", 0), web.make_observatory_handler(store, kcache))
            base_url = f"http://127.0.0.1:{srv.server_address[1]}"
            th = threading.Thread(target=srv.serve_forever, daemon=True)
            th.start()
            try:
                c_mx, _, _ = _http_get(base_url, "/matrix")
                self.assertEqual(c_mx, 200)

                code, _ct, body = _http_get(base_url, "/api/status")
                self.assertEqual(code, 200)
                st = json.loads(body)
                self.assertEqual(st["status"], "FINAL_SUMMARY")
                self.assertEqual(st["m_cum"], M_CUM_V4)
                self.assertEqual(st["m_cum"], 329)
                self.assertAlmostEqual(st["t_crit"], T_CRIT_V4, places=4)
                self.assertEqual(st["global_max_abs_drift_e8"], 0)
                self.assertEqual(len(st["portfolios"]), 44)
                self.assertEqual(len(st["differentials"]), 48)
                self.assertEqual(len(st["vaults_health"]), 11)
                self.assertGreater(st["feeder_health"]["events_count"], 0)
                self.assertEqual(st["post_close_summary"]["total"], 0)
                self.assertEqual(st["mid_e8_coverage"]["source"], "market_1m.jsonl")
                self.assertEqual(st["mid_e8_coverage"]["coverage_pct"], 100.0)

                code, _ct, body = _http_get(base_url, "/api/audit?format=text")
                self.assertEqual(code, 200)
                self.assertIn("VORTEX-ALFA-4.2 FORENSIC AUDIT", body.decode("utf-8"))

                code, _ct, body = _http_get(base_url, "/api/vault/M1FortressV3/trades?tier=Tier100")
                self.assertEqual(code, 200)
                self.assertGreaterEqual(json.loads(body)["total_matched"], 1)

                code, _ct, body = _http_get(base_url, "/api/vault/M4FortressV3/fifo")
                self.assertEqual(code, 200)
                self.assertEqual(len(json.loads(body)["tiers"]), 4)
            finally:
                srv.shutdown()
                srv.server_close()

            pilot = web.PilotStateStore(sum_p, out_p, None)
            p_snap = pilot.snapshot(force_health=True)
            self.assertEqual(p_snap["status"], "FINAL_SUMMARY")
            self.assertEqual(p_snap["m_cum_ref"], 329)
            self.assertEqual(p_snap["global_max_abs_drift_e8"], 0)
            self.assertEqual(len(p_snap["portfolios"]), 12)
            self.assertEqual(len(p_snap["differentials"]), 8)

    def test_live_feeder_ticker_mark_and_index_price_carryover(self) -> None:
        class _CaptureOut:
            def __init__(self) -> None:
                self.events: list[dict] = []

            def emit(self, obj: dict, flush: bool = True) -> bool:
                self.events.append(obj)
                return True

        out = _CaptureOut()
        health = feeder.FeederHealth()
        sym_set = frozenset(("SOLUSDT", "EDENUSDT"))
        tickers = {s: feeder.TickerState() for s in sym_set}
        t0 = 1_770_000_000_000_000_000

        # 1. Snapshot with markPrice + indexPrice
        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.SOLUSDT",
                "type": "snapshot",
                "ts": 1_770_000_000_000,
                "data": {
                    "symbol": "SOLUSDT",
                    "fundingRate": "0.0001",
                    "nextFundingTime": "1770003600000",
                    "markPrice": "100.50",
                    "indexPrice": "100.25",
                },
            },
            t0,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 1)
        self.assertEqual(out.events[0]["mark_price_e8"], 10_050_000_000)
        self.assertEqual(out.events[0]["index_price_e8"], 10_025_000_000)
        self.assertFalse(out.events[0]["is_settlement"])

        # 2. Partial delta without indexPrice preserves carryover on markPrice update
        t1 = t0 + feeder.FUNDING_THROTTLE_NS
        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.SOLUSDT",
                "type": "delta",
                "ts": 1_770_000_001_000,
                "data": {"symbol": "SOLUSDT", "markPrice": "100.60"},
            },
            t1,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 2)
        self.assertEqual(out.events[1]["mark_price_e8"], 10_060_000_000)
        self.assertEqual(out.events[1]["index_price_e8"], 10_025_000_000)

        # 3. indexPrice-only delta after throttle emits updated index_price_e8 with mark carryover
        t2 = t1 + feeder.FUNDING_THROTTLE_NS
        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.SOLUSDT",
                "type": "delta",
                "ts": 1_770_000_002_000,
                "data": {"symbol": "SOLUSDT", "indexPrice": "100.30"},
            },
            t2,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 3)
        self.assertEqual(out.events[2]["mark_price_e8"], 10_060_000_000)
        self.assertEqual(out.events[2]["index_price_e8"], 10_030_000_000)

        # 4. Rollover settlement emits both mark_price_e8 and carryover index_price_e8
        t3 = t2 + 500_000_000
        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.SOLUSDT",
                "type": "delta",
                "ts": 1_770_003_600_000,
                "data": {
                    "symbol": "SOLUSDT",
                    "fundingRate": "0.0002",
                    "nextFundingTime": "1770032400000",
                    "markPrice": "100.70",
                },
            },
            t3,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 4)
        self.assertTrue(out.events[3]["is_settlement"])
        self.assertEqual(out.events[3]["mark_price_e8"], 10_070_000_000)
        self.assertEqual(out.events[3]["index_price_e8"], 10_030_000_000)

        # 5. Symbol without indexPrice emits 0 on regular update and rollover settlement
        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.EDENUSDT",
                "type": "snapshot",
                "ts": 1_770_000_000_000,
                "data": {
                    "symbol": "EDENUSDT",
                    "fundingRate": "-0.0001",
                    "nextFundingTime": "1770003600000",
                    "markPrice": "1.25",
                },
            },
            t0,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 5)
        self.assertEqual(out.events[4]["symbol"], "EDENUSDT")
        self.assertEqual(out.events[4]["mark_price_e8"], 125_000_000)
        self.assertEqual(out.events[4]["index_price_e8"], 0)
        self.assertFalse(out.events[4]["is_settlement"])

        feeder.handle_bybit_ticker(
            {
                "topic": "tickers.EDENUSDT",
                "type": "delta",
                "ts": 1_770_003_600_000,
                "data": {
                    "symbol": "EDENUSDT",
                    "fundingRate": "0.0001",
                    "nextFundingTime": "1770032400000",
                    "markPrice": "1.26",
                },
            },
            t1,
            tickers,
            out,  # type: ignore[arg-type]
            health,
            symbol_set=sym_set,
        )
        self.assertEqual(len(out.events), 6)
        self.assertTrue(out.events[5]["is_settlement"])
        self.assertEqual(out.events[5]["mark_price_e8"], 126_000_000)
        self.assertEqual(out.events[5]["index_price_e8"], 0)
        self.assertEqual(health.bybit_funding, 6)


if __name__ == "__main__":
    unittest.main(verbosity=2)
