use serde::{Deserialize, Serialize};

use crate::domain::error::DomainError;
use crate::domain::normal_dist::normal_cdf;
use crate::domain::stats::{newey_west, newey_west_lag, welford_mean};

pub const MIN_LEDOIT_WOLF_N: usize = 10;

const PCT_SCALE: f64 = 100.0;
const MIN_CALMAR_DD_PCT: f64 = 1e-12;
const MIN_STD_EPS: f64 = 1e-12;
const ZERO_DELTA_EPS: f64 = 1e-15;

/// Summary metrics derived from a strictly positive equity curve under an explicit
/// `days_per_year` calendar convention.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EquityMetrics {
    pub periods: usize,
    pub days_per_year: f64,
    pub total_return_pct: f64,
    pub cagr_pct: f64,
    pub ann_vol_pct: Option<f64>,
    pub ann_sharpe_raw: Option<f64>,
    pub sortino_raw: Option<f64>,
    pub max_drawdown_pct: f64,
    pub calmar_ratio: Option<f64>,
}

/// Result of the Ledoit-Wolf (2008) HAC asymptotic test for Sharpe ratio difference.
#[derive(Copy, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SharpeDiffTest {
    pub n: usize,
    pub days_per_year: f64,
    pub lag: usize,
    pub sr_strat_raw: f64,
    pub sr_bench_raw: f64,
    pub delta_sr_raw: f64,
    pub sr_strat_ann: f64,
    pub sr_bench_ann: f64,
    pub delta_sr_ann: f64,
    pub se_nw_raw: f64,
    pub se_nw_ann: f64,
    pub t_lw: f64,
    pub p_value_two_sided: f64,
}

fn validate_days_per_year(days_per_year: f64) -> Result<(), DomainError> {
    if !days_per_year.is_finite() || days_per_year <= 0.0 {
        return Err(DomainError::InvalidStatParam("days_per_year"));
    }
    Ok(())
}

/// Computes equity curve performance and tail-risk ratios without implicit calendar assumptions.
pub fn compute_equity_metrics(
    equity_curve: &[f64],
    days_per_year: f64,
) -> Result<EquityMetrics, DomainError> {
    validate_days_per_year(days_per_year)?;
    if equity_curve.len() < 2 {
        return Err(DomainError::InvalidStatParam("equity_curve_len"));
    }

    let periods = equity_curve.len() - 1;
    let mut returns = Vec::with_capacity(periods);
    let (mut peak, mut max_dd, mut prev) = (equity_curve[0], 0.0_f64, equity_curve[0]);
    for (idx, &eq) in equity_curve.iter().enumerate() {
        if !eq.is_finite() {
            return Err(DomainError::NonFiniteValue("equity_curve"));
        }
        if eq <= 0.0 {
            return Err(DomainError::InvalidStatParam("equity_non_positive"));
        }
        if idx > 0 {
            let ret = (eq - prev) / prev;
            if !ret.is_finite() {
                return Err(DomainError::NonFiniteValue("equity_period_return"));
            }
            returns.push(ret);
            peak = peak.max(eq);
            max_dd = max_dd.max((peak - eq) / peak);
            prev = eq;
        }
    }

    let total_ratio = equity_curve[periods] / equity_curve[0];
    let total_return_pct = (total_ratio - 1.0) * PCT_SCALE;
    let cagr_pct = (total_ratio.powf(days_per_year / (periods as f64)) - 1.0) * PCT_SCALE;
    if !total_return_pct.is_finite() || !cagr_pct.is_finite() || !max_dd.is_finite() {
        return Err(DomainError::NonFiniteValue("equity_summary"));
    }

    let mean_r =
        welford_mean(&returns)?.ok_or(DomainError::InvalidStatParam("equity_curve_len"))?;
    let ann_scale = days_per_year.sqrt();
    let (ann_vol_pct, ann_sharpe_raw) = if periods >= 2 {
        let s2 =
            returns.iter().map(|&r| (r - mean_r).powi(2)).sum::<f64>() / ((periods - 1) as f64);
        let std_r = s2.sqrt();
        match (s2.is_finite() && std_r.is_finite(), std_r > MIN_STD_EPS) {
            (true, true) => (
                Some(std_r * ann_scale * PCT_SCALE),
                Some((mean_r / std_r) * ann_scale),
            ),
            (true, false) => (Some(0.0), None),
            (false, _) => (None, None),
        }
    } else {
        (None, None)
    };

    let down_dev =
        (returns.iter().map(|&r| r.min(0.0).powi(2)).sum::<f64>() / (periods as f64)).sqrt();
    let sortino_raw =
        (down_dev.is_finite() && down_dev > 0.0).then_some((mean_r / down_dev) * ann_scale);
    let max_drawdown_pct = max_dd * PCT_SCALE;
    let calmar_ratio = (max_drawdown_pct > MIN_CALMAR_DD_PCT)
        .then_some(cagr_pct / max_drawdown_pct)
        .filter(|v| v.is_finite());

    Ok(EquityMetrics {
        periods,
        days_per_year,
        total_return_pct,
        cagr_pct,
        ann_vol_pct,
        ann_sharpe_raw,
        sortino_raw,
        max_drawdown_pct,
        calmar_ratio,
    })
}

fn mle_moments(values: &[f64]) -> Result<(f64, f64, f64), DomainError> {
    let mean = welford_mean(values)?.ok_or(DomainError::InvalidStatParam("sharpe_diff_min_n"))?;
    let var = values.iter().map(|&r| (r - mean).powi(2)).sum::<f64>() / (values.len() as f64);
    if !var.is_finite() || var <= 0.0 {
        return Err(DomainError::InvalidStatParam("sharpe_diff_zero_variance"));
    }
    Ok((mean, var, var.sqrt()))
}

fn sr_influence(ret: f64, mu: f64, var: f64, sigma: f64) -> f64 {
    let dev = ret - mu;
    dev / sigma - (mu / (2.0 * sigma.powi(3))) * (dev * dev - var)
}

/// Ledoit-Wolf (2008) HAC asymptotic test of `H0: SR_strat == SR_bench` reusing
/// `welford_mean` and `newey_west` from `crate::domain::stats`.
pub fn ledoit_wolf_sharpe_diff(
    strat_excess: &[f64],
    bench_excess: &[f64],
    days_per_year: f64,
) -> Result<SharpeDiffTest, DomainError> {
    validate_days_per_year(days_per_year)?;
    if strat_excess.len() != bench_excess.len() {
        return Err(DomainError::InvalidStatParam("sharpe_diff_len_mismatch"));
    }
    let n = strat_excess.len();
    if n < MIN_LEDOIT_WOLF_N {
        return Err(DomainError::InvalidStatParam("sharpe_diff_min_n"));
    }

    let (mu_s, var_s, sigma_s) = mle_moments(strat_excess)?;
    let (mu_b, var_b, sigma_b) = mle_moments(bench_excess)?;
    let (sr_strat_raw, sr_bench_raw) = (mu_s / sigma_s, mu_b / sigma_b);
    let mut delta_sr_raw = sr_strat_raw - sr_bench_raw;

    let mut shifted_z = Vec::with_capacity(n);
    for (&rs, &rb) in strat_excess.iter().zip(bench_excess.iter()) {
        let val = delta_sr_raw
            + (sr_influence(rs, mu_s, var_s, sigma_s) - sr_influence(rb, mu_b, var_b, sigma_b));
        if !val.is_finite() {
            return Err(DomainError::NonFiniteValue("ledoit_wolf_influence"));
        }
        shifted_z.push(val);
    }

    let (lag, se_nw_raw, t_lw, p_value_two_sided) = match newey_west(&shifted_z)? {
        Some(nw) => {
            let t_stat = delta_sr_raw / nw.se_nw;
            if !t_stat.is_finite() {
                return Err(DomainError::NonFiniteValue("ledoit_wolf_t_stat"));
            }
            let p_val = (2.0 * normal_cdf(-t_stat.abs())?).clamp(0.0, 1.0);
            (nw.lag, nw.se_nw, t_stat, p_val)
        }
        None if delta_sr_raw.abs() <= ZERO_DELTA_EPS => {
            delta_sr_raw = 0.0;
            (newey_west_lag(n), 0.0, 0.0, 1.0)
        }
        None => return Err(DomainError::InvalidStatParam("sharpe_diff_degenerate")),
    };

    let scale = days_per_year.sqrt();
    let ann = [sr_strat_raw, sr_bench_raw, delta_sr_raw, se_nw_raw].map(|v| v * scale);
    if ann.iter().any(|v| !v.is_finite()) {
        return Err(DomainError::NonFiniteValue("ledoit_wolf_annualized"));
    }

    Ok(SharpeDiffTest {
        n,
        days_per_year,
        lag,
        sr_strat_raw,
        sr_bench_raw,
        delta_sr_raw,
        sr_strat_ann: ann[0],
        sr_bench_ann: ann[1],
        delta_sr_ann: ann[2],
        se_nw_raw,
        se_nw_ann: ann[3],
        t_lw,
        p_value_two_sided,
    })
}

/// Spectral effective rank `N_eff = exp(-sum p_i ln p_i)` over non-negative eigenvalues.
pub fn effective_rank_neff(eigenvalues: &[f64]) -> Result<f64, DomainError> {
    if eigenvalues.is_empty() {
        return Err(DomainError::InvalidStatParam("eigenvalues_empty"));
    }
    let mut total = 0.0_f64;
    for &lam in eigenvalues {
        if !lam.is_finite() {
            return Err(DomainError::NonFiniteValue("eigenvalue"));
        }
        if lam < 0.0 {
            return Err(DomainError::InvalidStatParam("negative_eigenvalue"));
        }
        total += lam;
    }
    if !total.is_finite() || total <= 0.0 {
        return Err(DomainError::InvalidStatParam("eigenvalues_zero_trace"));
    }
    let mut entropy = 0.0_f64;
    for &lam in eigenvalues {
        if lam > 0.0 {
            let p = lam / total;
            entropy -= p * p.ln();
        }
    }
    let neff = entropy.exp();
    neff.is_finite()
        .then_some(neff)
        .ok_or(DomainError::NonFiniteValue("effective_rank_neff"))
}
