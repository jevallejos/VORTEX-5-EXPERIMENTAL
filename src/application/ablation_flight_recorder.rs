//! 1 Hz ring-buffer blackbox flight recorder for near-liquidation and liquidation events.

use crate::application::ablation_post_close::MAX_TRACKED_SYMS;
use crate::domain::signals::ablation_types::{ArmId, CapitalTier, LIQUIDATION_ADVERSE_BPS};
use crate::domain::types::{Side, SCALE_E8};
use serde::{Deserialize, Serialize};

/// Number of 1-second buckets retained per tracked symbol.
pub const FLIGHT_RING_SECS: usize = 60;
/// Deduplication cooldown per `(arm, symbol, side, trigger)` in nanoseconds (5 minutes).
pub const FLIGHT_DEDUP_WINDOW_NS: i64 = 300_000_000_000;
/// Maximum number of ablation arms tracked by the deduplication table.
pub const FLIGHT_MAX_ARMS: usize = 8;
/// MAE threshold (bps) corresponding to within 10% of isolated liquidation distance.
pub const NEAR_LIQ_10PCT_MAE_BPS: f64 = 944.5;
/// Maximum position age (seconds) for fast 500 bps drawdown flight blackbox trigger.
pub const FAST_DD_500BP_MAX_SECS: u32 = 600;
const FLIGHT_TRIGGERS: usize = 3;
const FLIGHT_DEDUP_LEN: usize = FLIGHT_MAX_ARMS * MAX_TRACKED_SYMS * 2 * FLIGHT_TRIGGERS;

/// Compact 1-second market microstructure and volatility snapshot.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct FlightSample1s {
    pub sec_epoch: i64,
    pub mid_e8: i64,
    pub mark_e8: i64,
    pub bid_l1_e8: i64,
    pub ask_l1_e8: i64,
    pub buy_vol_1s_e8: i64,
    pub sell_vol_1s_e8: i64,
    pub spread_bps: f32,
    pub sigma_60s_bps: f32,
    pub hawkes_rho: f32,
}

const _: () = assert!(std::mem::size_of::<FlightSample1s>() <= 96);

/// Trigger classification that emitted a flight blackbox record.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlightTrigger {
    #[serde(rename = "near_liq_10pct")]
    NearLiq10pct,
    #[serde(rename = "isolated_liquidation")]
    IsolatedLiquidation,
    #[serde(rename = "fast_dd_500bp")]
    FastDd500bp,
}

/// Complete forensic snapshot emitted when a near-liquidation or liquidation trigger fires.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FlightBlackboxRecord {
    pub ts_ns: i64,
    pub arm: ArmId,
    pub tier: CapitalTier,
    pub symbol: String,
    pub side: Side,
    pub trigger: FlightTrigger,
    pub entry_px_e8: i64,
    pub mark_px_e8: i64,
    pub mae_bps: f64,
    pub dist_liq_pct: f64,
    pub samples: Vec<FlightSample1s>,
}

/// Saturates an `i128` value to `[i64::MIN, i64::MAX]` without overflowing.
#[must_use]
pub const fn clamp_i128_to_i64(v: i128) -> i64 {
    if v > i64::MAX as i128 {
        return i64::MAX;
    }
    if v < i64::MIN as i128 {
        return i64::MIN;
    }
    v as i64
}

#[inline]
fn fin_f32(v: f64) -> f32 {
    if v.is_finite() && (v as f32).is_finite() {
        v as f32
    } else {
        0.0
    }
}

#[inline]
fn fin_f64(v: f64) -> f64 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn notional_e8(px_e8: i64, qty_e8: i64) -> i64 {
    let raw = i128::from(px_e8).saturating_mul(i128::from(qty_e8.max(0))) / SCALE_E8;
    clamp_i128_to_i64(raw).max(0)
}

#[inline]
fn set_book(s: &mut FlightSample1s, px: [i64; 3], spread_bps: f32) {
    s.mid_e8 = px[0];
    s.bid_l1_e8 = px[1];
    s.ask_l1_e8 = px[2];
    s.spread_bps = spread_bps;
}

/// Fixed-capacity 1 Hz ring-buffer flight recorder across all tracked symbols.
#[derive(Clone, Debug)]
pub struct FlightRecorder {
    rings: Box<[[FlightSample1s; FLIGHT_RING_SECS]]>,
    last_sec: [i64; MAX_TRACKED_SYMS],
    last_state: [FlightSample1s; MAX_TRACKED_SYMS],
    dedup_ns: [i64; FLIGHT_DEDUP_LEN],
}

impl FlightRecorder {
    /// Allocates the per-symbol 60-second ring buffers once at startup.
    #[must_use]
    pub fn new() -> Self {
        Self {
            rings: vec![[FlightSample1s::default(); FLIGHT_RING_SECS]; MAX_TRACKED_SYMS]
                .into_boxed_slice(),
            last_sec: [0; MAX_TRACKED_SYMS],
            last_state: [FlightSample1s::default(); MAX_TRACKED_SYMS],
            dedup_ns: [0; FLIGHT_DEDUP_LEN],
        }
    }

    fn prepare_slot(&mut self, si: usize, ts_ns: i64) -> Option<&mut FlightSample1s> {
        if si >= MAX_TRACKED_SYMS || ts_ns <= 0 {
            return None;
        }
        let sec = ts_ns.div_euclid(1_000_000_000);
        if sec <= 0 || sec < self.last_sec[si] {
            return None;
        }
        let idx = sec.rem_euclid(FLIGHT_RING_SECS as i64) as usize;
        let slot_ref = self.rings.get_mut(si)?.get_mut(idx)?;
        if sec > self.last_sec[si] {
            let mut init = self.last_state[si];
            init.sec_epoch = sec;
            init.buy_vol_1s_e8 = 0;
            init.sell_vol_1s_e8 = 0;
            init.hawkes_rho = 0.0;
            *slot_ref = init;
            self.last_sec[si] = sec;
        }
        Some(slot_ref)
    }

    fn vol_slot(&mut self, si: usize, ts_ns: i64, s: f32, r: f32) -> Option<&mut FlightSample1s> {
        self.last_state[si].sigma_60s_bps = s;
        self.last_state[si].hawkes_rho = r;
        let slot = self.prepare_slot(si, ts_ns)?;
        slot.sigma_60s_bps = s;
        slot.hawkes_rho = slot.hawkes_rho.max(r);
        Some(slot)
    }

    /// Records an L2 top-of-book update for symbol slot `si`.
    pub fn on_book_l2(
        &mut self,
        si: usize,
        ts_ns: i64,
        (bp, bq): (i64, i64),
        (ap, aq): (i64, i64),
        sigma_60s_bps: f64,
        hawkes_rho: f64,
    ) {
        if si >= MAX_TRACKED_SYMS || bp <= 0 || ap < bp {
            return;
        }
        let mid = clamp_i128_to_i64((i128::from(bp) + i128::from(ap)) / 2);
        let px = [mid, notional_e8(bp, bq), notional_e8(ap, aq)];
        let spread =
            fin_f32(((i128::from(ap) - i128::from(bp)) as f64) * 10_000.0 / (mid.max(1) as f64));
        set_book(&mut self.last_state[si], px, spread);
        if let Some(slot) = self.vol_slot(si, ts_ns, fin_f32(sigma_60s_bps), fin_f32(hawkes_rho)) {
            set_book(slot, px, spread);
        }
    }

    /// Accumulates a trade notional into the 1-second buy/sell volume bucket for symbol slot `si`.
    pub fn on_trade(
        &mut self,
        si: usize,
        ts_ns: i64,
        side: Side,
        (price_e8, qty_e8): (i64, i64),
        (sigma_60s_bps, hawkes_rho): (f64, f64),
    ) {
        if si >= MAX_TRACKED_SYMS || price_e8 <= 0 || qty_e8 <= 0 {
            return;
        }
        let not = notional_e8(price_e8, qty_e8);
        if let Some(slot) = self.vol_slot(si, ts_ns, fin_f32(sigma_60s_bps), fin_f32(hawkes_rho)) {
            if side == Side::Long {
                slot.buy_vol_1s_e8 = slot.buy_vol_1s_e8.saturating_add(not);
            } else {
                slot.sell_vol_1s_e8 = slot.sell_vol_1s_e8.saturating_add(not);
            }
        }
    }

    /// Updates the mark price snapshot for symbol slot `si`.
    pub fn on_funding_tick(&mut self, si: usize, ts_ns: i64, mark_px_e8: i64) {
        if si >= MAX_TRACKED_SYMS || mark_px_e8 <= 0 {
            return;
        }
        self.last_state[si].mark_e8 = mark_px_e8;
        if let Some(slot) = self.prepare_slot(si, ts_ns) {
            slot.mark_e8 = mark_px_e8;
        }
    }

    /// Returns the raw 60-second ring buffer slice for symbol slot `si`, if valid.
    #[must_use]
    pub fn ring_slice(&self, si: usize) -> Option<&[FlightSample1s; FLIGHT_RING_SECS]> {
        self.rings.get(si)
    }

    /// Returns up to 60 causal 1-second samples at or before `now_ns` (or latest slot if `now_ns <= 0`), sorted ascending.
    #[must_use]
    pub fn snapshot_samples_at(&self, si: usize, now_ns: i64) -> Vec<FlightSample1s> {
        if si >= MAX_TRACKED_SYMS {
            return Vec::new();
        }
        let now_sec = if now_ns > 0 {
            now_ns.div_euclid(1_000_000_000)
        } else {
            self.last_sec[si]
        };
        if now_sec <= 0 {
            return Vec::new();
        }
        let min_sec = now_sec.saturating_sub(FLIGHT_RING_SECS as i64).max(0);
        let mut out: Vec<FlightSample1s> = self.rings[si]
            .iter()
            .copied()
            .filter(|s| s.sec_epoch > min_sec && s.sec_epoch <= now_sec)
            .collect();
        out.sort_unstable_by_key(|s| s.sec_epoch);
        out
    }

    /// Returns the last up to 60 valid 1-second samples for symbol slot `si`, sorted ascending.
    #[must_use]
    pub fn snapshot_samples(&self, si: usize) -> Vec<FlightSample1s> {
        self.snapshot_samples_at(si, 0)
    }

    /// Returns `true` and records `ts_ns` if `(arm_idx, si, side, trigger)` is outside the cooldown window.
    pub fn should_emit(
        &mut self,
        arm_idx: usize,
        si: usize,
        side: Side,
        trigger: FlightTrigger,
        ts_ns: i64,
    ) -> bool {
        if arm_idx >= FLIGHT_MAX_ARMS || si >= MAX_TRACKED_SYMS || ts_ns <= 0 {
            return false;
        }
        let sd = usize::from(side != Side::Long);
        let tr = match trigger {
            FlightTrigger::NearLiq10pct => 0,
            FlightTrigger::IsolatedLiquidation => 1,
            FlightTrigger::FastDd500bp => 2,
        };
        let idx = (((arm_idx * MAX_TRACKED_SYMS + si) * 2 + sd) * FLIGHT_TRIGGERS) + tr;
        let prev = self.dedup_ns[idx];
        let ok = prev == 0 || ts_ns.saturating_sub(prev) >= FLIGHT_DEDUP_WINDOW_NS;
        if ok {
            self.dedup_ns[idx] = ts_ns;
        }
        ok
    }

    /// Builds a blackbox record with ring-buffer samples if deduplication permits emission.
    pub fn try_build_record(
        &mut self,
        (arm_idx, si): (usize, usize),
        meta: (ArmId, CapitalTier, &str, Side, FlightTrigger),
        px: (i64, i64, f64, f64),
        ts_ns: i64,
    ) -> Option<FlightBlackboxRecord> {
        if !self.should_emit(arm_idx, si, meta.3, meta.4, ts_ns) {
            return None;
        }
        Some(FlightBlackboxRecord {
            ts_ns,
            arm: meta.0,
            tier: meta.1,
            symbol: meta.2.to_owned(),
            side: meta.3,
            trigger: meta.4,
            entry_px_e8: px.0,
            mark_px_e8: px.1,
            mae_bps: fin_f64(px.2),
            dist_liq_pct: fin_f64(px.3),
            samples: self.snapshot_samples_at(si, ts_ns),
        })
    }

    /// Computes remaining percentage distance to isolated liquidation from MAE in basis points.
    #[must_use]
    pub fn calc_dist_liq_pct(mae_bps: f64) -> f64 {
        if !mae_bps.is_finite() {
            return 0.0;
        }
        ((-LIQUIDATION_ADVERSE_BPS - mae_bps) / 100.0).max(0.0)
    }
}

impl Default for FlightRecorder {
    fn default() -> Self {
        Self::new()
    }
}
