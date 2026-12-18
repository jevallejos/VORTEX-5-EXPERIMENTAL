//! Sprint #01 causal microstructure entry, queue-realism, and host-RSS sensors (zero-alloc hot path).

use serde::{Deserialize, Serialize};

use crate::application::ablation_telemetry::OpenPosition;
use crate::domain::signals::ablation_signals::SymbolMicroState;
use crate::domain::types::{Side, SCALE_E8};

/// Causal entry-time L1/basis/OFI/Hawkes/spread microstructure snapshot (`32 B <= 48 B`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct EntryMicroSnap {
    pub entry_bid_l1_e8: i64,
    pub entry_ask_l1_e8: i64,
    pub entry_basis_bps: f32,
    pub entry_ofi_10s: f32,
    pub entry_hawkes_rho: f32,
    pub entry_spread_bps: f32,
}
const _: () = assert!(std::mem::size_of::<EntryMicroSnap>() <= 48);

/// Entry queue fill realism metrics (`12 B`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct QueueFillRealism {
    pub queue_wait_ms: u32,
    pub l1_ratio_at_fill: f32,
    pub partial_fills: u16,
}
const _: () = assert!(std::mem::size_of::<QueueFillRealism>() == 12);

#[inline]
fn fin_f32(v: f64) -> f32 {
    if v.is_finite() {
        let f = v as f32;
        if f.is_finite() {
            return f;
        }
    }
    0.0
}

#[inline]
fn fin_f32_direct(v: f32) -> f32 {
    if v.is_finite() {
        v
    } else {
        0.0
    }
}

#[inline]
fn notional_e8(px_e8: i64, qty_e8: i64) -> i64 {
    if px_e8 <= 0 || qty_e8 <= 0 {
        return 0;
    }
    let raw = i128::from(px_e8).saturating_mul(i128::from(qty_e8)) / SCALE_E8;
    raw.clamp(0, i128::from(i64::MAX)) as i64
}

/// Captures entry-time microstructure telemetry from `SymbolMicroState` at `ts_ns`.
#[must_use]
pub fn capture_entry_micro_snap(st: Option<&SymbolMicroState>, ts_ns: i64) -> EntryMicroSnap {
    let Some(s) = st else {
        return EntryMicroSnap::default();
    };
    let (entry_bid_l1_e8, entry_ask_l1_e8) = s.latest_bbo().map_or((0, 0), |(bp, ap, bq, aq)| {
        (notional_e8(bp, bq), notional_e8(ap, aq))
    });
    EntryMicroSnap {
        entry_bid_l1_e8,
        entry_ask_l1_e8,
        entry_basis_bps: fin_f32_direct(s.last_basis_bps()),
        entry_ofi_10s: fin_f32(s.ofi_10s_at(ts_ns)),
        entry_hawkes_rho: fin_f32(s.hawkes_rho_at(ts_ns)),
        entry_spread_bps: fin_f32(s.spread_bps()),
    }
}

/// Computes `fill_qty / l1_qty` on the entry side (`0.0` on missing BBO or zero depth).
#[must_use]
pub fn compute_l1_ratio_at_fill(
    side: Side,
    fill_qty_e8: i64,
    bbo: Option<(i64, i64, i64, i64)>,
) -> f32 {
    if fill_qty_e8 <= 0 {
        return 0.0;
    }
    let Some((_, _, bq, aq)) = bbo else {
        return 0.0;
    };
    let l1_qty = match side {
        Side::Long => bq,
        Side::Short => aq,
    };
    if l1_qty <= 0 {
        return 0.0;
    }
    fin_f32((fill_qty_e8 as f64) / (l1_qty as f64))
}

/// Records BV-03 entry microstructure snapshot and BV-05 queue realism onto `OpenPosition`.
pub fn apply_entry_fill_sensors(
    pos: &mut OpenPosition,
    first: bool,
    fill_side: Side,
    fill_qty_e8: i64,
    queue_wait_ms: u32,
    st: Option<&SymbolMicroState>,
    fill_ts_ns: i64,
) {
    if first {
        pos.entry_snap = capture_entry_micro_snap(st, fill_ts_ns);
        pos.queue_realism.queue_wait_ms = queue_wait_ms;
        pos.queue_realism.l1_ratio_at_fill = compute_l1_ratio_at_fill(
            fill_side,
            fill_qty_e8,
            st.and_then(SymbolMicroState::latest_bbo),
        );
        pos.queue_realism.partial_fills = 1;
    } else {
        pos.queue_realism.partial_fills = pos.queue_realism.partial_fills.saturating_add(1);
    }
}

/// Parses resident RSS KiB (`resident_pages * 4`) from `/proc/self/statm` bytes without allocating.
#[must_use]
pub fn parse_statm_resident_kib(bytes: &[u8]) -> u64 {
    let mut idx = 0usize;
    let len = bytes.len();
    while idx < len && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    while idx < len && !bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    while idx < len && bytes[idx].is_ascii_whitespace() {
        idx += 1;
    }
    let start = idx;
    let mut pages = 0u64;
    while idx < len && bytes[idx].is_ascii_digit() {
        let digit = u64::from(bytes[idx] - b'0');
        pages = match pages.checked_mul(10).and_then(|v| v.checked_add(digit)) {
            Some(v) => v,
            None => return 0,
        };
        idx += 1;
    }
    if idx == start || (idx < len && !bytes[idx].is_ascii_whitespace()) {
        return 0;
    }
    pages.saturating_mul(4)
}

/// Reads current process resident set size in KiB from `/proc/self/statm` (0 heap allocs; 0 on non-Linux).
#[cfg(target_os = "linux")]
#[must_use]
pub fn read_engine_rss_kib() -> u64 {
    use std::io::Read;
    let Ok(mut file) = std::fs::File::open("/proc/self/statm") else {
        return 0;
    };
    let mut buf = [0u8; 128];
    let Ok(n) = file.read(&mut buf) else {
        return 0;
    };
    parse_statm_resident_kib(&buf[..n])
}

/// Reads current process resident set size in KiB (`0` on non-Linux targets).
#[cfg(not(target_os = "linux"))]
#[must_use]
pub const fn read_engine_rss_kib() -> u64 {
    0
}
