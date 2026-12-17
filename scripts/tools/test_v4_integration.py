#!/usr/bin/env python3
"""Offline E2E integration & contract verification suite for VORTEX-ALFA-4.2.

Verifies:
- 24-symbol live_feeder_bybit.py parity (--universe v13 / --universe v4 == union + BTCUSDT)
- 10-topic Bybit subscription chunking, 1000PEPEUSDT sub-cent E8 precision, reconnect rollover
- deploy/v4/ scripts & systemd hardening (bash -n, --dry-run --skip-build, :8794, /matrix, Tier100 tg,
  100,200,1000,2000, VORTEX_POST_CLOSE_TELEMETRY=0 -> --no-post-close-telemetry, 44 Portfolios / 11 Vaults)
- Zero hardcoded secrets, legacy -tg tokens, 9x4 hardcodes, or purged V4.0/legacy tokens
- Release binary E2E (target/release/vortex-alfa(.exe) --tiers 100,200,1000,2000 --vault-dir <tmp>)

Pure Python 3 stdlib (`unittest`). Zero network calls.
"""

from __future__ import annotations

import asyncio
import json
import os
from pathlib import Path
import re
import shlex
import shutil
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
import vortex_alfa4_telegram as tg  # noqa: E402
from web_observatory import CAUSAL_DIFF_PAIRS, M_CUM_V4, V4_ARMS  # noqa: E402

E8 = 100_000_000
BASE_T0_MS = 1_700_000_000_000


class CapturingStdout:
    """In-memory NDJSON collector replacing stdout in feeder unit tests."""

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


def _find_git_bash() -> str | None:
    if os.name == "nt":
        for cand in (
            r"C:\Program Files\Git\bin\bash.exe",
            r"C:\Program Files\Git\usr\bin\bash.exe",
            r"C:\Program Files (x86)\Git\bin\bash.exe",
        ):
            if Path(cand).is_file():
                return cand
        return None
    return shutil.which("bash")


def _release_binary() -> Path:
    names = ("vortex-alfa.exe", "vortex-alfa") if os.name == "nt" else ("vortex-alfa",)
    for name in names:
        p = REPO_ROOT / "target" / "release" / name
        if p.is_file():
            return p
    subprocess.run(
        ["cargo", "build", "--release", "--bin", "vortex-alfa"],
        cwd=str(REPO_ROOT),
        check=True,
    )
    for name in names:
        p = REPO_ROOT / "target" / "release" / name
        if p.is_file():
            return p
    raise FileNotFoundError("target/release/vortex-alfa binary missing after cargo build")


def _make_24_symbol_tape() -> list[dict]:
    """Build deterministic 24-symbol NDJSON stream opening & closing positions cleanly."""
    syms = list(feeder.resolve_symbols("v4"))
    events: list[dict] = []
    for idx, sym in enumerate(syms):
        if sym == "1000PEPEUSDT":
            tick, step, min_qty = 100, 100 * E8, 100 * E8
        elif sym == "DOGEUSDT":
            tick, step, min_qty = 10_000, E8, E8
        elif sym == "BTCUSDT":
            tick, step, min_qty = 10_000_000, 100_000, 100_000
        else:
            tick, step, min_qty = 100_000, 10_000_000, 10_000_000
        events.append(
            {
                "type": "Spec",
                "recv_ns": idx + 1,
                "exch_ns": idx + 1,
                "symbol": sym,
                "tick_size_e8": tick,
                "qty_step_e8": step,
                "min_order_qty_e8": min_qty,
                "min_notional_e8": 5 * E8,
                "funding_interval_mins": 480,
            }
        )

    events.extend(
        [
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
                "type": "BookL2",
                "recv_ns": 1_000_000_000,
                "exch_ns": 1_000_000_000,
                "symbol": "BTCUSDT",
                "bids": [[50_000 * E8, E8]],
                "asks": [[50_001 * E8, E8]],
            },
        ]
    )

    active_specs = [
        ("SOLUSDT", 100 * E8, 1_000_000),
        ("AVAXUSDT", 10 * E8, 100_000),
        ("DOGEUSDT", 20_000_000, 10_000),
        ("1000PEPEUSDT", 1_000_000, 100),
    ]
    for sym, px, tick in active_specs:
        delta = max(tick, px // 500)
        q0 = 50_000 * E8 if sym == "1000PEPEUSDT" else (1_000 * E8 if sym == "DOGEUSDT" else 100 * E8)
        q1 = q0 * 2
        events.extend(
            [
                {
                    "type": "OracleBbo",
                    "recv_ns": 1_000_000_000,
                    "exch_ns": 1_000_000_000,
                    "symbol": sym,
                    "bid_e8": px,
                    "ask_e8": px + tick,
                    "bid_qty_e8": q0,
                    "ask_qty_e8": q0,
                },
                {
                    "type": "BookL2",
                    "recv_ns": 1_000_000_000,
                    "exch_ns": 1_000_000_000,
                    "symbol": sym,
                    "bids": [[px, q0]],
                    "asks": [[px + tick, q0]],
                },
                {
                    "type": "BookL2",
                    "recv_ns": 2_000_000_000,
                    "exch_ns": 2_000_000_000,
                    "symbol": sym,
                    "bids": [[px + delta, q0]],
                    "asks": [[px + delta + tick, q0]],
                },
                {
                    "type": "BookL2",
                    "recv_ns": 3_000_000_000,
                    "exch_ns": 3_000_000_000,
                    "symbol": sym,
                    "bids": [[px, q0]],
                    "asks": [[px + tick, q0]],
                },
                {
                    "type": "OracleBbo",
                    "recv_ns": 3_000_000_000,
                    "exch_ns": 3_000_000_000,
                    "symbol": sym,
                    "bid_e8": px,
                    "ask_e8": px + tick,
                    "bid_qty_e8": q0,
                    "ask_qty_e8": q0,
                },
                {
                    "type": "FundingTick",
                    "recv_ns": 3_500_000_000,
                    "exch_ns": 3_500_000_000,
                    "symbol": sym,
                    "funding_rate": 0.00010,
                    "next_funding_ns": (BASE_T0_MS + 28_800_000) * 1_000_000,
                    "mark_price_e8": px,
                    "is_settlement": False,
                },
                {
                    "type": "OracleBbo",
                    "recv_ns": 5_005_000_000,
                    "exch_ns": 5_005_000_000,
                    "symbol": sym,
                    "bid_e8": px + delta,
                    "ask_e8": px + delta + tick,
                    "bid_qty_e8": q0,
                    "ask_qty_e8": q0,
                },
                {
                    "type": "OracleTrade",
                    "recv_ns": 5_010_000_000,
                    "exch_ns": 5_010_000_000,
                    "symbol": sym,
                    "side": "Long",
                    "price_e8": px + delta,
                    "qty_e8": q0 // 2,
                },
                {
                    "type": "BookL2",
                    "recv_ns": 5_020_000_000,
                    "exch_ns": 5_020_000_000,
                    "symbol": sym,
                    "bids": [[px, q1]],
                    "asks": [[px + tick, E8]],
                },
                {
                    "type": "Trade",
                    "recv_ns": 5_030_000_000,
                    "exch_ns": 5_030_000_000,
                    "symbol": sym,
                    "side": "Short",
                    "price_e8": px,
                    "qty_e8": q1 + q0,
                },
            ]
        )

    for idx, sym in enumerate(s for s in syms if s not in {"BTCUSDT", "SOLUSDT", "AVAXUSDT", "DOGEUSDT", "1000PEPEUSDT"}):
        px = (20 + idx) * E8
        events.append(
            {
                "type": "BookL2",
                "recv_ns": 5_500_000_000 + idx * 1_000,
                "exch_ns": 5_500_000_000 + idx * 1_000,
                "symbol": sym,
                "bids": [[px, 10 * E8]],
                "asks": [[px + 100_000, 10 * E8]],
            }
        )

    # Funding settlement while positions are open, TP closes on SOLUSDT + DOGEUSDT, feeder_status, and post-300s BookL2 pulses.
    events.extend(
        [
            {
                "type": "feeder_status",
                "recv_ns": 1_500_000_000,
                "exch_ns": 1_500_000_000,
                "status": "HEALTH",
                "detail": "bybit=24 binance=24",
            },
            {
                "type": "FundingTick",
                "recv_ns": 6_000_000_000,
                "exch_ns": 6_000_000_000,
                "symbol": "SOLUSDT",
                "funding_rate": 0.00010,
                "next_funding_ns": (BASE_T0_MS + 28_800_000) * 1_000_000,
                "mark_price_e8": 100 * E8,
                "is_settlement": True,
            },
            {
                "type": "BookL2",
                "recv_ns": 7_000_000_000,
                "exch_ns": 7_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[100 * E8 + 2_000_000, 10 * E8]],
                "asks": [[100 * E8 + 3_000_000, 10 * E8]],
            },
            {
                "type": "Trade",
                "recv_ns": 7_500_000_000,
                "exch_ns": 7_500_000_000,
                "symbol": "SOLUSDT",
                "side": "Long",
                "price_e8": 100 * E8 + 20_000_000,
                "qty_e8": 100 * E8,
            },
            {
                "type": "BookL2",
                "recv_ns": 7_050_000_000,
                "exch_ns": 7_050_000_000,
                "symbol": "DOGEUSDT",
                "bids": [[20_010_000, 1_000 * E8]],
                "asks": [[20_020_000, 1_000 * E8]],
            },
            {
                "type": "Trade",
                "recv_ns": 7_550_000_000,
                "exch_ns": 7_550_000_000,
                "symbol": "DOGEUSDT",
                "side": "Long",
                "price_e8": 20_040_000,
                "qty_e8": 1_000 * E8,
            },
            {
                "type": "BookL2",
                "recv_ns": 67_000_000_000,
                "exch_ns": 67_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[100 * E8 + 5_000_000, 10 * E8]],
                "asks": [[100 * E8 + 6_000_000, 10 * E8]],
            },
            {
                "type": "BookL2",
                "recv_ns": 315_000_000_000,
                "exch_ns": 315_000_000_000,
                "symbol": "SOLUSDT",
                "bids": [[100 * E8 + 25_000_000, 10 * E8]],
                "asks": [[100 * E8 + 26_000_000, 10 * E8]],
            },
            {
                "type": "BookL2",
                "recv_ns": 315_050_000_000,
                "exch_ns": 315_050_000_000,
                "symbol": "DOGEUSDT",
                "bids": [[20_050_000, 1_000 * E8]],
                "asks": [[20_060_000, 1_000 * E8]],
            },
            {
                "type": "feeder_status",
                "recv_ns": 316_000_000_000,
                "exch_ns": 316_000_000_000,
                "status": "HEALTH",
                "detail": "bybit=24 binance=24 pulse=end",
            },
        ]
    )
    return sorted(events, key=lambda ev: int(ev["recv_ns"]))


class TestV4Integration(unittest.TestCase):
    def test_feeder_24_symbol_universe_and_cli_parity(self) -> None:
        syms_v13 = feeder.resolve_symbols("v13")
        syms_v4 = feeder.resolve_symbols("v4")
        self.assertEqual(len(syms_v13), 24)
        self.assertEqual(syms_v4, syms_v13)
        self.assertEqual(syms_v4[0], "BTCUSDT")
        self.assertIn("1000PEPEUSDT", syms_v4)
        self.assertEqual(len(set(syms_v4)), 24)

        args_def = feeder.parse_args([])
        args_v4 = feeder.parse_args(["--universe", "v4"])
        args_v13 = feeder.parse_args(["--universe", "v13"])
        self.assertEqual(args_def.universe, "v4")
        self.assertEqual(args_v4.universe, "v4")
        self.assertEqual(args_v13.universe, "v13")
        self.assertTrue(feeder.USER_AGENT.startswith("VORTEX-ALFA-4/"))

        import record_raw_tape as rec_tape  # noqa: E402
        self.assertEqual(rec_tape.parse_args(["--universe", "v4"]).universe, "v4")

        rust_src = (REPO_ROOT / "src" / "domain" / "arms" / "universes.rs").read_text(encoding="utf-8")
        rust_syms = {s for s in re.findall(r'"([A-Z0-9]+USDT)"', rust_src) if s != "BTCUSDT"}
        self.assertEqual(len(rust_syms), 23)
        self.assertEqual(rust_syms, set(feeder.V13_OPERABLE_SYMBOLS))
        self.assertEqual(rust_syms | {"BTCUSDT"}, set(syms_v4))

    def test_bybit_10_topic_chunking_and_binance_urls(self) -> None:
        syms = feeder.resolve_symbols("v4")
        frames = feeder.build_bybit_subscribe_frames(syms)
        self.assertEqual(len(frames), 8)
        self.assertEqual([len(f["args"]) for f in frames], [10, 10, 10, 10, 10, 10, 10, 2])
        topics = [t for f in frames for t in f["args"]]
        self.assertEqual(len(topics), 72)
        self.assertEqual(len(set(topics)), 72)
        for f in frames:
            self.assertEqual(f["op"], "subscribe")
        self.assertAlmostEqual(feeder.BYBIT_SUBSCRIBE_DELAY_S, 0.05, places=9)

        bbo_url, tr_url = feeder.build_binance_stream_urls(syms)
        self.assertIn("btcusdt@bookTicker", bbo_url)
        self.assertIn("1000pepeusdt@bookTicker", bbo_url)
        self.assertIn("1000pepeusdt@aggTrade", tr_url)

    def test_1000pepeusdt_bybit_and_binance_subcent_precision(self) -> None:
        syms = feeder.resolve_symbols("v4")
        sym_set = frozenset(syms)
        books = {s: feeder.OrderBookState() for s in syms}
        tickers = {s: feeder.TickerState() for s in syms}
        out = CapturingStdout()
        health = feeder.FeederHealth()

        feeder.handle_bybit_orderbook(
            {
                "type": "snapshot",
                "ts": 1000,
                "data": {
                    "s": "1000PEPEUSDT",
                    "u": 1,
                    "b": [["0.00001234", "1000000"]],
                    "a": [["0.00001235", "1000000"]],
                },
            },
            1_000_000_000,
            books,
            out,
            health,
            sym_set,
        )
        feeder.handle_bybit_orderbook(
            {
                "type": "delta",
                "ts": 1100,
                "data": {
                    "s": "1000PEPEUSDT",
                    "u": 2,
                    "b": [["0.00001234", "2000000"]],
                    "a": [],
                },
            },
            1_100_000_000,
            books,
            out,
            health,
            sym_set,
        )
        feeder.handle_bybit_trades(
            {
                "ts": 1200,
                "data": [{"s": "1000PEPEUSDT", "S": "Buy", "p": "0.00001235", "v": "500000", "T": 1200}],
            },
            1_200_000_000,
            out,
            health,
            sym_set,
        )
        feeder.handle_binance_bbo(
            {"data": {"s": "1000PEPEUSDT", "b": "0.00001234", "a": "0.00001235", "B": "100000", "A": "100000", "T": 1250}},
            1_250_000_000,
            out,
            health,
            sym_set,
        )
        feeder.handle_binance_trade(
            {"data": {"s": "1000PEPEUSDT", "p": "0.00001235", "q": "250000", "m": False, "T": 1300}},
            1_300_000_000,
            out,
            health,
            sym_set,
        )
        feeder.handle_bybit_ticker(
            {
                "ts": 1400,
                "data": {
                    "symbol": "1000PEPEUSDT",
                    "fundingRate": "0.00010",
                    "nextFundingTime": str(BASE_T0_MS),
                    "markPrice": "0.00001234",
                },
            },
            1_400_000_000,
            tickers,
            out,
            health,
            sym_set,
        )
        types = [ev["type"] for ev in out.events]
        self.assertEqual(types, ["BookL2", "BookL2", "Trade", "OracleBbo", "OracleTrade", "FundingTick"])
        self.assertEqual(out.events[0]["bids"][0][0], 1_234)
        self.assertEqual(out.events[2]["price_e8"], 1_235)
        self.assertEqual(out.events[3]["bid_e8"], 1_234)
        self.assertEqual(out.events[5]["mark_price_e8"], 1_234)

    def test_bybit_ws_reconnect_rollover_once(self) -> None:
        t0_ms = BASE_T0_MS
        t1_ms = t0_ms + 28_800_000
        stop_event = asyncio.Event()
        out = CapturingStdout()
        health = feeder.FeederHealth()
        f1 = json.dumps(
            {
                "topic": "tickers.1000PEPEUSDT",
                "ts": 1000,
                "data": {"symbol": "1000PEPEUSDT", "fundingRate": "0.00030", "nextFundingTime": str(t0_ms), "markPrice": "0.00001234"},
            }
        )
        f2 = json.dumps(
            {
                "topic": "tickers.1000PEPEUSDT",
                "ts": 2000,
                "data": {"symbol": "1000PEPEUSDT", "fundingRate": "-0.00015", "nextFundingTime": str(t1_ms), "markPrice": "0.00001235"},
            }
        )
        f3 = json.dumps(
            {
                "topic": "tickers.1000PEPEUSDT",
                "ts": 2100,
                "data": {"symbol": "1000PEPEUSDT", "fundingRate": "-0.00015", "nextFundingTime": str(t1_ms), "markPrice": "0.00001235"},
            }
        )

        class FakeWs:
            conns = 0

            def __init__(self, *_a: object, **_kw: object) -> None:
                FakeWs.conns += 1
                self.cid = FakeWs.conns
                self.step = 0

            async def connect(self) -> None:
                return None

            async def send_text(self, _txt: str) -> None:
                return None

            async def recv_message(self, timeout: float = 60.0) -> str | None:
                self.step += 1
                if self.cid == 1:
                    if self.step == 1:
                        return f1
                    raise ConnectionError("forced drop before rollover")
                if self.step == 1:
                    return f2
                if self.step == 2:
                    stop_event.set()
                    return f3
                return None

            async def close(self) -> None:
                return None

        async def _fast_backoff(_ev: asyncio.Event, _d: float) -> bool:
            return stop_event.is_set()

        ssl_ctx = feeder.ssl.create_default_context()
        with (
            patch.object(feeder, "StdlibWebSocket", FakeWs),
            patch.object(feeder, "wait_stop_or_backoff", side_effect=_fast_backoff),
        ):
            asyncio.run(feeder.run_bybit_feed(ssl_ctx, stop_event, out, health, False))

        self.assertEqual(health.reconnect_bybit, 1)
        settlements = [e for e in out.events if e["is_settlement"]]
        self.assertEqual(len(settlements), 1)
        self.assertAlmostEqual(settlements[0]["funding_rate"], 0.00030, places=12)
        self.assertEqual(settlements[0]["next_funding_ns"], t0_ms * 1_000_000)

    def test_deploy_v4_static_and_dry_run_contracts(self) -> None:
        deploy_dir = REPO_ROOT / "deploy" / "v4"
        expected_files = {
            "install_v4_tokio.sh",
            "run_v4_168h.sh",
            "run_v4_web.sh",
            "vortex-alfa4-168h.service",
            "vortex-alfa4-web.service",
            "vortex-alfa4-tg.service",
        }
        actual_files = {p.name for p in deploy_dir.iterdir() if p.is_file()}
        self.assertEqual(actual_files, expected_files)

        contents: dict[str, str] = {}
        for name in expected_files:
            raw = (deploy_dir / name).read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), msg=f"UTF-8 BOM in {name}")
            self.assertNotIn(b"\r\n", raw, msg=f"CRLF found in {name}")
            contents[name] = raw.decode("utf-8")

        svc_168 = contents["vortex-alfa4-168h.service"]
        for req in (
            "44 Portfolios, 11 Vaults",
            "market_1m.jsonl",
            "WorkingDirectory=/home/ubuntu/vortex-alfa-4",
            "MemoryHigh=640M",
            "MemoryMax=1024M",
            "Restart=no",
            "KillMode=mixed",
            "KillSignal=SIGINT",
            "TimeoutStopSec=30",
            "ReadWritePaths=/home/ubuntu/vortex-alfa-4/data_local",
        ):
            self.assertIn(req, svc_168)

        svc_web = contents["vortex-alfa4-web.service"]
        for req in (
            "/matrix",
            "WorkingDirectory=/home/ubuntu/vortex-alfa-4",
            "VORTEX_WEB_PORT=8794",
            "VORTEX_VAULT_DIR=data_local/vault_v4_168h",
            'Environment="MALLOC_ARENA_MAX=2"',
            "MemoryHigh=160M",
            "MemoryMax=256M",
            "ReadOnlyPaths=/home/ubuntu/vortex-alfa-4/data_local",
        ):
            self.assertIn(req, svc_web)

        svc_tg = contents["vortex-alfa4-tg.service"]
        for req in (
            "11 Vaults",
            "WorkingDirectory=/home/ubuntu/vortex-alfa-4",
            "EnvironmentFile=/home/ubuntu/vortex-alfa-4/.env",
            "MemoryHigh=96M",
            "MemoryMax=128M",
            "Nice=15",
            "IOSchedulingClass=idle",
            "Restart=on-failure",
            "RestartSec=5s",
            "ReadWritePaths=/home/ubuntu/vortex-alfa-4/data_local",
            "scripts/vortex_alfa4_telegram.py",
            "--vault-dir data_local/vault_v4_168h",
            "--tiers Tier100",
            "--heartbeat-secs 0",
            "--include-tp-arm M1CycleV1,M1CycleV2,M1FortressV3,M3CycleV1,M3CycleV2,M4CycleV1,M4CycleV2,M4FortressV3",
            "--state-file data_local/v4_tg_state.json",
            "SyslogIdentifier=vortex-alfa4-tg",
        ):
            self.assertIn(req, svc_tg)
        self.assertNotIn("--tiers ALL", svc_tg)
        self.assertNotIn("--heartbeat-secs 14400", svc_tg)
        self.assertNotIn("--eof-summary", svc_tg)
        exec_line = next(ln for ln in svc_tg.splitlines() if ln.startswith("ExecStart="))
        tg_tokens = shlex.split(exec_line[len("ExecStart="):])
        tg_idx = next(i for i, tok in enumerate(tg_tokens) if tok.endswith("vortex_alfa4_telegram.py"))
        tg_args = tg.parse_args(tg_tokens[tg_idx + 1:])
        tg_tp_arms = tg.parse_arm_set(tg_args.include_tp_arm)
        self.assertEqual(
            tg_tp_arms,
            {
                "M1CycleV1", "M1CycleV2", "M1FortressV3",
                "M3CycleV1", "M3CycleV2",
                "M4CycleV1", "M4CycleV2", "M4FortressV3",
            },
        )
        self.assertTrue(tg_tp_arms.isdisjoint(tg.REF_ARMS))

        inst_sh = contents["install_v4_tokio.sh"]
        for req in (
            "sniper-tokio-4",
            "44 Portfolios",
            "11 Vaults",
            "market_1m.jsonl",
            "/matrix",
            "vortex-alfa4-168h.service",
            "vortex-alfa4-web.service",
            "vortex-alfa4-tg.service",
            "vortex_alfa4_telegram.py",
            "--tiers Tier100 --heartbeat-secs 0",
            "600",
            "TELEGRAM_BOT_TOKEN",
            "TELEGRAM_CHAT_ID",
        ):
            self.assertIn(req, inst_sh)
        for ln in inst_sh.splitlines():
            s = ln.strip()
            if not s.startswith("#"):
                self.assertNotRegex(s, r"^(?:sudo\s+)?systemctl\s+enable\b")
        self.assertNotIn('> "$ENV_FILE"', inst_sh)
        self.assertNotIn('tee "$ENV_FILE"', inst_sh)

        run_168 = contents["run_v4_168h.sh"]
        self.assertIn('TIERS="${VORTEX_TIERS:-100,200,1000,2000}"', run_168)
        self.assertIn('POST_CLOSE_TELEMETRY="${VORTEX_POST_CLOSE_TELEMETRY:-0}"', run_168)
        self.assertIn("--no-post-close-telemetry", run_168)
        self.assertIn("data_local/vault_v4_168h", run_168)
        self.assertIn("--tiers", run_168)
        self.assertIn("--out-jsonl /dev/null", run_168)
        self.assertNotIn("--trades-jsonl", run_168)
        self.assertIn("VORTEX_UNIVERSE:-v4", run_168)
        self.assertNotIn("VORTEX_UNIVERSE:-v13", run_168)
        self.assertIn('kill -INT "$FEEDER_PID"', run_168)
        self.assertNotRegex(run_168, r"kill[^\n]*ENGINE_PID")

        run_web = contents["run_v4_web.sh"]
        self.assertIn("8794", run_web)
        self.assertIn("44 Portfolios", run_web)
        self.assertIn("data_local/vault_v4_168h", run_web)
        self.assertIn("--vault-dir", run_web)
        self.assertIn('EVENTS_JSONL="${VORTEX_EVENTS_JSONL:-}"', run_web)
        self.assertIn('TRADES_JSONL="${VORTEX_TRADES_JSONL:-}"', run_web)
        self.assertNotIn("\n    --events-jsonl", run_web)
        self.assertNotIn("\n    --trades-jsonl", run_web)

        bash_exe = _find_git_bash()
        if bash_exe is not None:
            for sh_name in ("install_v4_tokio.sh", "run_v4_168h.sh", "run_v4_web.sh"):
                res_syn = subprocess.run(
                    [bash_exe, "-n", f"deploy/v4/{sh_name}"],
                    cwd=str(REPO_ROOT),
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(res_syn.returncode, 0, msg=f"bash -n {sh_name}: {res_syn.stderr}")

            res_dry = subprocess.run(
                [bash_exe, "deploy/v4/install_v4_tokio.sh", "--dry-run", "--repo-dir", ".", "--skip-build"],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(res_dry.returncode, 0, msg=f"dry-run failed: {res_dry.stderr}")
            self.assertIn("vault_v4_168h", res_dry.stdout)
            self.assertIn("8794", res_dry.stdout)
            self.assertIn("vortex-alfa4-tg.service", res_dry.stdout)
            self.assertIn("Tier100", res_dry.stdout)

    def test_v4_telegram_security_and_zero_legacy_or_hardcoded_secrets(self) -> None:
        legacy_pats = (
            re.compile("vortex-ablation-" + "tg", re.I),
            re.compile("vortex_paper_ablation_" + "telegram", re.I),
        )
        rust_forbidden = (
            re.compile("tele" + "gram", re.I),
            re.compile(r"(?<![a-zA-Z0-9_])\." + "env(?![a-zA-Z0-9_])", re.I),
            re.compile("bot" + "_" + "token", re.I),
            re.compile("chat" + "_" + "id", re.I),
        )
        hardcoded_secret_pats = (
            re.compile(r"\b\d{8,12}:[A-Za-z0-9_-]{30,}\b"),
            re.compile(r"(?:TELEGRAM_BOT_TOKEN|TELEGRAM_CHAT_ID)\s*=\s*['\"]?(?!\(|\[|\$|<REDACTED)[0-9A-Za-z_:-]{6,}"),
        )

        hits: list[str] = []
        research_dir = REPO_ROOT / "scripts" / "research"
        for root_sub in ("src", "scripts", "deploy/v4"):
            base = REPO_ROOT / root_sub
            for path in sorted(base.rglob("*")):
                if not path.is_file() or "__pycache__" in path.parts or research_dir in path.parents:
                    continue
                txt = path.read_text(encoding="utf-8", errors="replace")
                rel = path.relative_to(REPO_ROOT)
                for pat in legacy_pats + hardcoded_secret_pats:
                    if pat.search(txt):
                        hits.append(f"{rel}:{pat.pattern}")
                if root_sub == "src":
                    for pat in rust_forbidden:
                        if pat.search(txt):
                            hits.append(f"{rel}:{pat.pattern}")
        self.assertEqual(hits, [], msg=f"forbidden legacy or hardcoded-secret matches: {hits}")

        v40_pats = tuple(
            re.compile(r"\b" + p + r"\b")
            for p in (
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
        v40_targets = [
            REPO_ROOT / "scripts" / "vortex_alfa4_telegram.py",
            REPO_ROOT / "scripts" / "vortex_paper_ablation_web.py",
        ]
        for sub in ("scripts/web_observatory", "deploy/v4"):
            v40_targets.extend(
                sorted(p for p in (REPO_ROOT / sub).rglob("*") if p.is_file() and "__pycache__" not in p.parts)
            )
        v40_hits: list[str] = []
        for path in v40_targets:
            txt = path.read_text(encoding="utf-8", errors="replace")
            rel = path.relative_to(REPO_ROOT).as_posix()
            for pat in v40_pats:
                if pat.search(txt):
                    v40_hits.append(f"{rel}:{pat.pattern}")
        self.assertEqual(v40_hits, [], msg=f"purged V4.0 legacy tokens found: {v40_hits}")

        hc_pats = (
            re.compile(r"9\s*[x×]\s*4", re.I),
            re.compile(r"9&times;4", re.I),
            re.compile(r"\b9\s+(?:arms|brazos|vaults|baules|baúles)\b", re.I),
            re.compile(r"\b36\s+(?:portfolios|portafolios)\b", re.I),
        )
        hc_hits: list[str] = []
        for path in v40_targets:
            txt = path.read_text(encoding="utf-8", errors="replace")
            rel = path.relative_to(REPO_ROOT).as_posix()
            for pat in hc_pats:
                if pat.search(txt):
                    hc_hits.append(f"{rel}:{pat.pattern}")
        self.assertEqual(hc_hits, [], msg=f"hardcoded 9x4/36 references found: {hc_hits}")

        tg_script = REPO_ROOT / "scripts" / "vortex_alfa4_telegram.py"
        self.assertTrue(tg_script.is_file())
        tg_txt = tg_script.read_text(encoding="utf-8")
        self.assertIn('os.environ.get("TELEGRAM_BOT_TOKEN"', tg_txt)
        self.assertIn('os.environ.get("TELEGRAM_CHAT_ID"', tg_txt)
        self.assertNotIn("--env-file", tg_txt)

        vault_store_txt = (REPO_ROOT / "scripts" / "web_observatory" / "vault_store.py").read_text(encoding="utf-8")
        self.assertIn("vortex-alfa4-tg.service", vault_store_txt)

    def test_release_binary_24_sym_11_arm_11_vault_44_portfolio_e2e(self) -> None:
        bin_path = _release_binary()
        tape_events = _make_24_symbol_tape()

        with tempfile.TemporaryDirectory(prefix="va4_e2e_24sym_") as tmp:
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

            summary = json.loads(sum_p.read_text(encoding="utf-8"))
            self.assertEqual(summary["malformed_lines"], 0)
            self.assertEqual(summary["specs_loaded"], 24)
            self.assertEqual(summary["m_cum_ref"], M_CUM_V4)
            self.assertEqual(M_CUM_V4, 329)
            self.assertEqual(summary["global_max_abs_drift_e8"], 0)

            ports = summary["portfolios"]
            self.assertEqual(len(ports), 44)
            expected_arms = {arm for arm, *_ in V4_ARMS}
            expected_tiers = {"Tier100", "Tier200", "Tier1000", "Tier2000"}
            self.assertEqual({p["arm"] for p in ports}, expected_arms)
            self.assertEqual({p["tier"] for p in ports}, expected_tiers)
            diff_keys = (
                "m1_v1_minus_m1_ref",
                "m1_v2_minus_m1_ref",
                "m1_fortress_v3_minus_m1_ref",
                "m1_fortress_v3_minus_m1_v1",
                "m3_v1_minus_m3_ref",
                "m3_v2_minus_m3_ref",
                "m4_v1_minus_m4_ref",
                "m4_v2_minus_m4_ref",
                "m4_fortress_v3_minus_m4_ref",
                "m4_fortress_v3_minus_m4_v1",
                "m1_ref_minus_m3_ref",
                "m4_ref_minus_m3_ref",
            )
            self.assertEqual(len(CAUSAL_DIFF_PAIRS), 12)
            for dk in diff_keys:
                self.assertIn(dk, summary)
                self.assertEqual(len(summary[dk]), 4, msg=f"expected 4 tiers in {dk}")

            sum_all_p = vault_dir / "summary_all.json"
            latest_p = vault_dir / "latest_state.json"
            market_p = vault_dir / "market_1m.jsonl"
            self.assertTrue(sum_all_p.is_file())
            self.assertTrue(latest_p.is_file())
            self.assertTrue(market_p.is_file())
            sum_all = json.loads(sum_all_p.read_text(encoding="utf-8"))
            self.assertEqual(sum_all["global_max_abs_drift_e8"], 0)
            self.assertEqual(len(sum_all["arm_vaults"]), 11)

            mkt_rows = [json.loads(ln) for ln in market_p.read_text(encoding="utf-8").splitlines() if ln.strip()]
            self.assertGreater(len(mkt_rows), 0, msg="expected non-empty root market_1m.jsonl")
            for mr in mkt_rows:
                for sr in mr.get("symbols") or ():
                    self.assertIsNotNone(sr.get("mid_e8"))
                    self.assertGreater(int(sr["mid_e8"]), 0)
                    for oh_k in ("open_mid_e8", "high_mid_e8", "low_mid_e8", "close_mid_e8"):
                        self.assertGreater(int(sr[oh_k]), 0)

            total_post_close = 0
            for arm, vdir_name, *_ in V4_ARMS:
                vpath = vault_dir / vdir_name
                self.assertTrue(vpath.is_dir(), msg=f"missing vault dir for {arm}: {vpath}")
                for fname in ("summary.json", "trades.jsonl", "events.jsonl", "regime_1m.jsonl", "open_snap_15m.jsonl"):
                    self.assertTrue((vpath / fname).is_file(), msg=f"missing {fname} in {vpath}")
                arm_sum = json.loads((vpath / "summary.json").read_text(encoding="utf-8"))
                self.assertEqual(arm_sum["arm"], arm)
                self.assertEqual(arm_sum["max_abs_drift_e8"], 0)
                self.assertEqual(len(arm_sum["tiers"]), 4)
                self.assertIn("storm_shield_vetoes", arm_sum)
                self.assertIn("vol_cap_vetoes", arm_sum)

                reg_rows = [
                    json.loads(ln)
                    for ln in (vpath / "regime_1m.jsonl").read_text(encoding="utf-8").splitlines()
                    if ln.strip()
                ]
                self.assertGreater(len(reg_rows), 0, msg=f"empty regime_1m.jsonl in {vdir_name}")
                for rr in reg_rows:
                    self.assertNotIn("symbols", rr, msg=f"unexpected symbols in V4.2 {vdir_name}/regime_1m.jsonl")
                    for tr_row in rr.get("tiers") or ():
                        self.assertIn("storm_shield_vetoes", tr_row)
                        self.assertIn("vol_cap_vetoes", tr_row)

                ev_rows = [
                    json.loads(ln)
                    for ln in (vpath / "events.jsonl").read_text(encoding="utf-8").splitlines()
                    if ln.strip()
                ]
                feeder_ev = [e for e in ev_rows if e.get("event_type") == "feeder_status"]
                echo_zero = [
                    e for e in ev_rows
                    if e.get("event_type") == "queue_abort" and int(e.get("cancelled_orders") or 0) == 0
                ]
                pc_ev = [e for e in ev_rows if e.get("event_type") == "post_close_update"]
                self.assertGreater(len(feeder_ev), 0, msg=f"expected feeder_status in {vdir_name}")
                self.assertEqual(echo_zero, [], msg=f"echo_zero queue_abort found in {vdir_name}")
                total_post_close += len(pc_ev)
            self.assertEqual(total_post_close, 0, msg="expected 0 post_close_update with --no-post-close-telemetry")


if __name__ == "__main__":
    unittest.main(verbosity=2)
