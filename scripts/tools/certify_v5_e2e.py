#!/usr/bin/env python3
"""Full V5 Sprint #01 Certifier (CERT A Static Laws D, CERT B 180s Live Smoke, CERT C 4/4 Chaos)."""
from __future__ import annotations

import argparse
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from http.server import ThreadingHTTPServer
import io
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import tomllib
import urllib.error
import urllib.request

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS_DIR = ROOT / "scripts"
if str(SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(SCRIPTS_DIR))

import live_feeder_bybit as feeder
from web_observatory import E8, M_CUM_V5, UNIVERSES, V5_ARMS, V5_TIERS
from web_observatory.http_server import make_observatory_handler
from web_observatory.klines_cache import KlinesCache
from web_observatory.ui_matrix import render_matrix_html
from web_observatory.ui_templates import render_dashboard_html, render_legacy_html
from web_observatory.vault_store import VaultObservatoryStore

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


def _ok(msg: str) -> None:
    print(f"[CERT PASS] {msg}", flush=True)


def _find_bash() -> str:
    if found := shutil.which("bash"):
        if "system32" not in found.lower():
            return found
    git_bash = Path(r"C:\Program Files\Git\bin\bash.exe")
    if git_bash.is_file():
        return str(git_bash)
    raise RuntimeError("bash executable not found")


def _bash_path(p: Path) -> str:
    s = str(p.resolve())
    if len(s) >= 2 and s[1] == ":" and os.name == "nt":
        return f"/{s[0].lower()}{s[2:].replace(chr(92), '/')}"
    return s.replace("\\", "/")


def _find_release_binary() -> Path:
    names = ["vortex-alfa.exe", "vortex-alfa"] if os.name == "nt" else ["vortex-alfa"]
    for nm in names:
        cand = ROOT / "target" / "release" / nm
        if cand.is_file():
            return cand
    raise RuntimeError("missing release binary target/release/vortex-alfa(.exe)")


@contextmanager
def _serve_vault(vault_dir: Path):
    store = VaultObservatoryStore(vault_dir)
    handler = make_observatory_handler(store, KlinesCache(store=store), status_cache_ttl_s=0.25)
    srv = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    srv.daemon_threads = True
    th = threading.Thread(target=srv.serve_forever, kwargs={"poll_interval": 0.1}, daemon=True)
    th.start()
    try:
        yield f"http://127.0.0.1:{srv.server_port}"
    finally:
        srv.shutdown()
        srv.server_close()
        th.join(timeout=2.0)


def _http_get(url: str) -> tuple[int, bytes]:
    req = urllib.request.Request(url, method="GET")
    try:
        with urllib.request.urlopen(req, timeout=5.0) as resp:
            return resp.status, resp.read()
    except urllib.error.HTTPError as exc:
        return exc.code, exc.read()


def _synthetic_open_position_tape(include_noise: bool = False) -> list[bytes]:
    ts0 = 1_760_000_000_000_000_000
    px0 = 100 * E8
    out: list[bytes] = []

    def push(obj: dict[str, object]) -> None:
        out.append((json.dumps(obj, separators=(",", ":")) + "\n").encode("utf-8"))

    for sym in feeder.M4_SYMBOLS:
        push({
            "type": "Spec", "recv_ns": ts0, "exch_ns": ts0, "symbol": sym,
            "tick_size_e8": 1_000_000, "qty_step_e8": 100_000,
            "min_order_qty_e8": 100_000, "min_notional_e8": 5 * E8,
            "funding_interval_mins": 480,
        })
    if include_noise:
        push({
            "type": "Spec", "recv_ns": ts0, "exch_ns": ts0, "symbol": "DECOYUSDT",
            "tick_size_e8": 1_000_000, "qty_step_e8": 100_000,
            "min_order_qty_e8": 100_000, "min_notional_e8": 5 * E8,
            "funding_interval_mins": 480,
        })
        out.append(b"{corrupt_json_line\n")
        out.append(b'{"type":"BookL2","symbol":\n')

    ts = ts0 + 1_000_000_000
    push({"type": "feeder_status", "recv_ns": ts, "exch_ns": ts, "status": "STARTUP", "detail": "ok", "feeder_rss_kib": 19_000})
    push({"type": "OracleBbo", "recv_ns": ts, "exch_ns": ts, "symbol": "BTCUSDT", "bid_e8": 50_000 * E8, "ask_e8": 50_001 * E8, "bid_qty_e8": 5 * E8, "ask_qty_e8": 5 * E8})
    push({"type": "OracleTrade", "recv_ns": ts, "exch_ns": ts, "symbol": "BTCUSDT", "side": "Long", "price_e8": 50_000 * E8, "qty_e8": E8})

    targets = [("DECOYUSDT", ts), ("BTCUSDT", ts + 1_000_000), ("SOLUSDT", ts + 2_000_000)] if include_noise else [("SOLUSDT", ts)]
    for sym, base_t in targets:
        t = base_t
        push({"type": "BookL2", "recv_ns": t, "exch_ns": t, "symbol": sym, "bids": [[px0, 100_000]], "asks": [[px0 + 2_000_000, 100_000]], "bid_l5_e8": 250 * E8, "ask_l5_e8": 260 * E8})
        t += 2_000_000_000
        push({"type": "BookL2", "recv_ns": t, "exch_ns": t, "symbol": sym, "bids": [[px0 - 4_000_000, 100_000]], "asks": [[px0 - 2_000_000, 100_000]], "bid_l5_e8": 240 * E8, "ask_l5_e8": 255 * E8})
        t += 2_000_000_000
        push({"type": "OracleBbo", "recv_ns": t, "exch_ns": t, "symbol": sym, "bid_e8": px0 + 6_000_000, "ask_e8": px0 + 8_000_000, "bid_qty_e8": 10 * E8, "ask_qty_e8": 10 * E8})
        push({"type": "OracleTrade", "recv_ns": t, "exch_ns": t, "symbol": sym, "side": "Long", "price_e8": px0, "qty_e8": 20 * E8})
        push({"type": "BookL2", "recv_ns": t, "exch_ns": t, "symbol": sym, "bids": [[px0, 8 * E8]], "asks": [[px0 + 2_000_000, 100_000]], "bid_l5_e8": 900 * E8, "ask_l5_e8": 300 * E8})
        push({"type": "Trade", "recv_ns": t, "exch_ns": t, "symbol": sym, "side": "Long", "price_e8": px0, "qty_e8": 20 * E8})
        t += 30_000_000
        push({"type": "Trade", "recv_ns": t, "exch_ns": t, "symbol": sym, "side": "Short", "price_e8": px0, "qty_e8": 200 * E8})
        if include_noise:
            out.append(b'{"type":"Trade","recv_ns":null}\n')
        ts = t + 100_000_000
    return out


def run_cert_a() -> None:
    print("=== CERT A: Static Law D + V4 Cleanliness + Encoding + JS + data_local ===", flush=True)
    cargo = tomllib.loads((ROOT / "Cargo.toml").read_text(encoding="utf-8"))
    deps = cargo.get("dependencies") or {}
    dev_deps = cargo.get("dev-dependencies") or {}
    if len(deps) > 3:
        raise AssertionError(f"Cargo.toml has {len(deps)} deps > 3")
    if len(dev_deps) != 0:
        raise AssertionError(f"Cargo.toml has dev-dependencies: {list(dev_deps)}")

    max_lines = 0
    forbidden_rs = (".unwrap(", ".expect(", "panic!(", "todo!(", "unimplemented!(", "#[allow(dead_code)]")
    for rs in sorted((ROOT / "src").rglob("*.rs")):
        txt = rs.read_text(encoding="utf-8")
        lines = txt.splitlines()
        max_lines = max(max_lines, len(lines))
        if len(lines) > 350:
            raise AssertionError(f"Law D line count > 350 in {rs}: {len(lines)}")
        for lineno, ln in enumerate(lines, 1):
            for pat in forbidden_rs:
                if pat in ln:
                    raise AssertionError(f"Law D forbidden {pat!r} in {rs}:{lineno}")
            if "unsafe" in ln and "forbid(unsafe_code)" not in ln:
                raise AssertionError(f"Law D forbidden unsafe in {rs}:{lineno}: {ln}")
    _ok(f"Law D passed: deps={len(deps)} dev_deps=0 max_src_lines={max_lines}")

    for gone in (ROOT / "deploy" / "v4", ROOT / "scripts" / ("vortex_alfa4_" + "telegram.py")):
        if gone.exists():
            raise AssertionError(f"V4 artifact must not exist: {gone}")

    scan_paths: list[Path] = [ROOT / "Cargo.toml", ROOT / "scripts" / "live_feeder_bybit.py", ROOT / "scripts" / "vortex_paper_ablation_web.py"]
    for sub in (ROOT / "src", ROOT / "deploy" / "v5", ROOT / "scripts" / "web_observatory", ROOT / "scripts" / "tools"):
        for p in sorted(sub.rglob("*")):
            if not p.is_file() or "__pycache__" in p.parts:
                continue
            if sub.name == "tools" and p.name not in ("test_v5_integration.py", "test_v5_web_observatory.py", "certify_v5_e2e.py"):
                continue
            scan_paths.append(p)
    for fp in scan_paths:
        for lineno, ln in enumerate(fp.read_text(encoding="utf-8").splitlines(), 1):
            if fp.name == "install_v5_tokio.sh" and (ln.startswith("V4_REPO_CHK=") or ln.startswith("V4_SVC_CHK=")):
                continue
            for tok in V4_FORBIDDEN:
                if tok in ln:
                    raise AssertionError(f"V4 residual {tok!r} in {fp}:{lineno}")
    _ok("Zero V4 residuals and V4 artifacts absent")

    enc_files: list[Path] = [ROOT / "Cargo.toml"]
    for sub, glb in ((ROOT / "src", "*.rs"), (ROOT / "tests", "*.rs"), (ROOT / "deploy" / "v5", "*"), (ROOT / "scripts", "*.py")):
        for p in sorted(sub.rglob(glb)):
            if p.is_file() and "__pycache__" not in p.parts:
                enc_files.append(p)
    for p in enc_files:
        raw = p.read_bytes()
        if raw.startswith(b"\xef\xbb\xbf"):
            raise AssertionError(f"UTF-8 BOM in {p}")
        if b"\r\n" in raw:
            raise AssertionError(f"CRLF line endings in {p}")
        raw.decode("utf-8")
    _ok(f"100% UTF-8 without BOM + LF across {len(enc_files)} files")

    pycaches = [p for p in ROOT.rglob("__pycache__") if ".git" not in p.parts and "target" not in p.parts]
    if pycaches:
        raise AssertionError(f"__pycache__ count != 0: {pycaches}")
    _ok("PYCACHE_COUNT == 0")

    node = shutil.which("node")
    if not node:
        raise AssertionError("node executable required for node --check")
    for label, html in (("dash", render_dashboard_html()), ("matrix", render_matrix_html()), ("legacy", render_legacy_html())):
        scripts = re.findall(r"<script\b[^>]*>(.*?)</script>", html, flags=re.IGNORECASE | re.DOTALL)
        if not scripts:
            raise AssertionError(f"no <script> found in {label}")
        for idx, js in enumerate(scripts):
            with tempfile.NamedTemporaryFile("w", suffix=".js", encoding="utf-8", delete=False) as tf:
                tf.write(js)
                tp = tf.name
            try:
                res = subprocess.run([node, "--check", tp], capture_output=True, text=True)
                if res.returncode != 0:
                    raise AssertionError(f"node --check failed for {label}[{idx}]: {res.stderr}")
            finally:
                os.unlink(tp)
    _ok("node --check passed on /, /matrix, /legacy JS")

    dl = ROOT / "data_local"
    if dl.exists():
        leftovers = [p for p in dl.iterdir() if p.name != ".gitkeep"]
        if leftovers:
            raise AssertionError(f"data_local not clean: {leftovers}")
    _ok("data_local/ clean")


def run_cert_b(smoke_secs: float) -> None:
    print(f"=== CERT B: {smoke_secs:.0f}s Live Smoke + 7x4 Engine + Web Observatory ===", flush=True)
    bin_path = _find_release_binary()
    with tempfile.TemporaryDirectory(prefix="v5_cert_b_") as tmp:
        td = Path(tmp)
        tape = td / "live_smoke.ndjson"
        vdir = td / "vault_smoke"
        pulses_j = td / "pulses.jsonl"
        sum_j = td / "summary.json"

        with tape.open("wb") as tf:
            proc_f = subprocess.run(
                [sys.executable, "-B", str(ROOT / "scripts" / "live_feeder_bybit.py"), "--universe", "m4", "--max-secs", str(smoke_secs), "--health-secs", "30"],
                stdout=tf, stderr=subprocess.PIPE, text=True, timeout=max(60, int(smoke_secs + 60)),
            )
        if proc_f.returncode != 0:
            raise AssertionError(f"live feeder rc={proc_f.returncode}: {proc_f.stderr}")
        health_lines = [ln.strip() for ln in proc_f.stderr.splitlines() if ln.strip().startswith("[feeder health]")]
        if not health_lines:
            raise AssertionError(f"missing [feeder health] line in stderr:\n{proc_f.stderr}")
        last_health = health_lines[-1]
        if "reconnects=(bybit:0,binance_bbo:0,binance_trade:0)" not in last_health:
            raise AssertionError(f"expected reconnects == 0 in final health line ({last_health!r}):\n{proc_f.stderr}")

        spec_syms, book_syms, oracle_syms = set(), set(), set()
        has_l5, has_fs = False, False
        for ln in tape.read_text(encoding="utf-8").splitlines():
            if not ln.strip():
                continue
            ev = json.loads(ln)
            tp, sym = ev.get("type"), ev.get("symbol")
            if tp == "Spec" and sym:
                spec_syms.add(sym)
            elif tp == "BookL2" and sym:
                book_syms.add(sym)
                if int(ev.get("bid_l5_e8") or 0) > 0 and int(ev.get("ask_l5_e8") or 0) > 0:
                    has_l5 = True
            elif tp in ("OracleBbo", "OracleTrade") and sym:
                oracle_syms.add(sym)
            elif tp == "feeder_status":
                has_fs = True
        if len(spec_syms) != 19 or len(book_syms) != 19 or len(oracle_syms) != 19:
            raise AssertionError(f"coverage != 19/19: spec={len(spec_syms)} book={len(book_syms)} oracle={len(oracle_syms)}")
        if not has_l5 or not has_fs:
            raise AssertionError(f"missing live BV-01/BV-06 signals: has_l5={has_l5} has_fs={has_fs}")
        _ok(f"Feeder live 19/19 active | {last_health} | BV-01 & feeder_status present")

        with tape.open("rb") as tf:
            proc_e = subprocess.run(
                [
                    str(bin_path), "paper-live-ablation", "--input", "-", "--rtt-ms", "4.0",
                    "--pulse-secs", "60", "--tiers", "100,200,1000,2000",
                    "--vault-dir", str(vdir), "--out-jsonl", str(pulses_j), "--summary-json", str(sum_j),
                    "--no-post-close-telemetry",
                ],
                stdin=tf, capture_output=True, text=True, timeout=120,
            )
        if proc_e.returncode != 0:
            raise AssertionError(f"engine rc={proc_e.returncode}: {proc_e.stderr}")
        summary = json.loads(sum_j.read_text(encoding="utf-8"))
        if summary["malformed_lines"] != 0 or summary["m_cum_v5"] != M_CUM_V5 or summary["global_max_abs_drift_e8"] != 0:
            raise AssertionError(f"bad summary metrics: {summary}")
        if len(summary["portfolios"]) != 28:
            raise AssertionError(f"expected 28 portfolios, got {len(summary['portfolios'])}")

        total_trades = 0
        fs_count = 0
        for arm, *_ in V5_ARMS:
            tp_f = vdir / arm / "trades.jsonl"
            if tp_f.is_file():
                for ln in tp_f.read_text(encoding="utf-8").splitlines():
                    if not ln.strip():
                        continue
                    tr = json.loads(ln)
                    total_trades += 1
                    if tr.get("symbol") == "BTCUSDT":
                        raise AssertionError(f"BTCUSDT traded in {arm}")
                    for k in ("entry_bid_l1_e8", "entry_ask_l1_e8", "entry_basis_bps", "entry_ofi_10s", "entry_hawkes_rho", "entry_spread_bps", "queue_wait_ms", "partial_fills", "l1_ratio_at_fill"):
                        if k not in tr:
                            raise AssertionError(f"missing sensor {k} in {arm}/trades.jsonl")
            ev_f = vdir / arm / "events.jsonl"
            evs = [json.loads(ln) for ln in ev_f.read_text(encoding="utf-8").splitlines() if ln.strip()] if ev_f.is_file() else []
            if any(e.get("event_type") == "post_close_update" for e in evs):
                raise AssertionError(f"post_close_update emitted with --no-post-close-telemetry in {arm}")
            arm_fs = [e for e in evs if e.get("event_type") == "feeder_status" and "engine_rss_kib" in e and "feeder_rss_kib" in e]
            if not arm_fs:
                raise AssertionError(f"missing feeder_status RSS event in {arm}")
            if arm == "EXP_00_CTRL":
                fs_count = len(arm_fs)

        m1m = [json.loads(ln) for ln in (vdir / "market_1m.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
        l5_rows = sum(1 for r in m1m for s in r.get("symbols", []) if (s.get("min_bid_l5_e8") or 0) > 0 and (s.get("min_ask_l5_e8") or 0) > 0)
        if l5_rows <= 0:
            raise AssertionError("BV-01 min_bid_l5_e8/min_ask_l5_e8 not > 0 in market_1m.jsonl")

        with _serve_vault(vdir) as base:
            for ep in ("/", "/matrix", "/legacy", "/health", "/api/status", "/api/audit", "/api/audit?format=text"):
                code, body = _http_get(f"{base}{ep}")
                if code != 200:
                    raise AssertionError(f"HTTP {code} on {ep}")
                if ep == "/api/status":
                    st = json.loads(body)
                    if st["matrix_dims"] != {"arms": 7, "tiers": 4, "portfolios": 28}:
                        raise AssertionError(f"bad matrix_dims: {st['matrix_dims']}")
                    for row in st["portfolios"]:
                        if abs(row["e_total_mtm_usd"] - (row["op_wallet_usd"] + row["upnl_usd"] + row["vault_locked_usd"])) >= 0.005:
                            raise AssertionError(f"double-count detected in {row}")
                if ep == "/api/audit?format=text":
                    txt = body.decode("utf-8")
                    if "M_cum_v5=6" not in txt or "DRIFT_E8: 0" not in txt or "MATRIZ 28 PORTAFOLIOS" not in txt:
                        raise AssertionError("audit text missing M_cum_v5=6 / DRIFT_E8: 0 / 28p")
        _ok(
            f"CERT B 180s Live Smoke PASS | events={summary['events_total']} specs={summary['specs_loaded']} "
            f"bybit=({summary['bybit_book_events']},{summary['bybit_trade_events']},{summary['bybit_funding_events']}) "
            f"binance=({summary['binance_bbo_events']},{summary['binance_trade_events']}) malformed={summary['malformed_lines']} "
            f"drift={summary['global_max_abs_drift_e8']} portfolios={len(summary['portfolios'])} trades={total_trades} "
            f"m1m_l5_rows={l5_rows} feeder_status={fs_count} web=200"
        )


def run_cert_c() -> None:
    print("=== CERT C: 4/4 Adversarial Chaos ===", flush=True)
    bin_path = _find_release_binary()

    # Chaos 1: Corrupt/truncated NDJSON + DECOYUSDT + BTCUSDT bursts
    with tempfile.TemporaryDirectory(prefix="v5_chaos1_") as tmp:
        td = Path(tmp)
        vdir, sum_j = td / "vault", td / "sum.json"
        payload = b"".join(_synthetic_open_position_tape(include_noise=True))
        r = subprocess.run(
            [str(bin_path), "paper-live-ablation", "--input", "-", "--rtt-ms", "2.0", "--pulse-secs", "60", "--tiers", "100,200,1000,2000", "--vault-dir", str(vdir), "--out-jsonl", str(td / "p.jsonl"), "--summary-json", str(sum_j), "--no-post-close-telemetry"],
            input=payload, capture_output=True, timeout=60,
        )
        if r.returncode != 0:
            raise AssertionError(f"Chaos 1 rc={r.returncode}: {r.stderr.decode('utf-8', 'replace')}")
        s = json.loads(sum_j.read_text(encoding="utf-8"))
        if s["malformed_lines"] <= 0 or s["global_max_abs_drift_e8"] != 0:
            raise AssertionError(f"Chaos 1 invariants failed: {s}")
        for arm, *_ in V5_ARMS:
            tf = vdir / arm / "trades.jsonl"
            if tf.is_file():
                for ln in tf.read_text(encoding="utf-8").splitlines():
                    if ln.strip() and json.loads(ln).get("symbol") in ("DECOYUSDT", "BTCUSDT"):
                        raise AssertionError(f"Chaos 1 traded DECOY/BTC in {arm}")
    _ok("Chaos 1 (corrupt NDJSON + DECOYUSDT + BTCUSDT burst) passed")

    # Chaos 2: Abrupt EOF with open positions in ALL 7 arms
    with tempfile.TemporaryDirectory(prefix="v5_chaos2_") as tmp:
        td = Path(tmp)
        vdir, sum_j = td / "vault", td / "sum.json"
        payload = b"".join(_synthetic_open_position_tape(include_noise=False))
        r = subprocess.run(
            [str(bin_path), "paper-live-ablation", "--input", "-", "--rtt-ms", "0.0", "--pulse-secs", "600", "--tiers", "100,200,1000,2000", "--vault-dir", str(vdir), "--out-jsonl", str(td / "p.jsonl"), "--summary-json", str(sum_j), "--no-post-close-telemetry"],
            input=payload, capture_output=True, timeout=60,
        )
        if r.returncode != 0:
            raise AssertionError(f"Chaos 2 rc={r.returncode}: {r.stderr.decode('utf-8', 'replace')}")
        s = json.loads(sum_j.read_text(encoding="utf-8"))
        if s["global_max_abs_drift_e8"] != 0:
            raise AssertionError(f"Chaos 2 drift != 0: {s['global_max_abs_drift_e8']}")
        if any(p["active_slots"] != 0 for p in s["portfolios"]):
            raise AssertionError("Chaos 2 left open positions at EOF")
        if not any((p.get("zombies_open") or 0) > 0 for p in s["portfolios"]):
            raise AssertionError("Chaos 2 expected zombies_open > 0 before close_all_eof_mtm")
        for arm, *_ in V5_ARMS:
            trs = [json.loads(ln) for ln in (vdir / arm / "trades.jsonl").read_text(encoding="utf-8").splitlines() if ln.strip()]
            if not any(t.get("exit_reason") == "EndOfStreamMtm" for t in trs):
                raise AssertionError(f"Chaos 2 missing EndOfStreamMtm in {arm}")
    _ok("Chaos 2 (abrupt EOF close_all_eof_mtm across 7/7 vaults) passed")

    # Chaos 3: Concurrent live engine + 4 HTTP observatory workers
    with tempfile.TemporaryDirectory(prefix="v5_chaos3_") as tmp:
        td = Path(tmp)
        vdir, sum_j = td / "vault", td / "sum.json"
        chunks = _synthetic_open_position_tape(include_noise=False)
        out_log, err_log = td / "chaos3.out", td / "chaos3.err"
        with out_log.open("wb") as out_fh, err_log.open("wb") as err_fh:
            proc = subprocess.Popen(
                [str(bin_path), "paper-live-ablation", "--input", "-", "--rtt-ms", "0.0", "--pulse-secs", "1", "--tiers", "100,200,1000,2000", "--vault-dir", str(vdir), "--out-jsonl", str(td / "p.jsonl"), "--summary-json", str(sum_j), "--no-post-close-telemetry"],
                stdin=subprocess.PIPE, stdout=out_fh, stderr=err_fh,
            )
            with _serve_vault(vdir) as base:
                stop = threading.Event()

                def _worker() -> None:
                    eps = ("/api/status", "/api/audit", "/api/audit?format=text", "/matrix", "/api/vault/EXP_00_CTRL/trades?tier=Tier100")
                    idx = 0
                    while not stop.is_set():
                        c, body = _http_get(f"{base}{eps[idx % len(eps)]}")
                        if c != 200:
                            raise AssertionError(f"Chaos 3 HTTP {c}")
                        if eps[idx % len(eps)].startswith("/api/") and "format=text" not in eps[idx % len(eps)]:
                            json.loads(body)
                        idx += 1
                        time.sleep(0.02)

                with ThreadPoolExecutor(max_workers=4) as pool:
                    futs = [pool.submit(_worker) for _ in range(4)]
                    try:
                        assert proc.stdin is not None
                        for ch in chunks:
                            proc.stdin.write(ch)
                            proc.stdin.flush()
                            time.sleep(0.04)
                        proc.stdin.close()
                        rc = proc.wait(timeout=30)
                        if rc != 0:
                            raise AssertionError(f"Chaos 3 engine rc={rc}: {err_log.read_text('utf-8', 'replace')}")
                        time.sleep(0.35)
                    finally:
                        stop.set()
                        for fu in futs:
                            fu.result()
                _, raw_st = _http_get(f"{base}/api/status")
                final_st = json.loads(raw_st)
                if final_st["status"] != "FINAL_SUMMARY" or final_st["global_max_abs_drift_e8"] != 0 or len(final_st["portfolios"]) != 28 or final_st["m_cum"] != M_CUM_V5:
                    raise AssertionError(f"Chaos 3 final convergence failed: {final_st['status']}")
    _ok("Chaos 3 (concurrent live engine + 4 HTTP workers -> FINAL_SUMMARY) passed")

    # Chaos 4: bash -n + install --dry-run + anti-cross lock + git archive/working-tree check
    bash = _find_bash()
    d5 = ROOT / "deploy" / "v5"
    for sh in ("run_v5_sprint.sh", "run_v5_web.sh", "install_v5_tokio.sh"):
        r = subprocess.run([bash, "-n", _bash_path(d5 / sh)], capture_output=True, text=True)
        if r.returncode != 0:
            raise AssertionError(f"Chaos 4 bash -n {sh}: {r.stderr}")
    clean_env = dict(os.environ, VORTEX_V4_REPO_CHECK="/tmp/__no_v4_repo__", VORTEX_V4_SVC_CHECK="/tmp/__no_v4_svc__")
    dry = subprocess.run([bash, _bash_path(d5 / "install_v5_tokio.sh"), "--dry-run", "--repo-dir", _bash_path(ROOT), "--skip-build"], capture_output=True, text=True, env=clean_env)
    if dry.returncode != 0:
        raise AssertionError(f"Chaos 4 install --dry-run failed: {dry.stderr}")
    with tempfile.TemporaryDirectory(prefix="v5_chaos4_lock_") as lock_d:
        lock_env = dict(clean_env, VORTEX_V4_REPO_CHECK=_bash_path(Path(lock_d)))
        blk = subprocess.run([bash, _bash_path(d5 / "install_v5_tokio.sh"), "--dry-run", "--repo-dir", _bash_path(ROOT), "--skip-build"], capture_output=True, text=True, env=lock_env)
        if blk.returncode == 0:
            raise AssertionError("Chaos 4 anti-cross lock must fail non-zero")
    arc = subprocess.run(["git", "archive", "--format=tar", "HEAD"], cwd=ROOT, capture_output=True)
    if arc.returncode != 0:
        raise AssertionError(f"Chaos 4 git archive failed: {arc.stderr.decode('utf-8', 'replace')}")
    with tarfile.open(fileobj=io.BytesIO(arc.stdout), mode="r:*") as tf:
        head_names = [m.name for m in tf.getmembers()]
    for bad_seg in (".env", "data_local/", "__pycache__/"):
        if any(bad_seg in n for n in head_names):
            raise AssertionError(f"Chaos 4 git archive HEAD contains forbidden path {bad_seg}")
    ls = subprocess.run(["git", "ls-files", "--cached", "--others", "--exclude-standard"], cwd=ROOT, capture_output=True, text=True)
    if ls.returncode != 0:
        raise AssertionError(f"Chaos 4 git ls-files failed: {ls.stderr}")
    wt_files = [ln.strip().replace("\\", "/") for ln in ls.stdout.splitlines() if ln.strip() and (ROOT / ln.strip()).is_file()]
    for n in wt_files:
        base = n.rsplit("/", 1)[-1]
        if base == ".env" or base.startswith(".env.") or base.endswith((".pem", ".key")) or any(d in n for d in ("data_local/", "deploy/" + "v4/", "__pycache__/")):
            raise AssertionError(f"Chaos 4 working tree contains forbidden path {n}")
    for nm in DEPLOY_FILES:
        if not (d5 / nm).is_file():
            raise AssertionError(f"Chaos 4 missing working-tree {d5 / nm}")
    _ok(f"Chaos 4 (deploy/v5 syntax, --dry-run, anti-cross lock, git archive & working-tree clean ({len(wt_files)} files)) passed")


def main() -> int:
    ap = argparse.ArgumentParser(description="V5 Sprint #01 E2E & Chaos Certifier")
    ap.add_argument("--full", action="store_true", help="Run CERT A + CERT B (live smoke) + CERT C (default)")
    ap.add_argument("--offline-only", action="store_true", help="Run CERT A + CERT C without live network smoke")
    ap.add_argument("--cert-a-only", action="store_true", help="Run static CERT A only (no binary or network)")
    ap.add_argument("--smoke-secs", type=float, default=180.0, help="CERT B live smoke duration in seconds (default 180)")
    args = ap.parse_args()

    run_cert_a()
    if args.cert_a_only:
        return 0
    if not args.offline_only:
        run_cert_b(args.smoke_secs)
    run_cert_c()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
