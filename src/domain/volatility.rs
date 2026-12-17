use serde::{Deserialize, Serialize};

use crate::domain::error::DomainError;

/// Computes the per-bar Garman-Klass range variance with strict OHLC validation.
/// Returns exact `0.0` on flat bars (`O == H == L == C`) and clamps tiny numerical
/// overshoot via `.max(0.0)`.
pub fn garman_klass_var(open: f64, high: f64, low: f64, close: f64) -> Result<f64, DomainError> {
    if !open.is_finite() || !high.is_finite() || !low.is_finite() || !close.is_finite() {
        return Err(DomainError::NonFiniteValue("garman_klass_ohlc"));
    }
    if open <= 0.0 || low <= 0.0 || close <= 0.0 || high < open.max(close) || low > open.min(close)
    {
        return Err(DomainError::InvalidCandle(format!(
            "invalid OHLC for Garman-Klass: O={open}, H={high}, L={low}, C={close}"
        )));
    }
    if open == high && high == low && low == close {
        return Ok(0.0);
    }
    let hl = (high / low).ln();
    let co = (close / open).ln();
    let gk_coeff = 2.0 * core::f64::consts::LN_2 - 1.0;
    let var = (0.5 * hl * hl - gk_coeff * co * co).max(0.0);
    if !var.is_finite() {
        return Err(DomainError::NonFiniteValue("garman_klass_var"));
    }
    Ok(var)
}

/// Computes the per-bar Garman-Klass volatility (`sqrt(garman_klass_var)`).
pub fn garman_klass_vol(open: f64, high: f64, low: f64, close: f64) -> Result<f64, DomainError> {
    let var = garman_klass_var(open, high, low, close)?;
    let vol = var.sqrt();
    if !vol.is_finite() {
        return Err(DomainError::NonFiniteValue("garman_klass_vol"));
    }
    Ok(vol)
}

/// Causal EWMA estimator of Garman-Klass variance with explicit `span_bars` and
/// `days_per_year` (no implicit annualization constants).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CausalGkEwma {
    span_bars: usize,
    days_per_year: f64,
    alpha: f64,
    ewma_var: Option<f64>,
    bars_seen: usize,
}

impl CausalGkEwma {
    /// Constructs a causal Garman-Klass EWMA tracker for a given bar span and
    /// explicit annualization factor `days_per_year > 0.0`.
    pub fn new(span_bars: usize, days_per_year: f64) -> Result<Self, DomainError> {
        if span_bars == 0 {
            return Err(DomainError::InvalidStatParam("gk_ewma_span_bars"));
        }
        if !days_per_year.is_finite() || days_per_year <= 0.0 {
            return Err(DomainError::InvalidStatParam("gk_ewma_days_per_year"));
        }
        let alpha = 2.0 / ((span_bars as f64) + 1.0);
        Ok(Self {
            span_bars,
            days_per_year,
            alpha,
            ewma_var: None,
            bars_seen: 0,
        })
    }

    /// Updates the EWMA variance causally with one validated OHLC bar and returns
    /// the annualized Garman-Klass volatility `sqrt(ewma_var * days_per_year)`.
    pub fn update(
        &mut self,
        open: f64,
        high: f64,
        low: f64,
        close: f64,
    ) -> Result<f64, DomainError> {
        let bar_var = garman_klass_var(open, high, low, close)?;
        let next_var = match self.ewma_var {
            None => bar_var,
            Some(prev) => ((1.0 - self.alpha) * prev + self.alpha * bar_var).max(0.0),
        };
        if !next_var.is_finite() {
            return Err(DomainError::NonFiniteValue("gk_ewma_var"));
        }
        let ann_vol = (next_var * self.days_per_year).sqrt();
        if !ann_vol.is_finite() {
            return Err(DomainError::NonFiniteValue("gk_ewma_ann_vol"));
        }
        self.ewma_var = Some(next_var);
        self.bars_seen += 1;
        Ok(ann_vol)
    }

    #[must_use]
    pub const fn current_var(&self) -> Option<f64> {
        self.ewma_var
    }

    #[must_use]
    pub fn current_bar_vol(&self) -> Option<f64> {
        self.ewma_var.map(f64::sqrt)
    }

    #[must_use]
    pub fn current_ann_vol(&self) -> Option<f64> {
        self.ewma_var.map(|var| (var * self.days_per_year).sqrt())
    }

    #[must_use]
    pub const fn span_bars(&self) -> usize {
        self.span_bars
    }

    #[must_use]
    pub const fn days_per_year(&self) -> f64 {
        self.days_per_year
    }

    #[must_use]
    pub const fn alpha(&self) -> f64 {
        self.alpha
    }

    #[must_use]
    pub const fn bars_seen(&self) -> usize {
        self.bars_seen
    }

    #[must_use]
    pub const fn is_warmed_up(&self) -> bool {
        self.bars_seen >= self.span_bars
    }
}
