"""Thread-safe LRU Bybit V5 linear OHLC kline cache with streaming bounded-RAM vault fallback."""
from __future__ import annotations

from collections import OrderedDict
from collections.abc import Iterator
import json
from pathlib import Path
import threading
import time
from typing import Any
import urllib.parse
import urllib.request

from . import E8_F, UNIVERSES, is_forbidden_all, resolve_arm_strict, resolve_tier_strict, vault_dir_for_arm
from .vault_store import VaultObservatoryStore, _f, _i

_INTERVALS: dict[str, tuple[str, int, float]] = {
    "1m": ("1", 60_000, 15.0),
    "5m": ("5", 300_000, 30.0),
    "15m": ("15", 900_000, 60.0),
    "1h": ("60", 3_600_000, 120.0),
}
_ALLOWED_SYMBOLS: frozenset[str] = frozenset().union(*UNIVERSES.values(), {"BTCUSDT"})
_MAX_SCAN_BYTES = 1 * 1024 * 1024
_OFFLINE_CACHE_TTL_S = 15.0


def _px_keys(row: dict[str, Any], fkeys: tuple[str, ...], e8keys: tuple[str, ...]) -> float:
    for k in fkeys:
        if (px := _f(row.get(k))) > 0.0:
            return px
    for k in e8keys:
        if (raw := _i(row.get(k))) > 0:
            return raw / E8_F
    return 0.0


def _iter_jsonl_tail(path: Path) -> Iterator[dict[str, Any]]:
    if not path.is_file():
        return
    try:
        sz = path.stat().st_size
        with path.open("rb") as fh:
            if sz > _MAX_SCAN_BYTES:
                fh.seek(sz - _MAX_SCAN_BYTES)
                fh.readline()
            for ln in fh:
                if s := ln.decode("utf-8", errors="replace").strip():
                    try:
                        if isinstance(obj := json.loads(s), dict):
                            yield obj
                    except ValueError:
                        pass
    except OSError:
        return


def _ts_ms(row: dict[str, Any], *ns_keys: str) -> int:
    for k in ns_keys:
        if (ns := _i(row.get(k))) > 0:
            return ns // 1_000_000
    return max(0, _i(row.get("ts_ms")))


def _norm_tms(raw_t: Any) -> int:
    t = _i(raw_t)
    return t * 1000 if 0 < t < 100_000_000_000 else t


class _Bucketizer:
    __slots__ = ("bucket_ms", "buckets", "count")

    def __init__(self, bucket_ms: int) -> None:
        self.bucket_ms = bucket_ms
        self.buckets: dict[int, list[Any]] = {}
        self.count = 0

    def add(self, tms: int, px: float) -> None:
        if tms <= 0 or px <= 0.0:
            return
        self.add_ohlc(tms, px, px, px, px, 1.0)

    def add_ohlc(self, tms: int, o: float, h: float, l: float, c: float, v: float = 1.0) -> None:
        if tms <= 0 or o <= 0.0 or h <= 0.0 or l <= 0.0 or c <= 0.0:
            return
        hi = max(o, h, l, c)
        lo = min(o, h, l, c)
        vol = max(0.0, float(v))
        self.count += 1
        b = (tms // self.bucket_ms) * self.bucket_ms
        if (cur := self.buckets.get(b)) is None:
            self.buckets[b] = [o, hi, lo, c, vol, tms, tms]
        else:
            if hi > cur[1]:
                cur[1] = hi
            if lo < cur[2]:
                cur[2] = lo
            if tms >= cur[6]:
                cur[3] = c
                cur[6] = tms
            if tms < cur[5]:
                cur[0] = o
                cur[5] = tms
            cur[4] += vol

    def finalize(self, limit: int) -> list[dict[str, Any]]:
        if not self.buckets:
            return []
        keys = sorted(self.buckets)[-limit:]
        return [
            {"t": b, "o": v[0], "h": v[1], "l": v[2], "c": v[3], "v": float(v[4])}
            for b in keys
            for v in (self.buckets[b],)
        ]


class KlinesCache:
    """Thread-safe Bybit V5 linear kline cache with deterministic streaming vault offline fallback."""

    def __init__(
        self, vault_dir: Path | None = None, store: VaultObservatoryStore | None = None,
        offline: bool = False, max_entries: int = 128, bybit_timeout_s: float = 3.0,
    ) -> None:
        self.vault_dir = Path(vault_dir) if vault_dir else (store.vault_dir if store else None)
        self.store = store
        self.offline = bool(offline)
        self.max_entries = max(1, int(max_entries))
        self.bybit_timeout_s = max(0.2, float(bybit_timeout_s))
        self._lock = threading.Lock()
        self._cache: OrderedDict[tuple[Any, ...], tuple[float, list[dict[str, Any]]]] = OrderedDict()

    def _cache_get(self, key: tuple[Any, ...], ttl: float) -> list[dict[str, Any]] | None:
        now = time.monotonic()
        with self._lock:
            hit = self._cache.get(key)
            if hit is not None and (now - hit[0]) < ttl:
                self._cache.move_to_end(key)
                return [dict(c) for c in hit[1]]
            if hit is not None:
                del self._cache[key]
        return None

    def _cache_put(self, key: tuple[Any, ...], candles: list[dict[str, Any]]) -> None:
        if not candles:
            return
        with self._lock:
            self._cache[key] = (time.monotonic(), [dict(c) for c in candles])
            self._cache.move_to_end(key)
            while len(self._cache) > self.max_entries:
                self._cache.popitem(last=False)

    def _fetch_bybit(self, sym: str, bybit_iv: str, limit: int) -> list[dict[str, Any]]:
        query = urllib.parse.urlencode({"category": "linear", "symbol": sym, "interval": bybit_iv, "limit": limit})
        req = urllib.request.Request(
            f"https://api.bybit.com/v5/market/kline?{query}",
            headers={"User-Agent": "VORTEX-5-EXPERIMENTAL/5.0"},
        )
        with urllib.request.urlopen(req, timeout=self.bybit_timeout_s) as resp:
            payload = json.loads(resp.read().decode("utf-8", errors="replace"))
        if not isinstance(payload, dict) or payload.get("retCode") != 0:
            return []
        candles: list[dict[str, Any]] = []
        for row in (payload.get("result") or {}).get("list") or ():
            if not isinstance(row, (list, tuple)) or len(row) < 6:
                continue
            tms = _i(row[0])
            o, h, l, c, v = _f(row[1]), _f(row[2]), _f(row[3]), _f(row[4]), _f(row[5], -1.0)
            if tms > 0 and o > 0 and h > 0 and l > 0 and c > 0 and v >= 0.0:
                candles.append({"t": tms, "o": o, "h": h, "l": l, "c": c, "v": v})
        candles.sort(key=lambda item: item["t"])
        return candles[-limit:]

    def _offline_candles(
        self, canon_arm: str, sym: str, bucket_ms: int, limit: int,
        ctx: dict[str, Any], open_pos: dict[str, Any] | None,
    ) -> list[dict[str, Any]]:
        bz = _Bucketizer(bucket_ms)
        for bar in ctx.get("mid_bars") or ():
            if isinstance(bar, (list, tuple)) and len(bar) >= 5:
                v = _f(bar[5], 1.0) if len(bar) >= 6 else 1.0
                bz.add_ohlc(_norm_tms(bar[0]), _f(bar[1]), _f(bar[2]), _f(bar[3]), _f(bar[4]), v)
        candles = bz.finalize(limit)

        if not candles:
            for pt in ctx.get("mid_points") or ():
                if isinstance(pt, (list, tuple)) and len(pt) >= 2:
                    bz.add(_norm_tms(pt[0]), _f(pt[1]))
            candles = bz.finalize(limit)

        if not candles and self.vault_dir is not None:
            for rec in _iter_jsonl_tail(self.vault_dir / "market_1m.jsonl"):
                if (tms := _ts_ms(rec, "ts_ns")) <= 0:
                    continue
                for s_row in rec.get("symbols") or ():
                    if isinstance(s_row, dict) and str(s_row.get("symbol") or "").upper() == sym:
                        c_px = _px_keys(
                            s_row,
                            ("close_mid", "mid_px", "mark_px", "close", "px", "price"),
                            ("close_mid_e8", "mid_e8", "mid_px_e8", "mark_px_e8", "close_e8"),
                        )
                        if c_px > 0.0:
                            o_px = _px_keys(s_row, ("open_mid", "open"), ("open_mid_e8",)) or c_px
                            h_px = _px_keys(s_row, ("high_mid", "high"), ("high_mid_e8",)) or max(o_px, c_px)
                            l_px = _px_keys(s_row, ("low_mid", "low"), ("low_mid_e8",)) or min(o_px, c_px)
                            ticks = max(0.0, _f(s_row.get("ticks_1m"), 1.0))
                            bz.add_ohlc(tms, o_px, h_px, l_px, c_px, ticks)
            candles = bz.finalize(limit)

        arm_dir = (self.vault_dir / vault_dir_for_arm(canon_arm)) if self.vault_dir is not None else None
        if not candles and arm_dir is not None:
            for rec in _iter_jsonl_tail(arm_dir / "regime_1m.jsonl"):
                if (tms := _ts_ms(rec, "ts_ns")) <= 0:
                    continue
                for s_row in rec.get("symbols") or ():
                    if isinstance(s_row, dict) and str(s_row.get("symbol") or "").upper() == sym:
                        px = _px_keys(
                            s_row,
                            ("mid_px", "mark_px", "close", "px", "price"),
                            ("mid_e8", "mid_px_e8", "mark_px_e8", "mark_price_e8", "close_e8", "px_e8"),
                        )
                        bz.add(tms, px)
            candles = bz.finalize(limit)

        if not candles:
            for pt in ctx.get("price_points") or ():
                if isinstance(pt, (list, tuple)) and len(pt) >= 2:
                    bz.add(_norm_tms(pt[0]), _f(pt[1]))
            candles = bz.finalize(limit)

        if not candles and arm_dir is not None:
            for ev in _iter_jsonl_tail(arm_dir / "events.jsonl"):
                if str(ev.get("symbol") or "").upper() == sym and (tms := _ts_ms(ev, "ts_ns", "ref_ts_ns")) > 0:
                    px = _px_keys(ev, ("mark_px", "ref_px"), ("ref_px_e8", "mark_price_e8", "mark_px_e8", "entry_px_e8"))
                    bz.add(tms, px)
            for tr in _iter_jsonl_tail(arm_dir / "trades.jsonl"):
                if str(tr.get("symbol") or "").upper() != sym:
                    continue
                for ts_keys, pk_f, pk_e8 in (
                    (("first_fill_ts_ns", "close_ts_ns", "ts_ns"), ("entry_px",), ("entry_px_e8",)),
                    (("close_ts_ns", "ts_ns"), ("exit_px",), ("exit_px_e8",)),
                ):
                    if (tms := _ts_ms(tr, *ts_keys)) > 0:
                        bz.add(tms, _px_keys(tr, pk_f, pk_e8))
            candles = bz.finalize(limit)

        if not candles and self.store is not None:
            now_ms = int(time.time() * 1000)
            for p in self.store.get_audit_payload().get("open_positions") or ():
                if str(p.get("symbol") or "").upper() != sym:
                    continue
                ets = _i(p.get("entry_ts_ns")) // 1_000_000
                bz.add(ets if ets > 0 else now_ms, _f(p.get("entry_px")))
                bz.add(now_ms, _f(p.get("mark_px")))
            candles = bz.finalize(limit)

        if open_pos is not None and bz.count <= 1:
            epx, mpx = _f(open_pos.get("entry_px")), _f(open_pos.get("mark_px"))
            if epx > 0.0 and mpx > 0.0:
                now_ms = int(time.time() * 1000)
                ets = _i(open_pos.get("entry_ts_ns")) // 1_000_000
                bz.add(ets if ets > 0 else now_ms, epx)
                if bz.count <= 1:
                    bz.add(now_ms, mpx)
                candles = bz.finalize(limit)
        return candles

    def get_klines(self, symbol: str, interval: str, arm: str, tier: str, limit: int = 120) -> dict[str, Any]:
        """Return validated OHLC candles (Bybit V5 cached or cached streaming vault fallback) plus overlays."""
        canon_arm, canon_tier = resolve_arm_strict(arm), resolve_tier_strict(tier)
        iv = str(interval or "").strip()
        if is_forbidden_all(iv) or iv not in _INTERVALS:
            raise ValueError(f"unsupported kline interval: {interval!r}")
        sym = str(symbol or "").strip().upper()
        if is_forbidden_all(sym) or not (sym.isascii() and sym.isalnum()) or sym not in _ALLOWED_SYMBOLS:
            raise ValueError(f"unknown or forbidden symbol: {symbol!r}")
        lim = max(1, min(500, 120 if limit is None else int(limit)))

        ctx = self.store.get_klines_context(canon_arm, canon_tier, sym) if self.store is not None else {}
        open_pos, markers = ctx.get("open_position"), list(ctx.get("trade_markers") or ())
        bybit_iv, bucket_ms, ttl = _INTERVALS[iv]
        candles: list[dict[str, Any]] = []
        source, cached = "vault_offline_fallback", False

        if not self.offline:
            b_key = ("bybit", sym, iv, lim)
            if (hit := self._cache_get(b_key, ttl)) is not None:
                candles, source, cached = hit, "bybit_v5", True
            else:
                try:
                    if fetched := self._fetch_bybit(sym, bybit_iv, lim):
                        self._cache_put(b_key, fetched)
                        candles, source, cached = fetched, "bybit_v5", False
                except Exception:
                    candles = []

        if not candles:
            off_key = ("offline", canon_arm, canon_tier, sym, iv, lim)
            if (hit := self._cache_get(off_key, _OFFLINE_CACHE_TTL_S)) is not None:
                candles, source, cached = hit, "vault_offline_fallback", True
            else:
                candles = self._offline_candles(canon_arm, sym, bucket_ms, lim, ctx, open_pos)
                self._cache_put(off_key, candles)
                source, cached = "vault_offline_fallback", False

        return {
            "symbol": sym, "interval": iv, "arm": canon_arm, "tier": canon_tier,
            "source": source, "cached": cached, "candles": candles,
            "overlays": {
                "open_position": open_pos,
                "entry_px": open_pos["entry_px"] if open_pos else None,
                "tp_px": open_pos.get("tp_px") if open_pos else None,
                "sl_px": open_pos.get("sl_px") if open_pos else None,
                "liq_px": open_pos.get("liq_px") if open_pos else None,
                "trade_markers": markers,
            },
            "trade_markers": markers,
        }
