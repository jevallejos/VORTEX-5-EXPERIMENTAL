#!/usr/bin/env python3
"""Offline unit and CLI tests for scripts/tools/select_v13_universe.py.

Pure Python 3 stdlib (`unittest`). Zero network calls.
"""

from __future__ import annotations

import json
import math
from pathlib import Path
import statistics
import subprocess
import sys
import tempfile
import unittest

sys.dont_write_bytecode = True

TOOLS_DIR = Path(__file__).resolve().parent
REPO_ROOT = TOOLS_DIR.parents[1]
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import select_v13_universe as sel  # noqa: E402


def make_klines(n_bars: int = 168, step_ret: float = 0.01, base_px: float = 10.0) -> list[list[object]]:
    rows: list[list[object]] = []
    px = base_px
    for i in range(n_bars):
        if i > 0:
            sign = 1.0 if (i % 2 == 1) else -0.5
            px = px * math.exp(sign * step_ret)
        rows.append([i * 3_600_000, f"{px:.8f}", f"{px:.8f}", f"{px:.8f}", f"{px:.8f}", "1000"])
    return rows


def make_pair_records(
    symbol: str,
    *,
    base: str | None = None,
    byb_status: str = "Trading",
    byb_contract: str = "LinearPerpetual",
    byb_quote: str = "USDT",
    byb_settle: str = "USDT",
    byb_delivery: str = "0",
    byb_prelisting: bool = False,
    bin_status: str = "TRADING",
    bin_contract: str = "PERPETUAL",
    bin_quote: str = "USDT",
    bin_margin: str = "USDT",
    mark_px: float = 10.0,
    tick_byb: float = 0.001,
    tick_bin: float = 0.001,
    qty_step: float = 0.1,
    min_notional: float = 5.0,
    vol24h_bin: float = 100_000_000.0,
    vol24h_byb: float | None = None,
    spread_bin_bps: float = 1.0,
    spread_byb_bps: float = 1.0,
) -> dict[str, dict]:
    b_coin = base or symbol.replace("USDT", "")
    half_b = 0.5 * (spread_bin_bps / 10_000.0) * mark_px
    half_y = 0.5 * (spread_byb_bps / 10_000.0) * mark_px
    byb_turn = vol24h_byb if vol24h_byb is not None else (vol24h_bin * 0.5)
    return {
        "byb_inst": {
            "symbol": symbol,
            "baseCoin": b_coin,
            "quoteCoin": byb_quote,
            "settleCoin": byb_settle,
            "contractType": byb_contract,
            "status": byb_status,
            "deliveryTime": byb_delivery,
            "isPreListing": byb_prelisting,
            "priceFilter": {"tickSize": f"{tick_byb:.10f}"},
            "lotSizeFilter": {
                "qtyStep": f"{qty_step:.10f}",
                "minOrderQty": f"{qty_step:.10f}",
                "minNotionalValue": f"{min_notional:.4f}",
            },
        },
        "byb_tick": {
            "symbol": symbol,
            "markPrice": f"{mark_px:.10f}",
            "lastPrice": f"{mark_px:.10f}",
            "turnover24h": f"{byb_turn:.2f}",
            "bid1Price": f"{mark_px - half_y:.10f}",
            "ask1Price": f"{mark_px + half_y:.10f}",
        },
        "bin_inst": {
            "symbol": symbol,
            "baseAsset": b_coin,
            "quoteAsset": bin_quote,
            "marginAsset": bin_margin,
            "contractType": bin_contract,
            "status": bin_status,
            "filters": [{"filterType": "PRICE_FILTER", "tickSize": f"{tick_bin:.10f}"}],
        },
        "bin_24h": {"symbol": symbol, "quoteVolume": f"{vol24h_bin:.2f}"},
        "bin_bbo": {
            "symbol": symbol,
            "bidPrice": f"{mark_px - half_b:.10f}",
            "askPrice": f"{mark_px + half_b:.10f}",
        },
    }


class TestSelectV13Universe(unittest.TestCase):
    def test_gate1_exclusions(self) -> None:
        btc = make_pair_records("BTCUSDT", mark_px=50000.0, tick_byb=0.1, tick_bin=0.1, qty_step=0.001)
        ev_btc = sel.evaluate_symbol("BTCUSDT", btc["byb_inst"], btc["byb_tick"], btc["bin_inst"], btc["bin_24h"], btc["bin_bbo"])
        self.assertFalse(ev_btc["gate1_dual_trading"])
        self.assertIn("oracle_symbol_excluded", ev_btc["failed_gates"])

        for kwargs, expected_flag in (
            ({"byb_status": "Settling"}, "bybit_not_trading_linear_usdt_perp"),
            ({"byb_delivery": "1799999999000"}, "bybit_not_trading_linear_usdt_perp"),
            ({"byb_contract": "InversePerpetual"}, "bybit_not_trading_linear_usdt_perp"),
            ({"byb_prelisting": True}, "bybit_not_trading_linear_usdt_perp"),
            ({"bin_status": "BREAK"}, "binance_not_trading_usdt_perp"),
            ({"bin_contract": "CURRENT_QUARTER"}, "binance_not_trading_usdt_perp"),
            ({"bin_margin": "USDC"}, "binance_not_trading_usdt_perp"),
        ):
            rec = make_pair_records("FOOUSDT", **kwargs)
            ev = sel.evaluate_symbol("FOOUSDT", rec["byb_inst"], rec["byb_tick"], rec["bin_inst"], rec["bin_24h"], rec["bin_bbo"])
            self.assertFalse(ev["gate1_dual_trading"])
            self.assertIn(expected_flag, ev["failed_gates"])

        for stable in ("USDCUSDT", "USDEUSDT"):
            rec = make_pair_records(stable, mark_px=1.0, tick_byb=0.0001, tick_bin=0.0001)
            ev = sel.evaluate_symbol(stable, rec["byb_inst"], rec["byb_tick"], rec["bin_inst"], rec["bin_24h"], rec["bin_bbo"])
            self.assertFalse(ev["gate1_dual_trading"])
            self.assertIn("stablecoin_excluded", ev["failed_gates"])

        single = make_pair_records("ONLYBINUSDT")
        ev_s = sel.evaluate_symbol("ONLYBINUSDT", None, None, single["bin_inst"], single["bin_24h"], single["bin_bbo"])
        self.assertFalse(ev_s["gate1_dual_trading"])
        self.assertFalse(ev_s["present_bybit"])

    def test_gate2_volume_threshold(self) -> None:
        low = make_pair_records("LOWVOLUSDT", vol24h_bin=49_999_999.99)
        ev_low = sel.evaluate_symbol("LOWVOLUSDT", low["byb_inst"], low["byb_tick"], low["bin_inst"], low["bin_24h"], low["bin_bbo"])
        self.assertFalse(ev_low["gate2_bin_vol24h"])
        self.assertIn("gate2_vol24h_bin_lt_50m", ev_low["failed_gates"])

        exact = make_pair_records("EXACTVOLUSDT", vol24h_bin=50_000_000.0)
        ev_ex = sel.evaluate_symbol("EXACTVOLUSDT", exact["byb_inst"], exact["byb_tick"], exact["bin_inst"], exact["bin_24h"], exact["bin_bbo"])
        self.assertTrue(ev_ex["gate2_bin_vol24h"])

    def test_gate3_micro64_quant_and_zec_case(self) -> None:
        # ZECUSDT-like case: minNotional=5.0 passes, but qtyStep=0.01 * $800 = $8.00 > $5.50 fails
        zec = make_pair_records("ZECUSDT", mark_px=800.0, qty_step=0.01, min_notional=5.0, tick_byb=0.01, tick_bin=0.01)
        ev_zec = sel.evaluate_symbol("ZECUSDT", zec["byb_inst"], zec["byb_tick"], zec["bin_inst"], zec["bin_24h"], zec["bin_bbo"])
        self.assertFalse(ev_zec["gate3_micro64_quant"])
        self.assertIn("gate3_qty_step_usd_gt_5.50", ev_zec["failed_gates"])
        self.assertNotIn("gate3_min_notional_gt_5.50", ev_zec["failed_gates"])
        self.assertAlmostEqual(ev_zec["qty_step_usd"], 8.0, places=6)

        hi_min = make_pair_records("MINHOTUSDT", min_notional=5.51, qty_step=0.1, mark_px=10.0)
        ev_min = sel.evaluate_symbol("MINHOTUSDT", hi_min["byb_inst"], hi_min["byb_tick"], hi_min["bin_inst"], hi_min["bin_24h"], hi_min["bin_bbo"])
        self.assertFalse(ev_min["gate3_micro64_quant"])
        self.assertIn("gate3_min_notional_gt_5.50", ev_min["failed_gates"])

        boundary = make_pair_records("OKSTEPUSDT", mark_px=55.0, qty_step=0.1, min_notional=5.50, tick_byb=0.0055, tick_bin=0.0055)
        ev_ok = sel.evaluate_symbol("OKSTEPUSDT", boundary["byb_inst"], boundary["byb_tick"], boundary["bin_inst"], boundary["bin_24h"], boundary["bin_bbo"])
        self.assertTrue(ev_ok["gate3_micro64_quant"])

    def test_gate4_1tick_consistent_alignment(self) -> None:
        # Wide multi-tick book when tick_bps_bin = 1.0 -> cap = 2.0 -> 2.5 bps rejected
        wide_small_tick = make_pair_records("WIDESMALLUSDT", mark_px=10.0, tick_byb=0.001, tick_bin=0.001, spread_bin_bps=2.5, spread_byb_bps=1.0)
        ev1 = sel.evaluate_symbol("WIDESMALLUSDT", wide_small_tick["byb_inst"], wide_small_tick["byb_tick"], wide_small_tick["bin_inst"], wide_small_tick["bin_24h"], wide_small_tick["bin_bbo"])
        self.assertAlmostEqual(ev1["gate4_eff_max_spread_bin_bps"], 2.0, places=4)
        self.assertFalse(ev1["gate4_spread_bbo"])
        self.assertIn("gate4_spread_bin_gt_eff_cap", ev1["failed_gates"])

        # Tight 1-tick book with tick_bps_bin = 2.54 -> cap = min(4.0, 1.05 * 2.54) = 2.667 -> 2.54 accepted
        one_tick = make_pair_records("UNILIKEUSDT", mark_px=10.0, tick_byb=0.00254, tick_bin=0.00254, spread_bin_bps=2.54, spread_byb_bps=2.54)
        ev2 = sel.evaluate_symbol("UNILIKEUSDT", one_tick["byb_inst"], one_tick["byb_tick"], one_tick["bin_inst"], one_tick["bin_24h"], one_tick["bin_bbo"])
        self.assertAlmostEqual(ev2["gate4_eff_max_spread_bin_bps"], 2.667, places=3)
        self.assertTrue(ev2["gate4_spread_bbo"])

        # 2-tick wide book at tick_bps_bin = 1.5 -> cap = 2.0 -> 3.0 rejected
        two_tick = make_pair_records("TWOTICKUSDT", mark_px=10.0, tick_byb=0.0015, tick_bin=0.0015, spread_bin_bps=3.0, spread_byb_bps=1.5)
        ev3 = sel.evaluate_symbol("TWOTICKUSDT", two_tick["byb_inst"], two_tick["byb_tick"], two_tick["bin_inst"], two_tick["bin_24h"], two_tick["bin_bbo"])
        self.assertFalse(ev3["gate4_spread_bbo"])
        self.assertIn("gate4_spread_bin_gt_eff_cap", ev3["failed_gates"])

        # Hard cap at 4.0 bps even if tick_bps_bin > 4.0
        over_cap = make_pair_records("OVERCAPUSDT", mark_px=10.0, tick_byb=0.003, tick_bin=0.0042, spread_bin_bps=4.2, spread_byb_bps=3.0)
        ev4 = sel.evaluate_symbol("OVERCAPUSDT", over_cap["byb_inst"], over_cap["byb_tick"], over_cap["bin_inst"], over_cap["bin_24h"], over_cap["bin_bbo"])
        self.assertAlmostEqual(ev4["gate4_eff_max_spread_bin_bps"], 4.0, places=6)
        self.assertFalse(ev4["gate4_spread_bbo"])

        # Bybit spread > 4.0 bps rejected
        byb_wide = make_pair_records("BYBWIDEUSDT", mark_px=10.0, tick_byb=0.001, tick_bin=0.001, spread_bin_bps=1.0, spread_byb_bps=4.01)
        ev5 = sel.evaluate_symbol("BYBWIDEUSDT", byb_wide["byb_inst"], byb_wide["byb_tick"], byb_wide["bin_inst"], byb_wide["bin_24h"], byb_wide["bin_bbo"])
        self.assertFalse(ev5["gate4_spread_bbo"])
        self.assertIn("gate4_spread_byb_gt_4.0bps", ev5["failed_gates"])

    def test_gate5_tick_maker_bounds(self) -> None:
        for tick, expected_ok in ((0.00049, False), (0.0005, True), (0.004, True), (0.00401, False)):
            rec = make_pair_records("TICKUSDT", mark_px=10.0, tick_byb=tick, tick_bin=0.001, spread_bin_bps=1.0, spread_byb_bps=1.0)
            ev = sel.evaluate_symbol("TICKUSDT", rec["byb_inst"], rec["byb_tick"], rec["bin_inst"], rec["bin_24h"], rec["bin_bbo"])
            self.assertEqual(ev["gate5_tick_maker_bps"], expected_ok, msg=f"tick={tick}")

    def test_realized_vol_math_and_deterministic_cli_modes(self) -> None:
        kl = make_klines(168, step_ret=0.02)
        vol = sel.compute_realized_vol_7d(kl)
        self.assertIsNotNone(vol)
        assert vol is not None
        closes = [float(r[4]) for r in kl]
        expected_rets = [math.log(closes[i] / closes[i - 1]) for i in range(1, 168)]
        expected_s = statistics.stdev(expected_rets)
        self.assertAlmostEqual(vol["sigma_7d_1h"], expected_s, places=12)
        self.assertAlmostEqual(vol["sigma_7d_1h_bps"], expected_s * 10_000.0, places=5)
        self.assertAlmostEqual(vol["sigma_ann"], expected_s * math.sqrt(8760.0), places=5)
        self.assertIsNone(sel.compute_realized_vol_7d(kl[:167]))

        # Build offline fixture with 14 eligible (3 in STANDARD_12, 11 exclusive) + ZECUSDT + BTCUSDT + incomplete klines
        specs = [
            ("SOLUSDT", 0.030, 500e6, True),
            ("DOGEUSDT", 0.028, 300e6, True),
            ("AVAXUSDT", 0.020, 200e6, True),
            ("ZETAUSDT", 0.045, 250e6, False),
            ("STRKUSDT", 0.040, 220e6, False),
            ("AAAUSDT", 0.025, 180e6, False),
            ("BBBUSDT", 0.025, 320e6, False),  # ties AAAUSDT & CCCUSDT on sigma -> higher vol wins
            ("CCCUSDT", 0.025, 320e6, False),  # ties BBBUSDT on sigma & vol -> BBBUSDT wins alphabetically
            ("DDDUSDT", 0.022, 150e6, False),
            ("EEEUSDT", 0.019, 140e6, False),
            ("FFFUSDT", 0.018, 130e6, False),
            ("GGGUSDT", 0.017, 120e6, False),
            ("HHHUSDT", 0.016, 110e6, False),
            ("IIIUSDT", 0.015, 100e6, False),
        ]
        byb_inst, byb_tick, bin_syms, bin_24h, bin_bbo, klines = [], [], [], [], [], {}
        for sym, step_r, vol24, _ in specs:
            rec = make_pair_records(sym, vol24h_bin=vol24, mark_px=10.0, tick_byb=0.002, tick_bin=0.002, spread_bin_bps=2.0, spread_byb_bps=2.0)
            byb_inst.append(rec["byb_inst"])
            byb_tick.append(rec["byb_tick"])
            bin_syms.append(rec["bin_inst"])
            bin_24h.append(rec["bin_24h"])
            bin_bbo.append(rec["bin_bbo"])
            klines[sym] = make_klines(168, step_ret=step_r)

        # Incomplete kline pair must be dropped after structural check
        inc = make_pair_records("SHORTKLUSDT", vol24h_bin=900e6)
        byb_inst.append(inc["byb_inst"])
        byb_tick.append(inc["byb_tick"])
        bin_syms.append(inc["bin_inst"])
        bin_24h.append(inc["bin_24h"])
        bin_bbo.append(inc["bin_bbo"])
        klines["SHORTKLUSDT"] = make_klines(100, step_ret=0.09)

        # ZECUSDT & BTCUSDT rejected
        zec = make_pair_records("ZECUSDT", mark_px=800.0, qty_step=0.01, tick_byb=0.01, tick_bin=0.01, spread_bin_bps=0.125, spread_byb_bps=0.125, vol24h_bin=1.3e9)
        btc = make_pair_records("BTCUSDT", mark_px=50000.0, qty_step=0.001, tick_byb=0.1, tick_bin=0.1, spread_bin_bps=0.02, spread_byb_bps=0.02, vol24h_bin=20e9)
        for rec in (zec, btc):
            byb_inst.append(rec["byb_inst"])
            byb_tick.append(rec["byb_tick"])
            bin_syms.append(rec["bin_inst"])
            bin_24h.append(rec["bin_24h"])
            bin_bbo.append(rec["bin_bbo"])

        fixture = {
            "bybit_instruments": byb_inst,
            "bybit_tickers": byb_tick,
            "binance_exchange_info": {"symbols": bin_syms},
            "binance_ticker_24hr": bin_24h,
            "binance_book_ticker": bin_bbo,
            "binance_klines": klines,
        }

        with tempfile.TemporaryDirectory(prefix="va4_sel_") as tmp:
            tdir = Path(tmp)
            fix_p = tdir / "fixture.json"
            out_hi = tdir / "hivol.json"
            out_ex = tdir / "extra6.json"
            fix_p.write_text(json.dumps(fixture), encoding="utf-8")

            r_hi = subprocess.run(
                [sys.executable, "-B", str(TOOLS_DIR / "select_v13_universe.py"), "--mode", "hivol", "--offline-fixture", str(fix_p), "--out-json", str(out_hi)],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r_hi.returncode, 0, msg=r_hi.stderr)
            d_hi = json.loads(out_hi.read_text(encoding="utf-8"))
            self.assertEqual(len(d_hi["selected_symbols"]), 12)
            self.assertNotIn("BTCUSDT", d_hi["selected_symbols"])
            self.assertNotIn("ZECUSDT", d_hi["selected_symbols"])
            self.assertNotIn("SHORTKLUSDT", d_hi["selected_symbols"])
            # Deterministic order & tie-breakers: BBBUSDT before CCCUSDT before AAAUSDT
            self.assertEqual(
                d_hi["selected_symbols"][:7],
                ["ZETAUSDT", "STRKUSDT", "SOLUSDT", "DOGEUSDT", "BBBUSDT", "CCCUSDT", "AAAUSDT"],
            )
            self.assertEqual(d_hi["standard_12_overlap"]["count"], 3)
            self.assertFalse(d_hi["notable_rejected_audit"]["ZECUSDT"]["passed_all_gates"])
            self.assertIn("gate3_qty_step_usd_gt_5.50", d_hi["notable_rejected_audit"]["ZECUSDT"]["failed_gates"])

            r_ex = subprocess.run(
                [sys.executable, "-B", str(TOOLS_DIR / "select_v13_universe.py"), "--mode", "extra6", "--offline-fixture", str(fix_p), "--out-json", str(out_ex)],
                cwd=str(REPO_ROOT),
                capture_output=True,
                text=True,
                check=False,
            )
            self.assertEqual(r_ex.returncode, 0, msg=r_ex.stderr)
            d_ex = json.loads(out_ex.read_text(encoding="utf-8"))
            self.assertEqual(len(d_ex["selected_symbols"]), 6)
            self.assertEqual(d_ex["sort_by"], "bybit_volume")
            self.assertEqual(d_ex["standard_12_overlap"]["count"], 0)
            self.assertEqual(
                d_ex["selected_symbols"],
                ["BBBUSDT", "CCCUSDT", "ZETAUSDT", "STRKUSDT", "AAAUSDT", "DDDUSDT"],
            )

    def test_extra6_mode_bybit_volume_sorting_and_union_metadata(self) -> None:
        # Exclude STANDARD_12 & BTCUSDT; sort strictly by vol24h_byb desc -> vol24h_bin desc -> symbol asc.
        specs = [
            ("SOLUSDT", 0.050, 9_000e6, 9_000e6),   # in STANDARD_12 -> must be excluded
            ("DOGEUSDT", 0.045, 5_000e6, 5_000e6),  # in STANDARD_12 -> must be excluded
            ("EDENUSDT", 0.015, 300e6, 200e6),      # #1 by vol_byb even with lower sigma/bin than ZETA
            ("ZETAUSDT", 0.060, 800e6, 150e6),      # #2 by vol_byb
            ("TIEBUSDT", 0.012, 400e6, 120e6),      # ties on vol_byb=120M -> higher vol_bin=400M beats TIEA/TIEC
            ("TIEAUDT", 0.025, 250e6, 120e6),       # ties TIEAUDT vs TIECUSDT on vol_byb=120M & vol_bin=250M -> 'A' < 'C'
            ("TIECUSDT", 0.030, 250e6, 120e6),      # #5
            ("ENAUSDT", 0.018, 500e6, 90e6),        # #6
            ("STRKUSDT", 0.055, 600e6, 80e6),       # #7 alternate (higher sigma & bin, lower vol_byb)
        ]
        byb_inst, byb_tick, bin_syms, bin_24h, bin_bbo, klines = [], [], [], [], [], {}
        for sym, step_r, v_bin, v_byb in specs:
            rec = make_pair_records(
                sym,
                vol24h_bin=v_bin,
                vol24h_byb=v_byb,
                mark_px=10.0,
                tick_byb=0.002,
                tick_bin=0.002,
                spread_bin_bps=2.0,
                spread_byb_bps=2.0,
            )
            byb_inst.append(rec["byb_inst"])
            byb_tick.append(rec["byb_tick"])
            bin_syms.append(rec["bin_inst"])
            bin_24h.append(rec["bin_24h"])
            bin_bbo.append(rec["bin_bbo"])
            klines[sym] = make_klines(168, step_ret=step_r)

        btc = make_pair_records(
            "BTCUSDT",
            mark_px=50000.0,
            qty_step=0.001,
            tick_byb=0.1,
            tick_bin=0.1,
            spread_bin_bps=0.02,
            spread_byb_bps=0.02,
            vol24h_bin=20e9,
            vol24h_byb=15e9,
        )
        byb_inst.append(btc["byb_inst"])
        byb_tick.append(btc["byb_tick"])
        bin_syms.append(btc["bin_inst"])
        bin_24h.append(btc["bin_24h"])
        bin_bbo.append(btc["bin_bbo"])

        snapshots = {
            "bybit_instruments": byb_inst,
            "bybit_tickers": byb_tick,
            "binance_exchange_info": {"symbols": bin_syms},
            "binance_ticker_24hr": bin_24h,
            "binance_book_ticker": bin_bbo,
        }
        rep = sel.run_selection(snapshots, mode="extra6", klines_map=klines)
        self.assertEqual(rep["sort_by"], "bybit_volume")
        self.assertEqual(
            rep["selected_symbols"],
            ["EDENUSDT", "ZETAUSDT", "TIEBUSDT", "TIEAUDT", "TIECUSDT", "ENAUSDT"],
        )
        self.assertEqual(rep["standard_12_overlap"]["count"], 0)
        self.assertNotIn("BTCUSDT", rep["selected_symbols"])
        self.assertEqual(rep["hivol_12_overlap"]["count"], 3)
        self.assertEqual(rep["hivol_12_overlap"]["symbols"], ["EDENUSDT", "ZETAUSDT", "ENAUSDT"])
        self.assertEqual(rep["hivol_12_overlap"]["extra6_exclusive"], ["TIEBUSDT", "TIEAUDT", "TIECUSDT"])
        union = rep["union_all_universes"]
        self.assertNotIn("BTCUSDT", union["tradeable_symbols"])
        self.assertEqual(union["oracle_symbol"], "BTCUSDT")
        self.assertEqual(union["total_count"], 1 + union["tradeable_count"])
        self.assertLessEqual(union["total_count"], 30)


if __name__ == "__main__":
    unittest.main(verbosity=2)
