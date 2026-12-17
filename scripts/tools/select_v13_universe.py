#!/usr/bin/env python3
"""Ex-ante 5-gate dual-venue universe selector for VORTEX-ALFA V1.3.

Pure Python 3 stdlib implementation querying public Bybit V5 Linear and
Binance USDT-M Futures REST endpoints (or an offline JSON fixture) to
select deterministic, zero-lookahead operable universes (M1 HiVol & M4).
"""

from __future__ import annotations

import argparse
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import statistics
import sys
import time
from typing import Any
import urllib.error
import urllib.parse
import urllib.request

sys.dont_write_bytecode = True

ORACLE_SYMBOL = "BTCUSDT"
STANDARD_12: tuple[str, ...] = (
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
HIVOL_12: tuple[str, ...] = (
    "ZETAUSDT",
    "IOTXUSDT",
    "STRKUSDT",
    "RIVERUSDT",
    "EDENUSDT",
    "ALGOUSDT",
    "NMRUSDT",
    "ENAUSDT",
    "1000PEPEUSDT",
    "FILUSDT",
    "UNIUSDT",
    "DOGEUSDT",
)
STABLECOIN_BASES: frozenset[str] = frozenset(
    {
        "USDT",
        "USDC",
        "USDE",
        "FDUSD",
        "TUSD",
        "USDP",
        "DAI",
        "BUSD",
        "USDD",
        "PYUSD",
        "USD1",
        "RLUSD",
        "EUR",
        "EURI",
        "AEUR",
        "FRAX",
        "CRVUSD",
        "GHO",
        "LUSD",
        "SUSD",
        "USDS",
        "USTC",
    }
)

MIN_BIN_VOL24H_USDT = 50_000_000.0
MAX_MIN_NOTIONAL_BYB_USDT = 5.50
MAX_QTY_STEP_USD_BYB = 5.50
MAX_SPREAD_BIN_FLOOR_BPS = 2.0
MAX_SPREAD_BIN_HARD_CAP_BPS = 4.0
SPREAD_BIN_TICK_MULT = 1.05
MAX_SPREAD_BYB_BPS = 4.0
MIN_TICK_BPS_BYB = 0.5
MAX_TICK_BPS_BYB = 4.0
KLINE_LIMIT_1H = 168
ANNUAL_HOURS = 8760.0

USER_AGENT = "vortex-alfa-v13-selector"
BYBIT_BASE = "https://api.bybit.com"
BINANCE_BASE = "https://fapi.binance.com"


def _f(val: Any) -> float | None:
    if val is None or val == "":
        return None
    try:
        num = float(val)
    except (TypeError, ValueError):
        return None
    return num if math.isfinite(num) else None


def _http_get_json(url: str, timeout: float = 20.0, max_retries: int = 4) -> Any:
    last_err: Exception | None = None
    for attempt in range(max_retries):
        req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
        try:
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                return json.loads(resp.read().decode("utf-8"))
        except urllib.error.HTTPError as exc:
            last_err = exc
            if exc.code in (429, 500, 502, 503, 504) and attempt + 1 < max_retries:
                time.sleep(0.5 * (2**attempt))
                continue
            raise
        except (urllib.error.URLError, TimeoutError, json.JSONDecodeError) as exc:
            last_err = exc
            if attempt + 1 < max_retries:
                time.sleep(0.5 * (2**attempt))
                continue
            raise
    raise RuntimeError(f"GET {url} failed: {last_err}")


def fetch_bybit_instruments() -> list[dict[str, Any]]:
    items: list[dict[str, Any]] = []
    cursor = ""
    while True:
        params = {"category": "linear", "limit": "1000"}
        if cursor:
            params["cursor"] = cursor
        qs = urllib.parse.urlencode(params)
        payload = _http_get_json(f"{BYBIT_BASE}/v5/market/instruments-info?{qs}")
        if payload.get("retCode") != 0:
            raise RuntimeError(f"Bybit instruments retCode={payload.get('retCode')}: {payload.get('retMsg')}")
        res = payload.get("result") or {}
        items.extend(res.get("list") or [])
        nxt = str(res.get("nextPageCursor") or "").strip()
        if not nxt:
            break
        cursor = nxt
    return items


def fetch_live_snapshots() -> dict[str, Any]:
    byb_inst = fetch_bybit_instruments()
    byb_tick_resp = _http_get_json(f"{BYBIT_BASE}/v5/market/tickers?category=linear")
    if byb_tick_resp.get("retCode") != 0:
        raise RuntimeError(f"Bybit tickers retCode={byb_tick_resp.get('retCode')}")
    byb_tickers = (byb_tick_resp.get("result") or {}).get("list") or []
    bin_exch = _http_get_json(f"{BINANCE_BASE}/fapi/v1/exchangeInfo")
    bin_24h = _http_get_json(f"{BINANCE_BASE}/fapi/v1/ticker/24hr")
    bin_bbo = _http_get_json(f"{BINANCE_BASE}/fapi/v1/ticker/bookTicker")
    return {
        "bybit_instruments": byb_inst,
        "bybit_tickers": byb_tickers,
        "binance_exchange_info": bin_exch,
        "binance_ticker_24hr": bin_24h,
        "binance_book_ticker": bin_bbo,
    }


def fetch_binance_klines_1h(symbol: str, limit: int = KLINE_LIMIT_1H) -> list[list[Any]]:
    qs = urllib.parse.urlencode({"symbol": symbol, "interval": "1h", "limit": str(limit)})
    data = _http_get_json(f"{BINANCE_BASE}/fapi/v1/klines?{qs}")
    if not isinstance(data, list):
        raise RuntimeError(f"Unexpected klines payload for {symbol}")
    return data


def compute_realized_vol_7d(klines: list[list[Any]]) -> dict[str, Any] | None:
    closes: list[float] = []
    for row in klines:
        if not isinstance(row, (list, tuple)) or len(row) < 5:
            return None
        c = _f(row[4])
        if c is None or c <= 0.0:
            return None
        closes.append(c)
    if len(closes) != KLINE_LIMIT_1H:
        return None
    log_rets = [math.log(closes[i] / closes[i - 1]) for i in range(1, len(closes))]
    if len(log_rets) != KLINE_LIMIT_1H - 1:
        return None
    sigma_1h = statistics.stdev(log_rets)
    sigma_bps = sigma_1h * 10_000.0
    sigma_ann = sigma_1h * math.sqrt(ANNUAL_HOURS)
    return {
        "klines_count": len(closes),
        "returns_count": len(log_rets),
        "sigma_7d_1h": sigma_1h,
        "sigma_7d_1h_bps": round(sigma_bps, 6),
        "sigma_ann": round(sigma_ann, 6),
        "sigma_ann_pct": round(sigma_ann * 100.0, 4),
    }


def _spread_bps(bid: float | None, ask: float | None) -> float | None:
    if bid is None or ask is None or bid <= 0.0 or ask < bid:
        return None
    mid = 0.5 * (bid + ask)
    if mid <= 0.0:
        return None
    val = ((ask - bid) / mid) * 10_000.0
    return val if math.isfinite(val) else None


def _is_bybit_eligible_inst(inst: dict[str, Any]) -> bool:
    delivery = str(inst.get("deliveryTime") or "0").strip()
    return (
        inst.get("status") == "Trading"
        and inst.get("contractType") == "LinearPerpetual"
        and inst.get("quoteCoin") == "USDT"
        and inst.get("settleCoin") == "USDT"
        and not bool(inst.get("isPreListing"))
        and delivery in ("0", "")
    )


def _binance_tick_size(inst: dict[str, Any] | None) -> float | None:
    for flt in (inst or {}).get("filters") or []:
        if flt.get("filterType") == "PRICE_FILTER":
            return _f(flt.get("tickSize"))
    return None


def _is_binance_eligible_inst(inst: dict[str, Any]) -> bool:
    return (
        inst.get("status") == "TRADING"
        and inst.get("contractType") == "PERPETUAL"
        and inst.get("quoteAsset") == "USDT"
        and inst.get("marginAsset") == "USDT"
    )


def evaluate_symbol(
    symbol: str,
    byb_inst: dict[str, Any] | None,
    byb_tick: dict[str, Any] | None,
    bin_inst: dict[str, Any] | None,
    bin_24h: dict[str, Any] | None,
    bin_bbo: dict[str, Any] | None,
) -> dict[str, Any]:
    failed: list[str] = []
    if symbol == ORACLE_SYMBOL:
        failed.append("oracle_symbol_excluded")
    if byb_inst is None or not _is_bybit_eligible_inst(byb_inst):
        failed.append("bybit_not_trading_linear_usdt_perp")
    if bin_inst is None or not _is_binance_eligible_inst(bin_inst):
        failed.append("binance_not_trading_usdt_perp")
    base_bin = str((bin_inst or {}).get("baseAsset") or "").upper()
    base_byb = str((byb_inst or {}).get("baseCoin") or "").upper()
    if base_bin in STABLECOIN_BASES or base_byb in STABLECOIN_BASES:
        failed.append("stablecoin_excluded")

    gate1_ok = len(failed) == 0

    vol24h_bin = _f((bin_24h or {}).get("quoteVolume"))
    vol24h_byb = _f((byb_tick or {}).get("turnover24h"))
    gate2_ok = vol24h_bin is not None and vol24h_bin >= MIN_BIN_VOL24H_USDT
    if not gate2_ok:
        failed.append("gate2_vol24h_bin_lt_50m")

    lot = (byb_inst or {}).get("lotSizeFilter") or {}
    pf = (byb_inst or {}).get("priceFilter") or {}
    min_notional_byb = _f(lot.get("minNotionalValue"))
    qty_step_byb = _f(lot.get("qtyStep"))
    min_order_qty_byb = _f(lot.get("minOrderQty"))
    tick_size_byb = _f(pf.get("tickSize"))
    mark_px_byb = _f((byb_tick or {}).get("markPrice")) or _f((byb_tick or {}).get("lastPrice"))

    qty_step_usd = (
        qty_step_byb * mark_px_byb
        if qty_step_byb is not None and qty_step_byb > 0.0 and mark_px_byb is not None and mark_px_byb > 0.0
        else None
    )
    min_not_ok = min_notional_byb is not None and 0.0 < min_notional_byb <= MAX_MIN_NOTIONAL_BYB_USDT
    step_usd_ok = qty_step_usd is not None and qty_step_usd <= MAX_QTY_STEP_USD_BYB
    if not min_not_ok:
        failed.append("gate3_min_notional_gt_5.50")
    if not step_usd_ok:
        failed.append("gate3_qty_step_usd_gt_5.50")
    gate3_ok = min_not_ok and step_usd_ok

    bid_b = _f((bin_bbo or {}).get("bidPrice"))
    ask_b = _f((bin_bbo or {}).get("askPrice"))
    bid_y = _f((byb_tick or {}).get("bid1Price"))
    ask_y = _f((byb_tick or {}).get("ask1Price"))
    tick_size_bin = _binance_tick_size(bin_inst)
    bin_mid = (
        0.5 * (bid_b + ask_b)
        if bid_b is not None and ask_b is not None and bid_b > 0.0 and ask_b >= bid_b
        else None
    )
    tick_bps_bin = (
        (tick_size_bin / bin_mid) * 10_000.0
        if tick_size_bin is not None and tick_size_bin > 0.0 and bin_mid is not None and bin_mid > 0.0
        else None
    )
    eff_max_spread_bin_bps = (
        min(
            MAX_SPREAD_BIN_HARD_CAP_BPS,
            max(MAX_SPREAD_BIN_FLOOR_BPS, SPREAD_BIN_TICK_MULT * tick_bps_bin),
        )
        if tick_bps_bin is not None
        else None
    )
    spread_bin_bps = _spread_bps(bid_b, ask_b)
    spread_byb_bps = _spread_bps(bid_y, ask_y)
    sp_bin_ok = (
        spread_bin_bps is not None
        and eff_max_spread_bin_bps is not None
        and spread_bin_bps <= eff_max_spread_bin_bps
    )
    sp_byb_ok = spread_byb_bps is not None and spread_byb_bps <= MAX_SPREAD_BYB_BPS
    if not sp_bin_ok:
        failed.append("gate4_spread_bin_gt_eff_cap")
    if not sp_byb_ok:
        failed.append("gate4_spread_byb_gt_4.0bps")
    gate4_ok = sp_bin_ok and sp_byb_ok

    tick_bps_byb = (
        (tick_size_byb / mark_px_byb) * 10_000.0
        if tick_size_byb is not None and tick_size_byb > 0.0 and mark_px_byb is not None and mark_px_byb > 0.0
        else None
    )
    gate5_ok = tick_bps_byb is not None and MIN_TICK_BPS_BYB <= tick_bps_byb <= MAX_TICK_BPS_BYB
    if not gate5_ok:
        failed.append("gate5_tick_bps_outside_0.5_4.0")

    return {
        "symbol": symbol,
        "present_bybit": byb_inst is not None,
        "present_binance": bin_inst is not None,
        "gate1_dual_trading": gate1_ok,
        "gate2_bin_vol24h": gate2_ok,
        "gate3_micro64_quant": gate3_ok,
        "gate4_spread_bbo": gate4_ok,
        "gate5_tick_maker_bps": gate5_ok,
        "passed_structural_5": gate1_ok and gate2_ok and gate3_ok and gate4_ok and gate5_ok,
        "failed_gates": failed,
        "in_standard_12": symbol in STANDARD_12,
        "vol24h_bin": round(vol24h_bin, 2) if vol24h_bin is not None else None,
        "vol24h_byb": round(vol24h_byb, 2) if vol24h_byb is not None else None,
        "mark_px_byb": mark_px_byb,
        "tick_size_byb": tick_size_byb,
        "tick_bps_byb": round(tick_bps_byb, 6) if tick_bps_byb is not None else None,
        "tick_size_bin": tick_size_bin,
        "tick_bps_bin": round(tick_bps_bin, 6) if tick_bps_bin is not None else None,
        "gate4_eff_max_spread_bin_bps": round(eff_max_spread_bin_bps, 6)
        if eff_max_spread_bin_bps is not None
        else None,
        "qty_step_byb": qty_step_byb,
        "qty_step_usd": round(qty_step_usd, 6) if qty_step_usd is not None else None,
        "min_order_qty_byb": min_order_qty_byb,
        "min_notional_byb": min_notional_byb,
        "spread_bin_bps": round(spread_bin_bps, 6) if spread_bin_bps is not None else None,
        "spread_byb_bps": round(spread_byb_bps, 6) if spread_byb_bps is not None else None,
    }


def run_selection(
    snapshots: dict[str, Any],
    *,
    mode: str = "hivol",
    sort_by: str | None = None,
    top_n: int | None = None,
    klines_map: dict[str, list[list[Any]]] | None = None,
    request_delay_ms: int = 60,
) -> dict[str, Any]:
    eff_sort = sort_by if sort_by is not None else ("bybit_volume" if mode == "extra6" else "sigma")
    byb_inst_map = {
        str(x.get("symbol")): x for x in snapshots.get("bybit_instruments", []) if x.get("symbol")
    }
    byb_tick_map = {
        str(x.get("symbol")): x for x in snapshots.get("bybit_tickers", []) if x.get("symbol")
    }
    bin_exch_syms = (snapshots.get("binance_exchange_info") or {}).get("symbols") or []
    bin_inst_map = {str(x.get("symbol")): x for x in bin_exch_syms if x.get("symbol")}
    bin_24h_map = {
        str(x.get("symbol")): x for x in snapshots.get("binance_ticker_24hr", []) if x.get("symbol")
    }
    bin_bbo_map = {
        str(x.get("symbol")): x for x in snapshots.get("binance_book_ticker", []) if x.get("symbol")
    }

    byb_linear_perps = sum(1 for v in byb_inst_map.values() if _is_bybit_eligible_inst(v))
    bin_usdt_perps = sum(1 for v in bin_inst_map.values() if _is_binance_eligible_inst(v))
    all_symbols = sorted(set(byb_inst_map) | set(bin_inst_map))
    dual_set = set(byb_inst_map) & set(bin_inst_map)

    eval_map: dict[str, dict[str, Any]] = {}
    structural_pass: list[dict[str, Any]] = []
    for sym in all_symbols:
        ev = evaluate_symbol(
            sym,
            byb_inst_map.get(sym),
            byb_tick_map.get(sym),
            bin_inst_map.get(sym),
            bin_24h_map.get(sym),
            bin_bbo_map.get(sym),
        )
        eval_map[sym] = ev
        if ev["passed_structural_5"]:
            structural_pass.append(ev)

    eligible: list[dict[str, Any]] = []
    for idx, ev in enumerate(structural_pass):
        sym = ev["symbol"]
        if klines_map is not None:
            raw_klines = klines_map.get(sym, [])
        else:
            if idx > 0 and request_delay_ms > 0:
                time.sleep(request_delay_ms / 1000.0)
            raw_klines = fetch_binance_klines_1h(sym, KLINE_LIMIT_1H)
        vol = compute_realized_vol_7d(raw_klines)
        if vol is None:
            ev["failed_gates"].append("klines_incomplete_168h")
            ev["passed_all_gates"] = False
            continue
        ev.update(vol)
        ev["passed_all_gates"] = True
        eligible.append(ev)

    pool = [e for e in eligible if not (mode == "extra6" and e["in_standard_12"])]
    if eff_sort == "bybit_volume":
        pool.sort(key=lambda c: (-(c["vol24h_byb"] or 0.0), -(c["vol24h_bin"] or 0.0), c["symbol"]))
    elif eff_sort == "volume":
        pool.sort(key=lambda c: (-(c["vol24h_bin"] or 0.0), -c["sigma_7d_1h_bps"], c["symbol"]))
    else:
        pool.sort(key=lambda c: (-c["sigma_7d_1h_bps"], -(c["vol24h_bin"] or 0.0), c["symbol"]))

    target_n = top_n if top_n is not None else (12 if mode == "hivol" else 6)
    selected = []
    for rank, item in enumerate(pool[:target_n], start=1):
        row = dict(item)
        row["rank"] = rank
        selected.append(row)
    alternates = []
    for rank, item in enumerate(pool[target_n : target_n + 10], start=target_n + 1):
        row = dict(item)
        row["rank"] = rank
        alternates.append(row)

    rank_lookup = {r["symbol"]: r["rank"] for r in selected + alternates}
    for rank, item in enumerate(pool, start=1):
        rank_lookup.setdefault(item["symbol"], rank)
    selected_syms = [r["symbol"] for r in selected]
    selected_set = set(selected_syms)
    std_set = set(STANDARD_12)
    hivol_set = set(HIVOL_12)
    union_tradeable = sorted((std_set | hivol_set | selected_set) - {ORACLE_SYMBOL})
    all_feeder_syms = [ORACLE_SYMBOL] + union_tradeable

    def _diag(sym: str) -> dict[str, Any]:
        ev = eval_map.get(sym)
        if ev is None:
            return {"symbol": sym, "present_bybit": False, "present_binance": False, "passed_all_gates": False}
        out = dict(ev)
        out["passed_all_gates"] = bool(ev.get("passed_all_gates", False))
        out["selected"] = sym in selected_set
        out["rank"] = rank_lookup.get(sym)
        return out

    hi_vol_rejected = [
        _diag(ev["symbol"])
        for ev in eval_map.values()
        if ev["symbol"] in dual_set
        and not ev.get("passed_all_gates", False)
        and (ev.get("vol24h_bin") or 0.0) >= MIN_BIN_VOL24H_USDT
    ]
    hi_vol_rejected.sort(key=lambda r: (-(r.get("vol24h_bin") or 0.0), r["symbol"]))

    return {
        "generated_utc": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "mode": mode,
        "sort_by": eff_sort,
        "source": "offline_fixture" if klines_map is not None else "live_bybit_v5_and_binance_usdm",
        "gates_spec": {
            "gate1_dual_trading": "Trading USDT Perpetual on both venues, exact identical symbol, != BTCUSDT, non-stablecoin",
            "gate2_min_bin_vol24h_usdt": MIN_BIN_VOL24H_USDT,
            "gate3_max_min_notional_byb_usdt": MAX_MIN_NOTIONAL_BYB_USDT,
            "gate3_max_qty_step_usd_byb": MAX_QTY_STEP_USD_BYB,
            "gate4_spread_bin_floor_bps": MAX_SPREAD_BIN_FLOOR_BPS,
            "gate4_spread_bin_hard_cap_bps": MAX_SPREAD_BIN_HARD_CAP_BPS,
            "gate4_spread_bin_tick_mult": SPREAD_BIN_TICK_MULT,
            "gate4_max_spread_byb_bps": MAX_SPREAD_BYB_BPS,
            "gate4_alignment_note": "1-tick consistent alignment with Gate 5 [0.5, 4.0] bps: spread_bin <= min(4.0, max(2.0, 1.05 * tick_bps_bin)), spread_byb <= 4.0",
            "gate5_tick_bps_byb_range": [MIN_TICK_BPS_BYB, MAX_TICK_BPS_BYB],
            "vol_window_1h_bars": KLINE_LIMIT_1H,
        },
        "counts": {
            "bybit_linear_perps": byb_linear_perps,
            "binance_usdt_perps": bin_usdt_perps,
            "dual_venue_intersection": len(dual_set),
            "passed_gate1": sum(1 for e in eval_map.values() if e["gate1_dual_trading"]),
            "passed_gate2": sum(1 for e in eval_map.values() if e["gate1_dual_trading"] and e["gate2_bin_vol24h"]),
            "passed_gate3": sum(1 for e in eval_map.values() if e["gate1_dual_trading"] and e["gate3_micro64_quant"]),
            "passed_gate4": sum(1 for e in eval_map.values() if e["gate1_dual_trading"] and e["gate4_spread_bbo"]),
            "passed_gate5": sum(1 for e in eval_map.values() if e["gate1_dual_trading"] and e["gate5_tick_maker_bps"]),
            "passed_all_5_structural": len(structural_pass),
            "klines_complete_168h": len(eligible),
            "mode_pool_count": len(pool),
            "selected_count": len(selected),
        },
        "selected_symbols": selected_syms,
        "selected": selected,
        "alternates": alternates,
        "standard_12_overlap": {
            "count": len(selected_set & std_set),
            "symbols": [s for s in selected_syms if s in std_set],
            "hivol_exclusive": [s for s in selected_syms if s not in std_set],
            "standard_exclusive": sorted(std_set - selected_set),
        },
        "hivol_12_overlap": {
            "count": len(selected_set & hivol_set),
            "symbols": [s for s in selected_syms if s in hivol_set],
            "extra6_exclusive": [s for s in selected_syms if s not in hivol_set],
            "hivol_exclusive": sorted(hivol_set - selected_set),
        },
        "union_all_universes": {
            "oracle_symbol": ORACLE_SYMBOL,
            "tradeable_symbols": union_tradeable,
            "tradeable_count": len(union_tradeable),
            "all_feeder_symbols": all_feeder_syms,
            "total_count": len(all_feeder_syms),
        },
        "notable_rejected_audit": {
            "ZECUSDT": _diag("ZECUSDT"),
            "BTCUSDT": {**_diag("BTCUSDT"), "excluded_reason": "ORACLE_SYMBOL"},
            "standard_12_status": [_diag(s) for s in STANDARD_12],
            "high_volume_rejected_top15": hi_vol_rejected[:15],
        },
    }


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="Ex-ante 5-gate Bybit+Binance universe selector")
    ap.add_argument("--mode", choices=["hivol", "extra6"], default="hivol")
    ap.add_argument("--sort-by", choices=["sigma", "volume", "bybit_volume"], default=None)
    ap.add_argument("--top-n", type=int, default=None)
    ap.add_argument("--out-json", type=Path, required=True)
    ap.add_argument("--offline-fixture", type=Path, default=None)
    ap.add_argument("--request-delay-ms", type=int, default=60)
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    if args.offline_fixture is not None:
        fixture = json.loads(args.offline_fixture.read_text(encoding="utf-8"))
        snapshots = fixture
        klines_map = fixture.get("binance_klines", {})
    else:
        snapshots = fetch_live_snapshots()
        klines_map = None

    report = run_selection(
        snapshots,
        mode=args.mode,
        sort_by=args.sort_by,
        top_n=args.top_n,
        klines_map=klines_map,
        request_delay_ms=args.request_delay_ms,
    )
    args.out_json.parent.mkdir(parents=True, exist_ok=True)
    payload = json.dumps(report, indent=2) + "\n"
    args.out_json.write_bytes(payload.encode("utf-8"))

    target_n = args.top_n if args.top_n is not None else (12 if args.mode == "hivol" else 6)
    if len(report["selected_symbols"]) < target_n:
        print(
            f"ERROR: only {len(report['selected_symbols'])} candidates passed (expected {target_n})",
            file=sys.stderr,
        )
        return 2
    print(
        f"SELECTED ({args.mode}, n={len(report['selected_symbols'])}): "
        + ", ".join(report["selected_symbols"])
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
