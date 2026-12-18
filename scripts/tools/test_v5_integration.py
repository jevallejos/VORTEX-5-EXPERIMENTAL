#!/usr/bin/env python3
"""Integration and deploy QA suite for V5 Sprint #01 (feeder, deploy/v5, release binary E2E)."""
from __future__ import annotations

import asyncio
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import live_feeder_bybit as feeder
from web_observatory import E8, M_CUM_V5, UNIVERSES, V5_ARMS, V5_TIERS

V4_FORBIDDEN = (
    ":" + "8794",
    "52.194." + "189.19",
    "deploy/" + "v4",
    "44" + "p",
    "M1" + "Ref",
    "M3" + "Ref",
    "M4" + "Ref",
    "M4" + "FortressV3",
    "vortex_alfa4_" + "telegram",
    "vortex-" + "alfa4",
    "VORTEX-" + "ALFA-4",
)
DEPLOY_FILES = (
    "run_v5_sprint.sh",
    "run_v5_web.sh",
    "vortex-v5-sprint.service",
    "vortex-v5-web.service",
    "install_v5_tokio.sh",
)


def _find_bash() -> str | None:
    if found := shutil.which("bash"):
        # Avoid WSL stub in System32 unless Git Bash is unavailable.
        if "system32" not in found.lower():
            return found
    git_bash = Path(r"C:\Program Files\Git\bin\bash.exe")
    if git_bash.is_file():
        return str(git_bash)
    return shutil.which("bash")


def _bash_path(p: Path) -> str:
    s = str(p.resolve())
    if len(s) >= 2 and s[1] == ":" and os.name == "nt":
        return f"/{s[0].lower()}{s[2:].replace(chr(92), '/')}"
    return s.replace("\\", "/")


def _find_release_binary() -> Path | None:
    names = ["vortex-alfa.exe", "vortex-alfa"] if os.name == "nt" else ["vortex-alfa"]
    for nm in names:
        cand = ROOT / "target" / "release" / nm
        if cand.is_file():
            return cand
    return None


class _MemoryOut:
    def __init__(self) -> None:
        self.broken_pipe = False
        self.rows: list[dict[str, object]] = []

    def emit(self, obj: dict[str, object], flush: bool = True) -> bool:
        self.rows.append(obj)
        return True

    def flush(self) -> None:
        return


def _build_synthetic_19_sym_ndjson() -> bytes:
    ts0 = 1_760_000_000_000_000_000
    syms = list(feeder.M4_SYMBOLS)
    px0 = 100 * E8
    lines: list[dict[str, object]] = []
    for sym in syms:
        lines.append({
            "type": "Spec", "recv_ns": ts0, "exch_ns": ts0, "symbol": sym,
            "tick_size_e8": 1_000_000, "qty_step_e8": 100_000,
            "min_order_qty_e8": 100_000, "min_notional_e8": 5 * E8,
            "funding_interval_mins": 480,
        })
    ts = ts0 + 1_000_000_000
    lines.append({"type": "feeder_status", "recv_ns": ts, "exch_ns": ts, "status": "STARTUP", "detail": "specs=19 symbols=19", "feeder_rss_kib": 21_500})
    lines.append({"type": "OracleBbo", "recv_ns": ts, "exch_ns": ts, "symbol": "BTCUSDT", "bid_e8": 50_000 * E8, "ask_e8": 50_001 * E8, "bid_qty_e8": 5 * E8, "ask_qty_e8": 5 * E8})
    lines.append({"type": "OracleTrade", "recv_ns": ts, "exch_ns": ts, "symbol": "BTCUSDT", "side": "Long", "price_e8": 50_000 * E8, "qty_e8": E8})

    for sym in UNIVERSES["UNIVERSE_18"]:
        lines.append({"type": "BookL2", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "bids": [[px0, 100_000]], "asks": [[px0 + 2_000_000, 100_000]], "bid_l5_e8": 250 * E8, "ask_l5_e8": 260 * E8})
        ts += 2_000_000_000
        lines.append({"type": "BookL2", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "bids": [[px0 - 4_000_000, 100_000]], "asks": [[px0 - 2_000_000, 100_000]], "bid_l5_e8": 240 * E8, "ask_l5_e8": 255 * E8})
        ts += 2_000_000_000
        lines.append({"type": "OracleBbo", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "bid_e8": px0 + 6_000_000, "ask_e8": px0 + 8_000_000, "bid_qty_e8": 10 * E8, "ask_qty_e8": 10 * E8})
        lines.append({"type": "OracleTrade", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "side": "Long", "price_e8": px0, "qty_e8": 20 * E8})
        lines.append({"type": "BookL2", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "bids": [[px0, 8 * E8]], "asks": [[px0 + 2_000_000, 100_000]], "bid_l5_e8": 900 * E8, "ask_l5_e8": 300 * E8})
        lines.append({"type": "Trade", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "side": "Long", "price_e8": px0, "qty_e8": 20 * E8})
        ts += 30_000_000
        lines.append({"type": "Trade", "recv_ns": ts, "exch_ns": ts, "symbol": sym, "side": "Short", "price_e8": px0, "qty_e8": 200 * E8})

    ts += 65_000_000_000
    lines.append({"type": "BookL2", "recv_ns": ts, "exch_ns": ts, "symbol": "SOLUSDT", "bids": [[px0 + 1_000_000, 5 * E8]], "asks": [[px0 + 3_000_000, 5 * E8]], "bid_l5_e8": 500 * E8, "ask_l5_e8": 520 * E8})
    return ("\n".join(json.dumps(x, separators=(",", ":")) for x in lines) + "\n").encode("utf-8")


class TestV5Integration(unittest.TestCase):
    def test_feeder_19_symbols_chunking_bv01_and_bv06(self) -> None:
        args = feeder.parse_args([])
        self.assertEqual(args.universe, "m4")
        syms_m4 = feeder.resolve_symbols("m4")
        syms_v5 = feeder.resolve_symbols("v5")
        self.assertEqual(syms_m4, syms_v5)
        self.assertEqual(len(syms_m4), 19)
        self.assertEqual(syms_m4[0], "BTCUSDT")
        self.assertEqual(set(syms_m4[1:]), set(UNIVERSES["UNIVERSE_18"]))

        frames = feeder.build_bybit_subscribe_frames(syms_m4)
        self.assertEqual(len(frames), 6)
        self.assertEqual(sum(len(f["args"]) for f in frames), 57)
        for frame in frames:
            self.assertLessEqual(len(frame["args"]), 10)

        out = _MemoryOut()
        health = feeder.FeederHealth()
        books = {"SOLUSDT": feeder.OrderBookState()}
        snap_msg = {
            "topic": "orderbook.50.SOLUSDT",
            "type": "snapshot",
            "ts": 1_760_000_000_000,
            "data": {
                "s": "SOLUSDT",
                "u": 1,
                "b": [["100.0", "2.0"], ["99.9", "3.0"], ["99.8", "4.0"], ["99.7", "5.0"], ["99.6", "6.0"], ["99.5", "100.0"]],
                "a": [["100.1", "1.5"], ["100.2", "2.5"], ["100.3", "3.5"], ["100.4", "4.5"], ["100.5", "5.5"], ["100.6", "100.0"]],
            },
        }
        feeder.handle_bybit_orderbook(snap_msg, 1_760_000_000_000_000_000, books, out, health, symbol_set=frozenset({"SOLUSDT"}))
        self.assertEqual(len(out.rows), 1)
        b_ev = out.rows[0]
        self.assertEqual(b_ev["type"], "BookL2")
        self.assertEqual(len(b_ev["bids"]), 5)
        self.assertEqual(len(b_ev["asks"]), 5)
        exp_bid_l5 = sum((p * q) // E8 for p, q in b_ev["bids"])
        exp_ask_l5 = sum((p * q) // E8 for p, q in b_ev["asks"])
        self.assertEqual(b_ev["bid_l5_e8"], exp_bid_l5)
        self.assertEqual(b_ev["ask_l5_e8"], exp_ask_l5)
        self.assertGreater(exp_bid_l5, 0)

        rss = feeder.read_feeder_rss_kib()
        self.assertIsInstance(rss, int)
        self.assertGreaterEqual(rss, 0)
        feeder.emit_feeder_status(out, "HEARTBEAT", "ok", recv_ns=1_760_000_001_000_000_000)
        fs_ev = out.rows[-1]
        self.assertEqual(fs_ev["type"], "feeder_status")
        self.assertIsInstance(fs_ev["feeder_rss_kib"], int)
        self.assertGreaterEqual(fs_ev["feeder_rss_kib"], 0)

    def test_deploy_v5_contracts_encoding_bash_syntax_and_anti_cross_lock(self) -> None:
        d5 = ROOT / "deploy" / "v5"
        self.assertFalse((ROOT / "deploy" / "v4").exists())
        self.assertFalse((ROOT / "scripts" / ("vortex_alfa4_" + "telegram.py")).exists())
        for name in DEPLOY_FILES:
            p = d5 / name
            self.assertTrue(p.is_file(), f"missing {p}")
            raw = p.read_bytes()
            self.assertFalse(raw.startswith(b"\xef\xbb\xbf"), f"BOM in {name}")
            self.assertNotIn(b"\r\n", raw, f"CRLF in {name}")
            raw.decode("utf-8")

        sprint_sh = (d5 / "run_v5_sprint.sh").read_text(encoding="utf-8")
        for req in ("VORTEX_UNIVERSE:-m4", "VORTEX_MAX_SECS:-432000", "VORTEX_TIERS:-100,200,1000,2000", "--universe", "--max-secs", "--tiers", "--no-post-close-telemetry", "data_local/vault_v5_s01_120h", "data_local/v5_s01_120h_summary.json", 'kill -INT "$FEEDER_PID"'):
            self.assertIn(req, sprint_sh)
        self.assertNotIn("telegram", sprint_sh.lower())

        web_sh = (d5 / "run_v5_web.sh").read_text(encoding="utf-8")
        self.assertIn("8795", web_sh)
        self.assertIn("127.0.0.1", web_sh)

        svc_sp = (d5 / "vortex-v5-sprint.service").read_text(encoding="utf-8")
        for req in ("Restart=no", "KillMode=mixed", "KillSignal=SIGINT", "MemoryHigh=640M", "MemoryMax=1024M", "/home/ubuntu/vortex-5-experimental"):
            self.assertIn(req, svc_sp)
        svc_wb = (d5 / "vortex-v5-web.service").read_text(encoding="utf-8")
        for req in ("VORTEX_WEB_PORT=8795", "MALLOC_ARENA_MAX=2", "MemoryHigh=160M", "MemoryMax=256M", "/home/ubuntu/vortex-5-experimental"):
            self.assertIn(req, svc_wb)

        bash = _find_bash()
        self.assertIsNotNone(bash, "bash required to validate deploy/v5/*.sh")
        for sh_name in ("run_v5_sprint.sh", "run_v5_web.sh", "install_v5_tokio.sh"):
            r = subprocess.run([bash, "-n", _bash_path(d5 / sh_name)], capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, f"bash -n {sh_name}: {r.stderr}")

        install_sh = _bash_path(d5 / "install_v5_tokio.sh")
        repo_arg = _bash_path(ROOT)
        clean_env = dict(os.environ)
        clean_env["VORTEX_V4_REPO_CHECK"] = "/tmp/__nonexistent_v4_repo_chk__"
        clean_env["VORTEX_V4_SVC_CHECK"] = "/tmp/__nonexistent_v4_svc_chk__"
        ok_dry = subprocess.run([bash, install_sh, "--dry-run", "--repo-dir", repo_arg, "--skip-build"], capture_output=True, text=True, env=clean_env)
        self.assertEqual(ok_dry.returncode, 0, f"install --dry-run failed: {ok_dry.stdout}\n{ok_dry.stderr}")

        with tempfile.TemporaryDirectory(prefix="v4_lock_dir_") as lock_dir:
            env1 = dict(clean_env, VORTEX_V4_REPO_CHECK=lock_dir)
            r1 = subprocess.run([bash, install_sh, "--dry-run", "--repo-dir", repo_arg, "--skip-build"], capture_output=True, text=True, env=env1)
            self.assertNotEqual(r1.returncode, 0, "anti-cross lock did not fail on existing repo dir")
            self.assertIn("anti-cross-contamination lock", r1.stderr)

            lock_file = Path(lock_dir) / "dummy_v4.service"
            lock_file.write_text("[Unit]\n", encoding="utf-8", newline="\n")
            env2 = dict(clean_env, VORTEX_V4_SVC_CHECK=_bash_path(lock_file))
            r2 = subprocess.run([bash, install_sh, "--dry-run", "--repo-dir", repo_arg, "--skip-build"], capture_output=True, text=True, env=env2)
            self.assertNotEqual(r2.returncode, 0, "anti-cross lock did not fail on existing service file")
            self.assertIn("anti-cross-contamination lock", r2.stderr)

    def test_zero_v4_residual_tokens_across_v5_files(self) -> None:
        scan_files: list[Path] = []
        for sub in (ROOT / "deploy" / "v5", ROOT / "scripts" / "web_observatory"):
            scan_files.extend(p for p in sub.rglob("*") if p.is_file() and "__pycache__" not in p.parts)
        scan_files.extend([
            ROOT / "scripts" / "vortex_paper_ablation_web.py",
            ROOT / "scripts" / "live_feeder_bybit.py",
        ])
        for fp in scan_files:
            lines = fp.read_text(encoding="utf-8").splitlines()
            for lineno, line in enumerate(lines, 1):
                if fp.name == "install_v5_tokio.sh" and (line.startswith("V4_REPO_CHK=") or line.startswith("V4_SVC_CHK=")):
                    continue
                for tok in V4_FORBIDDEN:
                    self.assertNotIn(tok, line, f"residual token {tok!r} in {fp}:{lineno}")

    @unittest.skipIf(os.environ.get("VORTEX_SKIP_BINARY_E2E") == "1", "skipped via VORTEX_SKIP_BINARY_E2E=1")
    def test_release_binary_19_symbols_7x4_28_portfolios_e2e(self) -> None:
        bin_path = _find_release_binary()
        if bin_path is None:
            self.fail("missing release binary target/release/vortex-alfa(.exe) — build before running full integration E2E")
        payload = _build_synthetic_19_sym_ndjson()
        with tempfile.TemporaryDirectory(prefix="v5_bin_e2e_") as tmp:
            td = Path(tmp)
            vdir = td / "vault_v5"
            out_j = td / "pulses.jsonl"
            sum_j = td / "summary.json"
            proc = subprocess.run(
                [
                    str(bin_path), "paper-live-ablation",
                    "--input", "-", "--rtt-ms", "4.0", "--pulse-secs", "60",
                    "--tiers", "100,200,1000,2000", "--no-post-close-telemetry",
                    "--vault-dir", str(vdir), "--out-jsonl", str(out_j), "--summary-json", str(sum_j),
                ],
                input=payload, capture_output=True, timeout=60,
            )
            self.assertEqual(proc.returncode, 0, proc.stderr.decode("utf-8", errors="replace"))
            summary = json.loads(sum_j.read_text(encoding="utf-8"))
            self.assertEqual(summary["m_cum_v5"], M_CUM_V5)
            self.assertEqual(summary["global_max_abs_drift_e8"], 0)
            self.assertEqual(len(summary["portfolios"]), 28)
            for arm, *_ in V5_ARMS:
                self.assertTrue((vdir / arm / "summary.json").is_file())
            self.assertTrue((vdir / "summary_all.json").is_file())
            m1m = [json.loads(ln) for ln in (vdir / "market_1m.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
            self.assertTrue(any(s.get("min_bid_l5_e8") and s.get("min_ask_l5_e8") for rec in m1m for s in rec.get("symbols", [])))
            evs = [json.loads(ln) for ln in (vdir / "EXP_00_CTRL" / "events.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
            fs_evs = [e for e in evs if e.get("event_type") == "feeder_status"]
            self.assertTrue(fs_evs)
            self.assertIn("engine_rss_kib", fs_evs[0])
            self.assertEqual(fs_evs[0]["feeder_rss_kib"], 21_500)


if __name__ == "__main__":
    unittest.main()
