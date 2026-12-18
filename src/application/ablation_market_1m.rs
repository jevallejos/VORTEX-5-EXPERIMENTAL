use std::{collections::BTreeMap, fs::File, io::BufWriter};

pub use crate::application::ablation_market_1m_types::*;
pub use crate::application::ablation_shield_veto::{classify_slot_veto, SlotVetoInfo};
use crate::application::{ablation_io::write_jsonl_line, ablation_post_close::MAX_TRACKED_SYMS};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_signals::SignalEngine;
use crate::domain::types::{Side, SCALE_E8};

fn fin(v: f64) -> f64 {
    [0.0, v][usize::from(v.is_finite())]
}
fn depth_e8(px: i64, qty: i64) -> i128 {
    i128::from(px).saturating_mul(i128::from(qty.max(0))) / SCALE_E8
}
fn calc_basis_bps(mark_e8: i128, index_e8: i128) -> Option<f32> {
    if mark_e8 <= 0 || index_e8 <= 0 {
        return None;
    }
    let b = ((mark_e8 - index_e8).abs() as f64 * 10_000.0 / index_e8 as f64) as f32;
    b.is_finite().then_some(b)
}
fn upd_min(cur: &mut i128, flags: &mut u8, bit: u8, val: i128) -> bool {
    if val <= 0 {
        return false;
    }
    *cur = [val, (*cur).min(val)][usize::from((*flags & bit) != 0)];
    *flags |= bit;
    true
}
fn upd_side(s: &mut MarketBar1mSlot, bid: i128, ask: i128, lb: &mut i128, la: &mut i128) {
    if upd_min(&mut s.min_bid_l1_e8, &mut s.flags, BIT_HAS_BID_L1, bid) {
        *lb = bid;
    }
    if upd_min(&mut s.min_ask_l1_e8, &mut s.flags, BIT_HAS_ASK_L1, ask) {
        *la = ask;
    }
}
fn pick_pos(slot_v: i128, last_v: i128) -> Option<i128> {
    (slot_v > 0)
        .then_some(slot_v)
        .or_else(|| (last_v > 0).then_some(last_v))
}
fn slot_basis(slot: &MarketBar1mSlot, last_m: i128, last_x: i128) -> Option<f32> {
    if (slot.flags & BIT_HAS_BASIS) != 0 {
        slot.max_abs_basis_1m_bps
            .is_finite()
            .then_some(slot.max_abs_basis_1m_bps)
    } else {
        calc_basis_bps(last_m, last_x)
    }
}
fn slot_funding(slot: &MarketBar1mSlot, has_f: u8, last_f: i64) -> Option<i64> {
    if (slot.flags & BIT_HAS_FUNDING) != 0 {
        Some(slot.funding_rate_e8)
    } else if has_f != 0 {
        Some(last_f)
    } else {
        None
    }
}

/// Zero-allocation per-symbol 1-minute market bar accumulator and pulse snapshot builder.
#[derive(Clone, Debug)]
pub struct MarketBar1mTracker {
    slots: [MarketBar1mSlot; MAX_TRACKED_SYMS],
    last_mids_e8: [i128; MAX_TRACKED_SYMS],
    last_spread_bps: [f64; MAX_TRACKED_SYMS],
    last_mark_e8: [i128; MAX_TRACKED_SYMS],
    last_index_e8: [i128; MAX_TRACKED_SYMS],
    last_funding_e8: [i64; MAX_TRACKED_SYMS],
    has_funding: [u8; MAX_TRACKED_SYMS],
    last_bid_l1_e8: [i128; MAX_TRACKED_SYMS],
    last_ask_l1_e8: [i128; MAX_TRACKED_SYMS],
}

impl MarketBar1mTracker {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            slots: [EMPTY_SLOT; MAX_TRACKED_SYMS],
            last_mids_e8: [0; MAX_TRACKED_SYMS],
            last_spread_bps: [0.0; MAX_TRACKED_SYMS],
            last_mark_e8: [0; MAX_TRACKED_SYMS],
            last_index_e8: [0; MAX_TRACKED_SYMS],
            last_funding_e8: [0; MAX_TRACKED_SYMS],
            has_funding: [0; MAX_TRACKED_SYMS],
            last_bid_l1_e8: [0; MAX_TRACKED_SYMS],
            last_ask_l1_e8: [0; MAX_TRACKED_SYMS],
        }
    }

    pub fn on_book_l2(&mut self, si: usize, bid: (i64, i64), ask: (i64, i64)) {
        self.on_book_l2_with_l5(si, bid, ask, (0, 0));
    }

    pub fn on_book_l2_with_l5(
        &mut self,
        si: usize,
        (bp, bq): (i64, i64),
        (ap, aq): (i64, i64),
        (bid_l5, ask_l5): (i128, i128),
    ) {
        if si >= MAX_TRACKED_SYMS || bp <= 0 || ap <= 0 {
            return;
        }
        let mid = (i128::from(bp) + i128::from(ap)) / 2;
        if mid <= 0 {
            return;
        }
        let sp = fin(((i128::from(ap) - i128::from(bp)) as f64) * 10_000.0 / (mid as f64));
        let (bid_l1, ask_l1) = (depth_e8(bp, bq), depth_e8(ap, aq));
        let l1 = bid_l1.min(ask_l1);
        let s = &mut self.slots[si];
        if s.ticks_1m == 0 {
            (s.open_mid_e8, s.high_mid_e8, s.low_mid_e8, s.close_mid_e8) = (mid, mid, mid, mid);
            s.spread_max_1m_bps = sp;
        } else {
            s.high_mid_e8 = s.high_mid_e8.max(mid);
            s.low_mid_e8 = s.low_mid_e8.min(mid);
            s.close_mid_e8 = mid;
            s.spread_max_1m_bps = s.spread_max_1m_bps.max(sp);
        }
        if l1 > 0 {
            s.min_l1_depth_e8 = [l1, s.min_l1_depth_e8.min(l1)][usize::from(s.has_l1_depth != 0)];
            s.has_l1_depth = 1;
        }
        upd_side(
            s,
            bid_l1,
            ask_l1,
            &mut self.last_bid_l1_e8[si],
            &mut self.last_ask_l1_e8[si],
        );
        _ = upd_min(&mut s.min_bid_l5_e8, &mut s.flags, BIT_HAS_BID_L5, bid_l5);
        _ = upd_min(&mut s.min_ask_l5_e8, &mut s.flags, BIT_HAS_ASK_L5, ask_l5);
        s.ticks_1m = s.ticks_1m.saturating_add(1);
        (self.last_mids_e8[si], self.last_spread_bps[si]) = (mid, sp);
    }

    pub fn on_trade(&mut self, si: usize, side: Side, price_e8: i64, qty_e8: i64) {
        if si >= MAX_TRACKED_SYMS || price_e8 <= 0 || qty_e8 <= 0 {
            return;
        }
        let not = depth_e8(price_e8, qty_e8);
        let s = &mut self.slots[si];
        if side == Side::Long {
            s.buy_vol_1m_e8 = s.buy_vol_1m_e8.saturating_add(not);
        } else {
            s.sell_vol_1m_e8 = s.sell_vol_1m_e8.saturating_add(not);
        }
    }

    pub fn on_funding_tick(
        &mut self,
        si: usize,
        funding_rate: f64,
        mark_px_e8: i64,
        index_px_e8: i64,
    ) {
        if si >= MAX_TRACKED_SYMS {
            return;
        }
        let s = &mut self.slots[si];
        if mark_px_e8 > 0 {
            let m = i128::from(mark_px_e8);
            self.last_mark_e8[si] = m;
            s.close_mark_e8 = m;
        }
        if index_px_e8 > 0 {
            let x = i128::from(index_px_e8);
            self.last_index_e8[si] = x;
            s.close_index_e8 = x;
        }
        if funding_rate.is_finite() {
            let fr_e8 = (funding_rate * 1e8)
                .round()
                .clamp(i64::MIN as f64, i64::MAX as f64) as i64;
            self.last_funding_e8[si] = fr_e8;
            self.has_funding[si] = 1;
            s.funding_rate_e8 = fr_e8;
            s.flags |= BIT_HAS_FUNDING;
        }
        let (eff_mark, eff_index) = (self.last_mark_e8[si], self.last_index_e8[si]);
        if let Some(basis_bps) = calc_basis_bps(eff_mark, eff_index) {
            s.max_abs_basis_1m_bps = if (s.flags & BIT_HAS_BASIS) != 0 {
                s.max_abs_basis_1m_bps.max(basis_bps)
            } else {
                basis_bps
            };
            s.flags |= BIT_HAS_BASIS;
        }
    }

    pub fn on_hawkes(&mut self, si: usize, rho: f64) {
        if si < MAX_TRACKED_SYMS && rho.is_finite() && rho > 0.0 {
            let r = rho as f32;
            if r.is_finite() {
                let s = &mut self.slots[si];
                s.max_hawkes_rho_1m = s.max_hawkes_rho_1m.max(r);
            }
        }
    }

    #[must_use]
    pub const fn last_mark_e8(&self, si: usize) -> i64 {
        if si >= MAX_TRACKED_SYMS {
            return 0;
        }
        let v = self.last_mark_e8[si];
        if v > i64::MAX as i128 {
            i64::MAX
        } else if v < i64::MIN as i128 {
            i64::MIN
        } else {
            v as i64
        }
    }

    #[must_use]
    pub const fn current_min_l1_sides(&self, si: usize) -> (i128, i128) {
        if si >= MAX_TRACKED_SYMS {
            return (0, 0);
        }
        let s = &self.slots[si];
        let bi = ((s.flags & BIT_HAS_BID_L1) != 0) as usize;
        let ai = ((s.flags & BIT_HAS_ASK_L1) != 0) as usize;
        (
            [self.last_bid_l1_e8[si], s.min_bid_l1_e8][bi],
            [self.last_ask_l1_e8[si], s.min_ask_l1_e8][ai],
        )
    }

    pub fn build_pulse_record(
        &mut self,
        (pulse_seq, ts_ns, btc_u): (u64, i64, f64),
        spec_syms: &[String],
        sig_eng: &SignalEngine,
        bin_sp: &BTreeMap<String, f64>,
    ) -> Market1mRecord {
        let mut symbols = Vec::with_capacity(spec_syms.len().min(MAX_TRACKED_SYMS));
        for (si, sym) in spec_syms.iter().enumerate().take(MAX_TRACKED_SYMS) {
            let (slot, st) = (self.slots[si], sig_eng.symbol_state(sym));
            let sp = if self.last_mids_e8[si] > 0 {
                fin(self.last_spread_bps[si])
            } else {
                fin(st.map_or(0.0, |s| s.spread_bps()))
            };
            let sigma_60s_bps = fin(st.map_or(0.0, |s| s.sigma_60s_bps()));
            let spread_bin_bps = fin(bin_sp.get(sym.as_str()).copied().unwrap_or(0.0));
            let (o, h, l, c, l1, min_bid_l1_e8, min_ask_l1_e8, smax) = if slot.ticks_1m > 0 {
                let d = (slot.has_l1_depth != 0).then_some(slot.min_l1_depth_e8);
                let b1 = ((slot.flags & BIT_HAS_BID_L1) != 0).then_some(slot.min_bid_l1_e8);
                let a1 = ((slot.flags & BIT_HAS_ASK_L1) != 0).then_some(slot.min_ask_l1_e8);
                (
                    Some(slot.open_mid_e8),
                    Some(slot.high_mid_e8),
                    Some(slot.low_mid_e8),
                    Some(slot.close_mid_e8),
                    d,
                    b1,
                    a1,
                    fin(slot.spread_max_1m_bps),
                )
            } else {
                let carry = (self.last_mids_e8[si] > 0)
                    .then_some(self.last_mids_e8[si])
                    .or_else(|| {
                        st.and_then(|x| x.latest_bbo())
                            .filter(|&(b, a, _, _)| b > 0 && a >= b)
                            .map(|(b, a, _, _)| (i128::from(b) + i128::from(a)) / 2)
                    });
                (carry, carry, carry, carry, None, None, None, sp)
            };
            symbols.push(Market1mSymbol {
                symbol: sym.clone(),
                mid_e8: c,
                open_mid_e8: o,
                high_mid_e8: h,
                low_mid_e8: l,
                close_mid_e8: c,
                min_l1_depth_e8: l1,
                spread_bps: sp,
                spread_max_1m_bps: smax,
                spread_bin_bps,
                sigma_60s_bps,
                ticks_1m: slot.ticks_1m,
                close_mark_e8: pick_pos(slot.close_mark_e8, self.last_mark_e8[si]),
                close_index_e8: pick_pos(slot.close_index_e8, self.last_index_e8[si]),
                max_abs_basis_1m_bps: slot_basis(
                    &slot,
                    self.last_mark_e8[si],
                    self.last_index_e8[si],
                ),
                funding_rate_e8: slot_funding(
                    &slot,
                    self.has_funding[si],
                    self.last_funding_e8[si],
                ),
                min_bid_l1_e8,
                min_ask_l1_e8,
                min_bid_l5_e8: (slot.ticks_1m > 0 && (slot.flags & BIT_HAS_BID_L5) != 0)
                    .then_some(slot.min_bid_l5_e8),
                min_ask_l5_e8: (slot.ticks_1m > 0 && (slot.flags & BIT_HAS_ASK_L5) != 0)
                    .then_some(slot.min_ask_l5_e8),
                buy_vol_1m_e8: slot.buy_vol_1m_e8,
                sell_vol_1m_e8: slot.sell_vol_1m_e8,
                max_hawkes_rho_1m: slot.max_hawkes_rho_1m,
            });
        }
        self.slots = [EMPTY_SLOT; MAX_TRACKED_SYMS];
        Market1mRecord {
            pulse_seq,
            ts_ns,
            btc_u_bps: fin(btc_u),
            symbols,
        }
    }

    pub fn write_pulse(
        &mut self,
        w: &mut BufWriter<File>,
        meta: (u64, i64, f64),
        spec_syms: &[String],
        sig_eng: &SignalEngine,
        bin_sp: &BTreeMap<String, f64>,
    ) -> Result<(), DomainError> {
        let rec = self.build_pulse_record(meta, spec_syms, sig_eng, bin_sp);
        write_jsonl_line(w, &rec, "market_1m")
    }
}

impl Default for MarketBar1mTracker {
    fn default() -> Self {
        Self::new()
    }
}
