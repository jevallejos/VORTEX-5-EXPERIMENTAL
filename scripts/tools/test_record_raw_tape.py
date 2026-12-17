#!/usr/bin/env python3
"""Offline stdlib unittest suite for scripts/tools/record_raw_tape.py.

Pure Python 3 standard library (`unittest` + `unittest.mock`). Zero network calls.
All subprocess invocations spawn a temporary local fake feeder script with `-B`.
"""

from __future__ import annotations

from collections import namedtuple
import gzip
import hashlib
import json
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch

sys.dont_write_bytecode = True

TOOLS_DIR = Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import record_raw_tape as rec  # noqa: E402

DiskUsage = namedtuple("DiskUsage", ["total", "used", "free"])
GIB = 1024 ** 3
RECORDER_SCRIPT = TOOLS_DIR / "record_raw_tape.py"

FAKE_FEEDER_SOURCE = """\
#!/usr/bin/env python3
from __future__ import annotations
import argparse
import json
from pathlib import Path
import sys
import time

sys.dont_write_bytecode = True

def make_events(run_tag: str) -> list[dict]:
    return [
        {"type": "Spec", "recv_ns": 1, "exch_ns": 1, "symbol": "SOLUSDT", "tag": run_tag},
        {"type": "Spec", "recv_ns": 2, "exch_ns": 2, "symbol": "BTCUSDT"},
        {"type": "BookL2", "recv_ns": 10, "exch_ns": 10, "symbol": "SOLUSDT", "bids": [[100, 1]], "asks": [[101, 1]]},
        {"type": "BookL2", "recv_ns": 11, "exch_ns": 11, "symbol": "SOLUSDT", "bids": [[100, 2]], "asks": [[101, 1]]},
        {"type": "Trade", "recv_ns": 12, "exch_ns": 12, "symbol": "SOLUSDT", "side": "Long", "price_e8": 100, "qty_e8": 5},
        {"type": "FundingTick", "recv_ns": 13, "exch_ns": 13, "symbol": "SOLUSDT", "funding_rate": 0.0001, "next_funding_ns": 20, "mark_price_e8": 100, "is_settlement": False},
        {"type": "OracleBbo", "recv_ns": 14, "exch_ns": 14, "symbol": "BTCUSDT", "bid_e8": 900, "ask_e8": 901, "bid_qty_e8": 1, "ask_qty_e8": 1},
        {"type": "OracleTrade", "recv_ns": 15, "exch_ns": 15, "symbol": "BTCUSDT", "side": "Short", "price_e8": 900, "qty_e8": 2},
        {"type": "CustomHeartbeat", "recv_ns": 16},
    ]

def main() -> int:
    p = argparse.ArgumentParser()
    p.add_argument("--max-secs", type=float, default=0.0)
    p.add_argument("--mode", default="burst")
    p.add_argument("--tag", default="ok")
    p.add_argument("--ready-file", default="")
    p.add_argument("--extra-marker", default="")
    args = p.parse_args()

    out = sys.stdout.buffer
    events = make_events(args.tag)

    if args.extra_marker:
        Path(args.extra_marker).write_text(f"max_secs={args.max_secs};tag={args.tag}", encoding="utf-8")

    if args.mode == "burst":
        for ev in events:
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
        out.flush()
        return 0

    if args.mode == "malformed":
        for ev in events[:4]:
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
        out.write(b"{not_valid_json\\n")
        for ev in events[4:]:
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
        out.flush()
        return 0

    if args.mode == "stream_forever":
        idx = 0
        for ev in events[:4]:
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
            idx += 1
        out.flush()
        if args.ready_file:
            Path(args.ready_file).write_text("ready", encoding="utf-8")
        while True:
            ev = events[idx % len(events)]
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
            out.flush()
            idx += 1
            time.sleep(0.02)

    if args.mode == "hang_after_burst":
        for ev in events[:5]:
            out.write((json.dumps(ev, separators=(",", ":")) + "\\n").encode("utf-8"))
        out.flush()
        if args.ready_file:
            Path(args.ready_file).write_text("ready", encoding="utf-8")
        for _ in range(300):
            time.sleep(0.05)
        return 0

    return 2

if __name__ == "__main__":
    raise SystemExit(main())
"""


def write_fake_feeder(directory: Path) -> Path:
    """Create temporary local fake feeder Python script."""
    feeder_path = directory / "fake_feeder.py"
    feeder_path.write_text(FAKE_FEEDER_SOURCE, encoding="utf-8", newline="\n")
    return feeder_path


def run_cli(*cli_args: str) -> subprocess.CompletedProcess[str]:
    """Run record_raw_tape.py CLI with python -B (zero bytecode files)."""
    return subprocess.run(
        [sys.executable, "-B", str(RECORDER_SCRIPT), *cli_args],
        capture_output=True,
        text=True,
        timeout=30,
        check=False,
    )


class TestRecordRawTape(unittest.TestCase):
    """Offline tests for raw NDJSON tape recording and verification."""

    def test_01_gzip_recording_manifest_and_verify_cli(self) -> None:
        """Gzip recording produces valid .ndjson.gz, exact counts, sha256, and passes --verify."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_gz_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            out_dir = tdir / "tapes"
            marker = tdir / "forwarded_args.txt"

            proc = run_cli(
                "--out-dir",
                str(out_dir),
                "--min-free-gb",
                "0.01",
                "--max-secs",
                "12.5",
                "--feeder-script",
                str(feeder),
                "--feeder-arg=--mode",
                "--feeder-arg=burst",
                "--feeder-arg=--tag",
                "--feeder-arg=alpha",
                "--feeder-arg=--extra-marker",
                f"--feeder-arg={marker}",
            )
            self.assertEqual(proc.returncode, 0, msg=f"stderr={proc.stderr}")
            self.assertTrue(marker.is_file())
            self.assertEqual(marker.read_text(encoding="utf-8"), "max_secs=12.5;tag=alpha")

            tapes = list(out_dir.glob("raw_tape_*Z.ndjson.gz"))
            self.assertEqual(len(tapes), 1, msg=f"files={list(out_dir.iterdir())}")
            tape_path = tapes[0]
            meta_path = Path(f"{tape_path}.meta.json")
            self.assertTrue(meta_path.is_file())

            meta = json.loads(meta_path.read_text(encoding="utf-8"))
            self.assertEqual(meta["tape_file"], tape_path.name)
            self.assertTrue(meta["compressed"])
            self.assertEqual(meta["stop_reason"], "feeder_eof")
            self.assertEqual(meta["feeder_returncode"], 0)
            self.assertEqual(meta["events_total"], 9)
            self.assertEqual(meta["specs"], 2)
            self.assertEqual(meta["bybit_book"], 2)
            self.assertEqual(meta["bybit_trade"], 1)
            self.assertEqual(meta["bybit_funding"], 1)
            self.assertEqual(meta["binance_bbo"], 1)
            self.assertEqual(meta["binance_trade"], 1)
            self.assertEqual(meta["other_events"], 1)
            self.assertEqual(meta["malformed_lines"], 0)

            disk_bytes = tape_path.read_bytes()
            self.assertEqual(meta["file_bytes"], len(disk_bytes))
            self.assertEqual(meta["sha256"], hashlib.sha256(disk_bytes).hexdigest())
            raw_bytes = gzip.decompress(disk_bytes)
            self.assertEqual(meta["raw_bytes"], len(raw_bytes))
            self.assertEqual(meta["uncompressed_sha256"], hashlib.sha256(raw_bytes).hexdigest())

            ver = run_cli("--verify", str(tape_path))
            self.assertEqual(ver.returncode, 0, msg=f"stdout={ver.stdout}\nstderr={ver.stderr}")
            report = json.loads(ver.stdout)
            self.assertTrue(report["ok"])
            self.assertTrue(report["gzip_integrity_ok"])
            self.assertTrue(report["manifest_present"])
            self.assertTrue(report["manifest_ok"])
            self.assertEqual(report["events_total"], 9)
            self.assertEqual(report["malformed_lines"], 0)

    def test_02_no_gzip_plain_ndjson_and_verify(self) -> None:
        """--no-gzip writes plain .ndjson with matching sha256/uncompressed_sha256 and passes --verify."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_plain_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            out_dir = tdir / "tapes"

            proc = run_cli(
                "--out-dir",
                str(out_dir),
                "--no-gzip",
                "--min-free-gb",
                "0.01",
                "--feeder-script",
                str(feeder),
                "--feeder-arg=--mode",
                "--feeder-arg=burst",
            )
            self.assertEqual(proc.returncode, 0, msg=f"stderr={proc.stderr}")

            tapes = list(out_dir.glob("raw_tape_*Z.ndjson"))
            self.assertEqual(len(tapes), 1)
            tape_path = tapes[0]
            meta = json.loads(Path(f"{tape_path}.meta.json").read_text(encoding="utf-8"))

            self.assertFalse(meta["compressed"])
            self.assertEqual(meta["sha256"], meta["uncompressed_sha256"])
            self.assertEqual(meta["file_bytes"], meta["raw_bytes"])
            self.assertEqual(meta["events_total"], 9)
            self.assertEqual(meta["specs"], 2)

            ver = run_cli("--verify", str(tape_path))
            self.assertEqual(ver.returncode, 0, msg=ver.stdout)
            report = json.loads(ver.stdout)
            self.assertTrue(report["ok"])
            self.assertFalse(report["compressed"])
            self.assertTrue(report["manifest_ok"])

    def test_03a_min_free_gb_preflight_blocks_spawn_and_output(self) -> None:
        """Pre-flight disk shortage fails non-zero without spawning feeder or creating files."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_preflight_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            marker = tdir / "should_not_exist.txt"
            out_file = tdir / "nested" / "tape.ndjson.gz"

            with patch("shutil.disk_usage", return_value=DiskUsage(100 * GIB, 98 * GIB, 2 * GIB)):
                rc, manifest = rec.record_tape(
                    output=out_file,
                    compressed=True,
                    min_free_gb=5.0,
                    feeder_script=feeder,
                    feeder_args=["--mode", "burst", "--extra-marker", str(marker)],
                )

            self.assertNotEqual(rc, 0)
            self.assertEqual(manifest, {})
            self.assertFalse(out_file.exists())
            self.assertFalse(Path(f"{out_file}.meta.json").exists())
            self.assertFalse(marker.exists())

    def test_03b_min_free_gb_midstream_stops_cleanly_and_verifies(self) -> None:
        """Mid-stream disk shortage triggers stop_reason='min_free_gb' with valid closed gzip."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_diskguard_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            out_file = tdir / "guarded.ndjson.gz"

            # Call 1: pre-flight (OK), Call 2: after 3 lines (OK), Call 3+: after 6 lines (LOW!)
            responses = [
                DiskUsage(100 * GIB, 50 * GIB, 50 * GIB),
                DiskUsage(100 * GIB, 50 * GIB, 50 * GIB),
            ]
            low_disk = DiskUsage(100 * GIB, 99 * GIB, 1 * GIB)

            def fake_disk_usage(_path: object) -> DiskUsage:
                if responses:
                    return responses.pop(0)
                return low_disk

            with patch("shutil.disk_usage", side_effect=fake_disk_usage):
                rc = rec.main([
                    "--output",
                    str(out_file),
                    "--min-free-gb",
                    "5.0",
                    "--disk-check-every",
                    "3",
                    "--max-secs",
                    "30.0",
                    "--feeder-script",
                    str(feeder),
                    "--feeder-arg=--mode",
                    "--feeder-arg=stream_forever",
                ])

            self.assertEqual(rc, 0)
            self.assertTrue(out_file.is_file())
            meta = json.loads(Path(f"{out_file}.meta.json").read_text(encoding="utf-8"))
            self.assertEqual(meta["stop_reason"], "min_free_gb")
            self.assertEqual(meta["events_total"], 6)
            self.assertEqual(meta["malformed_lines"], 0)

            ver_code, report = rec.verify_tape(out_file)
            self.assertEqual(ver_code, 0, msg=report)
            self.assertTrue(report["ok"])
            self.assertTrue(report["gzip_integrity_ok"])
            self.assertTrue(report["manifest_ok"])

    def test_04_max_secs_and_simulated_signal_clean_gzip_shutdown(self) -> None:
        """Both --max-secs deadline and stop_event.set() close gzip trailer cleanly."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_stop_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)

            # 4a: --max-secs enforced by recorder while feeder sleeps past deadline
            max_secs_out = tdir / "deadline.ndjson.gz"
            ready_a = tdir / "ready_a.flag"
            with patch("shutil.disk_usage", return_value=DiskUsage(100 * GIB, 20 * GIB, 80 * GIB)):
                rc_a, meta_a = rec.record_tape(
                    output=max_secs_out,
                    compressed=True,
                    max_secs=0.4,
                    min_free_gb=5.0,
                    feeder_script=feeder,
                    feeder_args=["--mode", "hang_after_burst", "--ready-file", str(ready_a)],
                )
            self.assertEqual(rc_a, 0)
            self.assertEqual(meta_a["stop_reason"], "max_secs")
            self.assertGreaterEqual(meta_a["events_total"], 5)
            ver_a, rep_a = rec.verify_tape(max_secs_out)
            self.assertEqual(ver_a, 0, msg=rep_a)
            self.assertTrue(rep_a["gzip_integrity_ok"])

            # 4b: simulated signal via stop_event.set() while feeder is idle/blocked
            sig_out = tdir / "signal.ndjson.gz"
            ready_b = tdir / "ready_b.flag"
            stop_ev = threading.Event()

            def trigger_signal() -> None:
                deadline = time.monotonic() + 5.0
                while time.monotonic() < deadline:
                    if ready_b.exists():
                        time.sleep(0.15)
                        break
                    time.sleep(0.02)
                stop_ev.set()

            trigger_thread = threading.Thread(target=trigger_signal, daemon=True)
            trigger_thread.start()
            with patch("shutil.disk_usage", return_value=DiskUsage(100 * GIB, 20 * GIB, 80 * GIB)):
                rc_b, meta_b = rec.record_tape(
                    output=sig_out,
                    compressed=True,
                    max_secs=30.0,
                    min_free_gb=5.0,
                    feeder_script=feeder,
                    feeder_args=["--mode", "hang_after_burst", "--ready-file", str(ready_b)],
                    stop_event=stop_ev,
                )
            trigger_thread.join(timeout=2.0)

            self.assertEqual(rc_b, 0)
            self.assertEqual(meta_b["stop_reason"], "signal")
            self.assertEqual(meta_b["events_total"], 5)
            ver_b, rep_b = rec.verify_tape(sig_out)
            self.assertEqual(ver_b, 0, msg=rep_b)
            self.assertTrue(rep_b["gzip_integrity_ok"])
            self.assertTrue(rep_b["manifest_ok"])

    def test_05_verify_failures_on_corruption_and_tampering(self) -> None:
        """--verify exits non-zero on truncated .ndjson.gz, malformed JSON, and tampered manifest sha256."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_verify_fail_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            base_gz = tdir / "valid.ndjson.gz"

            with patch("shutil.disk_usage", return_value=DiskUsage(100 * GIB, 20 * GIB, 80 * GIB)):
                rc, base_meta = rec.record_tape(
                    output=base_gz,
                    compressed=True,
                    min_free_gb=5.0,
                    feeder_script=feeder,
                    feeder_args=["--mode", "burst"],
                )
            self.assertEqual(rc, 0)
            valid_gz_bytes = base_gz.read_bytes()

            # 5a: truncated .ndjson.gz (missing gzip trailer)
            trunc_gz = tdir / "truncated.ndjson.gz"
            trunc_gz.write_bytes(valid_gz_bytes[:-6])
            ver_trunc = run_cli("--verify", str(trunc_gz))
            self.assertNotEqual(ver_trunc.returncode, 0)
            rep_trunc = json.loads(ver_trunc.stdout)
            self.assertFalse(rep_trunc["ok"])
            self.assertFalse(rep_trunc["gzip_integrity_ok"])

            # 5a-ii: empty 0-byte .ndjson.gz must also fail
            empty_gz = tdir / "empty.ndjson.gz"
            empty_gz.write_bytes(b"")
            ver_empty = run_cli("--verify", str(empty_gz))
            self.assertNotEqual(ver_empty.returncode, 0)
            self.assertFalse(json.loads(ver_empty.stdout)["gzip_integrity_ok"])

            # 5b: malformed JSON line / invalid UTF-8 inside plain .ndjson and .ndjson.gz
            bad_plain = tdir / "bad.ndjson"
            bad_plain.write_bytes(b'{"type":"Spec"}\n{"broken": \n[1,2,3]\n\xff\xfe\n')
            ver_bad_plain = run_cli("--verify", str(bad_plain))
            self.assertNotEqual(ver_bad_plain.returncode, 0)
            rep_bad_plain = json.loads(ver_bad_plain.stdout)
            self.assertFalse(rep_bad_plain["ok"])
            self.assertEqual(rep_bad_plain["malformed_lines"], 3)
            self.assertEqual(rep_bad_plain["specs"], 1)

            bad_gz = tdir / "bad_line.ndjson.gz"
            with gzip.open(bad_gz, "wb") as gz_out:
                gz_out.write(b'{"type":"Spec"}\nNOT_JSON\n')
            ver_bad_gz = run_cli("--verify", str(bad_gz))
            self.assertNotEqual(ver_bad_gz.returncode, 0)
            rep_bad_gz = json.loads(ver_bad_gz.stdout)
            self.assertFalse(rep_bad_gz["ok"])
            self.assertTrue(rep_bad_gz["gzip_integrity_ok"])
            self.assertEqual(rep_bad_gz["malformed_lines"], 1)

            # 5c: tampered manifest sha256 and tampered manifest event count
            tampered_gz = tdir / "tampered.ndjson.gz"
            tampered_gz.write_bytes(valid_gz_bytes)
            tampered_meta = dict(base_meta)
            tampered_meta["tape_file"] = tampered_gz.name
            tampered_meta["sha256"] = "0" * 64
            Path(f"{tampered_gz}.meta.json").write_text(
                json.dumps(tampered_meta, indent=2) + "\n",
                encoding="utf-8",
                newline="\n",
            )
            ver_tampered = run_cli("--verify", str(tampered_gz))
            self.assertNotEqual(ver_tampered.returncode, 0)
            rep_tampered = json.loads(ver_tampered.stdout)
            self.assertFalse(rep_tampered["ok"])
            self.assertTrue(rep_tampered["manifest_present"])
            self.assertFalse(rep_tampered["manifest_ok"])

            tampered_count_meta = dict(base_meta)
            tampered_count_meta["tape_file"] = tampered_gz.name
            tampered_count_meta["specs"] = 999
            Path(f"{tampered_gz}.meta.json").write_text(
                json.dumps(tampered_count_meta, indent=2) + "\n",
                encoding="utf-8",
                newline="\n",
            )
            ver_tampered_cnt = run_cli("--verify", str(tampered_gz))
            self.assertNotEqual(ver_tampered_cnt.returncode, 0)
            self.assertFalse(json.loads(ver_tampered_cnt.stdout)["manifest_ok"])

            # 5d: non-existent file fails cleanly with JSON report
            ver_missing = run_cli("--verify", str(tdir / "does_not_exist.ndjson.gz"))
            self.assertNotEqual(ver_missing.returncode, 0)
            self.assertFalse(json.loads(ver_missing.stdout)["ok"])

    def test_06_malformed_line_from_feeder_recorded_and_rejected_by_verify(self) -> None:
        """Malformed feeder stdout line sets malformed_lines==1 in manifest and fails --verify."""
        with tempfile.TemporaryDirectory(prefix="va4_tape_malformed_") as tmp:
            tdir = Path(tmp)
            feeder = write_fake_feeder(tdir)
            out_file = tdir / "with_malformed.ndjson.gz"

            proc = run_cli(
                "--output",
                str(out_file),
                "--min-free-gb",
                "0.01",
                "--feeder-script",
                str(feeder),
                "--feeder-arg=--mode",
                "--feeder-arg=malformed",
            )
            self.assertEqual(proc.returncode, 0, msg=proc.stderr)

            meta = json.loads(Path(f"{out_file}.meta.json").read_text(encoding="utf-8"))
            self.assertEqual(meta["malformed_lines"], 1)
            self.assertEqual(meta["events_total"], 9)

            ver = run_cli("--verify", str(out_file))
            self.assertNotEqual(ver.returncode, 0)
            report = json.loads(ver.stdout)
            self.assertFalse(report["ok"])
            self.assertEqual(report["malformed_lines"], 1)
            self.assertTrue(report["manifest_ok"])

    def test_07_signal_handler_install_invoke_and_restore(self) -> None:
        """Signal handlers trigger stop_event cleanly and restore prior handlers."""
        ev = threading.Event()
        sigint_before = signal.getsignal(signal.SIGINT)
        sigterm_before = signal.getsignal(signal.SIGTERM)
        sigbreak = getattr(signal, "SIGBREAK", None)
        sigbreak_before = signal.getsignal(sigbreak) if sigbreak is not None else None

        prev = rec._install_signal_handlers(ev)
        try:
            handler = signal.getsignal(signal.SIGINT)
            self.assertTrue(callable(handler))
            handler(signal.SIGINT, None)
            self.assertTrue(ev.is_set())
        finally:
            rec._restore_signal_handlers(prev)

        self.assertEqual(signal.getsignal(signal.SIGINT), sigint_before)
        self.assertEqual(signal.getsignal(signal.SIGTERM), sigterm_before)
        if sigbreak is not None:
            self.assertEqual(signal.getsignal(sigbreak), sigbreak_before)


if __name__ == "__main__":
    unittest.main(verbosity=2)
