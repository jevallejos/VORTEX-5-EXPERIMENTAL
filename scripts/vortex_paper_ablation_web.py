#!/usr/bin/env python3
"""Read-only Web Observatory CLI facade for VORTEX-5-EXPERIMENTAL Sprint #01 (:8795) & legacy pilot store."""
from __future__ import annotations

import argparse
from collections import defaultdict, deque
from datetime import datetime, timezone
from http.server import ThreadingHTTPServer
import json
import os
from pathlib import Path
import sys
import threading
import time
from typing import Any

sys.dont_write_bytecode = True

_SCRIPTS_DIR = Path(__file__).resolve().parent
if str(_SCRIPTS_DIR) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIR))

from web_observatory import CAUSAL_DIFF_PAIRS, M_CUM_V5, T_CRIT_V5, V5_ARMS  # noqa: E402
from web_observatory.http_server import make_observatory_handler  # noqa: E402
from web_observatory.klines_cache import KlinesCache  # noqa: E402
from web_observatory.vault_store import (  # noqa: E402
    MIB, VaultObservatoryStore, _JsonlTail, _collect_server_health, _f as _num, _i as _int,
)

ACTIVE_ARMS = tuple(a for a, *_ in V5_ARMS)
ACTIVE_ARMS_SET = set(ACTIVE_ARMS)
TIERS = ("Tier100", "Tier200", "Tier1000", "Tier2000")
_TIER_INIT_USD = {"Tier100": 100.0, "Tier200": 200.0, "Tier1000": 1000.0, "Tier2000": 2000.0}
TARGET_HOURS, MAX_STORED_TRADES, HEALTH_TTL_SECS = 120.0, 2000, 10.0
_VETO_KEYS = ("oracle", "hawkes", "friction", "vol_cap", "storm_shield", "dir_drift", "btc_guard", "slot_cap", "imbalance_penalty")


class BoundedThreadingHTTPServer(ThreadingHTTPServer):
    """ThreadingHTTPServer with daemon threads and bounded concurrent worker semaphore."""

    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, server_address: tuple[str, int], RequestHandlerClass: Any, max_workers: int = 8) -> None:
        self._req_sem = threading.BoundedSemaphore(max(1, int(max_workers)))
        super().__init__(server_address, RequestHandlerClass)

    def process_request_thread(self, request: Any, client_address: Any) -> None:
        try:
            super().process_request_thread(request, client_address)
        finally:
            self._req_sem.release()

    def process_request(self, request: Any, client_address: Any) -> None:
        self._req_sem.acquire()
        try:
            super().process_request(request, client_address)
        except Exception:
            self._req_sem.release()
            raise


def _fmt_hms(secs: float | int | None) -> str:
    if secs is None:
        return "-"
    t = max(0, int(secs))
    return f"{t // 3600:02d}h{(t % 3600) // 60:02d}m{t % 60:02d}s"


def _norm_pos(row: dict[str, Any]) -> dict[str, Any]:
    entry, mark, liq = _int(row.get("entry_px_e8")) / 1e8, _int(row.get("mark_px_e8")) / 1e8, _int(row.get("liq_px_e8")) / 1e8
    tp_raw, sl_raw, side = row.get("tp_px_e8"), row.get("sl_px_e8"), str(row.get("side") or "")
    dliq = (((mark - liq) / mark * 100.0) if side == "Long" else ((liq - mark) / mark * 100.0)) if (mark > 0.0 and liq > 0.0) else None
    return {
        "arm": str(row.get("arm") or ""), "tier": str(row.get("tier") or ""), "symbol": str(row.get("symbol") or ""), "side": side,
        "qty": _int(row.get("qty_e8")) / 1e8, "entry_px": entry, "mark_px": mark,
        "tp_px": (_int(tp_raw) / 1e8) if tp_raw is not None else None, "sl_px": (_int(sl_raw) / 1e8) if sl_raw is not None else None,
        "liq_px": liq, "dist_liq_pct": round(dliq, 2) if dliq is not None else None,
        "upnl_usd": _int(row.get("upnl_e8")) / 1e8, "hold_secs": _num(row.get("hold_secs")), "entry_ts_ns": _int(row.get("entry_ts_ns")),
    }


def _norm_trade(row: dict[str, Any]) -> dict[str, Any]:
    fees_e8 = _int(row["fees_e8"]) if row.get("fees_e8") is not None else _int(row.get("fee_in_e8")) + _int(row.get("fee_out_e8"))
    hold_s = _num(row["hold_secs"]) if row.get("hold_secs") is not None else (_int(row.get("hold_ns")) / 1e9)
    return {
        "ts_ns": _int(row.get("close_ts_ns") or row.get("ts_ns")), "arm": str(row.get("arm") or ""), "tier": str(row.get("tier") or ""),
        "symbol": str(row.get("symbol") or ""), "side": str(row.get("side") or ""),
        "qty": _int(row.get("qty_e8")) / 1e8, "entry_px": _int(row.get("entry_px_e8")) / 1e8, "exit_px": _int(row.get("exit_px_e8")) / 1e8,
        "gross_usd": _int(row.get("gross_e8")) / 1e8, "fees_usd": fees_e8 / 1e8,
        "funding_usd": _int(row.get("funding_e8")) / 1e8, "net_usd": _int(row.get("net_e8")) / 1e8,
        "net_bps": _num(row.get("net_bps")), "hold_secs": hold_s, "exit_reason": str(row.get("exit_reason") or ""),
        "wallet_after_usd": _int(row.get("wallet_after_e8")) / 1e8, "drift_e8": _int(row.get("drift_e8")),
    }


def _norm_portfolio(row: dict[str, Any], slot_counts: dict[tuple[str, str], tuple[int, int]]) -> dict[str, Any]:
    arm, tier = str(row.get("arm") or ""), str(row.get("tier") or "")
    wal, mtm = _int(row.get("wallet_e8")) / 1e8, _int(row.get("equity_mtm_e8")) / 1e8
    upnl, net = _int(row.get("unrealized_pnl_e8")) / 1e8, _int(row.get("realized_net_e8")) / 1e8
    fees, fund = _int(row.get("fees_e8")) / 1e8, _int(row.get("funding_e8")) / 1e8
    init_cap = _TIER_INIT_USD.get(tier, 100.0)
    vb = row.get("veto_breakdown") if isinstance(row.get("veto_breakdown"), dict) else {}
    act_l, act_s = slot_counts.get((arm, tier), (0, 0))
    return {
        "arm": arm, "tier": tier, "wallet_usd": wal, "equity_mtm_usd": mtm, "mtm_pct": ((mtm - init_cap) / init_cap) * 100.0,
        "upnl_usd": upnl, "gross_usd": net + fees + fund, "fees_usd": fees, "funding_usd": fund, "net_usd": net,
        "trades_closed": _int(row.get("trades_closed")), "wins": _int(row.get("wins")), "losses": _int(row.get("losses")),
        "win_rate_pct": _num(row.get("win_rate")) * 100.0, "avg_win_usd": _num(row.get("avg_win_usd")),
        "avg_loss_usd": _num(row.get("avg_loss_usd")), "mae_p95_bps": _num(row.get("mae_p95_bps")),
        "mae_p99_bps": _num(row.get("mae_p99_bps")), "hold_med_secs": _num(row.get("hold_median_secs")),
        "hold_p95_secs": _num(row.get("hold_p95_secs")), "markout_1s_bps": _num(row.get("markout_1s_bps")),
        "markout_5s_bps": _num(row.get("markout_5s_bps")), "markout_15s_bps": _num(row.get("markout_15s_bps")),
        "active_long": act_l, "active_short": act_s, "zombies_open": _int(row.get("zombies_open")),
        "liquidations_count": _int(row.get("liquidations_count")), "queue_aborts_count": _int(row.get("queue_aborts_count")),
        "max_abs_drift_e8": _int(row.get("max_abs_drift_e8")), "vetoes": {k: _int(vb.get(k)) for k in _VETO_KEYS},
    }


class PilotStateStore:
    """Retrocompatible single-stream pilot state store covering EXP_00_CTRL..EXP_06_HEAT_HALFCLIP."""

    def __init__(self, summary_path: Path, events_path: Path, trades_path: Path | None) -> None:
        self.summary_path, self.events_path, self.trades_path = summary_path, events_path, trades_path
        self.data_dir = events_path.parent
        self._lock = threading.Lock()
        self._ev_tail, self._tr_tail = _JsonlTail(), _JsonlTail()
        self._pulse_count, self._first_ts_ns, self._latest_pulse = 0, None, None
        self._hourly_samples: list[dict[str, Any]] = []
        self._tr_skipped_other = 0
        self._trades: deque[dict[str, Any]] = deque(maxlen=MAX_STORED_TRADES)
        self._health_ts, self._health_cache = 0.0, {}

    def _compact_hour(self, obj: dict[str, Any]) -> dict[str, Any]:
        ts_ns = _int(obj.get("ts_ns"))
        t0 = self._first_ts_ns or ts_ns
        t100, t200, t1k, t2k = {}, {}, {}, {}
        tier_map = {"Tier100": t100, "Tier200": t200, "Tier1000": t1k, "Tier2000": t2k}
        for r in obj.get("snapshots") or ():
            if (arm := str(r.get("arm") or "")) not in ACTIVE_ARMS_SET:
                continue
            bucket = tier_map.get(str(r.get("tier") or ""))
            if bucket is None:
                continue
            bucket[arm] = {
                "mtm": round(_int(r.get("equity_mtm_e8")) / 1e8, 4),
                "wal": round(_int(r.get("wallet_e8")) / 1e8, 4),
                "cls": _int(r.get("trades_closed")),
                "zmb": _int(r.get("zombies_open")),
                "liq": _int(r.get("liquidations_count")),
            }
        return {
            "ts_ns": ts_ns,
            "utc": datetime.fromtimestamp(ts_ns / 1e9, tz=timezone.utc).strftime("%m-%d %H:%MZ") if ts_ns else "-",
            "elapsed_h": round(max(0.0, (ts_ns - t0) / 3.6e12), 2),
            "t100": t100, "t200": t200, "t1k": t1k, "t2k": t2k,
        }

    def _reset_events(self) -> None:
        self._pulse_count, self._first_ts_ns, self._latest_pulse = 0, None, None
        self._hourly_samples.clear()

    def _ingest_event(self, obj: dict[str, Any]) -> None:
        self._pulse_count += 1
        ts_ns = _int(obj.get("ts_ns"))
        if self._first_ts_ns is None and ts_ns > 0:
            self._first_ts_ns = ts_ns
        if self._pulse_count == 1 or self._pulse_count % 60 == 0:
            self._hourly_samples.append(self._compact_hour(obj))
        self._latest_pulse = {
            "ts_ns": ts_ns,
            "events_processed": _int(obj.get("events_processed")),
            "snapshots": [r for r in (obj.get("snapshots") or ()) if r.get("arm") in ACTIVE_ARMS_SET],
            "open_positions": [p for p in (obj.get("open_positions") or ()) if p.get("arm") in ACTIVE_ARMS_SET],
        }

    def _reset_trades(self) -> None:
        self._tr_skipped_other = 0
        self._trades.clear()

    def _ingest_trade(self, obj: dict[str, Any]) -> None:
        if obj.get("arm") not in ACTIVE_ARMS_SET:
            self._tr_skipped_other += 1
        else:
            self._trades.append(_norm_trade(obj))

    def _tail_events(self) -> None:
        self._ev_tail.poll(self.events_path, on_row=self._ingest_event, on_reset=self._reset_events)

    def _tail_trades(self) -> None:
        self._tr_tail.poll(self.trades_path, on_row=self._ingest_trade, on_reset=self._reset_trades)

    def _get_health(self, force: bool = False) -> dict[str, Any]:
        now = time.monotonic()
        if not force and self._health_cache and (now - self._health_ts) < HEALTH_TTL_SECS:
            return self._health_cache
        h = _collect_server_health(self.data_dir)
        files_mb: dict[str, float] = {}
        for lbl, p in (("events_jsonl", self.events_path), ("trades_jsonl", self.trades_path)):
            if p is not None and p.is_file():
                try:
                    files_mb[lbl] = round(p.stat().st_size / MIB, 2)
                except OSError:
                    pass
        for k, d in (("host_swap_total_mb", 0.0), ("cgroup_120h_mib", {}), ("feeder_health", [])):
            h.setdefault(k, d)
        h["files_mb"] = files_mb
        self._health_cache, self._health_ts = h, now
        return h

    def _read_summary(self) -> dict[str, Any] | None:
        if not self.summary_path.is_file():
            return None
        try:
            raw = self.summary_path.read_text(encoding="utf-8")
            obj = json.loads(raw) if raw.strip() else None
            return obj if isinstance(obj, dict) else None
        except Exception:
            return None

    def snapshot(self, force_health: bool = False) -> dict[str, Any]:
        with self._lock:
            self._tail_events()
            self._tail_trades()
            summary, pulse, hourly = self._read_summary(), self._latest_pulse, list(self._hourly_samples)
            if pulse is not None:
                cur_h = self._compact_hour(pulse)
                if not hourly or hourly[-1]["ts_ns"] != cur_h["ts_ns"]:
                    hourly.append(cur_h)
            tr_stored, tr_skipped, recent_50 = len(self._trades), self._tr_skipped_other, list(reversed(self._trades))[:50]
            pulse_count, first_ts_ns = self._pulse_count, self._first_ts_ns

        health = self._get_health(force=force_health)
        if summary is not None:
            status = "FINAL_SUMMARY"
            raw_snaps = [r for r in (summary.get("portfolios") or summary.get("snapshots") or ()) if isinstance(r, dict) and r.get("arm") in ACTIVE_ARMS_SET]
            raw_open, events_proc, last_ts_ns = [], _int(summary.get("events_total") or summary.get("events_processed")), _int((pulse or {}).get("ts_ns"))
        elif pulse is not None:
            status, raw_snaps, raw_open, events_proc, last_ts_ns = "PULSE", pulse["snapshots"], pulse["open_positions"], pulse["events_processed"], pulse["ts_ns"]
        else:
            status, raw_snaps, raw_open, events_proc, last_ts_ns = "WAITING", [], [], 0, 0

        open_pos = sorted((_norm_pos(p) for p in raw_open), key=lambda x: x["upnl_usd"])
        slot_counts: dict[tuple[str, str], list[int]] = defaultdict(lambda: [0, 0])
        for p in open_pos:
            if p["side"] in ("Long", "Short"):
                slot_counts[(p["arm"], p["tier"])][0 if p["side"] == "Long" else 1] += 1
        slot_tuples = {k: (v[0], v[1]) for k, v in slot_counts.items()}

        order = {(a, t): i for i, (a, t) in enumerate((a, t) for a in ACTIVE_ARMS for t in TIERS)}
        portfolios = sorted((_norm_portfolio(r, slot_tuples) for r in raw_snaps), key=lambda p: order.get((p["arm"], p["tier"]), 99))
        by_key = {(p["arm"], p["tier"]): p for p in portfolios}
        for p in open_pos:
            port_ref = by_key.get((p["arm"], p["tier"]))
            w_op = float((port_ref or {}).get("wallet_usd") or _TIER_INIT_USD.get(p["tier"], 100.0))
            p["w_op_usd"] = w_op
            p["upnl_pct_cap"] = round((p["upnl_usd"] / w_op) * 100.0, 4) if w_op > 0.0 else 0.0
        diffs = [
            {
                "pair": lbl, "tier": tier, "d_mtm_usd": round(ra["equity_mtm_usd"] - rb["equity_mtm_usd"], 4),
                "d_net_usd": round(ra["net_usd"] - rb["net_usd"], 4), "d_fees_usd": round(ra["fees_usd"] - rb["fees_usd"], 4),
                "d_mae95_bps": round(ra["mae_p95_bps"] - rb["mae_p95_bps"], 2), "d_mo15s_bps": round(ra["markout_15s_bps"] - rb["markout_15s_bps"], 2),
                "d_liq": ra["liquidations_count"] - rb["liquidations_count"],
            }
            for tier in TIERS
            for lbl, a, b in CAUSAL_DIFF_PAIRS
            if (ra := by_key.get((a, tier))) and (rb := by_key.get((b, tier)))
        ]
        m_cum = _int((summary or {}).get("m_cum_v5") or (summary or {}).get("m_cum_ref"), M_CUM_V5)
        elapsed_h = ((last_ts_ns - first_ts_ns) / 3.6e12) if (first_ts_ns and last_ts_ns >= first_ts_ns) else 0.0
        return {
            "status": status, "banner": f"VORTEX-5-EXPERIMENTAL | Sprint #01 (120h / Guillotina 72h) | M_cum_v5={m_cum}",
            "classification": "DIAGNOSTIC_ABLATION_ONLY", "m_cum": m_cum, "m_cum_v5": m_cum, "m_cum_ref": m_cum,
            "t_crit": T_CRIT_V5, "t_crit_ref": T_CRIT_V5,
            "utc_now": datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC"), "pulses": pulse_count,
            "elapsed_h": round(elapsed_h, 2), "target_h": TARGET_HOURS, "progress_pct": round(min(100.0, elapsed_h / TARGET_HOURS * 100.0), 1),
            "events_processed": events_proc, "trades_stored": tr_stored, "trades_skipped": tr_skipped,
            "global_max_abs_drift_e8": max((abs(p["max_abs_drift_e8"]) for p in portfolios), default=0),
            "portfolios": portfolios, "differentials": diffs, "open_positions": open_pos, "hourly": hourly, "health": health, "recent_trades": recent_50,
        }

    def query_trades(self, arm: str = "", tier: str = "", symbol: str = "", reason: str = "", page: int = 1, page_size: int = 100) -> dict[str, Any]:
        with self._lock:
            self._tail_trades()
            all_tr = list(reversed(self._trades))
        avail_syms, avail_rsns = sorted({t["symbol"] for t in all_tr if t["symbol"]}), sorted({t["exit_reason"] for t in all_tr if t["exit_reason"]})
        matched = [t for t in all_tr if (not arm or t["arm"] == arm) and (not tier or t["tier"] == tier) and (not symbol or t["symbol"] == symbol) and (not reason or t["exit_reason"] == reason)]
        by_rsn: dict[str, list[Any]] = defaultdict(lambda: [0, 0.0, 0.0, 0.0, 0.0, 0.0])
        by_sym: dict[str, list[Any]] = defaultdict(lambda: [0, 0, 0.0, 0.0, 0.0])
        tot_w = 0
        tot_gross = tot_fees = tot_fund = tot_net = 0.0
        for t in matched:
            is_w = 1 if t["net_usd"] > 0.0 else 0
            tot_w += is_w; tot_gross += t["gross_usd"]; tot_fees += t["fees_usd"]; tot_fund += t["funding_usd"]; tot_net += t["net_usd"]
            rk = by_rsn[t["exit_reason"] or "-"]
            rk[0] += 1; rk[1] += t["gross_usd"]; rk[2] += t["fees_usd"]; rk[3] += t["net_usd"]; rk[4] += t["net_bps"]; rk[5] += t["hold_secs"]
            sk = by_sym[t["symbol"] or "-"]
            sk[0] += 1; sk[1] += is_w; sk[2] += t["gross_usd"]; sk[3] += t["fees_usd"]; sk[4] += t["net_usd"]
        total = len(matched)
        if page_size <= 0:
            items, total_pages, cur_page, start_idx = matched[:5000], 1, 1, 0
        else:
            page_size = min(max(page_size, 10), 1000)
            total_pages = max(1, (total + page_size - 1) // page_size)
            cur_page = min(max(1, page), total_pages)
            start_idx = (cur_page - 1) * page_size
            items = matched[start_idx : start_idx + page_size]
        return {
            "total_matched": total, "page": cur_page, "page_size": page_size, "total_pages": total_pages,
            "start_rank": start_idx + 1 if items else 0, "end_rank": start_idx + len(items),
            "available_symbols": avail_syms, "available_reasons": avail_rsns,
            "totals": {"n": total, "wins": tot_w, "losses": total - tot_w, "wr_pct": round(100.0 * tot_w / total, 1) if total else 0.0, "gross_usd": round(tot_gross, 4), "fees_usd": round(tot_fees, 4), "funding_usd": round(tot_fund, 4), "net_usd": round(tot_net, 4)},
            "by_reason": [{"exit_reason": r, "n": v[0], "gross_usd": round(v[1], 4), "fees_usd": round(v[2], 4), "net_usd": round(v[3], 4), "avg_bps": round(v[4] / v[0], 2) if v[0] else 0.0, "avg_hold_secs": round(v[5] / v[0], 1) if v[0] else 0.0} for r, v in sorted(by_rsn.items(), key=lambda kv: kv[1][3])],
            "by_symbol": [{"symbol": s, "n": v[0], "wins": v[1], "losses": v[0] - v[1], "wr_pct": round(100.0 * v[1] / v[0], 1) if v[0] else 0.0, "gross_usd": round(v[2], 4), "fees_usd": round(v[3], 4), "net_usd": round(v[4], 4)} for s, v in sorted(by_sym.items(), key=lambda kv: kv[1][4])],
            "items": items,
        }

    def build_audit_text(self) -> str:
        snap = self.snapshot(force_health=True)
        h = snap["health"]
        with self._lock:
            all_tr = list(self._trades)
        lines: list[str] = [
            "=== [1/6] RELOJ, PROGRESO 120H (GUILLOTINA 72H), SERVICIOS, RAM Y DISCO ===",
            f"UTC_NOW: {snap['utc_now']} | STATUS: {snap['status']} | PROGRESO: {snap['elapsed_h']:.2f}h / 120.00h ({snap['progress_pct']:.1f}%)",
            f"PULSES: {snap['pulses']} | EVENTS: {snap['events_processed']:,} | TRADES: {snap['trades_stored']} (OTROS: {snap['trades_skipped']}) | DRIFT_E8: {snap['global_max_abs_drift_e8']}",
        ]
        add = lines.append
        for svc, st in h["services"].items():
            add(f"  {svc:28s} state={st['state']}/{st['sub']} restarts={st['restarts']} mem={st['mem_mib']}MiB peak={st['peak_mib']}MiB")
        add(f"  HOST_RAM: avail={h['host_ram_avail_mb']:.0f}/{h['host_ram_total_mb']:.0f}MB | SWAP={h['host_swap_used_mb']:.0f}/{h.get('host_swap_total_mb', 0):.0f}MB | DISK_FREE={h['disk_free_gb']}/{h['disk_total_gb']}GB ({h['disk_used_pct']}% used)")
        fm = h.get("files_mb") or {}
        add(f"  FILES_MB: events={fm.get('events_jsonl', 0)}MB trades={fm.get('trades_jsonl', 0)}MB")
        add("")
        add("=== [2/6] RESUMEN PORTAFOLIOS V5 SPRINT #01 (EXP_00..EXP_06) ===")
        for p in snap["portfolios"]:
            wl = f"{p['wins']}/{p['losses']}"
            add(f"{p['arm']:20s} {p['tier']:10s} {p['wallet_usd']:9.4f} {p['equity_mtm_usd']:9.4f} {p['mtm_pct']:+6.2f}% {p['upnl_usd']:+9.4f} {p['net_usd']:+9.4f} {p['gross_usd']:+9.4f} {p['fees_usd']:7.4f} {p['funding_usd']:+7.4f} {p['trades_closed']:4d} {wl:>7s} {p['win_rate_pct']:5.1f} {p['zombies_open']:3d} {p['liquidations_count']:3d} {p['max_abs_drift_e8']:2d}")
        add("")
        add("--- DIFERENCIALES CAUSALES SPRINT #01 ---")
        for d in snap["differentials"]:
            add(f"{d['tier']:10s} | {d['pair']:34s} | dMTM={d['d_mtm_usd']:+9.4f} | dNet={d['d_net_usd']:+9.4f} | dFees={d['d_fees_usd']:+8.4f} | dMAE95={d['d_mae95_bps']:+6.1f} | dMO15s={d['d_mo15s_bps']:+6.2f} | dLiq={d['d_liq']:+d}")
        add("")
        add("=== [3/6] EVOLUCION HORARIA (EXP_00_CTRL / EXP_01 / EXP_04) ===")
        for pt in snap["hourly"]:
            t100, t2k = pt["t100"], pt["t2k"]
            add(f"{pt['utc']:12s} {pt['elapsed_h']:5.1f}h {t100.get('EXP_00_CTRL', {}).get('mtm', 0):8.4f} {t100.get('EXP_01_SLOTS_12', {}).get('mtm', 0):8.4f} {t100.get('EXP_04_CPE_1HZ', {}).get('mtm', 0):8.4f} {t2k.get('EXP_00_CTRL', {}).get('mtm', 0):9.2f} {t2k.get('EXP_03_FIFOCAP_1K', {}).get('mtm', 0):9.2f}")
        add("")
        add("=== [4/6] POSICIONES ABIERTAS ACTUALES (Tier100) ===")
        for p in [x for x in snap["open_positions"] if x["tier"] == "Tier100"]:
            add(f"{p['arm']:20s} {p['symbol']:11s} {p['side']:5s} {p['entry_px']:10.5f} {p['mark_px']:10.5f} {p['upnl_usd']:+8.4f} {_fmt_hms(p['hold_secs']):>9s}")
        add("")
        add("=== [5/6] AUDITORIA DE TRADES CERRADOS ===")
        add(f"total_v5={len(all_tr)} | max_trade_drift_e8={max((abs(t['drift_e8']) for t in all_tr), default=0)}")
        add("")
        add("=== [6/6] ULTIMOS 20 TRADES EN Tier100 ===")
        for t in [t for t in all_tr if t["tier"] == "Tier100"][-20:]:
            ts = datetime.fromtimestamp(t["ts_ns"] / 1e9, tz=timezone.utc).strftime("%m-%d %H:%M:%S")
            add(f"{ts}Z | {t['arm']:20s} | {t['symbol']:11s} {t['side']:5s} | net={t['net_usd']:+.4f} ({t['net_bps']:+6.2f}bp) | fee={t['fees_usd']:.4f} | hold={_fmt_hms(t['hold_secs'])} | {t['exit_reason']}")
        return "\n".join(lines) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description="VORTEX-5-EXPERIMENTAL Sprint #01 Web Observatory & Legacy Server")
    ap.add_argument("--host", default="127.0.0.1", help="Bind host (default: 127.0.0.1)")
    ap.add_argument("--port", type=int, default=int(os.environ.get("VORTEX_WEB_PORT", "8795")), help="Bind port (default: 8795)")
    ap.add_argument("--summary-json", default="", help="Optional legacy summary JSON path")
    ap.add_argument("--events-jsonl", default="", help="Optional legacy events/pulses JSONL path")
    ap.add_argument("--trades-jsonl", default="", help="Optional legacy trades JSONL path")
    ap.add_argument("--vault-dir", default="", help="V5 Sprint #01 isolated forensic vault directory (e.g. data_local/vault_v5_s01_120h)")
    ap.add_argument("--offline-klines", action="store_true", help="Disable live Bybit REST kline requests and use deterministic vault offline fallback")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    args = parse_args(argv)
    vault_dir = Path(args.vault_dir) if args.vault_dir else None
    store = VaultObservatoryStore(
        vault_dir=vault_dir,
        summary_path=Path(args.summary_json) if args.summary_json else None,
        events_path=Path(args.events_jsonl) if args.events_jsonl else None,
        trades_path=Path(args.trades_jsonl) if args.trades_jsonl else None,
    )
    klines_cache = KlinesCache(vault_dir=vault_dir, store=store, offline=args.offline_klines)
    server = BoundedThreadingHTTPServer((args.host, args.port), make_observatory_handler(store, klines_cache))
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
    return 0


__all__ = [
    "ACTIVE_ARMS", "ACTIVE_ARMS_SET", "TIERS", "TARGET_HOURS", "MAX_STORED_TRADES", "HEALTH_TTL_SECS",
    "BoundedThreadingHTTPServer", "PilotStateStore", "VaultObservatoryStore", "KlinesCache",
    "make_observatory_handler", "parse_args", "main",
]

if __name__ == "__main__":
    raise SystemExit(main())
