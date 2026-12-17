use std::collections::VecDeque;

use crate::application::ablation_telemetry::ClosedTradeRecord;
use crate::application::ablation_vault_types::VaultEventRecord;
use crate::domain::signals::ablation_types::{ArmId, CapitalTier};
use crate::domain::types::{Side, BPS_PER_UNIT};

pub const MARKOUT_QUEUE_CAP: usize = 8192;
pub const MARKOUT_HORIZONS_NS: [i64; 4] =
    [1_000_000_000, 5_000_000_000, 15_000_000_000, 60_000_000_000];

/// Closed-trade markout tracking item waiting for 1s, 5s, 15s, and 60s book midpoints.
#[derive(Clone, Debug)]
pub struct PendingTradeMarkout {
    pub sym_idx: usize,
    pub arm: ArmId,
    pub tier: CapitalTier,
    pub trade_id: u64,
    pub symbol: String,
    pub side: Side,
    pub ref_ts_ns: i64,
    pub ref_px_e8: i64,
    pub horizons: [Option<f64>; 4],
}

impl PendingTradeMarkout {
    #[must_use]
    pub fn new(sym_idx: usize, trade_id: u64, rec: &ClosedTradeRecord, ref_ts_ns: i64) -> Self {
        Self {
            sym_idx,
            arm: rec.arm,
            tier: rec.tier,
            trade_id,
            symbol: rec.symbol.clone(),
            side: rec.side,
            ref_ts_ns,
            ref_px_e8: rec.markout_ref_px_e8(),
            horizons: [None; 4],
        }
    }

    fn into_event(self, ts_ns: i64, completed: bool) -> VaultEventRecord {
        VaultEventRecord::MarkoutUpdate {
            ts_ns,
            arm: self.arm,
            tier: self.tier,
            trade_id: self.trade_id,
            symbol: self.symbol,
            side: self.side,
            ref_ts_ns: self.ref_ts_ns,
            ref_px_e8: self.ref_px_e8,
            markout_1s_bps: self.horizons[0],
            markout_5s_bps: self.horizons[1],
            markout_15s_bps: self.horizons[2],
            markout_60s_bps: self.horizons[3],
            completed,
        }
    }
}

/// Bounded per-arm queue resolving multi-horizon markout updates without lookahead.
#[derive(Clone, Debug, Default)]
pub struct TradeMarkoutQueue {
    queue: VecDeque<PendingTradeMarkout>,
}

impl TradeMarkoutQueue {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Enqueues a closed trade, emitting the evicted front item as incomplete if full.
    pub fn push(&mut self, item: PendingTradeMarkout) -> Option<VaultEventRecord> {
        let evicted = if self.queue.len() >= MARKOUT_QUEUE_CAP {
            let ev_ts = item.ref_ts_ns;
            self.queue.pop_front().map(|old| {
                let ts = ev_ts.max(old.ref_ts_ns);
                old.into_event(ts, false)
            })
        } else {
            None
        };
        self.queue.push_back(item);
        evicted
    }

    /// Enqueues a closed trade if operable, returning any evicted incomplete entry.
    pub fn push_closed(
        &mut self,
        sym_idx: Option<usize>,
        trade_id: u64,
        rec: &ClosedTradeRecord,
        ref_ts_ns: i64,
    ) -> Option<VaultEventRecord> {
        let si = sym_idx?;
        self.push(PendingTradeMarkout::new(si, trade_id, rec, ref_ts_ns))
    }

    /// Advances unelapsed horizons for `sym_idx` using `mid_e8` at `now_ns` and drains completed items.
    pub fn on_book_mid(
        &mut self,
        sym_idx: usize,
        mid_e8: i64,
        now_ns: i64,
    ) -> Vec<VaultEventRecord> {
        if mid_e8 <= 0 || self.queue.is_empty() {
            return Vec::new();
        }
        let mut any_done = false;
        for item in &mut self.queue {
            if item.sym_idx == sym_idx && item.ref_px_e8 > 0 {
                let mk = item.side.sign_f64()
                    * ((i128::from(mid_e8) - i128::from(item.ref_px_e8)) as f64
                        / (item.ref_px_e8 as f64))
                    * BPS_PER_UNIT;
                if mk.is_finite() {
                    for (h, &win) in MARKOUT_HORIZONS_NS.iter().enumerate() {
                        if item.horizons[h].is_none()
                            && now_ns.saturating_sub(item.ref_ts_ns) >= win
                        {
                            item.horizons[h] = Some(mk);
                        }
                    }
                }
            }
            if item.horizons.iter().all(Option::is_some) {
                any_done = true;
            }
        }
        if !any_done {
            return Vec::new();
        }
        let mut completed = Vec::new();
        let n = self.queue.len();
        for _ in 0..n {
            if let Some(item) = self.queue.pop_front() {
                if item.horizons.iter().all(Option::is_some) {
                    completed.push(item.into_event(now_ns, true));
                } else {
                    self.queue.push_back(item);
                }
            }
        }
        if self.queue.is_empty() && self.queue.capacity() > 1024 {
            self.queue.shrink_to(256);
        }
        completed
    }

    /// Drains all remaining items at EOF, leaving unelapsed horizons as `None` (`null` in JSON).
    pub fn drain_eof(&mut self, eof_ts_ns: i64) -> Vec<VaultEventRecord> {
        let old = std::mem::take(&mut self.queue);
        let mut out = Vec::with_capacity(old.len());
        for item in old {
            let completed = item.horizons.iter().all(Option::is_some);
            out.push(item.into_event(eof_ts_ns, completed));
        }
        out
    }
}
