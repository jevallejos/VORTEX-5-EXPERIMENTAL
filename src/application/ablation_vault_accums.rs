use crate::application::ablation_metrics::RingQuantileBuffer;
use crate::application::ablation_telemetry::ClosedTradeRecord;

/// Streaming per-tier fill-ratio quantile & stub/full-fill accumulator.
#[derive(Clone, Debug, Default)]
pub struct FillRatioAccum {
    pub trades: u64,
    pub sum: f64,
    pub quantiles: RingQuantileBuffer,
    pub stub_fills_lt_15pct: u64,
    pub full_fills_ge_99pct: u64,
}

impl FillRatioAccum {
    pub fn record(&mut self, fill_ratio: f64) {
        let fr = if fill_ratio.is_finite() {
            fill_ratio
        } else {
            0.0
        };
        self.trades += 1;
        self.sum += fr;
        self.quantiles.push(fr);
        self.stub_fills_lt_15pct += u64::from(fr < 0.15);
        self.full_fills_ge_99pct += u64::from(fr >= 0.99);
    }

    #[must_use]
    pub fn mean(&self) -> f64 {
        if self.trades == 0 {
            0.0
        } else {
            self.sum / (self.trades as f64)
        }
    }
}

/// Streaming per-symbol realized PnL, fee, funding, and stub-fill accumulator.
#[derive(Clone, Debug, Default)]
pub struct SymbolTradeAccum {
    pub trades: u64,
    pub wins: u64,
    pub losses: u64,
    pub gross_e8: i128,
    pub fees_e8: i128,
    pub funding_e8: i128,
    pub net_e8: i128,
    pub stub_fills: u64,
    pub fill_sum: f64,
}

impl SymbolTradeAccum {
    pub fn record(&mut self, r: &ClosedTradeRecord, is_stub: bool, fill_ratio: f64) {
        self.trades += 1;
        self.wins += u64::from(r.net_e8 > 0);
        self.losses += u64::from(r.net_e8 <= 0);
        self.gross_e8 = self.gross_e8.saturating_add(r.gross_e8);
        self.fees_e8 = self.fees_e8.saturating_add(r.fees_e8);
        self.funding_e8 = self.funding_e8.saturating_add(r.funding_e8);
        self.net_e8 = self.net_e8.saturating_add(r.net_e8);
        self.stub_fills += u64::from(is_stub);
        if fill_ratio.is_finite() {
            self.fill_sum += fill_ratio;
        }
    }

    #[must_use]
    pub fn mean_fill_ratio(&self) -> f64 {
        if self.trades == 0 {
            0.0
        } else {
            self.fill_sum / (self.trades as f64)
        }
    }
}
