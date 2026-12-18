"""Thread-safe V5 Sprint #01 vault data store, anti-double-count metrics engine, and bounded-RAM queries."""
from __future__ import annotations

from collections import OrderedDict, defaultdict, deque
from datetime import datetime, timezone
import json
from pathlib import Path
import shutil
import subprocess
import sys
import threading
import time
from typing import Any, Callable

from . import (
    ARM_META, CAUSAL_DIFF_PAIRS, CLASSIFICATION, E8_F, M_CUM_V5, T_CRIT_V5,
    V5_ARMS, V5_DEFAULT_TIERS, V5_TIERS, arm_badge_label, format_tier_label,
    is_forbidden_all, is_fortress_arm, norm_arm_any, norm_tier_or_empty,
    resolve_arm_strict, resolve_tier_strict, tier_w0_e8, universe_for_arm,
)
from .goal_metrics import (
    compress_compact_series, compute_goal_100_to_150, fmt_utc, tier100_compact_from_tier,
)

HEALTH_TTL_SECS, TARGET_HOURS, MIB = 10.0, 120.0, 1024.0 * 1024.0
_PRUNE_LVL = {"AntiStub": "Nivel 0 (AntiStub)", "BreakevenDecay": "Nivel 1 (BreakevenDecay)", "Emergency": "Nivel 2 (Emergency)"}
_V5_SVCS = ("vortex-v5-sprint.service", "vortex-v5-web.service")
_VETO_KEYS = ("oracle", "hawkes", "friction", "vol_cap", "storm_shield", "dir_drift", "btc_guard", "slot_cap", "imbalance_penalty")
_MK_KEYS = ("markout_1s_bps", "markout_5s_bps", "markout_15s_bps", "markout_60s_bps")
_TRADES_MAXLEN = 2000
_EVENTS_MAXLEN = 1000
_MARKOUTS_MAXLEN = 2000
_REGIME_MAXLEN = 1500
_MID_SYM_MAXLEN = 240
_FEEDER_MAXLEN = 20
_EVENT_OPT_SLOTS = (
    "cycle_op_gain_e8", "liq_debt_e8", "debt_paid_e8", "babies_spared", "g_cycle_e8",
    "actual_red_cost_e8", "net_post_e8", "vault_transfer_e8", "capital_retained_e8",
    "op_wallet_after_e8", "vault_locked_after_e8", "reds_closed", "taker_fills",
    "theta_pct", "ratio_pct", "drift_e8", "variant", "cycle_num", "rule", "action",
    "cost_e8", "sinking_fund_e8", "mae_bps", "amount_e8", "vault_pending_after_e8",
    "phase_after", "mark_price_e8", "funding_cost_e8", "margin_lost_e8", "net_e8",
    "trade_id", "status", "detail", "engine_rss_kib", "feeder_rss_kib",
)


def _i(v: Any, d: int = 0) -> int:
    try:
        return int(v) if v is not None else d
    except (TypeError, ValueError):
        return d


def _f(v: Any, d: float = 0.0) -> float:
    try:
        x = float(v) if v is not None else d
        return x if x == x and x not in (float("inf"), float("-inf")) else d
    except (TypeError, ValueError):
        return d


def _opt_i(v: Any) -> int | None:
    return _i(v) if v is not None else None


def _opt_f(v: Any) -> float | None:
    return _f(v) if v is not None else None


def _opt_intern(v: Any) -> str | None:
    return sys.intern(str(v)) if v is not None else None


def _quantile(vals: list[float], q: float) -> float:
    if not vals:
        return 0.0
    s = sorted(vals)
    idx = max(0.0, min(1.0, q)) * (len(s) - 1)
    lo = int(idx)
    return s[lo] + (idx - lo) * (s[min(len(s) - 1, lo + 1)] - s[lo])


def _read_json_cached(cache: dict[str, tuple[tuple[int, int, int], dict[str, Any]]], key: str, path: Path | None) -> dict[str, Any] | None:
    if path is None or not path.is_file():
        cache.pop(key, None)
        return None
    try:
        st = path.stat()
        sig = (st.st_mtime_ns, st.st_size, getattr(st, "st_ino", 0))
        if (hit := cache.get(key)) and hit[0] == sig:
            return hit[1]
        raw = path.read_text(encoding="utf-8", errors="replace").strip()
        if raw and isinstance(obj := json.loads(raw), dict):
            cache[key] = (sig, obj)
            return obj
    except (OSError, ValueError, TypeError):
        pass
    return hit[1] if (hit := cache.get(key)) else None


class _JsonlTail:
    __slots__ = ("offset", "partial", "sig")
    CHUNK_BYTES = 256 * 1024
    MAX_PARTIAL_BYTES = 4 * 1024 * 1024

    def __init__(self) -> None:
        self.offset: int = 0
        self.partial: bytes = b""
        self.sig: tuple[int, int, int] = (0, 0, 0)

    def poll(
        self,
        path: Path | None,
        on_row: Callable[[dict[str, Any]], None],
        on_reset: Callable[[], None] | None = None,
    ) -> bool:
        if path is None or not path.is_file():
            was = self.offset > 0 or bool(self.partial)
            self.offset, self.partial, self.sig = 0, b"", (0, 0, 0)
            if was and on_reset is not None:
                on_reset()
            return was
        try:
            st = path.stat()
            sig = (st.st_mtime_ns, st.st_size, getattr(st, "st_ino", 0))
            if sig == self.sig and st.st_size == self.offset:
                return False
            reset = st.st_size < self.offset or bool(sig[2] and self.sig[2] and sig[2] != self.sig[2])
            if reset:
                self.offset, self.partial = 0, b""
                if on_reset is not None:
                    on_reset()
            with path.open("rb") as fh:
                fh.seek(self.offset)
                while self.offset < st.st_size and (chunk := fh.read(self.CHUNK_BYTES)):
                    self.offset += len(chunk)
                    buf = self.partial + chunk
                    nl = buf.rfind(b"\n")
                    if nl == -1:
                        self.partial = buf if len(buf) <= self.MAX_PARTIAL_BYTES else b""
                        continue
                    complete = buf[:nl]
                    rem = buf[nl + 1:]
                    self.partial = rem if len(rem) <= self.MAX_PARTIAL_BYTES else b""
                    for raw_ln in complete.split(b"\n"):
                        s = raw_ln.strip()
                        if not s:
                            continue
                        try:
                            obj = json.loads(s.decode("utf-8", errors="replace"))
                        except ValueError:
                            continue
                        if isinstance(obj, dict):
                            on_row(obj)
            self.sig = sig
            return reset
        except OSError:
            return False


class _TradeRec:
    __slots__ = (
        "trade_id", "arm", "tier", "symbol", "side", "ts_ns", "first_fill_ts_ns",
        "hold_secs", "fees_usd", "fee_in_usd", "fee_out_usd", "net_e8", "drift_e8",
        "exit_reason", "prune_rule", "fill_ratio", "is_stub_fill", "qty",
        "entry_px", "exit_px", "gross_usd", "funding_usd", "net_usd",
        "wallet_after_usd", "vault_locked_usd", "sinking_fund_after_usd",
        "net_bps", "mfe_bps", "mae_bps", "min_dist_liq_pct", "score_3f",
        "u_bin_bps", "spread_bin_bps", "spread_byb_bps", "sigma_60s_bps",
        "entry_bid_l1_e8", "entry_ask_l1_e8", "entry_basis_bps", "entry_ofi_10s",
        "entry_hawkes_rho", "entry_spread_bps", "queue_wait_ms", "partial_fills",
        "l1_ratio_at_fill",
    )

    def __init__(self, row: dict[str, Any], arm: str, tier: str) -> None:
        fees_e8 = _i(row["fees_e8"]) if row.get("fees_e8") is not None else _i(row.get("fee_in_e8")) + _i(row.get("fee_out_e8"))
        self.trade_id: int = _i(row.get("trade_id"))
        self.arm: str = sys.intern(arm)
        self.tier: str = sys.intern(tier)
        self.symbol: str = sys.intern(str(row.get("symbol") or "").upper())
        self.side: str = sys.intern(str(row.get("side") or ""))
        self.ts_ns: int = _i(row.get("close_ts_ns") or row.get("ts_ns"))
        self.first_fill_ts_ns: int = _i(row.get("first_fill_ts_ns"))
        self.hold_secs: float = _f(row["hold_secs"]) if row.get("hold_secs") is not None else _i(row.get("hold_ns")) / 1e9
        self.fees_usd: float = fees_e8 / E8_F
        self.fee_in_usd: float = (_i(row.get("fee_in_e8")) / E8_F) if row.get("fee_in_e8") is not None else (fees_e8 / (2.0 * E8_F))
        self.fee_out_usd: float = (_i(row.get("fee_out_e8")) / E8_F) if row.get("fee_out_e8") is not None else (fees_e8 / (2.0 * E8_F))
        self.net_e8: int = _i(row.get("net_e8"))
        self.drift_e8: int = _i(row.get("drift_e8"))
        self.exit_reason: str = sys.intern(str(row.get("exit_reason") or ""))
        self.prune_rule: str = sys.intern(str(row.get("prune_rule") or "None"))
        self.fill_ratio: float = _f(row.get("fill_ratio"), 1.0)
        self.is_stub_fill: bool = bool(row.get("is_stub_fill", False))
        self.qty: float = _i(row.get("qty_e8")) / E8_F
        self.entry_px: float = _i(row.get("entry_px_e8")) / E8_F
        self.exit_px: float = _i(row.get("exit_px_e8")) / E8_F
        self.gross_usd: float = _i(row.get("gross_e8")) / E8_F
        self.funding_usd: float = _i(row.get("funding_e8")) / E8_F
        self.net_usd: float = self.net_e8 / E8_F
        self.wallet_after_usd: float = _i(row.get("wallet_after_e8")) / E8_F
        self.vault_locked_usd: float = _i(row.get("vault_locked_e8")) / E8_F
        self.sinking_fund_after_usd: float = _i(row.get("sinking_fund_after_e8")) / E8_F
        self.net_bps: float = _f(row.get("net_bps"))
        self.mfe_bps: float = _f(row.get("mfe_bps"))
        self.mae_bps: float = _f(row.get("mae_bps"))
        self.min_dist_liq_pct: float = _f(row.get("min_dist_liq_pct"))
        self.score_3f: float = _f(row.get("score_3f"))
        self.u_bin_bps: float = _f(row.get("u_bin_bps"))
        self.spread_bin_bps: float = _f(row.get("spread_bin_bps"))
        self.spread_byb_bps: float = _f(row.get("spread_byb_bps"))
        self.sigma_60s_bps: float = _f(row.get("sigma_60s_bps"))
        self.entry_bid_l1_e8: int | None = _opt_i(row.get("entry_bid_l1_e8"))
        self.entry_ask_l1_e8: int | None = _opt_i(row.get("entry_ask_l1_e8"))
        self.entry_basis_bps: float | None = _opt_f(row.get("entry_basis_bps"))
        self.entry_ofi_10s: float | None = _opt_f(row.get("entry_ofi_10s"))
        self.entry_hawkes_rho: float | None = _opt_f(row.get("entry_hawkes_rho"))
        self.entry_spread_bps: float | None = _opt_f(row.get("entry_spread_bps"))
        self.queue_wait_ms: int | None = _opt_i(row.get("queue_wait_ms"))
        self.partial_fills: int | None = _opt_i(row.get("partial_fills"))
        self.l1_ratio_at_fill: float | None = _opt_f(row.get("l1_ratio_at_fill"))

    def to_dict(self, mk_tuple: tuple[float | None, float | None, float | None, float | None] | None = None) -> dict[str, Any]:
        mk = mk_tuple or (None, None, None, None)
        out: dict[str, Any] = {
            "trade_id": self.trade_id, "arm": self.arm, "tier": self.tier, "symbol": self.symbol, "side": self.side,
            "ts_ns": self.ts_ns, "close_ts_ns": self.ts_ns, "first_fill_ts_ns": self.first_fill_ts_ns,
            "hold_secs": self.hold_secs, "fees_usd": self.fees_usd, "fee_in_usd": self.fee_in_usd,
            "fee_out_usd": self.fee_out_usd, "net_e8": self.net_e8, "drift_e8": self.drift_e8,
            "exit_reason": self.exit_reason, "prune_rule": self.prune_rule,
            "fill_ratio": self.fill_ratio, "is_stub_fill": self.is_stub_fill,
            "qty": self.qty, "entry_px": self.entry_px, "exit_px": self.exit_px,
            "gross_usd": self.gross_usd, "funding_usd": self.funding_usd, "net_usd": self.net_usd,
            "wallet_after_usd": self.wallet_after_usd, "vault_locked_usd": self.vault_locked_usd,
            "sinking_fund_after_usd": self.sinking_fund_after_usd,
            "net_bps": self.net_bps, "mfe_bps": self.mfe_bps, "mae_bps": self.mae_bps,
            "min_dist_liq_pct": self.min_dist_liq_pct, "score_3f": self.score_3f,
            "u_bin_bps": self.u_bin_bps, "spread_bin_bps": self.spread_bin_bps,
            "spread_byb_bps": self.spread_byb_bps, "sigma_60s_bps": self.sigma_60s_bps,
            "markout_1s_bps": mk[0], "markout_5s_bps": mk[1], "markout_15s_bps": mk[2], "markout_60s_bps": mk[3],
        }
        for k in (
            "entry_bid_l1_e8", "entry_ask_l1_e8", "entry_basis_bps", "entry_ofi_10s",
            "entry_hawkes_rho", "entry_spread_bps", "queue_wait_ms", "partial_fills", "l1_ratio_at_fill",
        ):
            if (val := getattr(self, k)) is not None:
                out[k] = val
        return out


class _EventRec:
    __slots__ = (
        "arm", "tier", "event_type", "symbol", "side", "ts_ns",
    ) + _EVENT_OPT_SLOTS

    def __init__(self, row: dict[str, Any], arm: str, tier: str, et: str, sym: str, ts_ns: int) -> None:
        self.arm: str = sys.intern(arm)
        self.tier: str = sys.intern(tier)
        self.event_type: str = sys.intern(et)
        self.symbol: str = sys.intern(sym)
        self.side: str = sys.intern(str(row.get("side") or ""))
        self.ts_ns: int = ts_ns
        self.cycle_op_gain_e8 = _opt_i(row.get("cycle_op_gain_e8"))
        self.liq_debt_e8 = _opt_i(row.get("liq_debt_e8"))
        self.debt_paid_e8 = _opt_i(row.get("debt_paid_e8"))
        self.babies_spared = _opt_i(row.get("babies_spared"))
        self.g_cycle_e8 = _opt_i(row.get("g_cycle_e8"))
        self.actual_red_cost_e8 = _opt_i(row.get("actual_red_cost_e8"))
        self.net_post_e8 = _opt_i(row.get("net_post_e8"))
        self.vault_transfer_e8 = _opt_i(row.get("vault_transfer_e8"))
        self.capital_retained_e8 = _opt_i(row.get("capital_retained_e8"))
        self.op_wallet_after_e8 = _opt_i(row.get("op_wallet_after_e8"))
        self.vault_locked_after_e8 = _opt_i(row.get("vault_locked_after_e8"))
        self.reds_closed = _opt_i(row.get("reds_closed"))
        self.taker_fills = _opt_i(row.get("taker_fills"))
        self.theta_pct = _opt_f(row.get("theta_pct"))
        self.ratio_pct = _opt_f(row.get("ratio_pct"))
        self.drift_e8 = _opt_i(row.get("drift_e8"))
        self.variant = _opt_intern(row.get("variant"))
        self.cycle_num = _opt_i(row.get("cycle_num"))
        self.rule = _opt_intern(row.get("rule"))
        self.action = _opt_intern(row.get("action"))
        self.cost_e8 = _opt_i(row.get("cost_e8"))
        sf_raw = row.get("sinking_fund_e8") if row.get("sinking_fund_e8") is not None else row.get("sinking_fund_after_e8")
        self.sinking_fund_e8 = _opt_i(sf_raw)
        self.mae_bps = _opt_f(row.get("mae_bps"))
        self.amount_e8 = _opt_i(row.get("amount_e8"))
        self.vault_pending_after_e8 = _opt_i(row.get("vault_pending_after_e8"))
        self.phase_after = _opt_intern(row.get("phase_after"))
        mp_raw = row.get("mark_price_e8") if row.get("mark_price_e8") is not None else row.get("mark_px_e8")
        self.mark_price_e8 = _opt_i(mp_raw)
        self.funding_cost_e8 = _opt_i(row.get("funding_cost_e8"))
        self.margin_lost_e8 = _opt_i(row.get("margin_lost_e8"))
        self.net_e8 = _opt_i(row.get("net_e8"))
        self.trade_id = _opt_i(row.get("trade_id"))
        self.status = _opt_intern(row.get("status"))
        self.detail = str(row["detail"]) if row.get("detail") is not None else None
        self.engine_rss_kib = _opt_i(row.get("engine_rss_kib"))
        self.feeder_rss_kib = _opt_i(row.get("feeder_rss_kib"))

    def to_dict(self) -> dict[str, Any]:
        out: dict[str, Any] = {
            "arm": self.arm, "tier": self.tier, "event_type": self.event_type, "ts_ns": self.ts_ns,
        }
        if self.symbol:
            out["symbol"] = self.symbol
        if self.side:
            out["side"] = self.side
        for slot in _EVENT_OPT_SLOTS:
            if (val := getattr(self, slot)) is not None:
                out[slot] = val
        return out


class _MarketBar1m:
    __slots__ = (
        "ts_ms", "open_px", "high_px", "low_px", "close_px",
        "min_l1_depth_usd", "spread_max_1m_bps", "sigma_60s_bps", "ticks_1m",
    )

    def __init__(
        self,
        ts_ms: int,
        open_px: float,
        high_px: float,
        low_px: float,
        close_px: float,
        min_l1_depth_usd: float,
        spread_max_1m_bps: float,
        sigma_60s_bps: float,
        ticks_1m: int,
    ) -> None:
        self.ts_ms = ts_ms
        self.open_px = open_px
        self.high_px = high_px
        self.low_px = low_px
        self.close_px = close_px
        self.min_l1_depth_usd = min_l1_depth_usd
        self.spread_max_1m_bps = spread_max_1m_bps
        self.sigma_60s_bps = sigma_60s_bps
        self.ticks_1m = ticks_1m


class _RegimePoint:
    __slots__ = ("pulse_seq", "ts_s", "btc_u_bps", "mid_present", "symbols_count")

    def __init__(self, pulse_seq: int, ts_s: int, btc_u_bps: float, mid_present: int, symbols_count: int) -> None:
        self.pulse_seq = pulse_seq
        self.ts_s = ts_s
        self.btc_u_bps = btc_u_bps
        self.mid_present = mid_present
        self.symbols_count = symbols_count


class _FifoAccum:
    __slots__ = ("trades", "sum_fill", "stubs", "fulls", "tp_n", "sum_tp_bps", "net_usd", "sample")

    def __init__(self) -> None:
        self.trades: int = 0
        self.sum_fill: float = 0.0
        self.stubs: int = 0
        self.fulls: int = 0
        self.tp_n: int = 0
        self.sum_tp_bps: float = 0.0
        self.net_usd: float = 0.0
        self.sample: deque[float] = deque(maxlen=512)

    def record(self, fill_ratio: float, exit_reason: str, net_bps: float, net_usd: float) -> None:
        self.trades += 1
        self.sum_fill += fill_ratio
        if fill_ratio < 0.15:
            self.stubs += 1
        if fill_ratio >= 0.99:
            self.fulls += 1
        if exit_reason == "TakeProfitSv":
            self.tp_n += 1
            self.sum_tp_bps += net_bps
        self.net_usd += net_usd
        self.sample.append(fill_ratio)


class _ArmVaultCache:
    def __init__(self, arm: str, vdir: str) -> None:
        self.arm, self.vdir = sys.intern(arm), vdir
        self.tr_tail, self.ev_tail, self.reg_tail = _JsonlTail(), _JsonlTail(), _JsonlTail()
        self.trades: deque[_TradeRec] = deque(maxlen=_TRADES_MAXLEN)
        self.events: deque[_EventRec] = deque(maxlen=_EVENTS_MAXLEN)
        self.markouts_by_tid: OrderedDict[int, tuple[float | None, float | None, float | None, float | None]] = OrderedDict()
        self.regime_history: deque[_RegimePoint] = deque(maxlen=_REGIME_MAXLEN)
        self.tier100_series: list[tuple[int, float]] = []
        self.mid_history_by_sym: dict[str, deque[tuple[int, float]]] = {}
        self.feeder_events: deque[_EventRec] = deque(maxlen=_FEEDER_MAXLEN)
        self.feeder_last_ts_ns: int = 0
        self.feeder_last_status: str = ""
        self.feeder_last_detail: str = ""
        self.feeder_last_engine_rss_kib: int = 0
        self.feeder_last_feeder_rss_kib: int = 0
        self.feeder_reconnects: int = 0
        self.fast_dd_500bp_count: int = 0
        self.latest_trade_by_tier: dict[str, dict[str, Any]] = {}
        self.fifo_by_tier: dict[str, _FifoAccum] = defaultdict(_FifoAccum)
        self.event_counts: dict[tuple[str, str], int] = defaultdict(int)
        self.sweep_counts: dict[str, int] = defaultdict(int)
        self.cycle_flush_counts: dict[str, int] = defaultdict(int)
        self.prune_counts: dict[str, list[int]] = defaultdict(lambda: [0, 0, 0])
        self.prune_by_pos: dict[tuple[str, str, str], tuple[int, str]] = {}
        self.latest_regime: dict[str, Any] | None = None
        self.trades_total = self.events_total = self.regime_pulses = self.first_ts_ns = 0
        self.post_close_total = self.post_close_completed = 0
        self.post_close_hit_p8_up = self.post_close_hit_p8_down = 0
        self.post_close_sum_mfe = self.post_close_sum_mae = 0.0
        self.mid_e8_present_total = self.mid_e8_slots_total = 0

    def _note_ts(self, ts_ns: int) -> None:
        if ts_ns > 0 and (self.first_ts_ns == 0 or ts_ns < self.first_ts_ns):
            self.first_ts_ns = ts_ns

    def _reset_trades(self) -> None:
        self.trades.clear()
        self.latest_trade_by_tier.clear()
        self.fifo_by_tier.clear()
        self.trades_total = 0

    def _reset_events(self) -> None:
        for c in (
            self.events, self.markouts_by_tid, self.event_counts, self.sweep_counts,
            self.cycle_flush_counts, self.prune_counts, self.prune_by_pos, self.feeder_events,
        ):
            c.clear()
        self.events_total = 0
        self.feeder_last_ts_ns = 0
        self.feeder_last_status = ""
        self.feeder_last_detail = ""
        self.feeder_last_engine_rss_kib = 0
        self.feeder_last_feeder_rss_kib = 0
        self.feeder_reconnects = 0
        self.fast_dd_500bp_count = 0
        self.post_close_total = self.post_close_completed = 0
        self.post_close_hit_p8_up = self.post_close_hit_p8_down = 0
        self.post_close_sum_mfe = self.post_close_sum_mae = 0.0

    def _reset_regime(self) -> None:
        self.latest_regime = None
        self.tier100_series.clear()
        self.regime_history.clear()
        self.mid_history_by_sym.clear()
        self.regime_pulses = 0
        self.mid_e8_present_total = self.mid_e8_slots_total = 0

    def ingest_trade(self, row: dict[str, Any]) -> None:
        tier = norm_tier_or_empty(row.get("tier"))
        if not tier:
            return
        rec = _TradeRec(row, self.arm, tier)
        self.trades.append(rec)
        self.fifo_by_tier[tier].record(rec.fill_ratio, rec.exit_reason, rec.net_bps, rec.net_usd)
        self.latest_trade_by_tier[tier] = {
            k: row[k]
            for k in ("vault_locked_e8", "sinking_fund_after_e8", "vault_pending_e8", "compound_e8", "effective_clip_e8", "treasury_phase")
            if k in row and row[k] is not None
        }
        self.trades_total += 1
        self._note_ts(rec.ts_ns)

    def ingest_event(self, row: dict[str, Any]) -> None:
        et = str(row.get("event_type") or "")
        tier = "" if et == "feeder_status" else norm_tier_or_empty(row.get("tier"))
        ts_ns = _i(row.get("ts_ns"))
        self.events_total += 1
        self._note_ts(ts_ns)
        self.event_counts[(sys.intern(tier), sys.intern(et))] += 1

        if et in ("queue_abort", "slot_veto_signal", "flight_blackbox_60s", "shield_veto_signal"):
            if et == "flight_blackbox_60s" and row.get("trigger") == "fast_dd_500bp":
                self.fast_dd_500bp_count += 1
            return

        if et == "post_close_update":
            self.post_close_total += 1
            if bool(row.get("completed", False)):
                self.post_close_completed += 1
            hm = str(row.get("hit_maker_p8") or "").strip().lower()
            if hm == "up":
                self.post_close_hit_p8_up += 1
            elif hm == "down":
                self.post_close_hit_p8_down += 1
            self.post_close_sum_mfe += _f(row.get("post_mfe_bps"))
            self.post_close_sum_mae += _f(row.get("post_mae_bps"))
            return

        if et == "markout_update":
            if (tid := _i(row.get("trade_id"))) > 0:
                mk = (
                    round(float(row[_MK_KEYS[0]]), 3) if row.get(_MK_KEYS[0]) is not None else None,
                    round(float(row[_MK_KEYS[1]]), 3) if row.get(_MK_KEYS[1]) is not None else None,
                    round(float(row[_MK_KEYS[2]]), 3) if row.get(_MK_KEYS[2]) is not None else None,
                    round(float(row[_MK_KEYS[3]]), 3) if row.get(_MK_KEYS[3]) is not None else None,
                )
                self.markouts_by_tid[tid] = mk
                self.markouts_by_tid.move_to_end(tid)
                while len(self.markouts_by_tid) > _MARKOUTS_MAXLEN:
                    self.markouts_by_tid.popitem(last=False)
            return

        sym = str(row.get("symbol") or "").upper()
        ev = _EventRec(row, self.arm, tier, et, sym, ts_ns)

        if et == "feeder_status":
            st_str = ev.status or ""
            if ts_ns >= self.feeder_last_ts_ns:
                self.feeder_last_ts_ns = ts_ns
                self.feeder_last_status = st_str
                self.feeder_last_detail = ev.detail or ""
                if ev.engine_rss_kib is not None:
                    self.feeder_last_engine_rss_kib = ev.engine_rss_kib
                if ev.feeder_rss_kib is not None:
                    self.feeder_last_feeder_rss_kib = ev.feeder_rss_kib
            if "RECONNECT" in st_str.upper():
                self.feeder_reconnects += 1
            self.feeder_events.append(ev)
            self.events.append(ev)
            return

        self.events.append(ev)
        if et == "vault_sweep" and tier:
            self.sweep_counts[tier] += 1
        elif et == "cycle_flush" and tier:
            self.cycle_flush_counts[tier] += 1
        elif et == "prune_action" and tier:
            if (idx := {"AntiStub": 0, "BreakevenDecay": 1, "Emergency": 2}.get(ev.rule or "")) is not None:
                self.prune_counts[tier][idx] += 1
            self.prune_by_pos[(tier, ev.symbol, ev.side)] = (ts_ns, ev.rule or "Pruned")

    def ingest_regime(self, row: dict[str, Any]) -> None:
        pseq = _i(row.get("pulse_seq"))
        ts_ns = _i(row.get("ts_ns"))
        btc_u = _f(row.get("btc_u_bps"))
        self.regime_pulses += 1
        self._note_ts(ts_ns)
        syms = row.get("symbols") or ()
        sym_cnt = mid_present = 0
        ts_ms = ts_ns // 1_000_000
        for s_row in syms:
            if not isinstance(s_row, dict):
                continue
            sym_cnt += 1
            m_raw = s_row.get("mid_e8")
            if m_raw is not None and (m_e8 := _i(m_raw)) > 0:
                mid_present += 1
                if ts_ms > 0 and (sym_s := str(s_row.get("symbol") or "").upper()):
                    sym_i = sys.intern(sym_s)
                    dq = self.mid_history_by_sym.get(sym_i)
                    if dq is None:
                        dq = deque(maxlen=_MID_SYM_MAXLEN)
                        self.mid_history_by_sym[sym_i] = dq
                    dq.append((ts_ms, m_e8 / E8_F))
        self.mid_e8_present_total += mid_present
        self.mid_e8_slots_total += sym_cnt
        self.regime_history.append(_RegimePoint(pseq, ts_ns // 1_000_000_000, btc_u, mid_present, sym_cnt))
        self.latest_regime = {
            "pulse_seq": pseq, "ts_ns": ts_ns, "btc_u_bps": btc_u,
            "symbols_count": sym_cnt, "tiers": row.get("tiers") or (),
        }
        for tr in row.get("tiers") or ():
            if isinstance(tr, dict) and norm_tier_or_empty(tr.get("tier")) == "Tier100":
                pt = tier100_compact_from_tier(ts_ns, tr)
                if self.tier100_series and pt[0] == self.tier100_series[-1][0]:
                    self.tier100_series[-1] = pt
                else:
                    self.tier100_series.append(pt)
                if len(self.tier100_series) > 600:
                    self.tier100_series = compress_compact_series(self.tier100_series, 300)
                break

    def poll(self, vault_dir: Path) -> None:
        vp = vault_dir / self.vdir
        self.tr_tail.poll(vp / "trades.jsonl", on_row=self.ingest_trade, on_reset=self._reset_trades)
        self.ev_tail.poll(vp / "events.jsonl", on_row=self.ingest_event, on_reset=self._reset_events)
        self.reg_tail.poll(vp / "regime_1m.jsonl", on_row=self.ingest_regime, on_reset=self._reset_regime)


def _cmd_out(args: list[str]) -> str:
    try:
        return subprocess.check_output(args, text=True, timeout=1.5, stderr=subprocess.DEVNULL)
    except Exception:
        return ""


def _collect_server_health(base_dir: Path) -> dict[str, Any]:
    services, mem, df, dt, dp = {}, {}, 0.0, 0.0, 0.0
    for svc in _V5_SVCS:
        kv = dict(
            ln.split("=", 1)
            for ln in _cmd_out(["systemctl", "show", svc, "-p", "ActiveState", "-p", "SubState", "-p", "NRestarts", "-p", "MemoryCurrent", "-p", "MemoryPeak"]).splitlines()
            if "=" in ln
        )
        mc, mp = kv.get("MemoryCurrent", ""), kv.get("MemoryPeak", "")
        services[svc] = {
            "state": kv.get("ActiveState", "unknown"), "sub": kv.get("SubState", ""),
            "restarts": _i(kv.get("NRestarts")),
            "mem_mib": round(int(mc) / MIB, 1) if mc.isdigit() else 0.0,
            "peak_mib": round(int(mp) / MIB, 1) if mp.isdigit() else 0.0,
        }
    try:
        for ln in Path("/proc/meminfo").read_text(encoding="utf-8", errors="ignore").splitlines():
            if ln.startswith(("MemTotal:", "MemAvailable:", "SwapTotal:", "SwapFree:")):
                mem[ln.split(":", 1)[0]] = _i(ln.split()[1])
    except OSError:
        pass
    try:
        du = shutil.disk_usage(str(base_dir if base_dir.exists() else Path.cwd()))
        df, dt, dp = round(du.free / (1024.0 ** 3), 2), round(du.total / (1024.0 ** 3), 2), round(100.0 * du.used / max(1, du.total), 1)
    except OSError:
        pass
    warns = [
        ln for ln in _cmd_out(["journalctl", "-u", _V5_SVCS[0], "-n", "120", "--no-pager"]).splitlines()
        if any(t in ln.lower() for t in ("error", "warn", "traceback", "exception", "fail"))
    ][-8:]
    return {
        "services": services,
        "host_ram_avail_mb": round(mem.get("MemAvailable", 0) / 1024.0, 0),
        "host_ram_total_mb": round(mem.get("MemTotal", 0) / 1024.0, 0),
        "host_swap_used_mb": round(max(0, mem.get("SwapTotal", 0) - mem.get("SwapFree", 0)) / 1024.0, 0),
        "disk_free_gb": df, "disk_total_gb": dt, "disk_used_pct": dp, "warnings": warns,
    }


def _build_portfolio_row(
    arm: str, tier: str, row: dict[str, Any] | None, sum_tr: dict[str, Any] | None,
    reg_tr: dict[str, Any] | None, tr_row: dict[str, Any] | None,
    cache: _ArmVaultCache, slots: tuple[int, int], ts_ns: int,
) -> dict[str, Any]:
    _, short, label, tr_on, _, cyc_var = ARM_META[arm]
    w0_e8, has_data, r = tier_w0_e8(tier), row is not None, row or {}
    op_w = _i(r["wallet_e8"]) if r.get("wallet_e8") is not None else w0_e8
    upnl, eq_snap = _i(r.get("unrealized_pnl_e8")), _i(r.get("equity_mtm_e8"))
    pick = lambda k, tk=None: next(
        (s[key] for s, key in ((sum_tr, k), (reg_tr, k), (tr_row, tk or k), (r, k)) if s is not None and s.get(key) is not None),
        None,
    )
    raw_cf = r.get("cycle_flush") or (reg_tr or {}).get("cycle_flush") or (sum_tr or {}).get("cycle_flush")
    cf: dict[str, Any] = raw_cf if isinstance(raw_cf, dict) else {}
    if tr_on:
        vl = _i(vr) if (vr := pick("vault_locked_e8")) is not None else (max(0, eq_snap - op_w - upnl) if has_data else 0)
        sf, vp, comp = _i(pick("sinking_fund_e8", "sinking_fund_after_e8")), _i(pick("vault_pending_e8")), _i(pick("compound_e8"))
        w_op = w0_e8 + comp
        eff_clip = ec if (ec := _i(pick("effective_clip_e8"))) > 0 else (w_op * 21) // 64
        deficit = _i(ed) if (ed := pick("deficit_e8")) is not None else max(0, w0_e8 + comp + sf + vp - op_w)
        exp_ph = str(pick("treasury_phase") or "")
        phase = exp_ph if exp_ph and exp_ph != "None" else ("HouseMoney" if vl >= w0_e8 else "Payback")
        sweeps = _i(sum_tr["sweeps_count"]) if sum_tr and sum_tr.get("sweeps_count") is not None else cache.sweep_counts.get(tier, 0)
    elif cyc_var:
        vl = _i(cf["vault_locked_e8"]) if cf.get("vault_locked_e8") is not None else (max(0, eq_snap - op_w - upnl) if has_data else 0)
        sf = vp = deficit = sweeps = 0
        w_op = _i(cf["w_op_e8"]) if cf.get("w_op_e8") is not None else (w0_e8 + _i(pick("compound_e8")))
        comp = _i(pick("compound_e8")) if pick("compound_e8") is not None else max(0, w_op - w0_e8)
        base_w = min(w_op, _i(cf["w_cap_e8"])) if cf.get("w_cap_e8") is not None else w_op
        eff_clip = ec if (ec := _i(pick("effective_clip_e8"))) > 0 else (base_w * 21) // 64
        phase = str(cf.get("cycle_state") or "LOCKED_24H")
    else:
        vl = sf = vp = comp = deficit = sweeps = 0
        w_op, eff_clip, phase = w0_e8, (w0_e8 * 21) // 64, "None"

    p_as, p_bd, p_em = (
        _i(sum_tr[k]) if sum_tr and sum_tr.get(k) is not None else d
        for k, d in zip(("prunes_anti_stub", "prunes_breakeven_decay", "prunes_emergency"), cache.prune_counts.get(tier, [0, 0, 0]))
    )
    e_tot, net_e8, fees_e8, fund_e8 = op_w + upnl + vl, _i(r.get("realized_net_e8")), _i(r.get("fees_e8")), _i(r.get("funding_e8"))
    vb = r.get("veto_breakdown") if isinstance(r.get("veto_breakdown"), dict) else {}
    vetoes_dict = {k: _i(vb.get(k)) for k in _VETO_KEYS}
    ss_raw = vb.get("storm_shield")
    if ss_raw is None:
        ss_raw = pick("storm_shield_vetoes")
    storm_shield_vetoes = _i(ss_raw)
    vetoes_dict["storm_shield"] = storm_shield_vetoes
    vc_raw = vb.get("vol_cap")
    if vc_raw is None:
        vc_raw = pick("vol_cap_vetoes")
    vol_cap_vetoes = _i(vc_raw)
    vetoes_dict["vol_cap"] = vol_cap_vetoes
    dd_raw = vb.get("dir_drift")
    if dd_raw is None:
        dd_raw = pick("dir_drift_vetoes")
    dir_drift_vetoes = _i(dd_raw)
    vetoes_dict["dir_drift"] = dir_drift_vetoes
    act_l, act_s = slots if (slots[0] or slots[1]) else (_i(r.get("active_longs")), _i(r.get("active_shorts")))
    is_fortress = is_fortress_arm(arm)
    arm_badge = arm_badge_label(arm)

    cyc_op_e8 = _i(cf.get("cycle_op_gain_e8")) if cf.get("cycle_op_gain_e8") is not None else _i(cf.get("cycle_realized_net_e8"))
    liq_debt_e8 = _i(cf.get("liq_debt_e8"))
    debt_paid_e8 = _i(cf.get("debt_paid_e8"))
    g_min_e8 = _i(cf.get("g_min_e8"))
    red_cost_e8 = _i(cf.get("red_close_cost_e8"))

    out: dict[str, Any] = {
        "arm": arm, "short": short, "label": label, "tier": tier, "tier_label": format_tier_label(tier),
        "treasury_enabled": tr_on, "has_data": has_data, "ts_ns": ts_ns,
        "w0_e8": w0_e8, "w_op_e8": w_op, "op_wallet_e8": op_w, "wallet_usd": op_w / E8_F,
        "upnl_e8": upnl, "upnl_pct_cap": (upnl / max(1, w_op)) * 100.0,
        "vault_locked_e8": vl, "e_total_mtm_e8": e_tot, "equity_mtm_usd": e_tot / E8_F,
        "mtm_pct": ((e_tot - w0_e8) / max(1, w0_e8)) * 100.0,
        "sinking_fund_e8": sf, "vault_pending_e8": vp, "compound_e8": comp, "deficit_e8": deficit,
        "effective_clip_e8": eff_clip, "b_mid_e8": (w_op * 175) // 10_000, "b_max_e8": (w_op * 350) // 10_000,
        "min_sweep_lot_e8": w0_e8 // 100 if w0_e8 >= 100 else 1,
        "treasury_phase": phase, "sweeps_count": sweeps,
        "prunes_anti_stub": p_as, "prunes_breakeven_decay": p_bd, "prunes_emergency": p_em,
        "realized_net_e8": net_e8, "net_usd": net_e8 / E8_F, "fees_usd": fees_e8 / E8_F,
        "funding_usd": fund_e8 / E8_F, "gross_usd": (net_e8 + fees_e8 + fund_e8) / E8_F,
        "active_long": act_l, "active_short": act_s, "vetoes": vetoes_dict,
        "vol_cap_vetoes": vol_cap_vetoes, "storm_shield_vetoes": storm_shield_vetoes,
        "dir_drift_vetoes": dir_drift_vetoes, "is_fortress": is_fortress, "arm_badge": arm_badge,
        "cycle_variant": cyc_var or str(cf.get("variant") or ""),
        "cycle_engine_variant": str(cf.get("variant") or cyc_var),
        "cycle_state": str(cf.get("cycle_state") or "LOCKED_24H"),
        "cycle_elapsed_h": round(_f(cf.get("cycle_elapsed_h")), 2),
        "cycle_op_gain_e8": cyc_op_e8,
        "cycle_op_gain_usd": cyc_op_e8 / E8_F,
        "liq_debt_e8": liq_debt_e8,
        "liq_debt_usd": liq_debt_e8 / E8_F,
        "debt_paid_e8": debt_paid_e8,
        "debt_paid_usd": debt_paid_e8 / E8_F,
        "babies_spared": _i(cf.get("babies_spared")),
        "g_min_e8": g_min_e8,
        "g_min_usd": g_min_e8 / E8_F,
        "red_positions_count": _i(cf.get("red_positions_count")),
        "red_close_cost_e8": red_cost_e8,
        "red_close_cost_usd": red_cost_e8 / E8_F,
        "ratio_pct": _f(cf.get("ratio_pct")),
        "theta_pct": _f(cf.get("theta_pct")),
        "cycles_completed": _i(cf["cycles_completed"]) if cf.get("cycles_completed") is not None else cache.cycle_flush_counts.get(tier, 0),
        "limbo_hours": round(_f(cf.get("limbo_hours")), 3),
        "cycle_flush": cf if cf else None,
    }
    for k in ("w0", "w_op", "op_wallet", "upnl", "vault_locked", "e_total_mtm", "sinking_fund", "vault_pending", "compound", "deficit", "effective_clip"):
        out[f"{k}_usd"] = out[f"{k}_e8"] / E8_F
    for k in ("trades_closed", "wins", "losses", "zombies_open", "liquidations_count", "queue_aborts_count", "tranche_collapse_count", "skipped_min_notional_count", "max_abs_drift_e8"):
        out[k] = _i(r.get(k))
    for dst, src, mul in (
        ("win_rate_pct", "win_rate", 100.0), ("avg_win_usd", "avg_win_usd", 1.0),
        ("avg_loss_usd", "avg_loss_usd", 1.0), ("mae_p95_bps", "mae_p95_bps", 1.0),
        ("mae_p99_bps", "mae_p99_bps", 1.0), ("hold_med_secs", "hold_median_secs", 1.0),
        ("hold_p95_secs", "hold_p95_secs", 1.0), ("markout_1s_bps", "markout_1s_bps", 1.0),
        ("markout_5s_bps", "markout_5s_bps", 1.0), ("markout_15s_bps", "markout_15s_bps", 1.0),
    ):
        out[dst] = _f(r.get(src)) * mul
    return out


def _build_open_position(row: dict[str, Any], arm: str, tier: str, port: dict[str, Any], cache: _ArmVaultCache) -> dict[str, Any]:
    sym, side = str(row.get("symbol") or "").upper(), str(row.get("side") or "")
    qty_e8, entry_e8, mark_e8, liq_e8, upnl_e8 = (
        _i(row.get("qty_e8")), _i(row.get("entry_px_e8")), _i(row.get("mark_px_e8")),
        _i(row.get("liq_px_e8")), _i(row.get("upnl_e8")),
    )
    notional_e8_i = (entry_e8 * qty_e8) // 100_000_000
    entry_px, mark_px, liq_px = entry_e8 / E8_F, mark_e8 / E8_F, liq_e8 / E8_F
    margin_e8, sign = notional_e8_i // 5, (1.0 if side == "Long" else -1.0)
    dliq = (((mark_px - liq_px) / mark_px * 100.0) if side == "Long" else ((liq_px - mark_px) / mark_px * 100.0)) if (mark_px > 0 and liq_px > 0) else None
    mae_bps = _f(row["mae_bps"]) if row.get("mae_bps") is not None else (max(0.0, -sign * ((mark_px - entry_px) / entry_px) * 10_000.0) if (entry_px > 0 and mark_px > 0) else 0.0)
    eff_clip, hold_secs, entry_ts_ns, pr_on = port["effective_clip_e8"], _f(row.get("hold_secs")), _i(row.get("entry_ts_ns")), (port["treasury_enabled"] or bool(port["cycle_variant"]))
    fill_ratio = _f(row["fill_ratio"]) if row.get("fill_ratio") is not None else (min(1.0, notional_e8_i / max(1, eff_clip)) if eff_clip > 0 else 1.0)
    ev_p, p_state = cache.prune_by_pos.get((tier, sym, side)), str(row.get("prune_state") or "")
    if not p_state:
        if ev_p is not None and ev_p[0] >= entry_ts_ns:
            p_state = _PRUNE_LVL.get(ev_p[1], ev_p[1] or "Pruned")
        elif pr_on and hold_secs >= 28_800 and mae_bps > 120.0:
            p_state = "Nivel 1 @ 8h"
        elif pr_on and fill_ratio < 0.15 and hold_secs > 1800:
            p_state = "Nivel 0"
        else:
            p_state = "Normal"
    return {
        "arm": arm, "tier": tier, "symbol": sym, "side": side,
        "qty": qty_e8 / E8_F, "qty_e8": qty_e8, "entry_px": entry_px, "mark_px": mark_px, "liq_px": liq_px,
        "notional_usd": notional_e8_i / E8_F, "margin_usd": margin_e8 / E8_F,
        "tp_px": (_i(row["tp_px_e8"]) / E8_F) if row.get("tp_px_e8") is not None else None,
        "sl_px": (_i(row["sl_px_e8"]) / E8_F) if row.get("sl_px_e8") is not None else None,
        "dist_liq_pct": round(dliq, 2) if dliq is not None else None,
        "upnl_e8": upnl_e8, "upnl_usd": upnl_e8 / E8_F,
        "w_op_usd": port["w_op_usd"],
        "upnl_pct_cap": round((upnl_e8 / port["w_op_e8"]) * 100.0, 4) if port["w_op_e8"] > 0 else 0.0,
        "upnl_pct_price": round((upnl_e8 / notional_e8_i) * 100.0, 4) if notional_e8_i > 0 else 0.0,
        "upnl_roi_5x_pct": round((upnl_e8 / margin_e8) * 100.0, 3) if margin_e8 > 0 else 0.0,
        "mae_bps": round(mae_bps, 2), "fill_ratio": round(fill_ratio, 4),
        "prune_state": p_state, "hold_secs": hold_secs, "entry_ts_ns": entry_ts_ns,
    }


class VaultObservatoryStore:
    """Isolated V5 Sprint #01 observatory store with bounded-RAM streaming ingestion."""

    def __init__(self, vault_dir: Path | None = None, summary_path: Path | None = None, events_path: Path | None = None, trades_path: Path | None = None) -> None:
        self.vault_dir = Path(vault_dir) if vault_dir else None
        self.summary_path = Path(summary_path) if summary_path else None
        self.events_path = Path(events_path) if events_path else None
        self.trades_path = Path(trades_path) if trades_path else None
        self._lock = threading.Lock()
        self._arms = {a: _ArmVaultCache(a, vd) for a, vd, *_ in V5_ARMS}
        self._jcache: dict[str, tuple[tuple[int, int, int], dict[str, Any]]] = {}
        self._mkt_tail = _JsonlTail()
        self._market_bars_by_sym: dict[str, deque[_MarketBar1m]] = {}
        self._market_pulses = self._market_first_ts_ns = self._market_last_ts_ns = 0
        self._market_last_btc_u_bps = 0.0
        self._market_mid_present = self._market_mid_slots = 0
        self._market_l5_present = self._market_l5_slots = 0
        self._market_file_present = False
        self._leg_ev_tail, self._leg_tr_tail = _JsonlTail(), _JsonlTail()
        self._leg_pulse: dict[str, Any] | None = None
        self._leg_first_ts_ns = self._leg_pulses = 0
        self._health_ts, self._health_cache, self._last_mode = 0.0, {}, ""
        self._last_active_arms: list[str] = [a for a, *_ in V5_ARMS]
        self._last_active_tiers: list[str] = list(V5_DEFAULT_TIERS)

    def _reset_market(self) -> None:
        self._market_bars_by_sym.clear()
        self._market_pulses = self._market_first_ts_ns = self._market_last_ts_ns = 0
        self._market_last_btc_u_bps = 0.0
        self._market_mid_present = self._market_mid_slots = 0
        self._market_l5_present = self._market_l5_slots = 0
        self._market_file_present = False

    def _ingest_market(self, row: dict[str, Any]) -> None:
        self._market_file_present = True
        self._market_pulses += 1
        ts_ns = _i(row.get("ts_ns"))
        if ts_ns > 0:
            if self._market_first_ts_ns == 0 or ts_ns < self._market_first_ts_ns:
                self._market_first_ts_ns = ts_ns
            if ts_ns > self._market_last_ts_ns:
                self._market_last_ts_ns = ts_ns
        self._market_last_btc_u_bps = _f(row.get("btc_u_bps"))
        ts_ms = ts_ns // 1_000_000
        syms = row.get("symbols") or ()
        sym_cnt = mid_present = l5_present = 0
        for s_row in syms:
            if not isinstance(s_row, dict):
                continue
            sym_cnt += 1
            if _i(s_row.get("min_bid_l5_e8")) > 0 and _i(s_row.get("min_ask_l5_e8")) > 0:
                l5_present += 1
            c_raw = s_row.get("close_mid_e8") if s_row.get("close_mid_e8") is not None else s_row.get("mid_e8")
            c_e8 = _i(c_raw)
            o_e8 = _i(s_row.get("open_mid_e8")) or c_e8
            h_e8 = _i(s_row.get("high_mid_e8")) or max(o_e8, c_e8)
            l_e8 = _i(s_row.get("low_mid_e8")) or min(o_e8, c_e8)
            if c_e8 > 0 and o_e8 > 0 and h_e8 > 0 and l_e8 > 0:
                mid_present += 1
                if ts_ms > 0 and (sym_s := str(s_row.get("symbol") or "").upper()):
                    sym_i = sys.intern(sym_s)
                    dq = self._market_bars_by_sym.get(sym_i)
                    if dq is None:
                        dq = deque(maxlen=_MID_SYM_MAXLEN)
                        self._market_bars_by_sym[sym_i] = dq
                    dq.append(
                        _MarketBar1m(
                            ts_ms=ts_ms,
                            open_px=o_e8 / E8_F,
                            high_px=max(o_e8, h_e8, l_e8, c_e8) / E8_F,
                            low_px=min(o_e8, h_e8, l_e8, c_e8) / E8_F,
                            close_px=c_e8 / E8_F,
                            min_l1_depth_usd=_i(s_row.get("min_l1_depth_e8")) / E8_F,
                            spread_max_1m_bps=_f(s_row.get("spread_max_1m_bps")),
                            sigma_60s_bps=_f(s_row.get("sigma_60s_bps")),
                            ticks_1m=_i(s_row.get("ticks_1m")),
                        )
                    )
        self._market_mid_present += mid_present
        self._market_mid_slots += sym_cnt
        self._market_l5_present += l5_present
        self._market_l5_slots += sym_cnt

    def _detect_mode(self) -> str:
        vd = self.vault_dir
        if vd is not None and ((vd / "latest_state.json").is_file() or (vd / "summary_all.json").is_file() or any((vd / c.vdir).is_dir() for c in self._arms.values())):
            return "vault_v5"
        if any(p is not None and p.is_file() for p in (self.summary_path, self.events_path, self.trades_path)):
            return "legacy"
        return "vault_v5" if vd is not None else "legacy"

    def _reset_leg_events(self) -> None:
        self._leg_pulse = None
        self._leg_first_ts_ns = self._leg_pulses = 0
        for c in self._arms.values():
            c.tier100_series.clear()

    def _ingest_leg_event(self, row: dict[str, Any]) -> None:
        self._leg_pulse = row
        self._leg_pulses += 1
        ts_ns = _i(row.get("ts_ns"))
        if ts_ns > 0 and (self._leg_first_ts_ns == 0 or ts_ns < self._leg_first_ts_ns):
            self._leg_first_ts_ns = ts_ns
        for sn in row.get("snapshots") or ():
            if isinstance(sn, dict) and (arm := norm_arm_any(sn.get("arm"))) in self._arms and norm_tier_or_empty(sn.get("tier")) == "Tier100":
                c = self._arms[arm]
                pt = tier100_compact_from_tier(ts_ns, sn)
                if c.tier100_series and pt[0] == c.tier100_series[-1][0]:
                    c.tier100_series[-1] = pt
                else:
                    c.tier100_series.append(pt)
                if len(c.tier100_series) > 600:
                    c.tier100_series = compress_compact_series(c.tier100_series, 300)

    def _reset_leg_trades(self) -> None:
        for c in self._arms.values():
            c._reset_trades()

    def _ingest_leg_trade(self, row: dict[str, Any]) -> None:
        if (arm := norm_arm_any(row.get("arm"))) in self._arms:
            self._arms[arm].ingest_trade(row)

    def _refresh_unlocked(self) -> tuple[str, dict[str, Any] | None, dict[str, Any] | None, dict[str, dict[str, Any]]]:
        mode = self._detect_mode()
        if self._last_mode and mode != self._last_mode:
            self._arms = {a: _ArmVaultCache(a, vd) for a, vd, *_ in V5_ARMS}
            self._mkt_tail = _JsonlTail()
            self._reset_market()
            self._leg_pulse = None
            self._leg_first_ts_ns = self._leg_pulses = 0
            self._leg_ev_tail, self._leg_tr_tail = _JsonlTail(), _JsonlTail()
        self._last_mode = mode
        if mode == "vault_v5" and self.vault_dir is not None:
            latest = _read_json_cached(self._jcache, "latest", self.vault_dir / "latest_state.json")
            sum_all = _read_json_cached(self._jcache, "sum_all", self.vault_dir / "summary_all.json")
            mkt_path = self.vault_dir / "market_1m.jsonl"
            self._mkt_tail.poll(mkt_path, on_row=self._ingest_market, on_reset=self._reset_market)
            if mkt_path.is_file():
                self._market_file_present = True
            av_map = {a: av for av in (sum_all or {}).get("arm_vaults") or () if isinstance(av, dict) and (a := norm_arm_any(av.get("arm")))}
            for arm, c in self._arms.items():
                c.poll(self.vault_dir)
                if arm not in av_map and (arm_s := _read_json_cached(self._jcache, f"sum:{arm}", self.vault_dir / c.vdir / "summary.json")):
                    av_map[arm] = arm_s
            return mode, latest, sum_all, av_map
        sum_leg = _read_json_cached(self._jcache, "leg_sum", self.summary_path)
        self._leg_ev_tail.poll(self.events_path, on_row=self._ingest_leg_event, on_reset=self._reset_leg_events)
        self._leg_tr_tail.poll(self.trades_path, on_row=self._ingest_leg_trade, on_reset=self._reset_leg_trades)
        return mode, self._leg_pulse, sum_leg, {}

    def _get_health(self, force: bool = False) -> dict[str, Any]:
        now = time.monotonic()
        if force or not self._health_cache or (now - self._health_ts) >= HEALTH_TTL_SECS:
            self._health_cache = _collect_server_health(self.vault_dir or (self.events_path.parent if self.events_path else Path.cwd()))
            self._health_ts = now
        return self._health_cache

    def get_audit_payload(self, force_health: bool = False) -> dict[str, Any]:
        """Return isolated 7x4 portfolios, 24 differentials, open positions, $100->$150 goal, and vault health."""
        with self._lock:
            mode, latest, sum_all, av_map = self._refresh_unlocked()
            if sum_all is not None:
                status, raw_open, s_in = "FINAL_SUMMARY", [], (sum_all.get("summary") or {})
                raw_snaps = s_in.get("portfolios") or sum_all.get("portfolios") or sum_all.get("snapshots") or []
                ev_proc = _i(s_in.get("events_total") or sum_all.get("events_total") or sum_all.get("events_processed"))
                run_id = str(sum_all.get("run_id") or (latest or {}).get("run_id") or "")
                pulse_seq, last_ts_ns = _i((latest or {}).get("pulse_seq")), _i((latest or {}).get("ts_ns"))
                global_drift = _i(sum_all.get("global_max_abs_drift_e8") or s_in.get("global_max_abs_drift_e8"))
                m_cum_val = _i(s_in.get("m_cum_v5") or sum_all.get("m_cum_v5") or s_in.get("m_cum_ref") or M_CUM_V5)
            elif latest is not None:
                status, raw_snaps, raw_open = "PULSE", latest.get("snapshots") or [], latest.get("open_positions") or []
                ev_proc, pulse_seq = _i(latest.get("events_processed")), _i(latest.get("pulse_seq"))
                last_ts_ns, run_id = _i(latest.get("ts_ns")), str(latest.get("run_id") or "")
                global_drift = _i(latest.get("global_max_abs_drift_e8"))
                m_cum_val = M_CUM_V5
            else:
                has_dir = self.vault_dir is not None and (self.vault_dir.is_dir() or any((self.vault_dir / c.vdir).is_dir() for c in self._arms.values()))
                status, raw_snaps, raw_open, ev_proc, pulse_seq, last_ts_ns, run_id, global_drift = (
                    ("WAITING" if has_dir else "OFFLINE"), [], [], 0, 0, 0, "", 0
                )
                m_cum_val = M_CUM_V5

            present_tiers = {t for r in raw_snaps if isinstance(r, dict) and (t := norm_tier_or_empty(r.get("tier")))}
            active_tiers = [t for t, _, _ in V5_TIERS if t in present_tiers] or list(V5_DEFAULT_TIERS)
            self._last_active_tiers = list(active_tiers)
            present_arms = {a for r in raw_snaps if isinstance(r, dict) and (a := norm_arm_any(r.get("arm"))) in self._arms}
            if not present_arms and mode == "vault_v5" and self.vault_dir is not None:
                present_arms = {a for a, c in self._arms.items() if (self.vault_dir / c.vdir).is_dir()}
            active_arms = [a for a, *_ in V5_ARMS if a in present_arms] or [a for a, *_ in V5_ARMS]
            self._last_active_arms = list(active_arms)
            snap_by_key = {(a, t): r for r in raw_snaps if isinstance(r, dict) and (a := norm_arm_any(r.get("arm"))) in self._arms and (t := norm_tier_or_empty(r.get("tier")))}
            slots: dict[tuple[str, str], list[int]] = defaultdict(lambda: [0, 0])
            for p in raw_open:
                if isinstance(p, dict) and (a := norm_arm_any(p.get("arm"))) in self._arms and (t := norm_tier_or_empty(p.get("tier"))):
                    slots[(a, t)][0 if p.get("side") == "Long" else 1] += 1
            sum_tr = {(arm, t): tt for arm, av in av_map.items() for tt in av.get("treasury_tiers") or () if isinstance(tt, dict) and (t := norm_tier_or_empty(tt.get("tier")))}
            reg_tr = {
                (arm, t): rt
                for arm, c in self._arms.items()
                if (reg := c.latest_regime) and (latest is None or _i(reg.get("pulse_seq")) >= pulse_seq)
                for rt in reg.get("tiers") or ()
                if isinstance(rt, dict) and (t := norm_tier_or_empty(rt.get("tier")))
            }
            portfolios = [
                _build_portfolio_row(
                    arm, tier, snap_by_key.get((arm, tier)), sum_tr.get((arm, tier)),
                    reg_tr.get((arm, tier)), self._arms[arm].latest_trade_by_tier.get(tier),
                    self._arms[arm], (slots[(arm, tier)][0], slots[(arm, tier)][1]), last_ts_ns,
                )
                for arm in active_arms for tier in active_tiers
            ]
            by_key = {(p["arm"], p["tier"]): p for p in portfolios}
            open_pos = sorted(
                [
                    _build_open_position(p, a, t, by_key[(a, t)], self._arms[a])
                    for p in raw_open
                    if isinstance(p, dict) and (a := norm_arm_any(p.get("arm"))) in self._arms
                    and (t := norm_tier_or_empty(p.get("tier"))) and (a, t) in by_key
                ],
                key=lambda x: x["upnl_usd"],
            )
            diffs = [
                {
                    "pair": lbl, "arm_a": a, "arm_b": b, "tier": tier, "tier_label": format_tier_label(tier),
                    "d_mtm_usd": round(pa["e_total_mtm_usd"] - pb["e_total_mtm_usd"], 4),
                    "d_op_wallet_usd": round(pa["op_wallet_usd"] - pb["op_wallet_usd"], 4),
                    "d_vault_locked_usd": round(pa["vault_locked_usd"] - pb["vault_locked_usd"], 4),
                    "d_net_usd": round(pa["net_usd"] - pb["net_usd"], 4),
                    "d_fees_usd": round(pa["fees_usd"] - pb["fees_usd"], 4),
                    "d_mae95_bps": round(pa["mae_p95_bps"] - pb["mae_p95_bps"], 2),
                    "d_mo15s_bps": round(pa["markout_15s_bps"] - pb["markout_15s_bps"], 2),
                    "d_liq": pa["liquidations_count"] - pb["liquidations_count"],
                }
                for tier in active_tiers
                for lbl, a, b in CAUSAL_DIFF_PAIRS
                if (pa := by_key.get((a, tier))) and (pb := by_key.get((b, tier)))
            ]
            goal = compute_goal_100_to_150(
                self.vault_dir if mode == "vault_v5" else None,
                {k: v for k, v in by_key.items() if v["has_data"]},
                tier100_cache={a: list(c.tier100_series) for a, c in self._arms.items()},
                active_arms=active_arms,
            )

            best_fc = max(self._arms.values(), key=lambda c: (c.feeder_last_ts_ns, c.event_counts.get(("", "feeder_status"), 0)))
            feeder_health = {
                "last_ts_ns": best_fc.feeder_last_ts_ns,
                "last_utc": fmt_utc(best_fc.feeder_last_ts_ns),
                "last_status": best_fc.feeder_last_status,
                "last_detail": best_fc.feeder_last_detail,
                "engine_rss_kib": best_fc.feeder_last_engine_rss_kib,
                "feeder_rss_kib": best_fc.feeder_last_feeder_rss_kib,
                "reconnects_count": max((c.feeder_reconnects for c in self._arms.values()), default=0),
                "events_count": max((c.event_counts.get(("", "feeder_status"), 0) for c in self._arms.values()), default=0),
                "recent": [e.to_dict() for e in list(best_fc.feeder_events)[-10:]],
            }

            pc_tot = sum(c.post_close_total for c in self._arms.values())
            pc_comp = sum(c.post_close_completed for c in self._arms.values())
            pc_up = sum(c.post_close_hit_p8_up for c in self._arms.values())
            pc_dn = sum(c.post_close_hit_p8_down for c in self._arms.values())
            pc_mfe = sum(c.post_close_sum_mfe for c in self._arms.values())
            pc_mae = sum(c.post_close_sum_mae for c in self._arms.values())
            post_close_summary = {
                "total": pc_tot,
                "completed": pc_comp,
                "hit_p8_up": pc_up,
                "hit_p8_down": pc_dn,
                "hit_p8_up_pct": round(100.0 * pc_up / pc_tot, 2) if pc_tot > 0 else 0.0,
                "avg_post_mfe_bps": round(pc_mfe / pc_tot, 3) if pc_tot > 0 else 0.0,
                "avg_post_mae_bps": round(pc_mae / pc_tot, 3) if pc_tot > 0 else 0.0,
            }

            if self._market_file_present and self._market_mid_slots > 0:
                mid_pres = self._market_mid_present
                mid_slots = self._market_mid_slots
                mid_src = "market_1m.jsonl"
                sym_hist = sum(1 for q in self._market_bars_by_sym.values() if q)
            else:
                mid_pres = sum(self._arms[a].mid_e8_present_total for a in active_arms)
                mid_slots = sum(self._arms[a].mid_e8_slots_total for a in active_arms)
                mid_src = "regime_1m.jsonl"
                sym_hist = len({s for a in active_arms for s, q in self._arms[a].mid_history_by_sym.items() if q})
            mkt_file = (self.vault_dir / "market_1m.jsonl") if self.vault_dir is not None else None
            mkt_mb = round(mkt_file.stat().st_size / MIB, 2) if (mkt_file is not None and mkt_file.is_file()) else 0.0
            mid_e8_coverage = {
                "source": mid_src,
                "present": mid_pres,
                "total": mid_slots,
                "coverage_pct": round(100.0 * mid_pres / mid_slots, 2) if mid_slots > 0 else 0.0,
                "l5_present": self._market_l5_present,
                "l5_total": self._market_l5_slots,
                "l5_coverage_pct": round(100.0 * self._market_l5_present / self._market_l5_slots, 2) if self._market_l5_slots > 0 else 0.0,
                "symbols_with_history": sym_hist,
                "market_1m_pulses": self._market_pulses,
                "market_1m_mb": mkt_mb,
            }

            run_ts = int(run_id[7:]) if run_id.startswith("v5_run_") and run_id[7:].isdigit() else 0
            first_cands = (
                [c.first_ts_ns for c in self._arms.values() if c.first_ts_ns > 0]
                + ([self._market_first_ts_ns] if self._market_first_ts_ns > 0 else [])
                + ([self._leg_first_ts_ns] if self._leg_first_ts_ns > 0 else [])
                + ([run_ts] if run_ts > 0 else [])
            )
            first_ts = min(first_cands) if first_cands else last_ts_ns
            last_ts_ns = last_ts_ns or max([_i((c.latest_regime or {}).get("ts_ns")) for c in self._arms.values()] + [self._market_last_ts_ns, 0])
            elapsed_h = max(0.0, (last_ts_ns - first_ts) / 3.6e12) if (first_ts > 0 and last_ts_ns >= first_ts) else 0.0

            vaults_health = [
                {
                    "arm": arm, "vault_dir": vdir, "short": short, "label": label,
                    "treasury_enabled": tr_on, "cycle_variant": cyc_var,
                    "is_fortress": is_fortress_arm(arm), "arm_badge": arm_badge_label(arm),
                    "universe_name": univ, "universe_size": len(universe_for_arm(arm)),
                    "dir_exists": bool(vp and vp.is_dir()),
                    "files_mb": {
                        fn.replace(".", "_"): round((vp / fn).stat().st_size / MIB, 2) if (vp and (vp / fn).is_file()) else 0.0
                        for fn in ("trades.jsonl", "events.jsonl", "regime_1m.jsonl", "open_snap_15m.jsonl", "summary.json")
                    },
                    "trades_count": c.trades_total,
                    "events_count": c.events_total,
                    "regime_pulses": c.regime_pulses,
                    "latest_btc_u_bps": _f(reg.get("btc_u_bps")) if reg.get("btc_u_bps") is not None else self._market_last_btc_u_bps,
                    "latest_pulse_seq": _i(reg.get("pulse_seq")),
                    "latest_ts_ns": _i(reg.get("ts_ns")),
                    "symbols_count": _i(reg.get("symbols_count")),
                    "max_abs_drift_e8": max((abs(by_key[(arm, t)]["max_abs_drift_e8"]) for t in active_tiers if (arm, t) in by_key), default=0),
                    "post_close_count": c.post_close_total,
                    "queue_abort_count": sum(cnt for (_, et), cnt in c.event_counts.items() if et == "queue_abort"),
                    "slot_veto_count": sum(cnt for (_, et), cnt in c.event_counts.items() if et == "slot_veto_signal"),
                    "storm_shield_vetoes": sum(by_key[(arm, t)]["storm_shield_vetoes"] for t in active_tiers if (arm, t) in by_key),
                    "dir_drift_vetoes": sum(by_key[(arm, t)]["dir_drift_vetoes"] for t in active_tiers if (arm, t) in by_key),
                    "fast_dd_500bp_count": c.fast_dd_500bp_count,
                    "mid_e8_present": c.mid_e8_present_total,
                    "mid_e8_total": c.mid_e8_slots_total,
                    "feeder_status_count": c.event_counts.get(("", "feeder_status"), 0),
                    "feeder_reconnects": c.feeder_reconnects,
                }
                for arm in active_arms
                for vdir, short, label, tr_on, univ, cyc_var in (ARM_META[arm],)
                for c in (self._arms[arm],)
                for vp in ((self.vault_dir / vdir) if self.vault_dir is not None else None,)
                for reg in (c.latest_regime or {},)
            ]

        return {
            "mode": mode, "status": status, "classification": CLASSIFICATION,
            "m_cum": m_cum_val, "m_cum_v5": m_cum_val, "m_cum_ref": m_cum_val,
            "t_crit": T_CRIT_V5, "t_crit_ref": T_CRIT_V5,
            "banner": f"VORTEX-5-EXPERIMENTAL | Sprint #01 (120h / Guillotina 72h) | M_cum_v5={m_cum_val}",
            "active_arms": active_arms, "active_tiers": active_tiers, "run_id": run_id or "-",
            "utc_now": datetime.now(timezone.utc).strftime("%Y-%m-%d %H:%M:%S UTC"),
            "pulses": pulse_seq or max([c.regime_pulses for c in self._arms.values()] + [self._market_pulses, self._leg_pulses]),
            "pulse_seq": pulse_seq, "elapsed_h": round(elapsed_h, 2), "target_h": TARGET_HOURS,
            "progress_pct": round(min(100.0, (elapsed_h / TARGET_HOURS) * 100.0), 1),
            "events_processed": ev_proc,
            "global_max_abs_drift_e8": max([global_drift] + [abs(p["max_abs_drift_e8"]) for p in portfolios]),
            "portfolios": portfolios, "differentials": diffs, "open_positions": open_pos,
            "goal_100_to_150": goal, "feeder_health": feeder_health,
            "post_close_summary": post_close_summary, "mid_e8_coverage": mid_e8_coverage,
            "vaults_health": vaults_health, "health": self._get_health(force=force_health),
        }

    def snapshot(self, force_health: bool = False) -> dict[str, Any]:
        """Alias for get_audit_payload."""
        return self.get_audit_payload(force_health=force_health)

    def get_arm_trades(self, arm: str, tier: str, limit: int = 100, offset: int = 0, symbol: str = "", reason: str = "") -> dict[str, Any]:
        """Query closed trades strictly isolated to one (arm, tier) with markout correlation."""
        canon_arm, canon_tier = resolve_arm_strict(arm), resolve_tier_strict(tier)
        if (symbol.strip() and is_forbidden_all(symbol)) or (reason.strip() and is_forbidden_all(reason)):
            raise ValueError("forbidden aggregate filter in arm trades query")
        sym_f, rsn_f = symbol.strip().upper(), reason.strip()
        with self._lock:
            self._refresh_unlocked()
            c = self._arms[canon_arm]
            tier_tr = [t for t in c.trades if t.tier == canon_tier]
            markouts = dict(c.markouts_by_tid)
        matched = sorted(
            [t for t in tier_tr if (not sym_f or t.symbol == sym_f) and (not rsn_f or t.exit_reason == rsn_f)],
            key=lambda t: (t.ts_ns, t.trade_id),
            reverse=True,
        )
        by_rsn = defaultdict(lambda: [0, 0.0, 0.0, 0.0, 0.0, 0.0])
        by_sym = defaultdict(lambda: [0, 0, 0.0, 0.0, 0.0])
        tot_w = 0
        tg = tf = tfn = tn = 0.0
        for t in matched:
            w = 1 if t.net_e8 > 0 else 0
            tot_w += w
            tg += t.gross_usd
            tf += t.fees_usd
            tfn += t.funding_usd
            tn += t.net_usd
            rk = by_rsn[t.exit_reason or "-"]
            rk[0] += 1; rk[1] += t.gross_usd; rk[2] += t.fees_usd; rk[3] += t.net_usd; rk[4] += t.net_bps; rk[5] += t.hold_secs
            sk = by_sym[t.symbol or "-"]
            sk[0] += 1; sk[1] += w; sk[2] += t.gross_usd; sk[3] += t.fees_usd; sk[4] += t.net_usd
        off, lim, total = max(0, _i(offset)), min(max(1, _i(limit, 100)), 1000), len(matched)
        return {
            "arm": canon_arm, "tier": canon_tier, "total_matched": total, "limit": lim, "offset": off,
            "available_symbols": sorted(set(universe_for_arm(canon_arm)) | {t.symbol for t in tier_tr if t.symbol}),
            "available_reasons": sorted({t.exit_reason for t in tier_tr if t.exit_reason}),
            "totals": {
                "n": total, "wins": tot_w, "losses": total - tot_w,
                "wr_pct": round(100.0 * tot_w / total, 1) if total else 0.0,
                "gross_usd": round(tg, 4), "fees_usd": round(tf, 4),
                "funding_usd": round(tfn, 4), "net_usd": round(tn, 4),
            },
            "by_reason": [
                {"exit_reason": r, "n": v[0], "gross_usd": round(v[1], 4), "fees_usd": round(v[2], 4), "net_usd": round(v[3], 4), "avg_bps": round(v[4] / v[0], 2), "avg_hold_secs": round(v[5] / v[0], 1)}
                for r, v in sorted(by_rsn.items(), key=lambda kv: kv[1][3])
            ],
            "by_symbol": [
                {"symbol": s, "n": v[0], "wins": v[1], "losses": v[0] - v[1], "wr_pct": round(100.0 * v[1] / v[0], 1), "gross_usd": round(v[2], 4), "fees_usd": round(v[3], 4), "net_usd": round(v[4], 4)}
                for s, v in sorted(by_sym.items(), key=lambda kv: kv[1][4])
            ],
            "items": [t.to_dict(markouts.get(t.trade_id)) for t in matched[off: off + lim]],
        }

    def get_arm_events(self, arm: str, tier: str, limit: int = 100, event_type: str = "") -> dict[str, Any]:
        """Query Cycle-Flush, Feeder, and Pruning events isolated to one (arm, tier)."""
        canon_arm, canon_tier = resolve_arm_strict(arm), resolve_tier_strict(tier)
        if event_type.strip() and is_forbidden_all(event_type):
            raise ValueError(f"forbidden event_type filter: {event_type!r}")
        et_f = event_type.strip()
        lim = min(max(1, _i(limit, 100)), 1000)
        with self._lock:
            self._refresh_unlocked()
            c = self._arms[canon_arm]
            counts = {et: cnt for (t, et), cnt in c.event_counts.items() if t == canon_tier or (et == "feeder_status" and not t)}
            if et_f in ("queue_abort", "post_close_update", "markout_update", "slot_veto_signal", "flight_blackbox_60s", "shield_veto_signal"):
                return {
                    "arm": canon_arm, "tier": canon_tier, "total_matched": counts.get(et_f, 0),
                    "counts_by_type": counts, "available_types": sorted(counts), "items": [],
                }
            if et_f == "feeder_status":
                matched = sorted(c.feeder_events, key=lambda e: e.ts_ns, reverse=True)
                total_matched = counts.get("feeder_status", len(matched))
            else:
                matched = sorted(
                    (e for e in c.events if e.tier == canon_tier and e.event_type != "feeder_status" and (not et_f or e.event_type == et_f)),
                    key=lambda e: e.ts_ns,
                    reverse=True,
                )
                total_matched = len(matched)
            items = [e.to_dict() for e in matched[:lim]]
        return {
            "arm": canon_arm, "tier": canon_tier, "total_matched": total_matched,
            "counts_by_type": counts, "available_types": sorted(counts), "items": items,
        }

    def get_arm_fifo_curve(self, arm: str) -> dict[str, Any]:
        """Return active-tier FIFO fill-ratio curve for a single arm using incremental accumulators."""
        canon_arm = resolve_arm_strict(arm)
        with self._lock:
            mode, latest, sum_all, av_map = self._refresh_unlocked()
            c = self._arms[canon_arm]
            av = av_map.get(canon_arm) if mode == "vault_v5" else None
            snap_src = (sum_all.get("summary") or {}).get("portfolios") or sum_all.get("portfolios") or [] if sum_all else ((latest or {}).get("snapshots") or [])
            snap_tiers = {t for r in snap_src if isinstance(r, dict) and (t := norm_tier_or_empty(r.get("tier")))}
            fallback_tiers = list(self._last_active_tiers)
            fifo_snap = {
                t: (acc.trades, acc.sum_fill, acc.stubs, acc.fulls, acc.tp_n, acc.sum_tp_bps, acc.net_usd, list(acc.sample))
                for t, acc in c.fifo_by_tier.items()
            }
        curve = {norm_tier_or_empty(r.get("tier")): r for r in (av or {}).get("fill_ratio_curve") or () if isinstance(r, dict)}
        tier_set = (snap_tiers or set(fallback_tiers)) | set(curve) | set(fifo_snap)
        rows = []
        for tier, lbl, usd in [x for x in V5_TIERS if x[0] in tier_set]:
            b = curve.get(tier)
            acc_t = fifo_snap.get(tier)
            n = _i(b["trades"]) if b else (acc_t[0] if acc_t else 0)
            frs = acc_t[7] if acc_t else []
            stubs = _i(b["stub_fills_lt_15pct"]) if b else (acc_t[2] if acc_t else 0)
            fulls = _i(b["full_fills_ge_99pct"]) if b else (acc_t[3] if acc_t else 0)
            mean_fr = _f(b["mean_fill_ratio"]) if b else ((acc_t[1] / acc_t[0]) if (acc_t and acc_t[0] > 0) else 0.0)
            tp_avg = round(acc_t[5] / acc_t[4], 2) if (acc_t and acc_t[4] > 0) else 0.0
            net_u = round(acc_t[6], 4) if acc_t else 0.0
            rows.append({
                "tier": tier, "tier_label": lbl, "w0_usd": usd, "trades_closed": n,
                "mean_fill_ratio": round(mean_fr, 4),
                "p10_fill_ratio": round(_f(b["p10_fill_ratio"]) if b else _quantile(frs, 0.10), 4),
                "p50_fill_ratio": round(_f(b["p50_fill_ratio"]) if b else _quantile(frs, 0.50), 4),
                "p90_fill_ratio": round(_f(b["p90_fill_ratio"]) if b else _quantile(frs, 0.90), 4),
                "stub_fills_lt_15pct": stubs, "full_fills_ge_99pct": fulls,
                "stub_pct_lt15": round((stubs / n) * 100.0, 2) if n > 0 else 0.0,
                "avg_bps_tp": tp_avg, "net_usd": net_u,
            })
        return {"arm": canon_arm, "tiers": rows}

    def get_klines_context(self, arm: str, tier: str, symbol: str) -> dict[str, Any]:
        """Return live position, trade markers, mid_bars (market_1m), mid_points, and price_points."""
        canon_arm, canon_tier = resolve_arm_strict(arm), resolve_tier_strict(tier)
        sym = str(symbol or "").strip().upper()
        if not sym or is_forbidden_all(sym):
            raise ValueError(f"invalid symbol: {symbol!r}")
        payload = self.get_audit_payload()
        open_pos = next((p for p in payload["open_positions"] if p["arm"] == canon_arm and p["tier"] == canon_tier and p["symbol"] == sym), None)
        with self._lock:
            c = self._arms[canon_arm]
            trades = sorted([t for t in c.trades if t.tier == canon_tier and t.symbol == sym], key=lambda t: t.ts_ns)[-200:]
            evs = [e for e in c.events if e.tier == canon_tier and e.symbol == sym]
            mkt_bars = list(self._market_bars_by_sym.get(sym) or ())
            if mkt_bars:
                mid_bars = [(b.ts_ms, b.open_px, b.high_px, b.low_px, b.close_px, float(b.ticks_1m)) for b in mkt_bars]
                mid_pts = [(b.ts_ms, b.close_px) for b in mkt_bars]
            else:
                mid_bars = []
                mid_pts = list(c.mid_history_by_sym.get(sym) or ())
        markers, pts = [], []
        for t in trades:
            t0_ms = (t.first_fill_ts_ns // 1_000_000) if t.first_fill_ts_ns > 0 else (t.ts_ns // 1_000_000)
            t1_ms = t.ts_ns // 1_000_000
            markers.append({
                "trade_id": t.trade_id, "side": t.side, "entry_ts_ms": t0_ms, "exit_ts_ms": t1_ms,
                "entry_px": t.entry_px, "exit_px": t.exit_px, "net_usd": t.net_usd,
                "net_bps": t.net_bps, "exit_reason": t.exit_reason, "fill_ratio": t.fill_ratio,
            })
            if t0_ms > 0 and t.entry_px > 0:
                pts.append((t0_ms, t.entry_px))
            if t1_ms > 0 and t.exit_px > 0:
                pts.append((t1_ms, t.exit_px))
        for ev in evs:
            if ev.ts_ns > 0 and ev.mark_price_e8 and ev.mark_price_e8 > 0:
                pts.append((ev.ts_ns // 1_000_000, ev.mark_price_e8 / E8_F))
        if open_pos is not None and open_pos["mark_px"] > 0:
            pts.append((int(time.time() * 1000), open_pos["mark_px"]))
        pts.sort(key=lambda x: x[0])
        return {
            "arm": canon_arm, "tier": canon_tier, "symbol": sym,
            "in_arm_universe": sym in universe_for_arm(canon_arm),
            "open_position": open_pos, "trade_markers": markers,
            "mid_bars": mid_bars, "mid_points": mid_pts, "price_points": pts,
        }

    def build_audit_text(self) -> str:
        """Build complete V5 Sprint #01 forensic plain-text audit report."""
        d = self.get_audit_payload(force_health=True)
        h = d["health"]
        n_a = len(d.get("active_arms") or ())
        n_t = len(d["active_tiers"])
        fh, pc, mc = d["feeder_health"], d["post_close_summary"], d["mid_e8_coverage"]
        svcs_txt = " | ".join(f"{k}={v.get('state', 'unknown')}({v.get('mem_mib', 0.0)}MiB)" for k, v in (h.get("services") or {}).items())
        lines = [
            f"=== VORTEX-5-EXPERIMENTAL FORENSIC AUDIT ({d['classification']}) ===",
            f"UTC: {d['utc_now']} | MODE: {d['mode']} | STATUS: {d['status']} | RUN: {d['run_id']}",
            f"PROGRESO: {d['elapsed_h']:.2f}h / {d['target_h']:.0f}h ({d['progress_pct']:.1f}%) | PULSES: {d['pulses']} | EVENTS: {d['events_processed']:,} | DRIFT_E8: {d['global_max_abs_drift_e8']} | M_cum_v5={d['m_cum']} | t_crit={d['t_crit']:.4f}",
            f"HOST_RAM: {h['host_ram_avail_mb']:.0f}/{h['host_ram_total_mb']:.0f}MB | DISK_FREE: {h['disk_free_gb']}/{h['disk_total_gb']}GB ({h['disk_used_pct']}% used) | SERVICES: {svcs_txt}",
            f"FEEDER: status={fh['last_status'] or '-'} last_utc={fh['last_utc']} reconnects={fh['reconnects_count']} events={fh['events_count']} rss_kib(eng={fh.get('engine_rss_kib', 0)},feed={fh.get('feeder_rss_kib', 0)}) | POST_CLOSE: {pc['completed']}/{pc['total']} p8_up={pc['hit_p8_up']} ({pc['hit_p8_up_pct']}%) | MID_E8 ({mc.get('source', '-')}): {mc['present']}/{mc['total']} ({mc['coverage_pct']}%) L5_BV01={mc.get('l5_present', 0)}/{mc.get('l5_total', 0)}",
            "",
            "=== [1/4] META $100 -> $150 (Tier100, +50.00%) ===",
        ]
        lines += [
            f"{a['short']:5s} {a['arm']:20s} | E_MTM=${a['current_e_mtm_usd']:7.4f} (Op=${a['op_wallet_usd']:7.4f} uPnL={a['upnl_usd']:+7.4f} VL=${a['vault_locked_usd']:6.4f}) | Peak=${a['peak_e_mtm_usd']:7.4f} | Prog={a['progress_pct']:+6.2f}% | Hit150={a['hit_150']} ({a['first_hit_150_utc'] or '-'}) | ETA={a['eta_hours']}h"
            for a in d["goal_100_to_150"]["arms"]
        ]
        lines += ["", f"=== [2/4] MATRIZ {len(d['portfolios'])} PORTAFOLIOS ({n_a} BRAZOS x {n_t} TIERS) ==="]
        lines += [
            f"{p['short']:5s} {p['tier']:10s} | Op=${p['op_wallet_usd']:9.4f} VL=${p['vault_locked_usd']:8.4f} E_MTM=${p['e_total_mtm_usd']:9.4f} ({p['mtm_pct']:+6.2f}%) | uPnL={p['upnl_usd']:+8.4f} ({p['upnl_pct_cap']:+5.2f}%Cap) | Net={p['net_usd']:+8.4f} | {p['cycle_state']:10s} Cyc={p['cycles_completed']} Gc=${p['cycle_op_gain_usd']:+7.2f} Debt=${p['liq_debt_usd']:6.2f}/Paid=${p['debt_paid_usd']:6.2f} Spared={p['babies_spared']} r={p['ratio_pct']:.2f}%/th={p['theta_pct']:.2f}% VolCap={p['vol_cap_vetoes']} StormShield={p['storm_shield_vetoes']} DirDrift={p['dir_drift_vetoes']} T={p['trades_closed']} {p['wins']}/{p['losses']} L={p['liquidations_count']} D={p['max_abs_drift_e8']}"
            for p in d["portfolios"]
        ]
        lines += ["", "=== [3/4] DIFERENCIALES CAUSALES V5 SPRINT #01 ==="]
        lines += [
            f"{df['tier']:10s} | {df['pair']:34s} | dE_MTM={df['d_mtm_usd']:+9.4f} | dNet={df['d_net_usd']:+9.4f} | dVL={df['d_vault_locked_usd']:+8.4f} | dMAE95={df['d_mae95_bps']:+6.1f} | dLiq={df['d_liq']:+d}"
            for df in d["differentials"]
        ]
        lines += ["", f"=== [4/4] POSICIONES ABIERTAS ({len(d['open_positions'])}) & VAULTS ==="]
        lines += [
            f"{op['arm']:20s} {op['tier']:10s} {op['symbol']:12s} {op['side']:5s} | uPnL={op['upnl_usd']:+8.4f} ({op['upnl_pct_cap']:+5.2f}%Cap / {op['upnl_pct_price']:+5.2f}%Px / {op['upnl_roi_5x_pct']:+6.2f}%ROI5x) | DLiq={op['dist_liq_pct']}% MAE={op['mae_bps']:.1f}bp Fill={op['fill_ratio']*100:.1f}% | {op['prune_state']}"
            for op in d["open_positions"][:30]
        ]
        lines += [
            f"VAULT {vh['short']:5s} ({vh['vault_dir']:20s}): trades={vh['trades_count']} events={vh['events_count']} reg={vh['regime_pulses']} pc={vh['post_close_count']} qa={vh['queue_abort_count']} sv={vh['slot_veto_count']} ss={vh['storm_shield_vetoes']} dd={vh['dir_drift_vetoes']} fdd500={vh['fast_dd_500bp_count']} btc_u={vh['latest_btc_u_bps']:+.2f}bp mb={vh['files_mb']}"
            for vh in d["vaults_health"]
        ]
        return "\n".join(lines) + "\n"
