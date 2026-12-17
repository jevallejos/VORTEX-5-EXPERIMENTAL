"""Observational tracker for the V4.2 Tier100 ($100 -> $150, +50.00%) milestone."""
from __future__ import annotations

from datetime import datetime, timezone
import json
from pathlib import Path
from typing import Any

from . import E8_F, GOAL_START_USD, GOAL_TARGET_USD, V4_ARMS, norm_tier_or_empty


def fmt_utc(ts_ns: int) -> str:
    """Format nanosecond UTC timestamp as YYYY-MM-DD HH:MM:SSZ."""
    if ts_ns <= 0:
        return "-"
    return datetime.fromtimestamp(ts_ns / 1e9, tz=timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ")


def _fmt_utc_s(ts_s: int) -> str:
    if ts_s <= 0:
        return "-"
    return datetime.fromtimestamp(float(ts_s), tz=timezone.utc).strftime("%Y-%m-%d %H:%M:%SZ")


def _pick_keep_indices(n: int, peak_idx: int, hit_idx: int | None, max_points: int) -> list[int]:
    mandatory = [0, n - 1, peak_idx] + ([hit_idx] if hit_idx is not None else [])
    if max_points < 4:
        return sorted(list(dict.fromkeys(mandatory))[:max_points])
    keep = set(mandatory)
    grid = [round(k * (n - 1) / (max_points - 1)) for k in range(max_points)]
    candidates = [idx for idx in dict.fromkeys(grid) if idx not in keep]
    need = max_points - len(keep)
    extra = [candidates[int(j * len(candidates) / need)] for j in range(need)] if len(candidates) > need else candidates
    keep.update(extra)
    return sorted(keep)


def compress_compact_series(points: list[tuple[int, float]], max_points: int = 300) -> list[tuple[int, float]]:
    """Deterministically downsample (ts_s, e_mtm_usd) tuples preserving endpoints, peak, and first >= $150."""
    if max_points <= 0:
        return []
    if len(points) <= max_points:
        return list(points)
    pts = sorted(points, key=lambda p: p[0])
    n = len(pts)
    peak_idx = max(range(n), key=lambda i: pts[i][1])
    hit_idx = next((i for i, p in enumerate(pts) if p[1] >= GOAL_TARGET_USD), None)
    return [pts[i] for i in _pick_keep_indices(n, peak_idx, hit_idx, max_points)]


def compress_series(points: list[dict[str, Any]], max_points: int = 300) -> list[dict[str, Any]]:
    """Deterministically downsample an MTM dict series preserving endpoints, peak, and first >= $150."""
    if max_points <= 0:
        return []
    if len(points) <= max_points:
        return list(points)
    pts = sorted(points, key=lambda p: int(p.get("ts_ns") or (int(p.get("ts_s") or 0) * 1_000_000_000)))
    n = len(pts)
    peak_idx = max(range(n), key=lambda i: float(pts[i].get("e_mtm_usd") or 0.0))
    hit_idx = next((i for i, p in enumerate(pts) if float(p.get("e_mtm_usd") or 0.0) >= GOAL_TARGET_USD), None)
    return [pts[i] for i in _pick_keep_indices(n, peak_idx, hit_idx, max_points)]


def tier100_compact_from_tier(ts_ns: int, tr: dict[str, Any]) -> tuple[int, float]:
    """Return compact (ts_s, e_mtm_usd) from a regime_1m tier or snapshot dict without double-counting."""
    op_w = int(tr.get("wallet_e8") or 0)
    upnl = int(tr["upnl_e8"]) if tr.get("upnl_e8") is not None else int(tr.get("unrealized_pnl_e8") or 0)
    cf = tr.get("cycle_flush") if isinstance(tr.get("cycle_flush"), dict) else {}
    vl_raw = cf.get("vault_locked_e8") if cf.get("vault_locked_e8") is not None else tr.get("vault_locked_e8")
    if vl_raw is not None and (int(vl_raw) > 0 or tr.get("equity_mtm_e8") is None):
        vl = int(vl_raw)
    else:
        vl = max(0, int(tr.get("equity_mtm_e8") or 0) - op_w - upnl)
    e_tot = op_w + upnl + vl
    return (ts_ns // 1_000_000_000, round(e_tot / E8_F, 4))


def _stream_tier100_compact(path: Path) -> list[tuple[int, float]]:
    """Stream regime_1m.jsonl line-by-line into bounded compact (ts_s, e_mtm_usd) tuples."""
    if not path.is_file():
        return []
    pts: list[tuple[int, float]] = []
    try:
        with path.open("rb") as fh:
            for raw_ln in fh:
                s = raw_ln.decode("utf-8", errors="replace").strip()
                if not s:
                    continue
                try:
                    obj = json.loads(s)
                except ValueError:
                    continue
                if not isinstance(obj, dict):
                    continue
                ts_ns = int(obj.get("ts_ns") or 0)
                for tr in obj.get("tiers") or ():
                    if isinstance(tr, dict) and norm_tier_or_empty(tr.get("tier")) == "Tier100":
                        pt = tier100_compact_from_tier(ts_ns, tr)
                        if pts and pt[0] == pts[-1][0]:
                            pts[-1] = pt
                        else:
                            pts.append(pt)
                        if len(pts) > 600:
                            pts = compress_compact_series(pts, 300)
                        break
    except OSError:
        return []
    return compress_compact_series(pts, 300)


def _normalize_compact_points(raw_items: list[Any]) -> list[tuple[int, float]]:
    """Normalize cached compact tuples (or dicts) into sorted deduplicated (ts_s, e_mtm_usd)."""
    by_ts: dict[int, float] = {}
    for item in raw_items:
        if isinstance(item, (tuple, list)) and len(item) >= 2:
            ts_s = int(item[0] or 0)
            by_ts[ts_s] = round(float(item[1]), 4)
        elif isinstance(item, dict):
            if "e_mtm_usd" in item:
                ts_s = int(item["ts_s"]) if item.get("ts_s") is not None else int(item.get("ts_ns") or 0) // 1_000_000_000
                by_ts[ts_s] = round(float(item["e_mtm_usd"]), 4)
            else:
                ts_ns = int(item.get("ts_ns") or 0)
                for tr in item.get("tiers") or ():
                    if isinstance(tr, dict) and norm_tier_or_empty(tr.get("tier")) == "Tier100":
                        ts_s, val = tier100_compact_from_tier(ts_ns, tr)
                        by_ts[ts_s] = val
                        break
    return [(k, by_ts[k]) for k in sorted(by_ts)]


def _live_tier100_metrics(live: dict[str, Any]) -> tuple[int, float, float, float, float]:
    ts_s = int(live.get("ts_ns") or 0) // 1_000_000_000
    op_w = int(live["op_wallet_e8"]) / E8_F if "op_wallet_e8" in live else float(live.get("op_wallet_usd") or live.get("wallet_usd") or 0.0)
    upnl = int(live["upnl_e8"]) / E8_F if "upnl_e8" in live else float(live.get("upnl_usd") or 0.0)
    vl = int(live["vault_locked_e8"]) / E8_F if "vault_locked_e8" in live else float(live.get("vault_locked_usd") or 0.0)
    if "e_total_mtm_e8" in live:
        e_tot = int(live["e_total_mtm_e8"]) / E8_F
    elif "e_total_mtm_usd" in live:
        e_tot = float(live["e_total_mtm_usd"])
    else:
        e_tot = op_w + upnl + vl
    return (ts_s, round(e_tot, 4), round(op_w, 4), round(upnl, 4), round(vl, 4))


def compute_goal_100_to_150(
    vault_dir: Path | None,
    latest_portfolios: dict[tuple[str, str], dict[str, Any]],
    tier100_cache: dict[str, list[tuple[int, float]]] | None = None,
    active_arms: list[str] | tuple[str, ...] | set[str] | None = None,
) -> dict[str, Any]:
    """Compute observational $100 -> $150 (+50.00%) Tier100 progress across active arms (M1->M3->M4)."""
    arms_out: list[dict[str, Any]] = []
    target_delta = GOAL_TARGET_USD - GOAL_START_USD
    if active_arms:
        active_set = set(active_arms)
        selected_arms = [row for row in V4_ARMS if row[0] in active_set] or list(V4_ARMS)
    else:
        selected_arms = list(V4_ARMS)
    for arm, vdir, short, label, tr_on, _, cyc_var in selected_arms:
        if tier100_cache is not None and (arm in tier100_cache or vdir in tier100_cache):
            raw_pts = tier100_cache.get(arm) if arm in tier100_cache else (tier100_cache.get(vdir) or [])
            pts = _normalize_compact_points(raw_pts)
        elif vault_dir is not None:
            pts = _stream_tier100_compact(vault_dir / vdir / "regime_1m.jsonl")
        else:
            pts = []

        live = latest_portfolios.get((arm, "Tier100"))
        if live is not None:
            l_ts, l_tot, l_op, l_upnl, l_vl = _live_tier100_metrics(live)
            if l_ts > 0:
                if not pts or l_ts > pts[-1][0]:
                    pts.append((l_ts, l_tot))
                elif l_ts == pts[-1][0]:
                    pts[-1] = (l_ts, l_tot)
            if l_ts == 0 or not pts or l_ts >= pts[-1][0]:
                cur_usd, cur_op, cur_upnl, cur_vl = l_tot, l_op, l_upnl, l_vl
            else:
                cur_usd = pts[-1][1]
                cur_op, cur_upnl, cur_vl = cur_usd, 0.0, 0.0
        elif pts:
            cur_usd = pts[-1][1]
            cur_op, cur_upnl, cur_vl = cur_usd, 0.0, 0.0
        else:
            cur_usd, cur_op, cur_upnl, cur_vl = GOAL_START_USD, GOAL_START_USD, 0.0, 0.0

        comp_pts = compress_compact_series(pts, max_points=300)
        series = [
            {"ts_ns": t * 1_000_000_000, "ts_s": t, "utc": _fmt_utc_s(t), "e_mtm_usd": v}
            for t, v in comp_pts
        ]
        peak_usd = max([v for _, v in pts] + [cur_usd])
        first_hit_ts = next((t for t, v in pts if t > 0 and v >= GOAL_TARGET_USD), None)
        first_hit_utc = _fmt_utc_s(first_hit_ts) if first_hit_ts is not None else None
        delta_usd = cur_usd - GOAL_START_USD
        pct_from_100 = (delta_usd / GOAL_START_USD) * 100.0
        progress_pct = max(-100.0, min(999.0, (delta_usd / target_delta) * 100.0))
        remaining_usd = max(0.0, GOAL_TARGET_USD - cur_usd)
        hit_150 = cur_usd >= GOAL_TARGET_USD or first_hit_utc is not None

        eta_hours: float | None = None
        if not hit_150 and len(pts) >= 2:
            elapsed_h = (pts[-1][0] - pts[0][0]) / 3600.0
            if elapsed_h >= 0.25 and cur_usd > GOAL_START_USD:
                rate_per_hour = (cur_usd - GOAL_START_USD) / elapsed_h
                if rate_per_hour > 0.0:
                    eta_hours = round((GOAL_TARGET_USD - cur_usd) / rate_per_hour, 2)

        arms_out.append({
            "arm": arm,
            "short": short,
            "label": label,
            "treasury_enabled": tr_on,
            "cycle_variant": cyc_var,
            "current_e_mtm_usd": round(cur_usd, 4),
            "op_wallet_usd": round(cur_op, 4),
            "upnl_usd": round(cur_upnl, 4),
            "vault_locked_usd": round(cur_vl, 4),
            "peak_e_mtm_usd": round(peak_usd, 4),
            "delta_from_100_usd": round(delta_usd, 4),
            "pct_from_100": round(pct_from_100, 4),
            "progress_pct": round(progress_pct, 2),
            "remaining_usd": round(remaining_usd, 4),
            "hit_150": hit_150,
            "first_hit_150_utc": first_hit_utc,
            "eta_hours": eta_hours,
            "mtm_series": series,
        })

    return {"start_usd": GOAL_START_USD, "target_usd": GOAL_TARGET_USD, "target_pct": 50.0, "tier": "Tier100", "arms": arms_out}
