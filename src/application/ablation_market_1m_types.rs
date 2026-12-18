use serde::{Deserialize, Serialize};

use crate::application::ablation_post_close::MAX_TRACKED_SYMS;
use crate::application::ablation_telemetry::OpenPosition;
use crate::domain::cycle_flush_types::{BABY_IMMUNITY_MAX_AGE_NS, BABY_IMMUNITY_MIN_UPNL_BPS};
use crate::domain::signals::ablation_types::{ArmId, CapitalTier, InstrumentSpecE8};
use crate::domain::types::Side;

pub const MAX_TIERS: usize = 10;
pub const VETO_DEDUP_WINDOW_NS: i64 = 60_000_000_000;
pub const VETO_DEDUP_LEN: usize = MAX_TIERS * MAX_TRACKED_SYMS * 2;
pub const BIT_HAS_BID_L1: u8 = 1 << 0;
pub const BIT_HAS_ASK_L1: u8 = 1 << 1;
pub const BIT_HAS_BASIS: u8 = 1 << 2;
pub const BIT_HAS_FUNDING: u8 = 1 << 3;
pub const BIT_HAS_BID_L5: u8 = 1 << 4;
pub const BIT_HAS_ASK_L5: u8 = 1 << 5;

/// Fixed-size zero-allocation 1m OHLC, L1/L5 depth, flow, basis, funding, and Hawkes slot (`240 B`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct MarketBar1mSlot {
    pub open_mid_e8: i128,
    pub high_mid_e8: i128,
    pub low_mid_e8: i128,
    pub close_mid_e8: i128,
    pub min_l1_depth_e8: i128,
    pub min_bid_l1_e8: i128,
    pub min_ask_l1_e8: i128,
    pub min_bid_l5_e8: i128,
    pub min_ask_l5_e8: i128,
    pub buy_vol_1m_e8: i128,
    pub sell_vol_1m_e8: i128,
    pub close_mark_e8: i128,
    pub close_index_e8: i128,
    pub spread_max_1m_bps: f64,
    pub funding_rate_e8: i64,
    pub ticks_1m: u32,
    pub max_abs_basis_1m_bps: f32,
    pub max_hawkes_rho_1m: f32,
    pub has_l1_depth: u8,
    pub flags: u8,
}
const _: () = assert!(std::mem::size_of::<MarketBar1mSlot>() <= 256);

pub const EMPTY_SLOT: MarketBar1mSlot = MarketBar1mSlot {
    open_mid_e8: 0,
    high_mid_e8: 0,
    low_mid_e8: 0,
    close_mid_e8: 0,
    min_l1_depth_e8: 0,
    min_bid_l1_e8: 0,
    min_ask_l1_e8: 0,
    min_bid_l5_e8: 0,
    min_ask_l5_e8: 0,
    buy_vol_1m_e8: 0,
    sell_vol_1m_e8: 0,
    close_mark_e8: 0,
    close_index_e8: 0,
    spread_max_1m_bps: 0.0,
    funding_rate_e8: 0,
    ticks_1m: 0,
    max_abs_basis_1m_bps: 0.0,
    max_hawkes_rho_1m: 0.0,
    has_l1_depth: 0,
    flags: 0,
};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Market1mSymbol {
    pub symbol: String,
    pub mid_e8: Option<i128>,
    pub open_mid_e8: Option<i128>,
    pub high_mid_e8: Option<i128>,
    pub low_mid_e8: Option<i128>,
    pub close_mid_e8: Option<i128>,
    pub min_l1_depth_e8: Option<i128>,
    pub spread_bps: f64,
    pub spread_max_1m_bps: f64,
    pub spread_bin_bps: f64,
    pub sigma_60s_bps: f64,
    pub ticks_1m: u32,
    #[serde(default)]
    pub close_mark_e8: Option<i128>,
    #[serde(default)]
    pub close_index_e8: Option<i128>,
    #[serde(default)]
    pub max_abs_basis_1m_bps: Option<f32>,
    #[serde(default)]
    pub funding_rate_e8: Option<i64>,
    #[serde(default)]
    pub min_bid_l1_e8: Option<i128>,
    #[serde(default)]
    pub min_ask_l1_e8: Option<i128>,
    #[serde(default)]
    pub min_bid_l5_e8: Option<i128>,
    #[serde(default)]
    pub min_ask_l5_e8: Option<i128>,
    #[serde(default)]
    pub buy_vol_1m_e8: i128,
    #[serde(default)]
    pub sell_vol_1m_e8: i128,
    #[serde(default)]
    pub max_hawkes_rho_1m: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Market1mRecord {
    pub pulse_seq: u64,
    pub ts_ns: i64,
    pub btc_u_bps: f64,
    pub symbols: Vec<Market1mSymbol>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenSnap15mPos {
    pub tier: CapitalTier,
    pub trade_id: u64,
    pub symbol: String,
    pub side: Side,
    pub age_s: i64,
    pub fill_ratio_bps: i32,
    pub qty_e8: i64,
    pub entry_px_e8: i64,
    pub mark_px_e8: i64,
    pub upnl_e8: i128,
    pub open_fee_e8: i128,
    pub open_fund_e8: i128,
    pub w_op_e8: i128,
    pub is_baby: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct OpenSnap15mRecord {
    pub pulse_seq: u64,
    pub ts_ns: i64,
    pub arm: ArmId,
    pub positions: Vec<OpenSnap15mPos>,
}

#[derive(Clone, Debug)]
pub struct SlotVetoDedup {
    last_ns: [i64; VETO_DEDUP_LEN],
}

impl SlotVetoDedup {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_ns: [0; VETO_DEDUP_LEN],
        }
    }

    pub fn should_emit(&mut self, ti: usize, si: usize, sd: usize, ts: i64) -> bool {
        if ti >= MAX_TIERS || si >= MAX_TRACKED_SYMS || sd >= 2 {
            return false;
        }
        let idx = (ti * MAX_TRACKED_SYMS + si) * 2 + sd;
        let prev = self.last_ns[idx];
        let ok = prev == 0 || ts.saturating_sub(prev) >= VETO_DEDUP_WINDOW_NS;
        if ok {
            self.last_ns[idx] = ts;
        }
        ok
    }
}

impl Default for SlotVetoDedup {
    fn default() -> Self {
        Self::new()
    }
}

/// Builds a serializable 15m open-position snapshot entry from live position state.
pub fn build_open_snap_pos(
    tier: CapitalTier,
    trade_id: u64,
    p: &OpenPosition,
    (mark_px_e8, upnl_e8): (i64, i128),
    (now_ns, target_e8, w_op_e8): (i64, i128, i128),
) -> OpenSnap15mPos {
    let age_ns = now_ns.saturating_sub(p.entry_ts_ns).max(0);
    let tq = p.qty_e8.saturating_add(p.partial_exit.closed_qty_e8);
    let fn_e8 = InstrumentSpecE8::notional_e8(p.entry_px_e8, tq);
    let fill_ratio_bps = if target_e8 > 0 {
        (fn_e8.saturating_mul(10_000) / target_e8).clamp(0, i128::from(i32::MAX)) as i32
    } else {
        0
    };
    let enot = InstrumentSpecE8::notional_e8(p.entry_px_e8, p.qty_e8);
    let ubps = if enot > 0 {
        (upnl_e8 as f64 / enot as f64) * 10_000.0
    } else {
        f64::NAN
    };
    let is_baby =
        age_ns < BABY_IMMUNITY_MAX_AGE_NS && ubps.is_finite() && ubps > BABY_IMMUNITY_MIN_UPNL_BPS;
    OpenSnap15mPos {
        tier,
        trade_id,
        symbol: p.symbol.clone(),
        side: p.side,
        age_s: age_ns / 1_000_000_000,
        fill_ratio_bps,
        qty_e8: p.qty_e8,
        entry_px_e8: p.entry_px_e8,
        mark_px_e8,
        upnl_e8,
        open_fee_e8: p.entry_fees_e8,
        open_fund_e8: p.funding_cost_e8,
        w_op_e8,
        is_baby,
    }
}
