use std::{fs::File, io::BufWriter};

use serde::{ser::SerializeStruct, Deserialize, Serialize};

use crate::application::{ablation_io::*, ablation_vault_events::*};
use crate::domain::{error::DomainError, signals::ablation_types::ArmId, types::*};

pub const MAX_TRACKED_SYMS: usize = 24;
pub const POST_CLOSE_RING_CAP: usize = 2048;
const RING_MASK: usize = POST_CLOSE_RING_CAP - 1;
const S: i64 = 1_000_000_000;
pub const POST_CLOSE_HORIZONS_NS: [i64; 5] = [15 * S, 30 * S, 60 * S, 180 * S, 300 * S];
const CORR_WINDOW_NS: i64 = 60 * S;
const BIT_HAS_P8_TS: u8 = 0x40;
const BIT_ACTIVE: u8 = 0x80;
const _: () = assert!(POST_CLOSE_RING_CAP.is_power_of_two());

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitFirst {
    Up,
    Down,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PostCloseSlot {
    pub close_ts_ns: i64,
    pub trade_id: u64,
    pub ref_px_e8: i64,
    pub mo_bps: [f64; 5],
    pub post_mfe_bps: f64,
    pub post_mae_bps: f64,
    pub hit_p8_ts_ms: u32,
    pub tier_usd: u32,
    pub arm_idx: u8,
    pub sym_idx: u8,
    pub side_u8: u8,
    pub done_mask: u8,
    pub barriers: u8,
    pub _pad: [u8; 3],
}
const _: () = assert!(std::mem::size_of::<PostCloseSlot>() == 96);

impl PostCloseSlot {
    pub const fn is_active(&self) -> bool {
        (self.barriers & BIT_ACTIVE) != 0
    }
    pub const fn side(&self) -> Side {
        [Side::Long, Side::Short][(self.side_u8 != 0) as usize]
    }
    pub fn mo_opt(&self, i: usize) -> Option<f64> {
        (i < 5 && (self.done_mask & (1u8 << i)) != 0).then_some(self.mo_bps[i])
    }
    pub fn p8_ts_ms_opt(&self) -> Option<u64> {
        ((self.barriers & BIT_HAS_P8_TS) != 0).then_some(u64::from(self.hit_p8_ts_ms))
    }
    pub fn hit_opt(&self, sh: u8) -> Option<HitFirst> {
        let i = ((self.barriers >> sh) & 3) as usize;
        [None, Some(HitFirst::Up), Some(HitFirst::Down)]
            .get(i)
            .copied()
            .flatten()
    }
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    fn set_barrier(&mut self, sh: u8, up: f64, dn: f64, mk: f64) -> bool {
        if ((self.barriers >> sh) & 3) != 0 || (mk < up && mk > dn) {
            return false;
        }
        self.barriers |= ([1, 2][usize::from(mk <= dn)]) << sh;
        true
    }

    fn step_mid(&mut self, mid_e8: i64, now: i64) -> Option<Self> {
        if !self.is_active() || now < self.close_ts_ns || self.ref_px_e8 <= 0 {
            return None;
        }
        let diff = (i128::from(mid_e8) - i128::from(self.ref_px_e8)) as f64;
        let mk = self.side().sign_f64() * (diff / (self.ref_px_e8 as f64)) * BPS_PER_UNIT;
        if !mk.is_finite() {
            return None;
        }
        let el = now.saturating_sub(self.close_ts_ns);
        (self.post_mfe_bps, self.post_mae_bps) =
            (self.post_mfe_bps.max(mk), self.post_mae_bps.min(mk));
        if self.set_barrier(0, 8.0, -10.0, mk) {
            self.barriers |= BIT_HAS_P8_TS;
            self.hit_p8_ts_ms = (el / 1_000_000).clamp(0, i64::from(u32::MAX)) as u32;
        }
        if el <= CORR_WINDOW_NS {
            self.set_barrier(2, 15.0, -5.0, mk);
            self.set_barrier(4, 15.0, -8.0, mk);
        }
        for (h, &win) in POST_CLOSE_HORIZONS_NS.iter().enumerate() {
            let bit = 1u8 << h;
            if (self.done_mask & bit) == 0 && el >= win {
                (self.mo_bps[h], self.done_mask) = (mk, self.done_mask | bit);
            }
        }
        (self.done_mask == 0x1F).then(|| std::mem::take(self))
    }

    #[must_use]
    pub fn to_vault_event(&self, a: ArmId, sym: String, ts: i64, ok: bool) -> VaultEventRecord {
        VaultEventRecord::from_post_close(a, sym, ts, self, ok)
    }
}

struct SymbolRing {
    slots: Box<[PostCloseSlot]>,
    head: u64,
    tail: u64,
}

/// Per-symbol bounded O(1)-RAM post-close excursion and first-passage barrier tracker.
pub struct PostCloseTracker {
    rings: Box<[SymbolRing]>,
}

impl PostCloseTracker {
    #[must_use]
    pub fn new() -> Self {
        let slots = || vec![PostCloseSlot::default(); POST_CLOSE_RING_CAP].into_boxed_slice();
        let mut r = Vec::with_capacity(MAX_TRACKED_SYMS);
        for _ in 0..MAX_TRACKED_SYMS {
            r.push(SymbolRing {
                slots: slots(),
                head: 0,
                tail: 0,
            });
        }
        Self {
            rings: r.into_boxed_slice(),
        }
    }

    pub fn push_slot(
        &mut self,
        meta: (u8, usize, u32),
        tid: u64,
        sd: Side,
        ts: i64,
        px: i64,
    ) -> Option<PostCloseSlot> {
        let (arm_idx, si, tier_usd) = meta;
        if si >= MAX_TRACKED_SYMS || px <= 0 {
            return None;
        }
        let ring = &mut self.rings[si];
        let mut ev = None;
        if ring.tail.saturating_sub(ring.head) >= POST_CLOSE_RING_CAP as u64 {
            let old = std::mem::take(&mut ring.slots[(ring.head as usize) & RING_MASK]);
            ring.head = ring.head.saturating_add(1);
            ev = old.is_active().then_some(old);
        }
        let s = &mut ring.slots[(ring.tail as usize) & RING_MASK];
        *s = PostCloseSlot::default();
        (s.close_ts_ns, s.trade_id, s.ref_px_e8, s.tier_usd) = (ts, tid, px, tier_usd);
        (s.arm_idx, s.sym_idx, s.side_u8, s.barriers) =
            (arm_idx, si as u8, u8::from(sd != Side::Long), BIT_ACTIVE);
        ring.tail = ring.tail.saturating_add(1);
        ev
    }

    pub fn on_book_mid<F: FnMut(&PostCloseSlot, i64, bool) -> Result<(), DomainError>>(
        &mut self,
        si: usize,
        mid_e8: i64,
        now: i64,
        mut emit: F,
    ) -> Result<(), DomainError> {
        if si >= MAX_TRACKED_SYMS || mid_e8 <= 0 {
            return Ok(());
        }
        let ring = &mut self.rings[si];
        for seq in ring.head..ring.tail {
            if let Some(done) = ring.slots[(seq as usize) & RING_MASK].step_mid(mid_e8, now) {
                emit(&done, now, true)?;
            }
        }
        while ring.head < ring.tail && !ring.slots[(ring.head as usize) & RING_MASK].is_active() {
            ring.head = ring.head.saturating_add(1);
        }
        Ok(())
    }

    pub fn drain_eof<F: FnMut(&PostCloseSlot, i64, bool) -> Result<(), DomainError>>(
        &mut self,
        eof_ns: i64,
        mut emit: F,
    ) -> Result<(), DomainError> {
        for ring in self.rings.iter_mut() {
            for seq in ring.head..ring.tail {
                let s = &mut ring.slots[(seq as usize) & RING_MASK];
                if s.is_active() {
                    let done = std::mem::take(s);
                    emit(&done, eof_ns.max(done.close_ts_ns), done.done_mask == 0x1F)?;
                }
            }
            (ring.head, ring.tail) = (0, 0);
        }
        Ok(())
    }
}

impl Default for PostCloseTracker {
    fn default() -> Self {
        Self::new()
    }
}

struct TierStr(u32);
impl Serialize for TierStr {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            100 => s.serialize_str("Tier100"),
            200 => s.serialize_str("Tier200"),
            1000 => s.serialize_str("Tier1000"),
            2000 => s.serialize_str("Tier2000"),
            other => s.collect_str(&format_args!("Tier{other}")),
        }
    }
}

struct PostCloseEventRef<'a> {
    event_type: &'static str,
    ts_ns: i64,
    arm: ArmId,
    tier: TierStr,
    symbol: &'a str,
    slot: &'a PostCloseSlot,
    completed: bool,
}

impl Serialize for PostCloseEventRef<'_> {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        let s = self.slot;
        let mut m = ser.serialize_struct("PostCloseUpdate", 21)?;
        m.serialize_field("event_type", self.event_type)?;
        m.serialize_field("ts_ns", &self.ts_ns)?;
        m.serialize_field("arm", &self.arm)?;
        m.serialize_field("tier", &self.tier)?;
        m.serialize_field("trade_id", &s.trade_id)?;
        m.serialize_field("symbol", self.symbol)?;
        m.serialize_field("side", &s.side())?;
        m.serialize_field("ref_ts_ns", &s.close_ts_ns)?;
        m.serialize_field("ref_px_e8", &s.ref_px_e8)?;
        m.serialize_field("post_mfe_bps", &s.post_mfe_bps)?;
        m.serialize_field("post_mae_bps", &s.post_mae_bps)?;
        m.serialize_field("mo_15s_bps", &s.mo_opt(0))?;
        m.serialize_field("mo_30s_bps", &s.mo_opt(1))?;
        m.serialize_field("mo_60s_bps", &s.mo_opt(2))?;
        m.serialize_field("mo_180s_bps", &s.mo_opt(3))?;
        m.serialize_field("mo_300s_bps", &s.mo_opt(4))?;
        m.serialize_field("hit_maker_p8", &s.hit_opt(0))?;
        m.serialize_field("hit_p8_ts_ms", &s.p8_ts_ms_opt())?;
        m.serialize_field("hit_corr_m5_p15", &s.hit_opt(2))?;
        m.serialize_field("hit_corr_m8_p15", &s.hit_opt(4))?;
        m.serialize_field("completed", &self.completed)?;
        m.end()
    }
}

pub fn write_post_close_slot(
    w: &mut BufWriter<File>,
    arm: ArmId,
    symbol: &str,
    s: &PostCloseSlot,
    ts_ns: i64,
    completed: bool,
) -> Result<(), DomainError> {
    let ev = PostCloseEventRef {
        event_type: "post_close_update",
        ts_ns,
        arm,
        tier: TierStr(s.tier_usd),
        symbol,
        slot: s,
        completed,
    };
    write_jsonl_buffered(w, &ev, "post_close")
}
