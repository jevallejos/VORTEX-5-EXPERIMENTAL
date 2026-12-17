use serde::{Deserialize, Serialize};

use crate::application::ablation_post_close::MAX_TRACKED_SYMS;
use crate::domain::arms::{
    common_layers::{V13_MAX_DIR_IMBALANCE, V13_MAX_SAME_SIDE_SLOTS},
    ArmPolicy, EntryVeto,
};
use crate::domain::signals::ablation_types::{
    ArmId, CapitalTier, EntrySignal, VetoLayer, MAX_LONG_SLOTS, MAX_SHORT_SLOTS, MAX_TOTAL_SLOTS,
};
use crate::domain::types::Side;

pub const SHIELD_MAX_ARMS: usize = 16;
pub const SHIELD_DEDUP_WINDOW_NS: i64 = 60_000_000_000;
const SHIELD_DEDUP_LEN: usize = SHIELD_MAX_ARMS * MAX_TRACKED_SYMS * 2 * 2;

/// Volatility/storm shield layer that blocked an entry signal.
#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShieldVetoLayer {
    StormShield,
    VolCap,
}

/// Telemetry payload for an entry vetoed by StormShield or VolCap.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ShieldVetoInfo {
    pub layer: ShieldVetoLayer,
    pub mid_e8: i64,
    pub sigma_60s_bps: f64,
    pub spread_bps: f64,
}

/// Telemetry payload for an entry vetoed by slot or side capacity limits.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct SlotVetoInfo {
    pub veto_kind: &'static str,
    pub mid_e8: i64,
    pub sigma_60s_bps: f64,
    pub score_3f: f64,
    pub open_slots: usize,
    pub open_same_side: usize,
}

/// Classified entry veto outcome routed to slot-veto or shield-veto telemetry.
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum EntryVetoOutcome {
    Slot(SlotVetoInfo),
    Shield(ShieldVetoInfo),
}

fn fin(v: f64) -> f64 {
    [0.0, v][usize::from(v.is_finite())]
}

fn mid_e8(s: &EntrySignal) -> i64 {
    ((i128::from(s.bid_e8) + i128::from(s.ask_e8)) / 2) as i64
}

/// Classifies a `SlotCap` entry veto into `"slot_cap"` or `"side_cap"` telemetry when eligible.
#[must_use]
pub fn classify_slot_veto(
    pol: &dyn ArmPolicy,
    s: &EntrySignal,
    (nl, ns): (usize, usize),
    cool: bool,
    veto: EntryVeto,
) -> Option<SlotVetoInfo> {
    if cool || veto.layer != VetoLayer::SlotCap || veto.is_imbalance_penalty {
        return None;
    }
    if pol
        .max_entry_sigma_60s_bps()
        .is_some_and(|m| !s.sigma_60s_bps.is_finite() || s.sigma_60s_bps > m)
    {
        return None;
    }
    let (total, is_l, prune) = (
        nl + ns,
        s.side == Side::Long,
        pol.uses_surgical_pruning_v13(),
    );
    let (same, opp) = ([ns, nl][usize::from(is_l)], [nl, ns][usize::from(is_l)]);
    let max_s = if prune {
        V13_MAX_SAME_SIDE_SLOTS
    } else if is_l {
        MAX_LONG_SLOTS
    } else {
        MAX_SHORT_SLOTS
    };
    let imb_cap = prune && (same as isize) - (opp as isize) + 1 > V13_MAX_DIR_IMBALANCE;
    let veto_kind = if total >= MAX_TOTAL_SLOTS {
        "slot_cap"
    } else if same >= max_s || imb_cap {
        "side_cap"
    } else {
        return None;
    };
    Some(SlotVetoInfo {
        veto_kind,
        mid_e8: mid_e8(s),
        sigma_60s_bps: fin(s.sigma_60s_bps),
        score_3f: fin(s.score_3f),
        open_slots: total,
        open_same_side: same,
    })
}

/// Classifies a `StormShield` or `VolCap` veto layer into `ShieldVetoInfo`.
#[must_use]
pub fn classify_shield_veto(vl: VetoLayer, s: &EntrySignal) -> Option<ShieldVetoInfo> {
    let layer = match vl {
        VetoLayer::StormShield => ShieldVetoLayer::StormShield,
        VetoLayer::VolCap => ShieldVetoLayer::VolCap,
        _ => return None,
    };
    Some(ShieldVetoInfo {
        layer,
        mid_e8: mid_e8(s),
        sigma_60s_bps: fin(s.sigma_60s_bps),
        spread_bps: fin(s.spread_bps),
    })
}

/// Classifies a policy `check_entry` error into slot-veto or shield-veto telemetry.
#[must_use]
pub fn classify_entry_veto_err(
    pol: &dyn ArmPolicy,
    s: &EntrySignal,
    slots: (usize, usize),
    cool: bool,
    veto: EntryVeto,
) -> Option<EntryVetoOutcome> {
    classify_slot_veto(pol, s, slots, cool, veto)
        .map(EntryVetoOutcome::Slot)
        .or_else(|| classify_shield_veto(veto.layer, s).map(EntryVetoOutcome::Shield))
}

/// Persisted JSONL telemetry record for a deduplicated shield or vol-cap entry veto.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ShieldVetoRecord {
    pub ts_ns: i64,
    pub arm: ArmId,
    pub tier: CapitalTier,
    pub symbol: String,
    pub side: Side,
    pub layer: ShieldVetoLayer,
    pub mid_e8: i64,
    pub mark_e8: i64,
    pub sigma_60s_bps: f64,
    pub med_4h_bps: f32,
    pub med_2h_bps: f32,
    pub spread_bps: f64,
    pub min_bid_l1_e8: i128,
    pub min_ask_l1_e8: i128,
}

/// Zero-alloc per-(arm, symbol, side, layer) 60s emission deduplicator for shield vetoes.
#[derive(Clone, Debug)]
pub struct ShieldVetoDedup {
    last_ns: [i64; SHIELD_DEDUP_LEN],
}

impl ShieldVetoDedup {
    /// Creates an empty deduplicator with all slots uninitialized (`0`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_ns: [0; SHIELD_DEDUP_LEN],
        }
    }

    /// Returns `true` and records `ts_ns` if this `(arm, symbol, side, layer)` is outside the 60s window.
    pub fn should_emit(
        &mut self,
        arm_idx: usize,
        sym_idx: usize,
        side: Side,
        layer: ShieldVetoLayer,
        ts_ns: i64,
    ) -> bool {
        if arm_idx >= SHIELD_MAX_ARMS || sym_idx >= MAX_TRACKED_SYMS || ts_ns <= 0 {
            return false;
        }
        let sd = usize::from(side != Side::Long);
        let ly = usize::from(layer == ShieldVetoLayer::VolCap);
        let idx = (((arm_idx * MAX_TRACKED_SYMS + sym_idx) * 2 + sd) * 2) + ly;
        let prev = self.last_ns[idx];
        let ok = prev == 0 || ts_ns.saturating_sub(prev) >= SHIELD_DEDUP_WINDOW_NS;
        if ok {
            self.last_ns[idx] = ts_ns;
        }
        ok
    }
}

impl Default for ShieldVetoDedup {
    fn default() -> Self {
        Self::new()
    }
}
