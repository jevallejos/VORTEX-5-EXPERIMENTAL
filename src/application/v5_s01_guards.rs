use crate::application::{
    ablation_cycle_flush::submit_taker_close,
    ablation_fifo::{FifoDualClockEngine, OrderIntent, WireAction},
    ablation_flight_recorder::{FlightSample1s, FLIGHT_RING_SECS, NEAR_LIQ_10PCT_MAE_BPS},
    ablation_forensics::{compute_entry_order, SpecRegistry},
    ablation_hooks::{opp, passes_min_entry_clip, put_order, ret_bps},
    ablation_ledger::PortfolioLedger,
    ablation_policy::{ArmRuntime, BboMap, Ts},
    ablation_shield_veto::{classify_entry_veto_err, EntryVetoOutcome},
};
use crate::domain::{
    arms::{EntryVeto, SymbolMask},
    signals::ablation_types::{EntrySignal, ExitReason, InstrumentSpecE8, VetoLayer},
    types::Side,
};

pub const CPE_MIN_SAMPLES: usize = 10;
pub const CPE_L1_RATIO_MAX_PCT: i128 = 35;
pub const CPE_FLOW_MIN_PCT: i128 = 65;
pub const DIR_DRIFT_MAX_SYMBOLS: usize = 64;
pub const DIR_DRIFT_WINDOW_MIN: usize = 360;
pub const DIR_DRIFT_WARMUP_MIN: usize = 180;
pub const DIR_DRIFT_ACTIVATE_BPS: i128 = 600;
pub const DIR_DRIFT_RELEASE_BPS: i128 = 300;
pub const HEAT_ACTIVATE_NEG_BPS: i128 = -600;
pub const HEAT_RELEASE_NEG_BPS: i128 = -300;
const DIR_DRIFT_BUCKET_NS: i64 = 60_000_000_000;
const N_DD: usize = DIR_DRIFT_MAX_SYMBOLS;
const W_DD: usize = DIR_DRIFT_WINDOW_MIN;

fn step_hyst(cur: &mut bool, activate: bool, release: bool) {
    *cur = (*cur && !release) || (!*cur && activate);
}

/// Counts unique symbols in `mask` occupied by open positions or resting/in-flight entry orders.
#[must_use]
pub(crate) fn count_masked_slots(
    mask: SymbolMask,
    ledger: &PortfolioLedger,
    fifo: &FifoDualClockEngine,
    reg: &SpecRegistry,
) -> usize {
    use OrderIntent::Entry;
    let mut occ = 0u64;
    let rest = fifo.resting_orders();
    let rest = rest.filter(|o| o.intent == Entry).map(|o| &o.symbol);
    let infl = fifo.in_flight().iter().filter_map(|c| match &c.action {
        WireAction::Place(r) if r.intent == Entry => Some(&r.symbol),
        _ => None,
    });
    for sym in ledger.positions.keys().chain(rest).chain(infl) {
        if let Some(si) = reg.index_of(sym).filter(|&i| mask.contains(i)) {
            occ |= 1u64 << si;
        }
    }
    occ.count_ones() as usize
}

/// Evaluates the 1 Hz L1 collapse + hostile flow combo (CPE) over the causal 60s ring.
#[must_use]
pub fn eval_cpe_combo_1hz(
    ring: &[FlightSample1s; FLIGHT_RING_SECS],
    side: Side,
    now_ns: i64,
) -> bool {
    if now_ns <= 0 {
        return false;
    }
    let (now_sec, mut valid, mut curr_sec) = (now_ns.div_euclid(1_000_000_000), 0usize, 0i64);
    let min_sec = now_sec.saturating_sub(FLIGHT_RING_SECS as i64).max(0);
    let (mut cb, mut ca, mut mb, mut ma) = (0i64, 0i64, 0i64, 0i64);
    let (mut bv, mut sv) = (0i128, 0i128);
    for s in ring {
        if s.sec_epoch > min_sec && s.sec_epoch <= now_sec {
            valid += 1;
            if s.sec_epoch >= curr_sec {
                (curr_sec, cb, ca) = (s.sec_epoch, s.bid_l1_e8, s.ask_l1_e8);
            }
            (mb, ma) = (mb.max(s.bid_l1_e8), ma.max(s.ask_l1_e8));
            bv = bv.saturating_add(i128::from(s.buy_vol_1s_e8.max(0)));
            sv = sv.saturating_add(i128::from(s.sell_vol_1s_e8.max(0)));
        }
    }
    let total_vol = bv.saturating_add(sv);
    if valid < CPE_MIN_SAMPLES || total_vol <= 0 {
        return false;
    }
    let (c_l1, m_l1, flow) = [(cb, mb, sv), (ca, ma, bv)][usize::from(side == Side::Short)];
    let (c128, m128) = (i128::from(c_l1), i128::from(m_l1));
    m128 > 0
        && c128 >= 0
        && c128.saturating_mul(100) <= m128.saturating_mul(CPE_L1_RATIO_MAX_PCT)
        && flow.saturating_mul(100) >= total_vol.saturating_mul(CPE_FLOW_MIN_PCT)
}

/// Zero-alloc causal per-symbol 6h directional drift guard with hysteresis (+/-600 / +/-300 bps).
#[derive(Clone, Debug)]
pub struct DirDrift6hTracker {
    rings: Box<[[i128; W_DD]]>,
    head: [u16; N_DD],
    len: [u16; N_DD],
    veto_long: [bool; N_DD],
    veto_short: [bool; N_DD],
    last_minute_bucket: [i64; N_DD],
    cur_minute_bucket: [i64; N_DD],
    cur_mid_e8: [i128; N_DD],
    last_ret_6h_bps: [i128; N_DD],
}

impl Default for DirDrift6hTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl DirDrift6hTracker {
    #[must_use]
    pub fn new() -> Self {
        Self {
            rings: vec![[0i128; W_DD]; N_DD].into_boxed_slice(),
            head: [0; N_DD],
            len: [0; N_DD],
            veto_long: [false; N_DD],
            veto_short: [false; N_DD],
            last_minute_bucket: [i64::MIN; N_DD],
            cur_minute_bucket: [i64::MIN; N_DD],
            cur_mid_e8: [0; N_DD],
            last_ret_6h_bps: [0; N_DD],
        }
    }

    pub fn push_closed_minute(&mut self, si: usize, minute_bucket: i64, mid_e8: i128) -> bool {
        if si >= N_DD || mid_e8 <= 0 || minute_bucket <= self.last_minute_bucket[si] {
            return false;
        }
        let h = usize::from(self.head[si]);
        self.rings[si][h] = mid_e8;
        let nh = (h + 1) % W_DD;
        self.head[si] = nh as u16;
        let n = (usize::from(self.len[si]) + 1).min(W_DD);
        (self.len[si], self.last_minute_bucket[si]) = (n as u16, minute_bucket);
        let oldest_idx = [nh, 0][usize::from(n < W_DD)];
        if n >= DIR_DRIFT_WARMUP_MIN && self.rings[si][oldest_idx] > 0 {
            let mid_oldest = self.rings[si][oldest_idx];
            let ret = (mid_e8.saturating_sub(mid_oldest)).saturating_mul(10_000) / mid_oldest;
            self.last_ret_6h_bps[si] = ret;
            let (on, off) = (DIR_DRIFT_ACTIVATE_BPS, DIR_DRIFT_RELEASE_BPS);
            step_hyst(&mut self.veto_short[si], ret >= on, ret <= off);
            step_hyst(&mut self.veto_long[si], ret <= -on, ret >= -off);
        }
        true
    }

    fn flush_one(&mut self, si: usize, bucket: i64) -> bool {
        let cur_b = self.cur_minute_bucket[si];
        if cur_b == i64::MIN || cur_b >= bucket {
            return false;
        }
        let prev = std::mem::replace(&mut self.cur_mid_e8[si], 0);
        prev > 0 && self.push_closed_minute(si, cur_b, prev)
    }

    pub fn observe_book(&mut self, si: usize, ts_ns: i64, mid_e8: i128) -> bool {
        let bucket = ts_ns / DIR_DRIFT_BUCKET_NS;
        if si >= N_DD || ts_ns < 0 || bucket < self.cur_minute_bucket[si] {
            return false;
        }
        let committed = self.flush_one(si, bucket);
        self.cur_minute_bucket[si] = bucket;
        self.cur_mid_e8[si] = [self.cur_mid_e8[si], mid_e8][usize::from(mid_e8 > 0)];
        committed
    }

    pub fn flush_symbol_before(&mut self, si: usize, ts_ns: i64) {
        if si < N_DD && ts_ns >= 0 {
            let _ = self.flush_one(si, ts_ns / DIR_DRIFT_BUCKET_NS);
        }
    }

    pub fn flush_closed_before(&mut self, ts_ns: i64) {
        if ts_ns >= 0 {
            (0..N_DD).for_each(|si| self.flush_symbol_before(si, ts_ns));
        }
    }

    #[must_use]
    pub const fn is_side_vetoed(&self, si: usize, side: Side) -> bool {
        si < N_DD && [self.veto_long[si], self.veto_short[si]][!matches!(side, Side::Long) as usize]
    }

    #[must_use]
    pub const fn sample_count(&self, si: usize) -> usize {
        [0, self.len[si] as usize][(si < N_DD) as usize]
    }

    #[must_use]
    pub const fn last_ret_6h_bps(&self, si: usize) -> i128 {
        [0, self.last_ret_6h_bps[si]][(si < N_DD) as usize]
    }
}

/// Per-side unrealized-heat hysteresis state (halves entry clip without binary veto).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct HeatHalfclipState {
    pub heat_long: bool,
    pub heat_short: bool,
}

impl HeatHalfclipState {
    pub fn update_side(&mut self, side: Side, sum_upnl_e8: i128, w_op_e8: i128) -> bool {
        let slot = match side {
            Side::Long => &mut self.heat_long,
            Side::Short => &mut self.heat_short,
        };
        if w_op_e8 <= 0 {
            *slot = false;
            return false;
        }
        let lhs = sum_upnl_e8.saturating_mul(10_000);
        let (w_on, w_off) = (
            w_op_e8.saturating_mul(HEAT_ACTIVATE_NEG_BPS),
            w_op_e8.saturating_mul(HEAT_RELEASE_NEG_BPS),
        );
        step_hyst(slot, lhs <= w_on, lhs >= w_off);
        *slot
    }

    #[must_use]
    pub const fn is_active(&self, side: Side) -> bool {
        [self.heat_long, self.heat_short][!matches!(side, Side::Long) as usize]
    }

    #[must_use]
    pub const fn scale_clip_e8(&self, side: Side, base_clip_e8: i128) -> i128 {
        [base_clip_e8, base_clip_e8 / 2][self.is_active(side) as usize]
    }

    pub fn refresh(&mut self, ledger: &PortfolioLedger, books: &BboMap) {
        let ((long_u, short_u), w_op) = (compute_side_upnl_e8(ledger, books), ledger.w_op_e8());
        let _ = self.update_side(Side::Long, long_u, w_op);
        let _ = self.update_side(Side::Short, short_u, w_op);
    }
}

#[must_use]
pub fn compute_side_upnl_e8(ledger: &PortfolioLedger, books: &BboMap) -> (i128, i128) {
    let acc = |(l, s): (i128, i128), p| match ledger.position_mtm_e8(p, books) {
        Ok((_, u)) if p.side == Side::Long => (l.saturating_add(u), s),
        Ok((_, u)) => (l, s.saturating_add(u)),
        Err(_) => (l, s),
    };
    ledger.positions.values().fold((0, 0), acc)
}

pub(crate) fn try_trigger_cpe_1hz(
    arm: &mut ArmRuntime,
    sym: &str,
    mark_px_e8: i64,
    ts: Ts,
    ring: &[FlightSample1s; FLIGHT_RING_SECS],
) -> bool {
    let skip = !arm.policy.uses_cpe_combo_1hz()
        || arm.taker_sent.contains(sym)
        || arm.pruning.is_emergency_sent(sym)
        || arm.is_flushing(sym);
    let Some(p) = (!skip).then(|| arm.ledger.positions.get(sym)).flatten() else {
        return false;
    };
    let (side, qty, epx) = (p.side, p.qty_e8, p.entry_px_e8);
    let ret = ret_bps(side, epx, mark_px_e8);
    let ok = mark_px_e8 > 0 && epx > 0 && qty > 0 && ret.is_finite();
    if !ok || (-ret).max(0.0) < NEAR_LIQ_10PCT_MAE_BPS || !eval_cpe_combo_1hz(ring, side, ts.0) {
        return false;
    }
    let _ = arm.fifo.cancel_all_for_symbol(sym, false, ts.0, ts.1);
    let _ = arm.fifo.cancel_all_for_symbol(sym, true, ts.0, ts.1);
    arm.green_tp.remove(sym);
    let ord = (opp(side), qty, ExitReason::CpeCombo1Hz);
    submit_taker_close(&mut arm.fifo, &mut arm.taker_sent, sym, ord, ts);
    true
}

pub(crate) fn evaluate_s01_entry_veto(
    arm: &mut ArmRuntime,
    s: &EntrySignal,
    slots: (usize, usize),
    (cool, storm, dir_drift, si): (bool, bool, bool, usize),
    reg: &SpecRegistry,
) -> Option<Option<EntryVetoOutcome>> {
    use VetoLayer::*;
    let pol = arm.policy;
    let sig_bad = |m: f64| !s.sigma_60s_bps.is_finite() || s.sigma_60s_bps > m;
    let res = pol.check_entry(s, slots.0, slots.1, cool);
    let dd = pol.uses_dir_drift_6h() && dir_drift;
    let m = arm.extra6_mask;
    let cap = pol.max_extra6_slots().filter(|_| m.contains(si));
    let e6 = cap.is_some_and(|c| count_masked_slots(m, &arm.ledger, &arm.fifo, reg) >= c);
    let (layer, is_imbalance_penalty) = match res {
        Err(e) if e.layer != SlotCap => Some((e.layer, e.is_imbalance_penalty)),
        _ if pol.max_entry_sigma_60s_bps().is_some_and(sig_bad) => Some((VolCap, false)),
        _ if dd => Some((DirDrift, false)),
        _ if storm && (res.is_ok() || !cool) => Some((StormShield, false)),
        Err(e) => Some((e.layer, e.is_imbalance_penalty)),
        Ok(()) if e6 => Some((SlotCap, false)),
        Ok(()) => None,
    }?;
    let veto = EntryVeto {
        layer,
        is_imbalance_penalty,
    };
    arm.ledger.veto_breakdown.increment(layer);
    arm.ledger.veto_breakdown.imbalance_penalty += u64::from(is_imbalance_penalty);
    Some(classify_entry_veto_err(pol, s, slots, cool, veto))
}

pub(crate) fn submit_s01_entry(
    arm: &mut ArmRuntime,
    s: &EntrySignal,
    sp: &InstrumentSpecE8,
    (ts, sb, books): (Ts, f64, &BboMap),
    (pm, nl, ns, open): (i128, usize, usize, usize),
) {
    arm.update_heat(books);
    let (pol, l) = (arm.policy, &mut arm.ledger);
    let (free, base_clip) = (l.free_wallet_e8(pm), l.effective_clip_e8());
    let target_clip = arm.heat.scale_clip_e8(s.side, base_clip);
    let clip_ok = passes_min_entry_clip(free, target_clip, pol.min_entry_clip_ratio());
    match compute_entry_order(s, sp, free, target_clip, clip_ok) {
        None => {}
        Some(Err(())) => l.skipped_min_notional_count += 1,
        Some(Ok((px, q, ord_not))) => {
            let _ = put_order(&mut arm.fifo, &s.symbol, (s.side, px, q), None, ts);
            let meta = ((nl as i64) - (ns as i64), open, ts.0, ord_not);
            arm.forensics.record_entry_micro(s, sp, sb, meta);
        }
    }
}
