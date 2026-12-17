#!/usr/bin/env python3
"""Pure-stdlib NDJSON raw market tape recorder & offline integrity verifier.

Captures stdout NDJSON lines from `scripts/live_feeder_bybit.py` into a
streaming `.ndjson.gz` (or `--no-gzip` `.ndjson`) tape file alongside a sibling
`<output>.meta.json` manifest, with pre-flight and periodic disk-space checks,
deadline enforcement, and graceful signal handling that preserves the gzip
trailer.

Offline `--verify <PATH>` validates gzip stream completeness, UTF-8 / JSON
dict lines, event counts, SHA-256 digests, and sibling `.meta.json` parity.
Zero third-party dependencies.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
from datetime import datetime, timezone
import gzip
import hashlib
import json
from pathlib import Path
import queue
import shutil
import signal
import subprocess
import sys
import threading
import time
from typing import Any, BinaryIO, NoReturn
import zlib

sys.dont_write_bytecode = True

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_OUT_DIR = Path("data_local") / "tapes"
DEFAULT_FEEDER_SCRIPT = REPO_ROOT / "scripts" / "live_feeder_bybit.py"
GIB = 1024 ** 3
QUEUE_MAXSIZE = 4096
DISK_CHECK_INTERVAL_SECS = 2.0
STREAM_FLUSH_INTERVAL_SECS = 5.0
FEEDER_TERMINATE_TIMEOUT_SECS = 3.0
GZIP_COMPRESS_LEVEL = 6
HASH_CHUNK_BYTES = 1024 * 1024

EVENT_TYPE_FIELDS: dict[str, str] = {
    "Spec": "specs",
    "BookL2": "bybit_book",
    "Trade": "bybit_trade",
    "FundingTick": "bybit_funding",
    "OracleBbo": "binance_bbo",
    "OracleTrade": "binance_trade",
}

COUNT_FIELDS: tuple[str, ...] = (
    "events_total",
    "specs",
    "bybit_book",
    "bybit_trade",
    "bybit_funding",
    "binance_bbo",
    "binance_trade",
    "other_events",
    "malformed_lines",
)

_EOF = object()


def _reject_json_constant(value: str) -> NoReturn:
    """Reject non-standard NaN/Infinity tokens to match RFC 8259 / serde_json."""
    raise ValueError(f"non-standard JSON constant: {value}")


def _is_strict_int(value: object) -> bool:
    """Return True iff value is an int and not a bool."""
    return isinstance(value, int) and not isinstance(value, bool)


def _fmt_utc_iso(dt_obj: datetime) -> str:
    """Format UTC datetime in compact ISO-8601 Z representation."""
    return dt_obj.astimezone(timezone.utc).isoformat(timespec="milliseconds").replace("+00:00", "Z")


@dataclass
class EventCounters:
    """Line-by-line event classification counters for NDJSON tapes."""

    events_total: int = 0
    specs: int = 0
    bybit_book: int = 0
    bybit_trade: int = 0
    bybit_funding: int = 0
    binance_bbo: int = 0
    binance_trade: int = 0
    other_events: int = 0
    malformed_lines: int = 0

    def consume_line(self, raw_line: bytes) -> None:
        """Validate UTF-8 + JSON dict line and update counters."""
        try:
            text = raw_line.decode("utf-8")
        except UnicodeDecodeError:
            self.malformed_lines += 1
            return

        stripped = text.strip()
        if not stripped:
            return

        try:
            obj = json.loads(stripped, parse_constant=_reject_json_constant)
        except ValueError:
            self.malformed_lines += 1
            return

        if not isinstance(obj, dict):
            self.malformed_lines += 1
            return

        self.events_total += 1
        ev_type = obj.get("type")
        bucket = EVENT_TYPE_FIELDS.get(ev_type) if isinstance(ev_type, str) else None
        if bucket is not None:
            setattr(self, bucket, getattr(self, bucket) + 1)
        else:
            self.other_events += 1

    def as_dict(self) -> dict[str, int]:
        """Return counts in canonical manifest field order."""
        return {field: int(getattr(self, field)) for field in COUNT_FIELDS}


class _HashingSink:
    """Binary stream wrapper tracking exact bytes written and on-disk SHA-256."""

    def __init__(self, fh: BinaryIO) -> None:
        self._fh = fh
        self._hasher = hashlib.sha256()
        self.bytes_written = 0

    def write(self, data: bytes | bytearray | memoryview) -> int:
        view = memoryview(data)
        self._hasher.update(view)
        written = self._fh.write(view)
        self.bytes_written += len(view)
        return written

    def flush(self) -> None:
        self._fh.flush()

    def sha256_hex(self) -> str:
        return self._hasher.hexdigest()


def _existing_probe_dir(path: Path) -> Path:
    """Walk upward from path to the nearest existing ancestor for disk_usage."""
    cur = path.resolve()
    while not cur.exists():
        parent = cur.parent
        if parent == cur:
            break
        cur = parent
    return cur


def _check_disk_space(probe_path: Path, min_free_gb: float, phase: str) -> bool:
    """Check free disk space via shutil.disk_usage; log on deficit."""
    if min_free_gb <= 0.0:
        return True
    usage = shutil.disk_usage(probe_path)
    free_bytes = int(usage.free if hasattr(usage, "free") else usage[2])
    if free_bytes >= min_free_gb * float(GIB):
        return True
    free_gb = free_bytes / float(GIB)
    level = "error" if phase == "pre-flight" else "warn"
    suffix = "" if phase == "pre-flight" else "; stopping cleanly"
    print(
        f"[recorder {level}] insufficient disk space ({phase}): "
        f"free={free_gb:.2f} GiB < min_free_gb={min_free_gb:.2f} GiB{suffix}",
        file=sys.stderr,
        flush=True,
    )
    return False


def _stdout_reader_worker(
    stdout: BinaryIO,
    out_queue: queue.Queue[object],
    reader_stop: threading.Event,
) -> None:
    """Daemon worker reading binary lines from feeder stdout into a bounded queue."""
    try:
        while not reader_stop.is_set():
            line = stdout.readline()
            if not line:
                break
            while not reader_stop.is_set():
                try:
                    out_queue.put(line, timeout=0.2)
                    break
                except queue.Full:
                    continue
    except (OSError, ValueError):
        pass
    finally:
        while not reader_stop.is_set():
            try:
                out_queue.put(_EOF, timeout=0.2)
                break
            except queue.Full:
                continue


def _terminate_feeder(proc: subprocess.Popen[bytes]) -> int:
    """Terminate feeder gracefully, falling back to kill after 3s."""
    if proc.poll() is None:
        try:
            proc.terminate()
        except OSError:
            pass
        try:
            return proc.wait(timeout=FEEDER_TERMINATE_TIMEOUT_SECS)
        except subprocess.TimeoutExpired:
            try:
                proc.kill()
            except OSError:
                pass
            try:
                return proc.wait(timeout=FEEDER_TERMINATE_TIMEOUT_SECS)
            except subprocess.TimeoutExpired:
                return proc.returncode if proc.returncode is not None else -1
    return proc.wait()


def _install_signal_handlers(stop_event: threading.Event) -> dict[int, Any]:
    """Install SIGINT/SIGTERM/(SIGBREAK) handlers setting stop_event on main thread."""
    previous: dict[int, Any] = {}
    if threading.current_thread() is not threading.main_thread():
        return previous

    def _on_signal(_signum: int, _frame: object) -> None:
        stop_event.set()

    for sig_name in ("SIGINT", "SIGTERM", "SIGBREAK"):
        sig = getattr(signal, sig_name, None)
        if sig is None:
            continue
        try:
            previous[sig] = signal.getsignal(sig)
            signal.signal(sig, _on_signal)
        except (ValueError, OSError):
            pass
    return previous


def _restore_signal_handlers(previous: dict[int, Any]) -> None:
    """Restore previous signal handlers on the main thread."""
    if threading.current_thread() is not threading.main_thread():
        return
    for sig, handler in previous.items():
        try:
            signal.signal(sig, handler)
        except (ValueError, OSError):
            pass


def _resolve_output_path(
    out_dir: Path,
    output: Path | None,
    compressed: bool,
    started_dt: datetime,
) -> Path:
    """Determine target tape file path."""
    if output is not None:
        return output
    stamp = started_dt.strftime("%Y%m%dT%H%M%SZ")
    ext = ".ndjson.gz" if compressed else ".ndjson"
    return out_dir / f"raw_tape_{stamp}{ext}"


def _run_capture_loop(
    line_queue: queue.Queue[object],
    stream_writer: Any,
    counters: EventCounters,
    raw_hasher: Any,
    *,
    stop_event: threading.Event,
    probe_dir: Path,
    started_mono: float,
    max_secs: float,
    min_free_gb: float,
    disk_check_every: int,
) -> tuple[str, int]:
    """Drain queued stdout lines until signal, deadline, low disk, or EOF."""
    deadline_mono = (started_mono + max_secs) if max_secs > 0.0 else None
    last_disk_check = started_mono
    last_flush = started_mono
    lines_since_check = 0
    raw_bytes = 0

    while True:
        now = time.monotonic()
        if stop_event.is_set():
            return "signal", raw_bytes
        if deadline_mono is not None and now >= deadline_mono:
            return "max_secs", raw_bytes
        if min_free_gb > 0.0 and (now - last_disk_check) >= DISK_CHECK_INTERVAL_SECS:
            last_disk_check = now
            lines_since_check = 0
            if not _check_disk_space(probe_dir, min_free_gb, "mid-stream"):
                return "min_free_gb", raw_bytes

        wait_timeout = 0.2
        if deadline_mono is not None:
            remaining = deadline_mono - now
            if remaining <= 0.0:
                return "max_secs", raw_bytes
            wait_timeout = min(wait_timeout, remaining)

        try:
            item = line_queue.get(timeout=wait_timeout)
        except queue.Empty:
            continue

        if item is _EOF:
            if stop_event.is_set():
                return "signal", raw_bytes
            if deadline_mono is not None and time.monotonic() >= deadline_mono:
                return "max_secs", raw_bytes
            return "feeder_eof", raw_bytes

        if not isinstance(item, bytes):
            continue

        stream_writer.write(item)
        raw_bytes += len(item)
        raw_hasher.update(item)
        counters.consume_line(item)
        lines_since_check += 1

        now_after = time.monotonic()
        if min_free_gb > 0.0 and (
            lines_since_check >= disk_check_every
            or (now_after - last_disk_check) >= DISK_CHECK_INTERVAL_SECS
        ):
            last_disk_check = now_after
            lines_since_check = 0
            if not _check_disk_space(probe_dir, min_free_gb, "mid-stream"):
                return "min_free_gb", raw_bytes

        if (now_after - last_flush) >= STREAM_FLUSH_INTERVAL_SECS:
            stream_writer.flush()
            last_flush = now_after


def record_tape(
    *,
    out_dir: Path = DEFAULT_OUT_DIR,
    output: Path | None = None,
    compressed: bool = True,
    max_secs: float = 36000.0,
    min_free_gb: float = 5.0,
    disk_check_every: int = 500,
    feeder_script: Path = DEFAULT_FEEDER_SCRIPT,
    feeder_args: list[str] | None = None,
    universe: str | None = None,
    symbols: str | None = None,
    stop_event: threading.Event | None = None,
) -> tuple[int, dict[str, Any]]:
    """Run feeder subprocess and record NDJSON tape + sibling .meta.json manifest."""
    if max_secs < 0.0 or min_free_gb < 0.0 or disk_check_every < 1:
        print(
            "[recorder error] invalid numeric option: require max_secs>=0, min_free_gb>=0, disk_check_every>=1",
            file=sys.stderr,
            flush=True,
        )
        return 2, {}
    if universe is not None and universe not in ("v4", "v13", "v12"):
        print(
            f"[recorder error] invalid universe: {universe!r} (expected 'v4', 'v13', or 'v12')",
            file=sys.stderr,
            flush=True,
        )
        return 2, {}

    feeder_path = Path(feeder_script)
    if not feeder_path.is_file():
        print(f"[recorder error] feeder script not found: {feeder_path}", file=sys.stderr, flush=True)
        return 1, {}

    started_dt = datetime.now(timezone.utc)
    output_path = _resolve_output_path(Path(out_dir), output, compressed, started_dt)
    if output_path.exists() and output_path.is_dir():
        print(f"[recorder error] output path is a directory: {output_path}", file=sys.stderr, flush=True)
        return 1, {}

    probe_dir = _existing_probe_dir(output_path.parent)
    try:
        if not _check_disk_space(probe_dir, min_free_gb, "pre-flight"):
            return 1, {}
    except OSError as exc:
        print(f"[recorder error] failed to query disk usage at {probe_dir}: {exc}", file=sys.stderr, flush=True)
        return 1, {}

    symbols_clean = symbols.strip() if symbols is not None else ""
    manifest_universe = (
        universe if universe is not None else ("custom" if symbols_clean else "v4")
    )
    forwarded_universe_args: list[str] = []
    if universe is not None:
        forwarded_universe_args.extend(["--universe", universe])
    if symbols is not None and symbols_clean:
        forwarded_universe_args.extend(["--symbols", symbols])

    active_stop = stop_event if stop_event is not None else threading.Event()
    cmd = [
        sys.executable,
        "-B",
        str(feeder_path),
        "--max-secs",
        str(max_secs),
        *forwarded_universe_args,
        *(feeder_args or []),
    ]

    prev_signals = _install_signal_handlers(active_stop)
    started_mono = time.monotonic()
    print(
        f"[recorder] starting feeder={feeder_path} output={output_path} "
        f"compressed={compressed} universe={manifest_universe} "
        f"max_secs={max_secs} min_free_gb={min_free_gb}",
        file=sys.stderr,
        flush=True,
    )

    try:
        proc = subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=None)
    except OSError as exc:
        _restore_signal_handlers(prev_signals)
        print(f"[recorder error] failed to launch feeder: {exc}", file=sys.stderr, flush=True)
        return 1, {}

    raw_fh: BinaryIO | None = None
    gz_fh: gzip.GzipFile | None = None
    sink: _HashingSink | None = None
    reader_stop = threading.Event()
    reader_thread: threading.Thread | None = None

    counters = EventCounters()
    raw_hasher = hashlib.sha256()
    raw_bytes = 0
    stop_reason = "feeder_eof"
    feeder_returncode = -1

    try:
        if proc.stdout is None:
            raise RuntimeError("feeder stdout pipe unavailable")

        output_path.parent.mkdir(parents=True, exist_ok=True)
        raw_fh = open(output_path, "wb")
        sink = _HashingSink(raw_fh)
        stream_writer: Any
        if compressed:
            gz_fh = gzip.GzipFile(
                filename=output_path.name,
                mode="wb",
                compresslevel=GZIP_COMPRESS_LEVEL,
                fileobj=sink,
            )
            stream_writer = gz_fh
        else:
            stream_writer = sink

        line_queue: queue.Queue[object] = queue.Queue(maxsize=QUEUE_MAXSIZE)
        reader_thread = threading.Thread(
            target=_stdout_reader_worker,
            args=(proc.stdout, line_queue, reader_stop),
            name="tape-stdout-reader",
            daemon=True,
        )
        reader_thread.start()

        stop_reason, raw_bytes = _run_capture_loop(
            line_queue,
            stream_writer,
            counters,
            raw_hasher,
            stop_event=active_stop,
            probe_dir=probe_dir,
            started_mono=started_mono,
            max_secs=max_secs,
            min_free_gb=min_free_gb,
            disk_check_every=disk_check_every,
        )
    except KeyboardInterrupt:
        stop_reason = "signal"
    finally:
        feeder_returncode = _terminate_feeder(proc)
        reader_stop.set()
        if reader_thread is not None:
            reader_thread.join(timeout=1.0)
        if proc.stdout is not None and (reader_thread is None or not reader_thread.is_alive()):
            try:
                proc.stdout.close()
            except (OSError, ValueError):
                pass
        if gz_fh is not None:
            try:
                gz_fh.close()
            except OSError as exc:
                print(f"[recorder error] failed closing gzip stream: {exc}", file=sys.stderr, flush=True)
        if raw_fh is not None:
            for op in (raw_fh.flush, raw_fh.close):
                try:
                    op()
                except OSError:
                    pass
        _restore_signal_handlers(prev_signals)

    finished_dt = datetime.now(timezone.utc)
    duration_secs = round(max(0.0, time.monotonic() - started_mono), 6)
    file_bytes = output_path.stat().st_size if output_path.is_file() else 0
    file_sha256 = sink.sha256_hex() if sink is not None else hashlib.sha256(b"").hexdigest()
    uncompressed_sha256 = raw_hasher.hexdigest()

    manifest: dict[str, Any] = {
        "tape_file": output_path.name,
        "compressed": bool(compressed),
        "universe": manifest_universe,
        **({"symbols": symbols_clean} if symbols_clean else {}),
        "started_utc": _fmt_utc_iso(started_dt),
        "finished_utc": _fmt_utc_iso(finished_dt),
        "duration_secs": duration_secs,
        "stop_reason": stop_reason,
        "feeder_returncode": feeder_returncode,
        **counters.as_dict(),
        "raw_bytes": raw_bytes,
        "file_bytes": file_bytes,
        "sha256": file_sha256,
        "uncompressed_sha256": uncompressed_sha256,
    }

    meta_path = Path(f"{output_path}.meta.json")
    with open(meta_path, "w", encoding="utf-8", newline="\n") as meta_fh:
        meta_fh.write(json.dumps(manifest, indent=2, ensure_ascii=True) + "\n")

    print(
        f"[recorder] finished reason={stop_reason} feeder_rc={feeder_returncode} "
        f"events={counters.events_total} malformed={counters.malformed_lines} "
        f"file_bytes={file_bytes} raw_bytes={raw_bytes} sha256={file_sha256}",
        file=sys.stderr,
        flush=True,
    )
    if stop_reason == "feeder_eof" and feeder_returncode != 0:
        return 1, manifest
    return 0, manifest


def _hash_file_sha256(path: Path) -> tuple[int, str]:
    """Compute file byte size and SHA-256 hex digest in streaming chunks."""
    hasher = hashlib.sha256()
    total = 0
    with open(path, "rb") as fh:
        while True:
            chunk = fh.read(HASH_CHUNK_BYTES)
            if not chunk:
                break
            hasher.update(chunk)
            total += len(chunk)
    return total, hasher.hexdigest()


def _load_manifest(meta_path: Path) -> tuple[bool, dict[str, Any] | None, str | None]:
    """Load optional sibling .meta.json manifest."""
    if not meta_path.exists():
        return False, None, None
    if not meta_path.is_file():
        return True, None, f"manifest path is not a regular file: {meta_path}"
    try:
        obj = json.loads(meta_path.read_text(encoding="utf-8"), parse_constant=_reject_json_constant)
    except (OSError, UnicodeDecodeError, ValueError) as exc:
        return True, None, f"failed to parse manifest {meta_path}: {exc}"
    if not isinstance(obj, dict):
        return True, None, f"manifest must be a JSON object: {meta_path}"
    return True, obj, None


def _detect_verify_gzip(tape_path: Path, meta: dict[str, Any] | None) -> bool:
    """Detect whether verify target is gzipped from extension, manifest, or magic bytes."""
    lower = tape_path.name.lower()
    if lower.endswith(".gz"):
        return True
    if lower.endswith(".ndjson") or lower.endswith(".jsonl"):
        return False
    if meta is not None and isinstance(meta.get("compressed"), bool):
        return bool(meta["compressed"])
    try:
        with open(tape_path, "rb") as fh:
            return fh.read(2) == b"\x1f\x8b"
    except OSError:
        return False


def _validate_manifest_against_scan(
    meta_obj: dict[str, Any],
    *,
    file_sha256: str,
    uncompressed_sha256: str,
    is_gzip: bool,
    file_bytes: int,
    raw_bytes: int,
    counts: dict[str, int],
) -> list[str]:
    """Verify manifest fields match scanned tape digests, sizes, and counts."""
    errs: list[str] = []
    if meta_obj.get("sha256") != file_sha256:
        errs.append(f"manifest sha256 mismatch: expected {meta_obj.get('sha256')!r}, got {file_sha256!r}")
    if "uncompressed_sha256" in meta_obj and meta_obj.get("uncompressed_sha256") != uncompressed_sha256:
        errs.append(
            f"manifest uncompressed_sha256 mismatch: "
            f"expected {meta_obj.get('uncompressed_sha256')!r}, got {uncompressed_sha256!r}"
        )
    if "compressed" in meta_obj:
        if not isinstance(meta_obj["compressed"], bool) or meta_obj["compressed"] != is_gzip:
            errs.append(f"manifest compressed mismatch: expected {meta_obj.get('compressed')!r}, got {is_gzip!r}")
    for size_key, actual_size in (("file_bytes", file_bytes), ("raw_bytes", raw_bytes)):
        if size_key in meta_obj:
            val = meta_obj[size_key]
            if not _is_strict_int(val) or val != actual_size:
                errs.append(f"manifest {size_key} mismatch: expected {val!r}, got {actual_size}")
    for key in COUNT_FIELDS:
        val = meta_obj.get(key)
        if not _is_strict_int(val) or val != counts[key]:
            errs.append(f"manifest {key} mismatch: expected {val!r}, got {counts[key]}")
    return errs


def verify_tape(tape_path: Path) -> tuple[int, dict[str, Any]]:
    """Verify tape integrity, NDJSON UTF-8/JSON lines, digests, and sibling manifest."""
    path = Path(tape_path)
    meta_path = Path(f"{path}.meta.json")

    if not path.exists() or not path.is_file():
        err = f"tape file not found: {path}" if not path.exists() else f"tape path is not a regular file: {path}"
        return 1, {
            "ok": False,
            "tape_file": path.name,
            "path": str(path),
            "compressed": path.name.lower().endswith(".gz"),
            **EventCounters().as_dict(),
            "raw_bytes": 0,
            "file_bytes": 0,
            "sha256": None,
            "uncompressed_sha256": None,
            "gzip_integrity_ok": False,
            "manifest_path": str(meta_path),
            "manifest_present": meta_path.exists(),
            "manifest_ok": False,
            "errors": [err],
        }

    manifest_present, meta_obj, meta_err = _load_manifest(meta_path)
    file_bytes, file_sha256 = _hash_file_sha256(path)
    is_gzip = _detect_verify_gzip(path, meta_obj)

    counters = EventCounters()
    uncompressed_hasher = hashlib.sha256()
    raw_bytes = 0
    gzip_integrity_ok = True
    errors: list[str] = []

    if is_gzip and file_bytes == 0:
        gzip_integrity_ok = False
        errors.append("gzip integrity error: empty gzip file (0 bytes)")
    else:
        try:
            stream_ctx: Any = gzip.open(path, "rb") if is_gzip else open(path, "rb")
            with stream_ctx as stream_fh:
                for raw_line in stream_fh:
                    raw_bytes += len(raw_line)
                    uncompressed_hasher.update(raw_line)
                    counters.consume_line(raw_line)
        except (EOFError, gzip.BadGzipFile, zlib.error, OSError) as exc:
            gzip_integrity_ok = False
            errors.append(f"stream integrity error: {type(exc).__name__}: {exc}")

    uncompressed_sha256 = uncompressed_hasher.hexdigest()
    if counters.malformed_lines > 0:
        errors.append(f"detected {counters.malformed_lines} malformed NDJSON line(s)")

    manifest_ok = True
    if manifest_present:
        if meta_err is not None:
            manifest_ok = False
            errors.append(meta_err)
        elif meta_obj is not None:
            manifest_errs = _validate_manifest_against_scan(
                meta_obj,
                file_sha256=file_sha256,
                uncompressed_sha256=uncompressed_sha256,
                is_gzip=is_gzip,
                file_bytes=file_bytes,
                raw_bytes=raw_bytes,
                counts=counters.as_dict(),
            )
            if manifest_errs:
                manifest_ok = False
                errors.extend(manifest_errs)

    ok = gzip_integrity_ok and counters.malformed_lines == 0 and (not manifest_present or manifest_ok) and not errors
    report = {
        "ok": ok,
        "tape_file": path.name,
        "path": str(path),
        "compressed": is_gzip,
        **counters.as_dict(),
        "raw_bytes": raw_bytes,
        "file_bytes": file_bytes,
        "sha256": file_sha256,
        "uncompressed_sha256": uncompressed_sha256,
        "gzip_integrity_ok": gzip_integrity_ok,
        "manifest_path": str(meta_path),
        "manifest_present": manifest_present,
        "manifest_ok": manifest_ok if manifest_present else None,
        "errors": errors,
    }
    return (0 if ok else 1), report


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    """Parse CLI arguments for tape recording or offline verification."""
    parser = argparse.ArgumentParser(
        description="Record live Bybit/Binance NDJSON feeder stdout to gzipped tape or verify an existing tape."
    )
    parser.add_argument(
        "--out-dir",
        default=str(DEFAULT_OUT_DIR),
        help="Output directory for auto-named tapes (default: data_local/tapes).",
    )
    parser.add_argument(
        "--output",
        default=None,
        help="Optional explicit output file path; overrides --out-dir naming.",
    )
    parser.add_argument(
        "--no-gzip",
        action="store_true",
        help="Store uncompressed .ndjson instead of .ndjson.gz.",
    )
    parser.add_argument(
        "--max-secs",
        type=float,
        default=36000.0,
        help="Recording deadline in seconds, also passed as --max-secs to feeder (default: 36000.0 = 10h).",
    )
    parser.add_argument(
        "--min-free-gb",
        type=float,
        default=5.0,
        help="Minimum free disk space in GiB checked pre-flight and during capture (default: 5.0).",
    )
    parser.add_argument(
        "--disk-check-every",
        type=int,
        default=500,
        help="Lines interval for periodic disk space checks, also checked every 2.0s (default: 500).",
    )
    parser.add_argument(
        "--feeder-script",
        default=str(DEFAULT_FEEDER_SCRIPT),
        help="Feeder Python script path (default: <repo>/scripts/live_feeder_bybit.py).",
    )
    parser.add_argument(
        "--feeder-arg",
        action="append",
        default=[],
        help="Extra argument forwarded to the feeder script (repeatable).",
    )
    parser.add_argument(
        "--universe",
        choices=("v4", "v13", "v12"),
        default=None,
        help="Optional symbol universe preset forwarded to the feeder (v4, v13, or v12).",
    )
    parser.add_argument(
        "--symbols",
        default=None,
        help="Optional comma-separated symbol override forwarded to the feeder.",
    )
    parser.add_argument(
        "--verify",
        default=None,
        metavar="PATH",
        help="Offline verification mode for an existing .ndjson.gz or .ndjson tape.",
    )
    return parser.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    """CLI entrypoint."""
    args = parse_args(argv)
    if args.verify is not None:
        code, report = verify_tape(Path(args.verify))
        print(json.dumps(report, indent=2, ensure_ascii=True))
        return code

    code, _manifest = record_tape(
        out_dir=Path(args.out_dir),
        output=Path(args.output) if args.output is not None else None,
        compressed=not args.no_gzip,
        max_secs=args.max_secs,
        min_free_gb=args.min_free_gb,
        disk_check_every=args.disk_check_every,
        feeder_script=Path(args.feeder_script),
        feeder_args=list(args.feeder_arg),
        universe=args.universe,
        symbols=args.symbols,
    )
    return code


if __name__ == "__main__":
    raise SystemExit(main())
