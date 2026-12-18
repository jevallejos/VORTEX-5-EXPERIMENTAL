#!/usr/bin/env python3
"""Pure-stdlib read-only live market data feeder (Bybit Linear + Binance Futures).

Emits deterministic UTF-8 LF NDJSON events on stdout:
  1. Spec (19 M4/V5 symbols by default, 24 v4/v13 or 13 v12 symbols from Bybit REST instruments-info, flushed first)
  2. BookL2 (with top-5 L1-L5 notional sums), Trade, FundingTick (Bybit Linear WS v5)
  3. OracleBbo, OracleTrade (Binance Futures WS)
  4. feeder_status (STARTUP, HEALTH, RSS_15M, RECONNECT, SHUTDOWN with feeder_rss_kib)

Zero third-party imports. Zero API keys. Strictly read-only public market data.
"""

from __future__ import annotations

import argparse
import asyncio
import base64
from dataclasses import dataclass, field
from decimal import Decimal, InvalidOperation, ROUND_HALF_UP
import hashlib
import json
import math
import os
import re
try:
    import resource as _resource
except ImportError:
    _resource = None
import signal
import socket
import ssl
import struct
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

ORACLE_SYMBOL = "BTCUSDT"
OPERABLE_SYMBOLS: tuple[str, ...] = (
    "SOLUSDT",
    "SUIUSDT",
    "AVAXUSDT",
    "LINKUSDT",
    "NEARUSDT",
    "DOGEUSDT",
    "XRPUSDT",
    "ADAUSDT",
    "UNIUSDT",
    "DOTUSDT",
    "PENDLEUSDT",
    "XLMUSDT",
)
STANDARD_12_SYMBOLS: tuple[str, ...] = (
    "ADAUSDT",
    "AVAXUSDT",
    "DOGEUSDT",
    "DOTUSDT",
    "LINKUSDT",
    "NEARUSDT",
    "PENDLEUSDT",
    "SOLUSDT",
    "SUIUSDT",
    "UNIUSDT",
    "XLMUSDT",
    "XRPUSDT",
)
V12_SYMBOLS: tuple[str, ...] = (ORACLE_SYMBOL,) + STANDARD_12_SYMBOLS
V13_OPERABLE_SYMBOLS: tuple[str, ...] = (
    "1000PEPEUSDT",
    "AAVEUSDT",
    "ADAUSDT",
    "ALGOUSDT",
    "AVAXUSDT",
    "DOGEUSDT",
    "DOTUSDT",
    "EDENUSDT",
    "ENAUSDT",
    "FILUSDT",
    "IOTXUSDT",
    "LINKUSDT",
    "NEARUSDT",
    "NMRUSDT",
    "PENDLEUSDT",
    "RIVERUSDT",
    "SOLUSDT",
    "STRKUSDT",
    "SUIUSDT",
    "UNIUSDT",
    "XLMUSDT",
    "XRPUSDT",
    "ZETAUSDT",
)
V13_SYMBOLS: tuple[str, ...] = (ORACLE_SYMBOL,) + V13_OPERABLE_SYMBOLS
M4_OPERABLE_SYMBOLS: tuple[str, ...] = STANDARD_12_SYMBOLS + (
    "EDENUSDT",
    "ENAUSDT",
    "STRKUSDT",
    "1000PEPEUSDT",
    "AAVEUSDT",
    "ALGOUSDT",
)
M4_SYMBOLS: tuple[str, ...] = (ORACLE_SYMBOL,) + M4_OPERABLE_SYMBOLS
ALL_SYMBOLS: tuple[str, ...] = M4_SYMBOLS
SYMBOL_SET: frozenset[str] = frozenset(ALL_SYMBOLS)

E8_SCALE = Decimal("100000000")
DEFAULT_MIN_NOTIONAL_E8 = 5 * 100_000_000
USER_AGENT = "VORTEX-5-EXPERIMENTAL/5.0-LiveFeeder"

BYBIT_REST_URL = "https://api.bybit.com/v5/market/instruments-info"
BYBIT_WS_URL = "wss://stream.bybit.com/v5/public/linear"
BINANCE_MAX_STREAMS_PER_CONN = 200

WS_GUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"
MAX_WS_FRAME_BYTES = 16 * 1024 * 1024
MAX_WS_MSG_BYTES = 32 * 1024 * 1024
BYBIT_PING_INTERVAL_S = 20.0
BINANCE_PING_INTERVAL_S = 30.0
WS_READ_TIMEOUT_S = 60.0
BYBIT_SUBSCRIBE_CHUNK_SIZE = 10
BYBIT_SUB_BATCH_SIZE = BYBIT_SUBSCRIBE_CHUNK_SIZE
BYBIT_SUBSCRIBE_DELAY_S = 0.05
FUNDING_THROTTLE_NS = 1_000_000_000
RSS_STATUS_INTERVAL_S = 900.0
_SYMBOL_RE = re.compile(r"^[A-Z0-9]+$")


def resolve_symbols(
    universe: str = "m4",
    symbols_csv: str | None = None,
) -> tuple[str, ...]:
    """Resolve active symbols from custom CSV or universe preset, ensuring BTCUSDT oracle."""
    if symbols_csv is not None and symbols_csv.strip():
        deduped: list[str] = []
        seen: set[str] = set()
        for raw_part in symbols_csv.split(","):
            sym = raw_part.strip().upper()
            if not sym or not _SYMBOL_RE.fullmatch(sym):
                raise ValueError(f"invalid symbol token in symbols_csv: {raw_part!r}")
            if sym not in seen:
                seen.add(sym)
                deduped.append(sym)
        if not deduped:
            raise ValueError("empty symbol list")
        if ORACLE_SYMBOL not in seen:
            deduped.insert(0, ORACLE_SYMBOL)
        return tuple(deduped)
    if universe in ("m4", "v5"):
        return M4_SYMBOLS
    if universe in ("v4", "v13"):
        return V13_SYMBOLS
    if universe == "v12":
        return V12_SYMBOLS
    raise ValueError(
        f"unsupported universe: {universe!r} (expected 'm4', 'v5', 'v4', 'v13', or 'v12')"
    )


def build_bybit_subscribe_topics(
    symbols: tuple[str, ...] | list[str],
) -> list[str]:
    """Build Bybit v5 linear subscription topics (preserving 50-level orderbook depth)."""
    topics: list[str] = []
    for sym in symbols:
        topics.append(f"orderbook.50.{sym}")
        topics.append(f"publicTrade.{sym}")
        topics.append(f"tickers.{sym}")
    return topics


def build_bybit_subscribe_frames(
    symbols: tuple[str, ...] | list[str],
    chunk_size: int = BYBIT_SUBSCRIBE_CHUNK_SIZE,
) -> list[dict[str, object]]:
    """Chunk Bybit subscription topics into bounded subscribe frames."""
    if chunk_size <= 0:
        raise ValueError(f"chunk_size must be positive, got {chunk_size}")
    topics = build_bybit_subscribe_topics(symbols)
    return [
        {"op": "subscribe", "args": topics[idx : idx + chunk_size]}
        for idx in range(0, len(topics), chunk_size)
    ]


def build_binance_stream_urls(
    symbols: tuple[str, ...] | list[str],
) -> tuple[str, str]:
    """Build Binance Futures combined stream URLs for bookTicker and aggTrade."""
    if not symbols:
        raise ValueError("symbols must not be empty")
    if len(symbols) > BINANCE_MAX_STREAMS_PER_CONN:
        raise ValueError(
            f"Binance stream count {len(symbols)} exceeds limit {BINANCE_MAX_STREAMS_PER_CONN}"
        )
    streams_bbo = "/".join(f"{s.strip().lower()}@bookTicker" for s in symbols)
    streams_trade = "/".join(f"{s.strip().lower()}@aggTrade" for s in symbols)
    return (
        f"wss://fstream.binance.com/public/stream?streams={streams_bbo}",
        f"wss://fstream.binance.com/market/stream?streams={streams_trade}",
    )


BINANCE_STREAMS_BBO = "/".join(f"{s.lower()}@bookTicker" for s in ALL_SYMBOLS)
BINANCE_STREAMS_TRADE = "/".join(f"{s.lower()}@aggTrade" for s in ALL_SYMBOLS)
BINANCE_BBO_WS_URL, BINANCE_TRADE_WS_URL = build_binance_stream_urls(ALL_SYMBOLS)


def to_e8(value: object, allow_zero: bool = False) -> int | None:
    """Convert numeric string/number exactly to 1e8 integer via ROUND_HALF_UP."""
    if value is None or isinstance(value, bool):
        return None
    s = value.strip() if isinstance(value, str) else str(value).strip()
    if not s:
        return None
    try:
        dec = Decimal(s)
    except (InvalidOperation, ValueError):
        return None
    if not dec.is_finite():
        return None
    scaled = int((dec * E8_SCALE).to_integral_value(rounding=ROUND_HALF_UP))
    if allow_zero:
        return scaled if scaled >= 0 else None
    return scaled if scaled > 0 else None


def to_finite_float(value: object) -> float | None:
    """Parse finite float from string or number."""
    if value is None or isinstance(value, bool):
        return None
    try:
        fval = float(value)
    except (ValueError, TypeError):
        return None
    return fval if math.isfinite(fval) else None


def ms_to_ns(value: object, fallback_ns: int) -> int:
    """Convert millisecond timestamp to positive nanosecond timestamp."""
    if value is None or isinstance(value, bool):
        return fallback_ns
    try:
        ms = int(value)
    except (ValueError, TypeError):
        return fallback_ns
    return ms * 1_000_000 if ms > 0 else fallback_ns


def pos_int(value: object) -> int | None:
    """Parse strictly positive integer."""
    if value is None or isinstance(value, bool):
        return None
    try:
        ival = int(value)
    except (ValueError, TypeError):
        return None
    return ival if ival > 0 else None


@dataclass
class FeederHealth:
    start_mono: float = field(default_factory=time.monotonic)
    specs: int = 0
    bybit_book: int = 0
    bybit_trade: int = 0
    bybit_funding: int = 0
    binance_bbo: int = 0
    binance_trade: int = 0
    reconnect_bybit: int = 0
    reconnect_binance_bbo: int = 0
    reconnect_binance_trade: int = 0

    def format_line(self) -> str:
        elapsed = max(0.0, time.monotonic() - self.start_mono)
        return (
            f"[feeder health] elapsed={elapsed:.1f}s "
            f"specs={self.specs} "
            f"bybit_book={self.bybit_book} "
            f"bybit_trade={self.bybit_trade} "
            f"bybit_funding={self.bybit_funding} "
            f"binance_bbo={self.binance_bbo} "
            f"binance_trade={self.binance_trade} "
            f"reconnects=(bybit:{self.reconnect_bybit},"
            f"binance_bbo:{self.reconnect_binance_bbo},"
            f"binance_trade:{self.reconnect_binance_trade})"
        )


@dataclass
class OrderBookState:
    bids: dict[int, int] = field(default_factory=dict)
    asks: dict[int, int] = field(default_factory=dict)
    initialized: bool = False

    def reset(self) -> None:
        self.bids.clear()
        self.asks.clear()
        self.initialized = False

    def apply_levels(
        self, levels: object, side_map: dict[int, int]
    ) -> None:
        if not isinstance(levels, list):
            return
        for entry in levels:
            if not isinstance(entry, list) or len(entry) < 2:
                continue
            price_e8 = to_e8(entry[0], allow_zero=False)
            qty_e8 = to_e8(entry[1], allow_zero=True)
            if price_e8 is None or qty_e8 is None:
                continue
            if qty_e8 == 0:
                side_map.pop(price_e8, None)
            else:
                side_map[price_e8] = qty_e8

    def top5(self) -> tuple[list[list[int]], list[list[int]]] | None:
        if not self.initialized or not self.bids or not self.asks:
            return None
        top_bids = [
            [p, q]
            for p, q in sorted(
                self.bids.items(), key=lambda kv: kv[0], reverse=True
            )[:5]
        ]
        top_asks = [
            [p, q]
            for p, q in sorted(self.asks.items(), key=lambda kv: kv[0])[:5]
        ]
        if not top_bids or not top_asks:
            return None
        if top_bids[0][0] >= top_asks[0][0]:
            return None
        return top_bids, top_asks


@dataclass
class TickerState:
    funding_rate: float | None = None
    next_funding_ms: int | None = None
    mark_price_e8: int | None = None
    index_price_e8: int | None = None
    last_emit_ns: int = 0
    last_emitted_funding: float | None = None
    last_emitted_next_funding_ms: int | None = None
    last_emitted_mark_e8: int | None = None
    last_emitted_index_e8: int | None = None
    last_settled_next_ms: int | None = None


class NdjsonStdout:
    """Single-writer UTF-8 LF NDJSON emitter with clean BrokenPipe handling."""

    def __init__(self, stop_event: asyncio.Event) -> None:
        self._stop_event = stop_event
        self.broken_pipe = False
        self._buf = sys.stdout.buffer
        self._unflushed = 0
        self._last_flush = time.monotonic()

    def emit(self, obj: dict[str, object], flush: bool = True) -> bool:
        if self.broken_pipe:
            return False
        line = (
            json.dumps(obj, separators=(",", ":"), ensure_ascii=True) + "\n"
        ).encode("utf-8")
        try:
            self._buf.write(line)
            self._unflushed += 1
            now = time.monotonic()
            if flush or self._unflushed >= 16 or now - self._last_flush >= 0.02:
                self._buf.flush()
                self._unflushed = 0
                self._last_flush = now
            return True
        except BrokenPipeError:
            self.broken_pipe = True
            self._stop_event.set()
            return False
        except OSError:
            self.broken_pipe = True
            self._stop_event.set()
            return False

    def flush(self) -> None:
        if self.broken_pipe:
            return
        try:
            self._buf.flush()
            self._unflushed = 0
            self._last_flush = time.monotonic()
        except (BrokenPipeError, OSError):
            self.broken_pipe = True
            self._stop_event.set()


def read_feeder_rss_kib() -> int:
    """Return current process resident set size in KiB (0 on Windows or errors)."""
    if sys.platform.startswith("linux"):
        try:
            with open("/proc/self/statm", "r", encoding="ascii") as fh:
                parts = fh.read().split()
            if len(parts) >= 2:
                pages = int(parts[1])
                page_kib = max(1, os.sysconf("SC_PAGE_SIZE") // 1024)
                return max(0, pages * page_kib)
        except (OSError, ValueError, AttributeError):
            pass
    if os.name == "posix" and _resource is not None:
        try:
            return max(0, int(_resource.getrusage(_resource.RUSAGE_SELF).ru_maxrss))
        except (OSError, ValueError, AttributeError):
            return 0
    return 0


def emit_feeder_status(
    out: NdjsonStdout,
    status: str,
    detail: str,
    recv_ns: int | None = None,
) -> bool:
    ts = time.time_ns() if recv_ns is None else recv_ns
    return out.emit(
        {
            "type": "feeder_status",
            "recv_ns": ts,
            "exch_ns": ts,
            "status": status,
            "detail": detail,
            "feeder_rss_kib": read_feeder_rss_kib(),
        }
    )


class WsProtocolError(Exception):
    """Raised on invalid RFC 6455 handshake or framing."""


class StdlibWebSocket:
    """Pure-stdlib RFC 6455 TLS WebSocket client over asyncio streams."""

    def __init__(
        self,
        url: str,
        ssl_ctx: ssl.SSLContext,
        rtt_probe: bool = False,
        name: str = "ws",
    ) -> None:
        parsed = urllib.parse.urlparse(url)
        if parsed.scheme != "wss" or not parsed.hostname:
            raise ValueError(f"unsupported websocket url: {url}")
        self.host = parsed.hostname
        self.port = parsed.port or 443
        path = parsed.path or "/"
        self.target = f"{path}?{parsed.query}" if parsed.query else path
        self.ssl_ctx = ssl_ctx
        self.rtt_probe = rtt_probe
        self.name = name
        self.reader: asyncio.StreamReader | None = None
        self.writer: asyncio.StreamWriter | None = None
        self.send_lock = asyncio.Lock()
        self._frag_opcode: int | None = None
        self._frag_chunks: list[bytes] = []
        self._frag_bytes = 0

    async def connect(self, timeout: float = 15.0) -> None:
        t0 = time.perf_counter_ns()
        reader, writer = await asyncio.wait_for(
            asyncio.open_connection(
                self.host,
                self.port,
                ssl=self.ssl_ctx,
                server_hostname=self.host,
                limit=1024 * 1024,
            ),
            timeout=timeout,
        )
        self.reader = reader
        self.writer = writer
        sock = writer.get_extra_info("socket")
        if sock is not None:
            for level, opt, val in (
                (socket.IPPROTO_TCP, socket.TCP_NODELAY, 1),
                (socket.SOL_SOCKET, socket.SO_RCVBUF, 4 * 1024 * 1024),
                (socket.SOL_SOCKET, socket.SO_KEEPALIVE, 1),
            ):
                try:
                    sock.setsockopt(level, opt, val)
                except OSError:
                    pass

        key = base64.b64encode(os.urandom(16)).decode("ascii")
        expected_accept = base64.b64encode(
            hashlib.sha1((key + WS_GUID).encode("ascii")).digest()
        ).decode("ascii")
        req = (
            f"GET {self.target} HTTP/1.1\r\n"
            f"Host: {self.host}\r\n"
            f"Upgrade: websocket\r\n"
            f"Connection: Upgrade\r\n"
            f"Sec-WebSocket-Key: {key}\r\n"
            f"Sec-WebSocket-Version: 13\r\n"
            f"User-Agent: {USER_AGENT}\r\n"
            f"\r\n"
        ).encode("ascii")
        writer.write(req)
        await asyncio.wait_for(writer.drain(), timeout=timeout)

        raw_hdr = await asyncio.wait_for(
            reader.readuntil(b"\r\n\r\n"), timeout=timeout
        )
        lines = raw_hdr.decode("latin-1").split("\r\n")
        if not lines or " 101 " not in lines[0]:
            raise WsProtocolError(
                f"{self.name} handshake rejected: {lines[0] if lines else 'empty'}"
            )
        headers: dict[str, str] = {}
        for line in lines[1:]:
            if ":" in line:
                k, v = line.split(":", 1)
                headers[k.strip().lower()] = v.strip()

        if headers.get("upgrade", "").lower() != "websocket":
            raise WsProtocolError(f"{self.name} missing Upgrade: websocket")
        if "upgrade" not in headers.get("connection", "").lower():
            raise WsProtocolError(f"{self.name} missing Connection: Upgrade")
        if headers.get("sec-websocket-accept") != expected_accept:
            raise WsProtocolError(f"{self.name} invalid Sec-WebSocket-Accept")

        if self.rtt_probe:
            rtt_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
            print(
                f"[rtt-probe] ws_connect name={self.name} host={self.host} rtt_ms={rtt_ms:.2f}",
                file=sys.stderr,
                flush=True,
            )

    async def send_frame(self, opcode: int, payload: bytes) -> None:
        writer = self.writer
        if writer is None or writer.is_closing():
            raise ConnectionError("websocket writer closed")
        length = len(payload)
        first_byte = 0x80 | (opcode & 0x0F)
        if length < 126:
            header = struct.pack("!BB", first_byte, 0x80 | length)
        elif length <= 0xFFFF:
            header = struct.pack("!BBH", first_byte, 0x80 | 126, length)
        else:
            header = struct.pack("!BBQ", first_byte, 0x80 | 127, length)
        mask = os.urandom(4)
        masked = bytes(b ^ mask[i & 3] for i, b in enumerate(payload))
        async with self.send_lock:
            writer.write(header + mask + masked)
            await writer.drain()

    async def send_text(self, text: str) -> None:
        await self.send_frame(0x1, text.encode("utf-8"))

    async def _read_single_frame(
        self, timeout: float
    ) -> tuple[bool, int, bytes]:
        reader = self.reader
        if reader is None:
            raise ConnectionError("websocket reader not initialized")
        hdr = await asyncio.wait_for(reader.readexactly(2), timeout=timeout)
        b0, b1 = hdr[0], hdr[1]
        fin = bool(b0 & 0x80)
        if b0 & 0x70:
            raise WsProtocolError(f"{self.name} non-zero RSV bits: {b0:#x}")
        opcode = b0 & 0x0F
        masked = bool(b1 & 0x80)
        length = b1 & 0x7F
        if length == 126:
            ext = await asyncio.wait_for(reader.readexactly(2), timeout=timeout)
            length = struct.unpack("!H", ext)[0]
        elif length == 127:
            ext = await asyncio.wait_for(reader.readexactly(8), timeout=timeout)
            length = struct.unpack("!Q", ext)[0]
        if length > MAX_WS_FRAME_BYTES:
            raise WsProtocolError(f"{self.name} frame too large: {length}")
        mask_key = (
            await asyncio.wait_for(reader.readexactly(4), timeout=timeout)
            if masked
            else b""
        )
        payload = (
            await asyncio.wait_for(reader.readexactly(length), timeout=timeout)
            if length > 0
            else b""
        )
        if masked and payload:
            payload = bytes(b ^ mask_key[i & 3] for i, b in enumerate(payload))
        return fin, opcode, payload

    async def recv_message(self, timeout: float = WS_READ_TIMEOUT_S) -> str | None:
        """Read next complete text message, servicing control and fragmented frames."""
        while True:
            fin, opcode, payload = await self._read_single_frame(timeout)
            if opcode >= 0x8:
                if not fin or len(payload) > 125:
                    raise WsProtocolError(f"{self.name} invalid control frame")
                if opcode == 0x8:
                    try:
                        close_payload = payload[:2] if len(payload) >= 2 else b""
                        await self.send_frame(0x8, close_payload)
                    except OSError:
                        pass
                    return None
                if opcode == 0x9:
                    await self.send_frame(0xA, payload)
                continue

            if opcode in (0x1, 0x2):
                self._frag_chunks.clear()
                self._frag_bytes = 0
                if fin:
                    if opcode == 0x1:
                        return payload.decode("utf-8", errors="replace")
                    continue
                self._frag_opcode = opcode
                self._frag_chunks.append(payload)
                self._frag_bytes += len(payload)
            elif opcode == 0x0:
                if self._frag_opcode is None:
                    raise WsProtocolError(
                        f"{self.name} unexpected continuation frame"
                    )
                self._frag_bytes += len(payload)
                if self._frag_bytes > MAX_WS_MSG_BYTES:
                    raise WsProtocolError(
                        f"{self.name} fragmented message exceeded limit"
                    )
                self._frag_chunks.append(payload)
                if fin:
                    full = b"".join(self._frag_chunks)
                    op = self._frag_opcode
                    self._frag_chunks.clear()
                    self._frag_bytes = 0
                    self._frag_opcode = None
                    if op == 0x1:
                        return full.decode("utf-8", errors="replace")
            else:
                raise WsProtocolError(f"{self.name} unknown opcode: {opcode:#x}")

    async def close(self) -> None:
        writer = self.writer
        self.reader = None
        self.writer = None
        if writer is not None and not writer.is_closing():
            writer.close()
            try:
                await asyncio.wait_for(writer.wait_closed(), timeout=2.0)
            except (OSError, asyncio.TimeoutError):
                pass


def fetch_bybit_specs(
    rtt_probe: bool = False,
    symbols: tuple[str, ...] | None = None,
) -> list[dict[str, object]]:
    """Fetch Bybit linear instruments-info and build deterministic Spec dicts."""
    active_symbols = ALL_SYMBOLS if symbols is None else tuple(symbols)
    active_set = frozenset(active_symbols)
    if not active_symbols:
        return []
    found: dict[str, dict] = {}
    cursor = ""
    rest_ms_ns = 0
    t0 = time.perf_counter_ns()

    while len(found) < len(active_set):
        params: dict[str, str] = {"category": "linear", "limit": "1000"}
        if cursor:
            params["cursor"] = cursor
        url = f"{BYBIT_REST_URL}?{urllib.parse.urlencode(params)}"
        req = urllib.request.Request(
            url,
            headers={
                "User-Agent": USER_AGENT,
                "Accept": "application/json",
            },
        )
        with urllib.request.urlopen(req, timeout=15.0) as resp:
            raw = resp.read()
        payload = json.loads(raw.decode("utf-8"))
        if payload.get("retCode") != 0:
            raise RuntimeError(
                f"Bybit instruments-info error: retCode={payload.get('retCode')} "
                f"retMsg={payload.get('retMsg')}"
            )
        rest_ms_ns = ms_to_ns(payload.get("time"), time.time_ns())
        result = payload.get("result") or {}
        for item in result.get("list") or []:
            sym = item.get("symbol")
            if sym in active_set:
                found[sym] = item
        next_cursor = result.get("nextPageCursor") or ""
        if not next_cursor or next_cursor == cursor:
            break
        cursor = next_cursor

    if rtt_probe:
        rtt_ms = (time.perf_counter_ns() - t0) / 1_000_000.0
        print(
            f"[rtt-probe] rest_instruments_info rtt_ms={rtt_ms:.2f}",
            file=sys.stderr,
            flush=True,
        )

    missing = [s for s in active_symbols if s not in found]
    if missing:
        raise RuntimeError(f"Bybit instruments-info missing symbols: {missing}")

    recv_ns = time.time_ns()
    exch_ns = rest_ms_ns if rest_ms_ns > 0 else recv_ns
    specs: list[dict[str, object]] = []
    for sym in active_symbols:
        item = found[sym]
        price_filter = item.get("priceFilter") or {}
        lot_filter = item.get("lotSizeFilter") or {}
        tick_e8 = to_e8(price_filter.get("tickSize"), allow_zero=False)
        qty_step_e8 = to_e8(lot_filter.get("qtyStep"), allow_zero=False)
        min_qty_e8 = to_e8(lot_filter.get("minOrderQty"), allow_zero=False)
        min_notional_e8 = to_e8(
            lot_filter.get("minNotionalValue"), allow_zero=False
        )
        if min_notional_e8 is None:
            min_notional_e8 = DEFAULT_MIN_NOTIONAL_E8
        funding_mins = pos_int(item.get("fundingInterval")) or 480
        if tick_e8 is None or qty_step_e8 is None or min_qty_e8 is None:
            raise RuntimeError(f"Invalid spec filters for {sym}: {item}")
        specs.append(
            {
                "type": "Spec",
                "recv_ns": recv_ns,
                "exch_ns": exch_ns,
                "symbol": sym,
                "tick_size_e8": tick_e8,
                "qty_step_e8": qty_step_e8,
                "min_order_qty_e8": min_qty_e8,
                "min_notional_e8": min_notional_e8,
                "funding_interval_mins": funding_mins,
            }
        )
    return specs


def fetch_specs_with_retry(
    rtt_probe: bool = False,
    symbols: tuple[str, ...] | None = None,
) -> list[dict[str, object]]:
    """Retry startup instruments-info REST call up to 3 times."""
    last_err: Exception | None = None
    for attempt in range(1, 4):
        try:
            return fetch_bybit_specs(rtt_probe=rtt_probe, symbols=symbols)
        except (
            urllib.error.URLError,
            TimeoutError,
            OSError,
            ValueError,
            RuntimeError,
        ) as exc:
            last_err = exc
            print(
                f"[feeder warn] instruments-info attempt {attempt}/3 failed: {exc}",
                file=sys.stderr,
                flush=True,
            )
            if attempt < 3:
                time.sleep(1.5 * attempt)
    raise RuntimeError(f"instruments-info failed after 3 attempts: {last_err}")


def handle_bybit_orderbook(
    msg: dict,
    recv_ns: int,
    books: dict[str, OrderBookState],
    out: NdjsonStdout,
    health: FeederHealth,
    symbol_set: frozenset[str] | None = None,
) -> None:
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    data = msg.get("data")
    if not isinstance(data, dict):
        return
    sym = data.get("s")
    if not isinstance(sym, str) or sym not in active_set:
        return
    book = books.get(sym)
    if book is None:
        return
    msg_type = msg.get("type")
    if msg_type == "snapshot" or data.get("u") == 1:
        book.reset()
        book.apply_levels(data.get("b"), book.bids)
        book.apply_levels(data.get("a"), book.asks)
        book.initialized = True
    elif msg_type == "delta":
        if not book.initialized:
            return
        book.apply_levels(data.get("b"), book.bids)
        book.apply_levels(data.get("a"), book.asks)
    else:
        return

    top = book.top5()
    if top is None:
        return
    top_bids, top_asks = top
    bid_l5_e8 = sum((p * q) // 100_000_000 for p, q in top_bids)
    ask_l5_e8 = sum((p * q) // 100_000_000 for p, q in top_asks)
    exch_ns = ms_to_ns(msg.get("cts") or msg.get("ts"), recv_ns)
    ok = out.emit(
        {
            "type": "BookL2",
            "recv_ns": recv_ns,
            "exch_ns": exch_ns,
            "symbol": sym,
            "bids": top_bids,
            "asks": top_asks,
            "bid_l5_e8": bid_l5_e8,
            "ask_l5_e8": ask_l5_e8,
        }
    )
    if ok:
        health.bybit_book += 1


def handle_bybit_trades(
    msg: dict,
    recv_ns: int,
    out: NdjsonStdout,
    health: FeederHealth,
    symbol_set: frozenset[str] | None = None,
) -> None:
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    data = msg.get("data")
    if not isinstance(data, list):
        return
    fallback_exch = ms_to_ns(msg.get("ts"), recv_ns)
    emitted = False
    for item in data:
        if not isinstance(item, dict):
            continue
        sym = item.get("s")
        if not isinstance(sym, str) or sym not in active_set:
            continue
        raw_side = item.get("S")
        if raw_side == "Buy":
            side = "Long"
        elif raw_side == "Sell":
            side = "Short"
        else:
            continue
        price_e8 = to_e8(item.get("p"), allow_zero=False)
        qty_e8 = to_e8(item.get("v"), allow_zero=False)
        if price_e8 is None or qty_e8 is None:
            continue
        exch_ns = ms_to_ns(item.get("T"), fallback_exch)
        if out.emit(
            {
                "type": "Trade",
                "recv_ns": recv_ns,
                "exch_ns": exch_ns,
                "symbol": sym,
                "side": side,
                "price_e8": price_e8,
                "qty_e8": qty_e8,
            },
            flush=False,
        ):
            health.bybit_trade += 1
            emitted = True
        else:
            break
    if emitted:
        out.flush()


def handle_bybit_ticker(
    msg: dict,
    recv_ns: int,
    tickers: dict[str, TickerState],
    out: NdjsonStdout,
    health: FeederHealth,
    symbol_set: frozenset[str] | None = None,
) -> None:
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    data = msg.get("data")
    if not isinstance(data, dict):
        return
    sym = data.get("symbol")
    if not isinstance(sym, str) or sym not in active_set:
        return
    st = tickers.get(sym)
    if st is None:
        return

    incoming_fr = (
        to_finite_float(data.get("fundingRate"))
        if "fundingRate" in data
        else None
    )
    incoming_nft_ms = (
        pos_int(data.get("nextFundingTime"))
        if "nextFundingTime" in data
        else None
    )
    incoming_mp = (
        to_e8(data.get("markPrice"), allow_zero=False)
        if "markPrice" in data
        else None
    )
    incoming_ip = (
        to_e8(data.get("indexPrice"), allow_zero=False)
        if "indexPrice" in data
        else None
    )

    if incoming_nft_ms is not None and (
        (st.next_funding_ms is not None and incoming_nft_ms < st.next_funding_ms)
        or (
            st.last_settled_next_ms is not None
            and incoming_nft_ms <= st.last_settled_next_ms
        )
    ):
        return

    if incoming_mp is not None:
        st.mark_price_e8 = incoming_mp
    if incoming_ip is not None:
        st.index_price_e8 = incoming_ip

    prev_funding_rate = st.funding_rate
    prev_next_ms = st.next_funding_ms

    rollover = (
        incoming_nft_ms is not None
        and prev_next_ms is not None
        and incoming_nft_ms > prev_next_ms
        and st.last_settled_next_ms != prev_next_ms
        and prev_funding_rate is not None
        and st.mark_price_e8 is not None
    )

    exch_ns = ms_to_ns(msg.get("ts"), recv_ns)
    if (
        rollover
        and prev_funding_rate is not None
        and prev_next_ms is not None
        and st.mark_price_e8 is not None
    ):
        st.next_funding_ms = incoming_nft_ms
        if incoming_fr is not None:
            st.funding_rate = incoming_fr
        ok = out.emit(
            {
                "type": "FundingTick",
                "recv_ns": recv_ns,
                "exch_ns": exch_ns,
                "symbol": sym,
                "funding_rate": prev_funding_rate,
                "next_funding_ns": prev_next_ms * 1_000_000,
                "mark_price_e8": st.mark_price_e8,
                "index_price_e8": st.index_price_e8 or 0,
                "is_settlement": True,
            }
        )
        if ok:
            st.last_settled_next_ms = prev_next_ms
            st.last_emit_ns = recv_ns
            st.last_emitted_funding = prev_funding_rate
            st.last_emitted_next_funding_ms = prev_next_ms
            st.last_emitted_mark_e8 = st.mark_price_e8
            st.last_emitted_index_e8 = st.index_price_e8
            health.bybit_funding += 1
        return

    if incoming_fr is not None:
        st.funding_rate = incoming_fr
    if incoming_nft_ms is not None:
        st.next_funding_ms = incoming_nft_ms

    if (
        st.funding_rate is None
        or st.next_funding_ms is None
        or st.mark_price_e8 is None
    ):
        return

    funding_changed = st.funding_rate != st.last_emitted_funding
    next_funding_changed = (
        st.next_funding_ms != st.last_emitted_next_funding_ms
    )
    mark_changed = st.mark_price_e8 != st.last_emitted_mark_e8
    index_changed = st.index_price_e8 != st.last_emitted_index_e8
    throttled_ok = (recv_ns - st.last_emit_ns) >= FUNDING_THROTTLE_NS

    should_emit = (
        st.last_emit_ns == 0
        or funding_changed
        or next_funding_changed
        or ((mark_changed or index_changed) and throttled_ok)
    )
    if not should_emit:
        return

    ok = out.emit(
        {
            "type": "FundingTick",
            "recv_ns": recv_ns,
            "exch_ns": exch_ns,
            "symbol": sym,
            "funding_rate": st.funding_rate,
            "next_funding_ns": st.next_funding_ms * 1_000_000,
            "mark_price_e8": st.mark_price_e8,
            "index_price_e8": st.index_price_e8 or 0,
            "is_settlement": False,
        }
    )
    if ok:
        st.last_emit_ns = recv_ns
        st.last_emitted_funding = st.funding_rate
        st.last_emitted_next_funding_ms = st.next_funding_ms
        st.last_emitted_mark_e8 = st.mark_price_e8
        st.last_emitted_index_e8 = st.index_price_e8
        health.bybit_funding += 1


def handle_binance_bbo(
    msg: dict,
    recv_ns: int,
    out: NdjsonStdout,
    health: FeederHealth,
    symbol_set: frozenset[str] | None = None,
) -> None:
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    data = msg.get("data")
    if not isinstance(data, dict):
        return
    raw_sym = data.get("s")
    if not isinstance(raw_sym, str):
        return
    sym = raw_sym.strip().upper()
    if sym not in active_set:
        return
    bid_e8 = to_e8(data.get("b"), allow_zero=False)
    ask_e8 = to_e8(data.get("a"), allow_zero=False)
    bid_qty_e8 = to_e8(data.get("B"), allow_zero=False)
    ask_qty_e8 = to_e8(data.get("A"), allow_zero=False)
    if (
        bid_e8 is None
        or ask_e8 is None
        or bid_qty_e8 is None
        or ask_qty_e8 is None
        or bid_e8 > ask_e8
    ):
        return
    exch_ns = ms_to_ns(data.get("T") or data.get("E"), recv_ns)
    if out.emit(
        {
            "type": "OracleBbo",
            "recv_ns": recv_ns,
            "exch_ns": exch_ns,
            "symbol": sym,
            "bid_e8": bid_e8,
            "ask_e8": ask_e8,
            "bid_qty_e8": bid_qty_e8,
            "ask_qty_e8": ask_qty_e8,
        },
        flush=False,
    ):
        health.binance_bbo += 1


def handle_binance_trade(
    msg: dict,
    recv_ns: int,
    out: NdjsonStdout,
    health: FeederHealth,
    symbol_set: frozenset[str] | None = None,
) -> None:
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    data = msg.get("data")
    if not isinstance(data, dict):
        return
    raw_sym = data.get("s")
    if not isinstance(raw_sym, str):
        return
    sym = raw_sym.strip().upper()
    if sym not in active_set:
        return
    is_buyer_maker = data.get("m")
    if not isinstance(is_buyer_maker, bool):
        return
    price_e8 = to_e8(data.get("p"), allow_zero=False)
    qty_e8 = to_e8(data.get("q"), allow_zero=False)
    if price_e8 is None or qty_e8 is None:
        return
    side = "Short" if is_buyer_maker else "Long"
    exch_ns = ms_to_ns(data.get("T") or data.get("E"), recv_ns)
    if out.emit(
        {
            "type": "OracleTrade",
            "recv_ns": recv_ns,
            "exch_ns": exch_ns,
            "symbol": sym,
            "side": side,
            "price_e8": price_e8,
            "qty_e8": qty_e8,
        }
    ):
        health.binance_trade += 1


async def wait_stop_or_backoff(
    stop_event: asyncio.Event, delay_s: float
) -> bool:
    """Sleep up to delay_s unless stop_event fires; returns True if stopped."""
    try:
        await asyncio.wait_for(stop_event.wait(), timeout=delay_s)
        return True
    except asyncio.TimeoutError:
        return stop_event.is_set()


async def run_bybit_feed(
    ssl_ctx: ssl.SSLContext,
    stop_event: asyncio.Event,
    out: NdjsonStdout,
    health: FeederHealth,
    rtt_probe: bool,
    symbols: tuple[str, ...] | None = None,
    emit_status: bool = False,
) -> None:
    """Run Bybit Linear v5 WS feed with <=10 topic batches and 20s JSON ping."""
    active_symbols = ALL_SYMBOLS if symbols is None else tuple(symbols)
    active_set = frozenset(active_symbols)
    sub_frames = build_bybit_subscribe_frames(active_symbols)

    books = {sym: OrderBookState() for sym in active_symbols}
    tickers = {sym: TickerState() for sym in active_symbols}
    backoff = 1.0
    attempt = 0

    while not stop_event.is_set():
        attempt += 1
        ws = StdlibWebSocket(
            BYBIT_WS_URL, ssl_ctx, rtt_probe=rtt_probe, name="bybit_linear"
        )
        ping_task: asyncio.Task[None] | None = None
        last_ping_ns = 0
        for b in books.values():
            b.reset()
        # Preserve `tickers` across WS reconnects so cross-boundary funding rollovers reconcile once.
        conn_start = time.monotonic()

        try:
            await ws.connect()
            aborted_sub = False
            for idx, frame in enumerate(sub_frames):
                await ws.send_text(json.dumps(frame, separators=(",", ":")))
                if idx + 1 < len(sub_frames):
                    if await wait_stop_or_backoff(
                        stop_event, BYBIT_SUBSCRIBE_DELAY_S
                    ):
                        aborted_sub = True
                        break
            if aborted_sub:
                break

            async def pinger() -> None:
                nonlocal last_ping_ns
                while not stop_event.is_set():
                    if await wait_stop_or_backoff(
                        stop_event, BYBIT_PING_INTERVAL_S
                    ):
                        break
                    last_ping_ns = time.perf_counter_ns()
                    await ws.send_text('{"op":"ping"}')

            ping_task = asyncio.create_task(pinger())

            while not stop_event.is_set():
                raw = await ws.recv_message(timeout=WS_READ_TIMEOUT_S)
                if raw is None:
                    break
                recv_ns = time.time_ns()
                try:
                    msg = json.loads(raw)
                except ValueError:
                    continue
                if not isinstance(msg, dict):
                    continue

                op = msg.get("op")
                if op == "ping":
                    await ws.send_text('{"op":"pong"}')
                    continue
                if op == "pong":
                    if rtt_probe and last_ping_ns > 0:
                        rtt_ms = (
                            time.perf_counter_ns() - last_ping_ns
                        ) / 1_000_000.0
                        print(
                            f"[rtt-probe] bybit_ws_pong rtt_ms={rtt_ms:.2f}",
                            file=sys.stderr,
                            flush=True,
                        )
                        last_ping_ns = 0
                    continue
                if op == "subscribe":
                    if msg.get("success") is False:
                        print(
                            f"[feeder warn] bybit subscribe failed: {msg}",
                            file=sys.stderr,
                            flush=True,
                        )
                    continue

                topic = msg.get("topic")
                if not isinstance(topic, str):
                    continue
                if topic.startswith("orderbook.50."):
                    handle_bybit_orderbook(
                        msg, recv_ns, books, out, health, symbol_set=active_set
                    )
                elif topic.startswith("publicTrade."):
                    handle_bybit_trades(
                        msg, recv_ns, out, health, symbol_set=active_set
                    )
                elif topic.startswith("tickers."):
                    handle_bybit_ticker(
                        msg, recv_ns, tickers, out, health, symbol_set=active_set
                    )
                if out.broken_pipe:
                    break
        except (
            OSError,
            ssl.SSLError,
            asyncio.TimeoutError,
            asyncio.IncompleteReadError,
            ConnectionError,
            WsProtocolError,
        ) as exc:
            if not stop_event.is_set():
                print(
                    f"[feeder warn] bybit_linear disconnected: {exc}",
                    file=sys.stderr,
                    flush=True,
                )
        finally:
            if ping_task is not None:
                ping_task.cancel()
                await asyncio.gather(ping_task, return_exceptions=True)
            await ws.close()

        if stop_event.is_set() or out.broken_pipe:
            break
        if time.monotonic() - conn_start >= 10.0:
            backoff = 1.0
        health.reconnect_bybit += 1
        if emit_status:
            emit_feeder_status(
                out,
                "RECONNECT",
                f"bybit_linear reconnect={health.reconnect_bybit} backoff={backoff:.1f}s",
            )
        if await wait_stop_or_backoff(stop_event, backoff):
            break
        backoff = min(15.0, backoff * 2.0)


async def run_binance_feed(
    url: str,
    name: str,
    is_bbo: bool,
    ssl_ctx: ssl.SSLContext,
    stop_event: asyncio.Event,
    out: NdjsonStdout,
    health: FeederHealth,
    rtt_probe: bool,
    symbol_set: frozenset[str] | None = None,
    emit_status: bool = False,
) -> None:
    """Run Binance Futures combined WS stream (bookTicker or aggTrade)."""
    active_set = SYMBOL_SET if symbol_set is None else symbol_set
    backoff = 1.0

    while not stop_event.is_set():
        ws = StdlibWebSocket(url, ssl_ctx, rtt_probe=rtt_probe, name=name)
        ping_task: asyncio.Task[None] | None = None
        conn_start = time.monotonic()

        try:
            await ws.connect()

            async def pinger() -> None:
                while not stop_event.is_set():
                    if await wait_stop_or_backoff(
                        stop_event, BINANCE_PING_INTERVAL_S
                    ):
                        break
                    await ws.send_frame(0x9, b"vortex")

            ping_task = asyncio.create_task(pinger())

            while not stop_event.is_set():
                raw = await ws.recv_message(timeout=WS_READ_TIMEOUT_S)
                if raw is None:
                    break
                recv_ns = time.time_ns()
                try:
                    msg = json.loads(raw)
                except ValueError:
                    continue
                if not isinstance(msg, dict):
                    continue
                if is_bbo:
                    handle_binance_bbo(
                        msg, recv_ns, out, health, symbol_set=active_set
                    )
                else:
                    handle_binance_trade(
                        msg, recv_ns, out, health, symbol_set=active_set
                    )
                if out.broken_pipe:
                    break
        except (
            OSError,
            ssl.SSLError,
            asyncio.TimeoutError,
            asyncio.IncompleteReadError,
            ConnectionError,
            WsProtocolError,
        ) as exc:
            if not stop_event.is_set():
                print(
                    f"[feeder warn] {name} disconnected: {exc}",
                    file=sys.stderr,
                    flush=True,
                )
        finally:
            if ping_task is not None:
                ping_task.cancel()
                await asyncio.gather(ping_task, return_exceptions=True)
            await ws.close()

        if stop_event.is_set() or out.broken_pipe:
            break
        if time.monotonic() - conn_start >= 10.0:
            backoff = 1.0
        if is_bbo:
            health.reconnect_binance_bbo += 1
        else:
            health.reconnect_binance_trade += 1
        if emit_status:
            emit_feeder_status(
                out,
                "RECONNECT",
                f"{name} reconnects_bbo={health.reconnect_binance_bbo} reconnects_trade={health.reconnect_binance_trade} backoff={backoff:.1f}s",
            )
        if await wait_stop_or_backoff(stop_event, backoff):
            break
        backoff = min(15.0, backoff * 2.0)


async def run_health_logger(
    stop_event: asyncio.Event,
    health: FeederHealth,
    health_secs: float,
    out: NdjsonStdout | None = None,
    emit_status: bool = False,
) -> None:
    if health_secs <= 0.0:
        return
    while not stop_event.is_set():
        if await wait_stop_or_backoff(stop_event, health_secs):
            break
        line = health.format_line()
        print(line, file=sys.stderr, flush=True)
        if emit_status and out is not None:
            emit_feeder_status(out, "HEALTH", line)


async def run_rss_logger(
    stop_event: asyncio.Event,
    health: FeederHealth,
    out: NdjsonStdout,
    emit_status: bool,
    interval_s: float = RSS_STATUS_INTERVAL_S,
) -> None:
    if not emit_status or interval_s <= 0.0:
        return
    while not stop_event.is_set():
        if await wait_stop_or_backoff(stop_event, interval_s):
            break
        if out.broken_pipe:
            break
        emit_feeder_status(out, "RSS_15M", health.format_line())


async def run_deadline(stop_event: asyncio.Event, max_secs: float) -> None:
    if max_secs <= 0.0:
        return
    await wait_stop_or_backoff(stop_event, max_secs)
    stop_event.set()


async def async_main(args: argparse.Namespace) -> int:
    active_symbols = resolve_symbols(
        getattr(args, "universe", "m4"),
        getattr(args, "symbols", ""),
    )
    active_set = frozenset(active_symbols)
    bbo_ws_url, trade_ws_url = build_binance_stream_urls(active_symbols)

    stop_event = asyncio.Event()
    health = FeederHealth()
    out = NdjsonStdout(stop_event)

    specs = await asyncio.to_thread(
        fetch_specs_with_retry, args.rtt_probe, active_symbols
    )
    for spec in specs:
        if not out.emit(spec, flush=False):
            return 0
        health.specs += 1
    out.flush()
    if out.broken_pipe:
        return 0

    emit_status = not getattr(args, "no_feeder_status", False)
    if emit_status:
        emit_feeder_status(
            out,
            "STARTUP",
            f"specs={health.specs} symbols={len(active_symbols)}",
        )
        if out.broken_pipe:
            return 0

    loop = asyncio.get_running_loop()

    def _on_sig(_signum: int, _frame: object) -> None:
        loop.call_soon_threadsafe(stop_event.set)

    for sig_name in ("SIGINT", "SIGTERM"):
        sig = getattr(signal, sig_name, None)
        if sig is not None:
            try:
                signal.signal(sig, _on_sig)
            except (ValueError, OSError):
                pass

    ssl_ctx = ssl.create_default_context()
    tasks = [
        asyncio.create_task(
            run_bybit_feed(
                ssl_ctx,
                stop_event,
                out,
                health,
                args.rtt_probe,
                active_symbols,
                emit_status=emit_status,
            )
        ),
        asyncio.create_task(
            run_binance_feed(
                bbo_ws_url,
                "binance_bbo",
                True,
                ssl_ctx,
                stop_event,
                out,
                health,
                args.rtt_probe,
                active_set,
                emit_status=emit_status,
            )
        ),
        asyncio.create_task(
            run_binance_feed(
                trade_ws_url,
                "binance_trade",
                False,
                ssl_ctx,
                stop_event,
                out,
                health,
                args.rtt_probe,
                active_set,
                emit_status=emit_status,
            )
        ),
        asyncio.create_task(
            run_health_logger(
                stop_event,
                health,
                args.health_secs,
                out=out,
                emit_status=emit_status,
            )
        ),
    ]
    if emit_status:
        tasks.append(
            asyncio.create_task(
                run_rss_logger(stop_event, health, out, emit_status)
            )
        )
    if args.max_secs > 0.0:
        tasks.append(
            asyncio.create_task(run_deadline(stop_event, args.max_secs))
        )

    try:
        await stop_event.wait()
    finally:
        stop_event.set()
        for task in tasks:
            task.cancel()
        await asyncio.gather(*tasks, return_exceptions=True)
        if emit_status and not out.broken_pipe:
            emit_feeder_status(out, "SHUTDOWN", health.format_line())
        print(health.format_line(), file=sys.stderr, flush=True)

    return 0


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(
        description="Read-only Bybit + Binance Futures NDJSON live feeder"
    )
    parser.add_argument(
        "--max-secs",
        type=float,
        default=0.0,
        help="Stop after N seconds (0 or omitted runs until signal/EOF).",
    )
    parser.add_argument(
        "--rtt-probe",
        action="store_true",
        help="Log REST, WS connect, and WS ping/pong RTT probes to stderr.",
    )
    parser.add_argument(
        "--health-secs",
        type=float,
        default=15.0,
        help="Interval in seconds between stderr health logs (default 15.0).",
    )
    parser.add_argument(
        "--universe",
        choices=("m4", "v5", "v4", "v13", "v12"),
        default="m4",
        help="Preset symbol universe to stream (default: m4 = 19 symbols; 'v5' aliases m4).",
    )
    parser.add_argument(
        "--symbols",
        default="",
        help="Optional comma-separated symbol override (auto-includes BTCUSDT oracle).",
    )
    parser.add_argument(
        "--no-feeder-status",
        action="store_true",
        help="Disable emitting periodic/reconnect feeder_status NDJSON events on stdout.",
    )
    return parser.parse_args(argv)


def main() -> int:
    args = parse_args()
    if sys.platform == "win32" and hasattr(asyncio, "WindowsSelectorEventLoopPolicy"):
        asyncio.set_event_loop_policy(asyncio.WindowsSelectorEventLoopPolicy())
    try:
        return asyncio.run(async_main(args))
    except KeyboardInterrupt:
        return 0
    except BrokenPipeError:
        return 0
    except Exception as exc:
        print(f"[feeder error] {exc}", file=sys.stderr, flush=True)
        return 1
    finally:
        try:
            sys.stdout.flush()
        except (BrokenPipeError, OSError, ValueError):
            try:
                devnull = open(os.devnull, "w", encoding="utf-8")
                sys.stdout = devnull
            except OSError:
                pass


if __name__ == "__main__":
    raise SystemExit(main())
