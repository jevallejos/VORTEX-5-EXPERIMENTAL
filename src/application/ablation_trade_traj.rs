use serde::{Deserialize, Serialize};

use crate::application::ablation_telemetry::OpenPosition;
use crate::domain::signals::ablation_types::InstrumentSpecE8;
use crate::domain::types::{Side, SCALE_E8};

pub const BIT_HAS_NON_STUB: u8 = 1 << 0;
pub const BIT_HAS_30M_SNAP: u8 = 1 << 1;
pub const BIT_HAS_BE_TOUCH: u8 = 1 << 2;
pub const BIT_NEAR_LIQ_10PCT: u8 = 1 << 3;
pub const BIT_FAST_DD_500BP: u8 = 1 << 4;
pub const THIRTY_MIN_NS: i64 = 1_800_000_000_000;
pub const LADDER_SEC_UNSET: u32 = u32::MAX;
pub const LADDER_REC_UNSET: i32 = i32::MIN;
pub const MAE_STEP_200_BPS: f64 = 200.0;
pub const MAE_STEP_500_BPS: f64 = 500.0;
pub const MAE_STEP_945_BPS: f64 = 944.5;
pub const MAE_STEP_1500_BPS: f64 = 1500.0;

const fn default_sec_unset() -> u32 {
    LADDER_SEC_UNSET
}
const fn default_rec_unset() -> i32 {
    LADDER_REC_UNSET
}

/// Fixed-size zero-allocation intra-trade trajectory state (48 B `Copy`).
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeTrajectory5 {
    pub reached_non_stub_ts_ns: i64,
    pub first_be_touch_ts_ns: i64,
    pub fr_at_30m_bps: i32,
    pub upnl_at_30m_bps: i32,
    #[serde(default = "default_sec_unset")]
    pub sec_to_mae_200_bp: u32,
    #[serde(default = "default_sec_unset")]
    pub sec_to_mae_500_bp: u32,
    #[serde(default = "default_sec_unset")]
    pub sec_to_mae_945_bp: u32,
    #[serde(default = "default_sec_unset")]
    pub sec_to_mae_1500_bp: u32,
    #[serde(default = "default_rec_unset")]
    pub best_recovery_after_500bp_bps: i32,
    pub open_slots_same_side_at_entry: u16,
    pub flags: u8,
}
const _: () = assert!(std::mem::size_of::<TradeTrajectory5>() <= 64);

impl Default for TradeTrajectory5 {
    fn default() -> Self {
        Self::new()
    }
}

/// Inputs required to advance `TradeTrajectory5` on a symbol L2 book tick.
#[derive(Copy, Clone, Debug)]
pub struct TrajTickInput {
    pub ts_ns: i64,
    pub entry_ts_ns: i64,
    pub side: Side,
    pub entry_px_e8: i64,
    pub mark_px_e8: i64,
    pub qty_e8: i64,
    pub total_filled_qty_e8: i64,
    pub target_notional_e8: i128,
    pub open_fee_e8: i128,
    pub open_fund_e8: i128,
    pub mae_abs_bps: f64,
}

#[must_use]
pub const fn ceil_div_i128(num: i128, den: i128) -> i128 {
    if num <= 0 || den <= 0 {
        return 0;
    }
    num.saturating_add(den - 1) / den
}

const fn flag_opt<T: Copy>(flags: u8, bit: u8, val: T) -> Option<T> {
    if (flags & bit) != 0 {
        Some(val)
    } else {
        None
    }
}

const fn opt_sec(val: u32) -> Option<u32> {
    if val == LADDER_SEC_UNSET {
        None
    } else {
        Some(val)
    }
}

impl TradeTrajectory5 {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            reached_non_stub_ts_ns: 0,
            first_be_touch_ts_ns: 0,
            fr_at_30m_bps: 0,
            upnl_at_30m_bps: 0,
            sec_to_mae_200_bp: LADDER_SEC_UNSET,
            sec_to_mae_500_bp: LADDER_SEC_UNSET,
            sec_to_mae_945_bp: LADDER_SEC_UNSET,
            sec_to_mae_1500_bp: LADDER_SEC_UNSET,
            best_recovery_after_500bp_bps: LADDER_REC_UNSET,
            open_slots_same_side_at_entry: 0,
            flags: 0,
        }
    }

    pub fn set_same_side(&mut self, count: usize) {
        self.open_slots_same_side_at_entry = count.min(usize::from(u16::MAX)) as u16;
    }

    pub fn on_entry_fill(&mut self, ts: i64, filled_e8: i128, target_e8: i128) {
        if (self.flags & BIT_HAS_NON_STUB) == 0
            && target_e8 > 0
            && filled_e8.saturating_mul(100) >= target_e8.saturating_mul(15)
        {
            self.reached_non_stub_ts_ns = ts;
            self.flags |= BIT_HAS_NON_STUB;
        }
    }

    pub fn on_ladder_tick(&mut self, ts: i64, ets: i64, side: Side, epx: i64, px: i64) {
        if epx <= 0 || px <= 0 {
            return;
        }
        let diff = (i128::from(px) - i128::from(epx)) * [1, -1][usize::from(side != Side::Long)];
        let ret_f64 = (diff as f64) * 10_000.0 / (epx as f64);
        if !ret_f64.is_finite() {
            return;
        }
        let mae = (-ret_f64).max(0.0);
        let was_crossed_500 = self.sec_to_mae_500_bp != LADDER_SEC_UNSET;
        if was_crossed_500 {
            let ret_i32 = (diff.saturating_mul(10_000) / i128::from(epx))
                .clamp(i128::from(i32::MIN + 1), i128::from(i32::MAX))
                as i32;
            let cur = &mut self.best_recovery_after_500bp_bps;
            if *cur == LADDER_REC_UNSET || ret_i32 > *cur {
                *cur = ret_i32;
            }
        }
        let sec = ts
            .saturating_sub(ets)
            .max(0)
            .div_euclid(1_000_000_000)
            .min(i64::from(LADDER_SEC_UNSET - 1)) as u32;
        for (slot, thresh) in [
            (&mut self.sec_to_mae_200_bp, MAE_STEP_200_BPS),
            (&mut self.sec_to_mae_500_bp, MAE_STEP_500_BPS),
            (&mut self.sec_to_mae_945_bp, MAE_STEP_945_BPS),
            (&mut self.sec_to_mae_1500_bp, MAE_STEP_1500_BPS),
        ] {
            if *slot == LADDER_SEC_UNSET && mae >= thresh {
                *slot = sec;
            }
        }
    }

    pub fn on_book_tick(&mut self, i: &TrajTickInput) {
        self.on_ladder_tick(i.ts_ns, i.entry_ts_ns, i.side, i.entry_px_e8, i.mark_px_e8);
        let age = i.ts_ns.saturating_sub(i.entry_ts_ns);
        if age < THIRTY_MIN_NS || i.entry_px_e8 <= 0 || i.mark_px_e8 <= 0 {
            return;
        }
        let epx = i128::from(i.entry_px_e8);
        let diff = (i128::from(i.mark_px_e8) - epx) * [1, -1][usize::from(i.side != Side::Long)];
        if (self.flags & BIT_HAS_30M_SNAP) == 0 {
            let fn_e8 = InstrumentSpecE8::notional_e8(i.entry_px_e8, i.total_filled_qty_e8);
            let fr = if i.target_notional_e8 > 0 {
                (fn_e8.saturating_mul(10_000) / i.target_notional_e8).clamp(0, i128::from(i32::MAX))
                    as i32
            } else {
                0
            };
            let upnl = (diff.saturating_mul(10_000) / epx)
                .clamp(i128::from(i32::MIN), i128::from(i32::MAX)) as i32;
            (self.fr_at_30m_bps, self.upnl_at_30m_bps) = (fr, upnl);
            self.flags |= BIT_HAS_30M_SNAP;
        }
        if (self.flags & BIT_HAS_BE_TOUCH) == 0
            && i.mae_abs_bps.is_finite()
            && i.mae_abs_bps >= 50.0
        {
            let gross_mtm = diff.saturating_mul(i128::from(i.qty_e8)) / SCALE_E8;
            let not_now = InstrumentSpecE8::notional_e8(i.mark_px_e8, i.qty_e8);
            let exit_fee = ceil_div_i128(not_now.saturating_mul(2), 10_000);
            let net = gross_mtm
                .saturating_sub(i.open_fee_e8)
                .saturating_sub(exit_fee)
                .saturating_sub(i.open_fund_e8);
            if net >= 0 {
                self.first_be_touch_ts_ns = i.ts_ns;
                self.flags |= BIT_HAS_BE_TOUCH;
            }
        }
    }

    #[must_use]
    pub const fn reached_non_stub_ts_ns(&self) -> Option<i64> {
        flag_opt(self.flags, BIT_HAS_NON_STUB, self.reached_non_stub_ts_ns)
    }
    #[must_use]
    pub const fn fr_at_30m_bps(&self) -> Option<i32> {
        flag_opt(self.flags, BIT_HAS_30M_SNAP, self.fr_at_30m_bps)
    }
    #[must_use]
    pub const fn upnl_at_30m_bps(&self) -> Option<i32> {
        flag_opt(self.flags, BIT_HAS_30M_SNAP, self.upnl_at_30m_bps)
    }
    #[must_use]
    pub const fn first_be_touch_ts_ns(&self) -> Option<i64> {
        flag_opt(self.flags, BIT_HAS_BE_TOUCH, self.first_be_touch_ts_ns)
    }
    #[must_use]
    pub const fn open_slots_same_side_at_entry(&self) -> u16 {
        self.open_slots_same_side_at_entry
    }
    #[must_use]
    pub const fn sec_to_mae_200_bp(&self) -> Option<u32> {
        opt_sec(self.sec_to_mae_200_bp)
    }
    #[must_use]
    pub const fn sec_to_mae_500_bp(&self) -> Option<u32> {
        opt_sec(self.sec_to_mae_500_bp)
    }
    #[must_use]
    pub const fn sec_to_mae_945_bp(&self) -> Option<u32> {
        opt_sec(self.sec_to_mae_945_bp)
    }
    #[must_use]
    pub const fn sec_to_mae_1500_bp(&self) -> Option<u32> {
        opt_sec(self.sec_to_mae_1500_bp)
    }
    #[must_use]
    pub const fn best_recovery_after_500bp_bps(&self) -> Option<i32> {
        if self.best_recovery_after_500bp_bps == LADDER_REC_UNSET {
            None
        } else {
            Some(self.best_recovery_after_500bp_bps)
        }
    }
    #[must_use]
    pub const fn near_liq_10pct_fired(&self) -> bool {
        (self.flags & BIT_NEAR_LIQ_10PCT) != 0
    }
    pub fn mark_near_liq_10pct_fired(&mut self) {
        self.flags |= BIT_NEAR_LIQ_10PCT;
    }
    #[must_use]
    pub const fn fast_dd_500bp_fired(&self) -> bool {
        (self.flags & BIT_FAST_DD_500BP) != 0
    }
    pub fn mark_fast_dd_500bp_fired(&mut self) {
        self.flags |= BIT_FAST_DD_500BP;
    }
}

pub fn update_pos_traj_on_fill(p: &mut OpenPosition, target_e8: i128, ts_ns: i64) {
    let tq = p.qty_e8.saturating_add(p.partial_exit.closed_qty_e8);
    let filled = InstrumentSpecE8::notional_e8(p.entry_px_e8, tq);
    p.traj.on_entry_fill(ts_ns, filled, target_e8);
}

pub fn update_pos_traj_on_book(p: &mut OpenPosition, tgt: i128, bbo: Option<(i64, i64)>, ts: i64) {
    let Some((b, a)) = bbo.filter(|&(b, a)| b > 0 && a >= b) else {
        return;
    };
    let m = p.sprt.mae_bps;
    let inp = TrajTickInput {
        ts_ns: ts,
        entry_ts_ns: p.entry_ts_ns,
        side: p.side,
        entry_px_e8: p.entry_px_e8,
        mark_px_e8: [a, b][usize::from(p.side == Side::Long)],
        qty_e8: p.qty_e8,
        total_filled_qty_e8: p.qty_e8.saturating_add(p.partial_exit.closed_qty_e8),
        target_notional_e8: tgt,
        open_fee_e8: p.entry_fees_e8,
        open_fund_e8: p.funding_cost_e8,
        mae_abs_bps: [0.0, (-m).max(0.0)][usize::from(m.is_finite())],
    };
    p.traj.on_book_tick(&inp);
}

pub fn update_pos_traj_on_mark(p: &mut OpenPosition, mark_px_e8: i64, ts_ns: i64) {
    p.traj
        .on_ladder_tick(ts_ns, p.entry_ts_ns, p.side, p.entry_px_e8, mark_px_e8);
}
