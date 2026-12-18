"""Strict V5 Sprint #01 HTTP API router, status cache, and offline HTML server (:8795)."""
from __future__ import annotations

from http.server import BaseHTTPRequestHandler
import json
from pathlib import Path
import threading
import time
from typing import Any
from urllib.parse import parse_qs, unquote, urlparse

from . import (
    E8, M_CUM_V5, T_CRIT_V5, V5_ARMS, V5_DEFAULT_TIERS, V5_TIERS,
    arm_badge_label, is_fortress_arm, universe_for_arm, vault_dir_for_arm,
)
from .klines_cache import KlinesCache
from .ui_matrix import render_matrix_html
from .ui_templates import render_dashboard_html, render_legacy_html
from .vault_store import VaultObservatoryStore

_TIER_META_MAP = {t: (lbl, usd) for t, lbl, usd in V5_TIERS}


def _json_bytes(obj: Any) -> bytes:
    return json.dumps(obj, separators=(",", ":"), ensure_ascii=True).encode("utf-8")


def _qstr(qs: dict[str, list[str]], key: str, default: str = "") -> str:
    return qs[key][0] if key in qs else default


def _qint(qs: dict[str, list[str]], key: str, default: int) -> int:
    if key not in qs:
        return default
    raw = qs[key][0].strip()
    if not raw:
        return default
    try:
        return int(raw)
    except ValueError as exc:
        raise ValueError(f"invalid integer parameter {key!r}: {raw!r}") from exc


def _file_sig(path: Path | None) -> tuple[int, int]:
    if path is None:
        return (0, 0)
    try:
        st = path.stat()
        return (st.st_mtime_ns, st.st_size)
    except OSError:
        return (0, 0)


def _status_disk_sig(store: Any) -> tuple[tuple[int, int], ...]:
    vd = getattr(store, "vault_dir", None)
    if vd is not None:
        return (_file_sig(vd / "latest_state.json"), _file_sig(vd / "summary_all.json"))
    return (_file_sig(getattr(store, "summary_path", None)), _file_sig(getattr(store, "events_path", None)))


def _enrich_status(raw: dict[str, Any]) -> dict[str, Any]:
    """Return status payload enriched with V5 UI/API aliases and dynamic 7x4 heatmap without mutating input."""
    out = dict(raw)
    ports: list[dict[str, Any]] = []
    for p in raw.get("portfolios") or ():
        row = dict(p)
        arm = str(row.get("arm") or "")
        if arm:
            row.setdefault("vault_dir", vault_dir_for_arm(arm))
            row.setdefault("is_fortress", is_fortress_arm(arm))
            row.setdefault("arm_badge", arm_badge_label(arm))
        row.setdefault("e_total_mtm_usd", row.get("equity_mtm_usd", 0.0))
        row.setdefault("e_mtm_pct_w0", row.get("mtm_pct", 0.0))
        row.setdefault("realized_net_usd", row.get("net_usd", 0.0))
        row.setdefault("liquidations", row.get("liquidations_count", 0))
        vb = row.get("vetoes") if isinstance(row.get("vetoes"), dict) else {}
        row.setdefault("vol_cap_vetoes", int(vb.get("vol_cap", 0) or 0))
        row.setdefault("storm_shield_vetoes", int(vb.get("storm_shield", 0) or 0))
        row.setdefault("dir_drift_vetoes", int(vb.get("dir_drift", 0) or 0))
        act_l = int(row.get("active_longs", row.get("active_long", 0)) or 0)
        act_s = int(row.get("active_shorts", row.get("active_short", 0)) or 0)
        row["active_longs"] = act_l
        row["active_shorts"] = act_s
        row.setdefault("active_slots", act_l + act_s)
        ports.append(row)

    raw_active_arms = raw.get("active_arms")
    if raw_active_arms:
        arm_set = set(raw_active_arms)
        active_arms = [a for a, *_ in V5_ARMS if a in arm_set] or [a for a, *_ in V5_ARMS]
    else:
        present = {str(p.get("arm") or "") for p in ports if p.get("arm")}
        active_arms = [a for a, *_ in V5_ARMS if a in present] or [a for a, *_ in V5_ARMS]
    active_arms_set = set(active_arms)

    active_set = set(raw.get("active_tiers") or V5_DEFAULT_TIERS)
    active_tiers = [t for t, _, _ in V5_TIERS if t in active_set] or list(V5_DEFAULT_TIERS)
    by_key = {(p["arm"], p["tier"]): p for p in ports}
    ts_cands = [int(p.get("ts_ns") or 0) for p in ports]
    ts_cands.extend(int(v.get("latest_ts_ns") or 0) for v in (raw.get("vaults_health") or ()))

    heatmap: list[dict[str, Any]] = []
    for arm, vdir, short, label, _, _, cyc_var in [row for row in V5_ARMS if row[0] in active_arms_set]:
        cells = []
        for tier in active_tiers:
            _, usd = _TIER_META_MAP[tier]
            p = by_key.get((arm, tier)) or {}
            cells.append({
                "tier": tier,
                "op_wallet_usd": round(float(p.get("op_wallet_usd", float(usd))), 4),
                "vault_locked_usd": round(float(p.get("vault_locked_usd", 0.0)), 4),
                "realized_net_usd": round(float(p.get("realized_net_usd", 0.0)), 4),
                "e_total_mtm_usd": round(float(p.get("e_total_mtm_usd", float(usd))), 4),
                "e_mtm_pct_w0": round(float(p.get("e_mtm_pct_w0", 0.0)), 4),
                "upnl_usd": round(float(p.get("upnl_usd", 0.0)), 4),
                "upnl_pct_cap": round(float(p.get("upnl_pct_cap", 0.0)), 4),
                "trades_closed": int(p.get("trades_closed", 0)),
                "win_rate_pct": round(float(p.get("win_rate_pct", 0.0)), 1),
                "active_slots": int(p.get("active_slots", 0)),
                "active_longs": int(p.get("active_longs", 0)),
                "active_shorts": int(p.get("active_shorts", 0)),
                "liquidations": int(p.get("liquidations", 0)),
                "drift_e8": int(p.get("max_abs_drift_e8", 0)),
                "cycle_state": str(p.get("cycle_state") or "LOCKED_24H"),
                "cycle_op_gain_usd": round(float(p.get("cycle_op_gain_usd", 0.0)), 4),
                "liq_debt_usd": round(float(p.get("liq_debt_usd", 0.0)), 4),
                "babies_spared": int(p.get("babies_spared", 0)),
                "ratio_pct": round(float(p.get("ratio_pct", 0.0)), 2),
                "theta_pct": round(float(p.get("theta_pct", 0.0)), 2),
                "cycles_completed": int(p.get("cycles_completed", 0)),
                "vol_cap_vetoes": int(p.get("vol_cap_vetoes", 0)),
                "storm_shield_vetoes": int(p.get("storm_shield_vetoes", 0)),
                "dir_drift_vetoes": int(p.get("dir_drift_vetoes", 0)),
                "is_fortress": is_fortress_arm(arm),
                "arm_badge": arm_badge_label(arm),
            })
        heatmap.append({
            "arm": arm, "short": short, "label": label, "vault_dir": vdir,
            "cycle_variant": cyc_var, "is_fortress": is_fortress_arm(arm),
            "arm_badge": arm_badge_label(arm), "cells": cells,
        })

    m_cum = raw.get("m_cum", raw.get("m_cum_v5", raw.get("m_cum_ref", M_CUM_V5)))
    t_crit = raw.get("t_crit", raw.get("t_crit_ref", T_CRIT_V5))
    out["portfolios"] = ports
    out["active_arms"] = active_arms
    out["active_tiers"] = active_tiers
    out["matrix_dims"] = {"arms": len(active_arms), "tiers": len(active_tiers), "portfolios": len(active_arms) * len(active_tiers)}
    out["m_cum"] = m_cum
    out["m_cum_v5"] = m_cum
    out["m_cum_ref"] = m_cum
    out["t_crit"] = t_crit
    out["t_crit_ref"] = t_crit
    out["server_health"] = raw.get("health", {})
    out["universes"] = {a: list(universe_for_arm(a)) for a in active_arms}
    out["arms_meta"] = [
        {
            "arm": a, "vault_dir": vd, "short": sh, "label": lb,
            "treasury_enabled": tr, "universe_name": un, "cycle_variant": cv,
            "is_fortress": is_fortress_arm(a), "arm_badge": arm_badge_label(a),
            "symbols": list(universe_for_arm(a)),
        }
        for a, vd, sh, lb, tr, un, cv in V5_ARMS
        if a in active_arms_set
    ]
    out["tiers_meta"] = [
        {"tier": t, "label": _TIER_META_MAP[t][0], "w0_usd": float(_TIER_META_MAP[t][1]), "w0_e8": _TIER_META_MAP[t][1] * E8}
        for t in active_tiers
    ]
    out["ts_ns"] = max(ts_cands, default=0)
    out["heatmap"] = heatmap
    return out


def _build_audit_json(raw: dict[str, Any]) -> dict[str, Any]:
    m_cum = raw.get("m_cum", raw.get("m_cum_v5", raw.get("m_cum_ref", M_CUM_V5)))
    t_crit = raw.get("t_crit", raw.get("t_crit_ref", T_CRIT_V5))
    return {
        "classification": raw.get("classification"),
        "m_cum": m_cum,
        "m_cum_v5": m_cum,
        "m_cum_ref": m_cum,
        "t_crit": t_crit,
        "t_crit_ref": t_crit,
        "active_arms": raw.get("active_arms"),
        "active_tiers": raw.get("active_tiers"),
        "run_id": raw.get("run_id"),
        "status": raw.get("status"),
        "utc_now": raw.get("utc_now"),
        "events_processed": raw.get("events_processed"),
        "global_max_abs_drift_e8": raw.get("global_max_abs_drift_e8"),
        "vaults_health": raw.get("vaults_health"),
        "differentials": raw.get("differentials"),
        "goal_100_to_150": raw.get("goal_100_to_150"),
        "feeder_health": raw.get("feeder_health"),
        "post_close_summary": raw.get("post_close_summary"),
        "mid_e8_coverage": raw.get("mid_e8_coverage"),
        "summary_meta": {
            "mode": raw.get("mode"),
            "status": raw.get("status"),
            "run_id": raw.get("run_id"),
            "pulses": raw.get("pulses"),
            "pulse_seq": raw.get("pulse_seq"),
            "elapsed_h": raw.get("elapsed_h"),
            "target_h": raw.get("target_h"),
            "progress_pct": raw.get("progress_pct"),
            "banner": raw.get("banner"),
        },
        "server_health": raw.get("health"),
        "health": raw.get("health"),
    }


def make_observatory_handler(
    store: VaultObservatoryStore, klines_cache: KlinesCache, status_cache_ttl_s: float = 2.0,
) -> type[BaseHTTPRequestHandler]:
    """Create strict BaseHTTPRequestHandler bound to VaultObservatoryStore and KlinesCache with cached /api/status."""
    status_lock = threading.Lock()
    status_cache: dict[str, Any] = {"ts": 0.0, "sig": None, "body": b""}
    ttl_s = max(0.0, float(status_cache_ttl_s))

    def _get_status_bytes() -> bytes:
        now = time.monotonic()
        sig = _status_disk_sig(store)
        with status_lock:
            if (
                status_cache["body"]
                and ttl_s > 0.0
                and (now - status_cache["ts"]) < ttl_s
                and status_cache["sig"] == sig
            ):
                return status_cache["body"]
            body = _json_bytes(_enrich_status(store.get_audit_payload()))
            status_cache["ts"] = time.monotonic()
            status_cache["sig"] = _status_disk_sig(store)
            status_cache["body"] = body
            return body

    class ObservatoryHandler(BaseHTTPRequestHandler):
        def _send(self, code: int, ctype: str, body: bytes) -> None:
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("Cache-Control", "no-store")
            self.end_headers()
            try:
                self.wfile.write(body)
            except (BrokenPipeError, ConnectionResetError):
                pass

        def _send_json(self, code: int, payload: Any) -> None:
            self._send(code, "application/json; charset=utf-8", _json_bytes(payload))

        def do_GET(self) -> None:
            parsed = urlparse(self.path)
            path = parsed.path
            qs = parse_qs(parsed.query, keep_blank_values=True)
            try:
                if path in ("/", "/index.html"):
                    self._send(200, "text/html; charset=utf-8", render_dashboard_html().encode("utf-8"))
                    return
                if path in ("/matrix", "/matrix/"):
                    self._send(200, "text/html; charset=utf-8", render_matrix_html().encode("utf-8"))
                    return
                if path in ("/legacy", "/legacy/"):
                    self._send(200, "text/html; charset=utf-8", render_legacy_html().encode("utf-8"))
                    return
                if path == "/health":
                    self._send_json(200, {"ok": True})
                    return
                if path == "/api/status":
                    self._send(200, "application/json; charset=utf-8", _get_status_bytes())
                    return
                if path == "/api/audit":
                    if _qstr(qs, "format").strip().lower() in ("text", "txt"):
                        self._send(200, "text/plain; charset=utf-8", store.build_audit_text().encode("utf-8"))
                    else:
                        self._send_json(200, _build_audit_json(store.get_audit_payload()))
                    return
                if path.startswith("/api/vault/"):
                    parts = [unquote(p) for p in path[len("/api/vault/"):].split("/")]
                    if len(parts) == 2:
                        arm_raw, sub = parts
                        if sub == "trades":
                            res = store.get_arm_trades(
                                arm_raw, _qstr(qs, "tier"),
                                limit=_qint(qs, "limit", 100), offset=_qint(qs, "offset", 0),
                                symbol=_qstr(qs, "symbol"), reason=_qstr(qs, "reason"),
                            )
                            res["vault_dir"] = vault_dir_for_arm(res["arm"])
                            res["total"] = res["total_matched"]
                            self._send_json(200, res)
                            return
                        if sub == "events":
                            res = store.get_arm_events(
                                arm_raw, _qstr(qs, "tier"),
                                limit=_qint(qs, "limit", 100), event_type=_qstr(qs, "event_type"),
                            )
                            res["vault_dir"] = vault_dir_for_arm(res["arm"])
                            res["total"] = res["total_matched"]
                            self._send_json(200, res)
                            return
                        if sub == "fifo":
                            res = store.get_arm_fifo_curve(arm_raw)
                            res["vault_dir"] = vault_dir_for_arm(res["arm"])
                            res["scales"] = res["tiers"]
                            self._send_json(200, res)
                            return
                    self._send_json(404, {"error": "Not Found"})
                    return
                if path == "/api/klines":
                    res = klines_cache.get_klines(
                        symbol=_qstr(qs, "symbol"),
                        interval=_qstr(qs, "interval", "5m"),
                        arm=_qstr(qs, "arm"),
                        tier=_qstr(qs, "tier"),
                        limit=_qint(qs, "limit", 120),
                    )
                    self._send_json(200, res)
                    return
                if path == "/api/trades":
                    page = max(1, _qint(qs, "page", 1))
                    page_sz = _qint(qs, "page_size", _qint(qs, "limit", 100))
                    lim = min(max(1, page_sz), 1000)
                    off = max(0, _qint(qs, "offset", (page - 1) * lim))
                    res = store.get_arm_trades(
                        _qstr(qs, "arm"), _qstr(qs, "tier"),
                        limit=lim, offset=off,
                        symbol=_qstr(qs, "symbol"), reason=_qstr(qs, "reason"),
                    )
                    tot = res["total_matched"]
                    items = res["items"]
                    res["vault_dir"] = vault_dir_for_arm(res["arm"])
                    res["total"] = tot
                    res["page"] = (off // lim) + 1
                    res["page_size"] = lim
                    res["total_pages"] = max(1, (tot + lim - 1) // lim)
                    res["start_rank"] = off + 1 if items else 0
                    res["end_rank"] = off + len(items)
                    self._send_json(200, res)
                    return
            except ValueError as exc:
                self._send_json(400, {"error": str(exc)})
                return
            self._send_json(404, {"error": "Not Found"})

        def log_message(self, format: str, *args: Any) -> None:
            return

    return ObservatoryHandler
