use std::error::Error;

use vortex_alfa::domain::fees::{book_roundtrip_net_bps, leg_fee_e8, FeeSchedule};
use vortex_alfa::domain::normal_dist::{normal_cdf, normal_inv_cdf};
use vortex_alfa::domain::portfolio_metrics::{
    compute_equity_metrics, effective_rank_neff, ledoit_wolf_sharpe_diff,
};
use vortex_alfa::domain::stats::{
    evaluate_hypothesis_batch, holm_bonferroni_adjust, newey_west, GateVerdict,
    HypothesisCellInput, Moments4,
};
use vortex_alfa::domain::types::{BookTop, Bps, NotionalE8, PriceE8, QtyE8, Side, SCALE_E8};
use vortex_alfa::domain::volatility::{garman_klass_var, garman_klass_vol, CausalGkEwma};

type TestResult = Result<(), Box<dyn Error>>;

fn assert_close(actual: f64, expected: f64, tol: f64, label: &str) -> TestResult {
    if !actual.is_finite() || (actual - expected).abs() > tol {
        return Err(format!(
            "{label}: actual={actual:.16}, expected={expected:.16}, diff={:.3e}, tol={tol:.3e}",
            (actual - expected).abs()
        )
        .into());
    }
    Ok(())
}

#[test]
fn test_garman_klass_closed_form_and_flat_bar() -> TestResult {
    let var = garman_klass_var(100.0, 110.0, 95.0, 105.0)?;
    let vol = garman_klass_vol(100.0, 110.0, 95.0, 105.0)?;
    // Independent analytical derivation:
    // var = 0.5 * ln(110/95)^2 - (2*ln(2) - 1) * ln(105/100)^2 = 0.009826723275573502
    // vol = sqrt(var) = 0.09912983040222303
    assert_close(var, 0.009_826_723_275_573_502, 1e-15, "garman_klass_var")?;
    assert_close(vol, 0.099_129_830_402_223_03, 1e-15, "garman_klass_vol")?;

    let var_flat = garman_klass_var(100.0, 100.0, 100.0, 100.0)?;
    let vol_flat = garman_klass_vol(100.0, 100.0, 100.0, 100.0)?;
    assert_eq!(var_flat.to_bits(), 0.0_f64.to_bits());
    assert_eq!(vol_flat.to_bits(), 0.0_f64.to_bits());
    Ok(())
}

#[test]
fn test_causal_gk_ewma_closed_form_and_252_vs_365_scaling() -> TestResult {
    // span_bars = 3 -> alpha = 2 / (3 + 1) = 0.5
    let mut gk_252 = CausalGkEwma::new(3, 252.0)?;
    let mut gk_365 = CausalGkEwma::new(3, 365.0)?;
    assert_close(gk_252.alpha(), 0.5, 1e-15, "alpha")?;
    assert!(!gk_252.is_warmed_up());
    assert_eq!(gk_252.current_var(), None);

    let v1 = garman_klass_var(100.0, 110.0, 95.0, 105.0)?;
    let ann1_252 = gk_252.update(100.0, 110.0, 95.0, 105.0)?;
    let ann1_365 = gk_365.update(100.0, 110.0, 95.0, 105.0)?;
    assert_close(ann1_252, (v1 * 252.0).sqrt(), 1e-13, "ann1_252")?;
    assert_close(ann1_365, (v1 * 365.0).sqrt(), 1e-13, "ann1_365")?;
    assert!(!gk_252.is_warmed_up());

    // Flat bar -> bar_var = 0.0 -> ewma_var = 0.5 * v1
    let ann2_252 = gk_252.update(105.0, 105.0, 105.0, 105.0)?;
    let ann2_365 = gk_365.update(105.0, 105.0, 105.0, 105.0)?;
    assert_close(
        gk_252.current_var().ok_or("missing var2")?,
        0.5 * v1,
        1e-15,
        "var2",
    )?;
    assert_close(ann2_252, (0.5 * v1 * 252.0).sqrt(), 1e-13, "ann2_252")?;
    assert_close(ann2_365, (0.5 * v1 * 365.0).sqrt(), 1e-13, "ann2_365")?;

    // Scaled bar (same ratios as bar 1) -> bar_var = v1 -> ewma_var = 0.5*(0.5*v1) + 0.5*v1 = 0.75*v1
    let ann3_252 = gk_252.update(105.0, 115.5, 99.75, 110.25)?;
    let ann3_365 = gk_365.update(105.0, 115.5, 99.75, 110.25)?;
    assert!(gk_252.is_warmed_up());
    assert_eq!(gk_252.bars_seen(), 3);
    assert_close(
        gk_252.current_var().ok_or("missing var3")?,
        0.75 * v1,
        1e-15,
        "var3",
    )?;
    assert_close(
        gk_252.current_bar_vol().ok_or("missing bar_vol3")?,
        (0.75 * v1).sqrt(),
        1e-13,
        "bar_vol3",
    )?;
    assert_close(
        ann3_252 / ann3_365,
        (252.0_f64 / 365.0).sqrt(),
        1e-14,
        "cal_ratio",
    )?;
    Ok(())
}

#[test]
fn test_moments4_closed_form_exact() -> TestResult {
    // Data: [1, 2, 3, 4, 10], N = 5
    // Mean = 4.0, var = 12.5, std = sqrt(12.5), skew = 36 / 10^1.5, kurt = 2.788
    let data = [1.0, 2.0, 3.0, 4.0, 10.0];
    let m = Moments4::compute(&data)?.ok_or("expected Some(Moments4)")?;
    assert_eq!(m.n, 5);
    assert_close(m.mean, 4.0, 1e-14, "mean")?;
    assert_close(m.variance, 12.5, 1e-14, "variance")?;
    assert_close(m.std_dev, 3.535_533_905_932_737_8, 1e-14, "std_dev")?;
    assert_close(m.skewness, 1.138_419_957_660_616_5, 1e-13, "skewness")?;
    assert_close(m.kurtosis, 2.788, 1e-14, "kurtosis")?;
    Ok(())
}

#[test]
fn test_newey_west_closed_form_n8() -> TestResult {
    // N = 8: [1, 3, 2, 4, 3, 5, 4, 6], mean = 3.5, L = 2, LRV = 10/3, SE_NW = sqrt(5/12)
    let data = [1.0, 3.0, 2.0, 4.0, 3.0, 5.0, 4.0, 6.0];
    let res = newey_west(&data)?.ok_or("expected Some(NeweyWestResult)")?;
    assert_eq!(res.lag, 2);
    assert_close(res.lrv, 3.333_333_333_333_333_5, 1e-14, "lrv")?;
    assert_close(res.se_nw, 0.645_497_224_367_902_8, 1e-14, "se_nw")?;
    assert_close(res.t_nw, 5.422_176_684_690_384, 1e-13, "t_nw")?;
    assert!(res.p_value_two_sided > 0.0 && res.p_value_two_sided < 1e-7);
    Ok(())
}

#[test]
fn test_acklam_normal_inv_cdf_accuracy() -> TestResult {
    let cases = [
        (0.5_f64, 0.0_f64),
        (0.975, 1.959_963_984_540_054),
        (0.999, 3.090_232_306_167_813_6),
        (1.0 - 0.01 / 2.0, 2.575_829_303_548_900_4),
        (1e-6, -4.753_424_308_822_899),
        (1.0 - 1e-8, 5.612_001_244_174_789),
    ];
    for &(p, expected_z) in &cases {
        let z = normal_inv_cdf(p)?;
        assert_close(z, expected_z, 1e-9, &format!("normal_inv_cdf({p})"))?;
        let roundtrip_p = normal_cdf(z)?;
        assert_close(roundtrip_p, p, 1e-12, &format!("normal_cdf(inv({p}))"))?;
    }
    Ok(())
}

#[test]
fn test_holm_bonferroni_order_and_monotonicity() -> TestResult {
    let adj_monotone = holm_bonferroni_adjust(&[0.001, 0.01, 0.04, 0.03])?;
    assert_eq!(adj_monotone.len(), 4);
    assert_close(adj_monotone[0], 0.004, 1e-15, "holm[0]")?;
    assert_close(adj_monotone[1], 0.03, 1e-15, "holm[1]")?;
    assert_close(adj_monotone[2], 0.06, 1e-15, "holm[2]")?;
    assert_close(adj_monotone[3], 0.06, 1e-15, "holm[3]")?;
    assert!(adj_monotone[2] >= adj_monotone[3]);

    let adj_exact = holm_bonferroni_adjust(&[0.001, 0.01, 0.04, 0.02])?;
    assert_close(adj_exact[0], 0.004, 1e-15, "holm2[0]")?;
    assert_close(adj_exact[1], 0.03, 1e-15, "holm2[1]")?;
    assert_close(adj_exact[2], 0.04, 1e-15, "holm2[2]")?;
    assert_close(adj_exact[3], 0.04, 1e-15, "holm2[3]")?;
    Ok(())
}

#[test]
fn test_dsr_cross_sectional_std_and_diag_never_passes() -> TestResult {
    let r0 = vec![1.0, 3.0, 2.0, 4.0, 3.0, 5.0, 4.0, 6.0];
    let r1 = vec![-2.0, -4.0, -1.0, -5.0, -3.0, -6.0];
    let mut r2 = Vec::with_capacity(120);
    for _ in 0..60 {
        r2.push(4.0);
        r2.push(6.0);
    }

    let cells = vec![
        HypothesisCellInput {
            hypothesis: "H0".to_string(),
            horizon: "bar1".to_string(),
            returns_bps: r0,
        },
        HypothesisCellInput {
            hypothesis: "H1".to_string(),
            horizon: "bar1".to_string(),
            returns_bps: r1,
        },
        HypothesisCellInput {
            hypothesis: "H2".to_string(),
            horizon: "bar1".to_string(),
            returns_bps: r2,
        },
    ];

    let srs = [
        2.182_633_475_618_132_6_f64,
        -1.870_828_693_386_970_7_f64,
        4.979_123_082_096_552_f64,
    ];
    let sr_mean = (srs[0] + srs[1] + srs[2]) / 3.0;
    let expected_sr_cross_std =
        (((srs[0] - sr_mean).powi(2) + (srs[1] - sr_mean).powi(2) + (srs[2] - sr_mean).powi(2))
            / 2.0)
            .sqrt();

    let vip0 = evaluate_hypothesis_batch(&cells, &FeeSchedule::bybit_vip0())?;
    let actual_std = vip0.sr_cross_std.ok_or("expected Some(sr_cross_std)")?;
    assert_close(actual_std, expected_sr_cross_std, 1e-12, "sr_cross_std")?;
    assert!((actual_std - 1.0 / (120.0_f64).sqrt()).abs() > 1.0);
    assert!(vip0.cells[2].t_nw.unwrap_or(0.0) > vip0.t_crit);
    assert!(vip0.cells[2].dsr.unwrap_or(0.0) > 0.99);
    assert_eq!(vip0.cells[2].verdict, GateVerdict::Pass);

    let diag = evaluate_hypothesis_batch(&cells, &FeeSchedule::diag_zero_maker())?;
    for c in &diag.cells {
        assert!(!c.is_binding);
        assert_ne!(c.verdict, GateVerdict::Pass);
    }
    assert!(diag.cells[2].t_nw.unwrap_or(0.0) > diag.t_crit);
    assert!(diag.cells[2].dsr.unwrap_or(0.0) > 0.99);
    assert_eq!(diag.cells[2].verdict, GateVerdict::Fail);
    Ok(())
}

#[test]
fn test_vip0_ceil_fee_e8_and_book_roundtrip_asymmetry() -> TestResult {
    let vip0 = FeeSchedule::bybit_vip0();
    assert_eq!(
        leg_fee_e8(NotionalE8::new(100_000_001)?, vip0.taker_bps)?,
        55_001
    );
    assert_eq!(
        leg_fee_e8(NotionalE8::new(100_000_000)?, vip0.taker_bps)?,
        55_000
    );
    assert_eq!(leg_fee_e8(NotionalE8::new(1)?, vip0.maker_bps)?, 1);

    let entry_book = BookTop::new(
        PriceE8::new(100 * (SCALE_E8 as i64))?,
        PriceE8::new(100_1000_0000)?,
        QtyE8::new(SCALE_E8 as i64)?,
        QtyE8::new(SCALE_E8 as i64)?,
    )?;
    let exit_book = BookTop::new(
        PriceE8::new(101 * (SCALE_E8 as i64))?,
        PriceE8::new(101_2000_0000)?,
        QtyE8::new(SCALE_E8 as i64)?,
        QtyE8::new(SCALE_E8 as i64)?,
    )?;

    let long_net = book_roundtrip_net_bps(
        Side::Long,
        entry_book,
        exit_book,
        &vip0,
        true,
        true,
        Bps::ZERO,
    )?;
    assert_close(
        long_net.raw(),
        78.910_089_910_089_91,
        1e-11,
        "long_book_net",
    )?;

    let short_net = book_roundtrip_net_bps(
        Side::Short,
        entry_book,
        exit_book,
        &vip0,
        true,
        true,
        Bps::ZERO,
    )?;
    assert_close(short_net.raw(), -131.0, 1e-12, "short_book_net")?;
    Ok(())
}

#[test]
fn test_equity_metrics_closed_form_252_vs_365() -> TestResult {
    // Returns = [+0.01, -0.01, +0.01, +0.01] -> mean = 0.005, sample std = 0.01,
    // downside dev = 0.005, max_dd = 1.0%, total_return = 1.999799%
    let curve = [100.0, 101.0, 99.99, 100.9899, 101.999799];
    let m252 = compute_equity_metrics(&curve, 252.0)?;
    let m365 = compute_equity_metrics(&curve, 365.0)?;

    for &(m, d) in &[(&m252, 252.0_f64), (&m365, 365.0_f64)] {
        assert_eq!(m.periods, 4);
        assert_close(m.total_return_pct, 1.999_799, 1e-11, "total_return_pct")?;
        assert_close(m.max_drawdown_pct, 1.0, 1e-11, "max_drawdown_pct")?;
        assert_close(
            m.ann_vol_pct.ok_or("missing ann_vol_pct")?,
            d.sqrt(),
            1e-11,
            "ann_vol_pct",
        )?;
        assert_close(
            m.ann_sharpe_raw.ok_or("missing ann_sharpe_raw")?,
            0.5 * d.sqrt(),
            1e-11,
            "ann_sharpe_raw",
        )?;
        assert_close(
            m.sortino_raw.ok_or("missing sortino_raw")?,
            d.sqrt(),
            1e-11,
            "sortino_raw",
        )?;
        let expected_cagr = (1.019_997_99_f64.powf(d / 4.0) - 1.0) * 100.0;
        assert_close(m.cagr_pct, expected_cagr, 1e-9, "cagr_pct")?;
        assert_close(
            m.calmar_ratio.ok_or("missing calmar")?,
            expected_cagr,
            1e-9,
            "calmar_ratio",
        )?;
    }

    let sr_252 = m252.ann_sharpe_raw.ok_or("missing sr_252")?;
    let sr_365 = m365.ann_sharpe_raw.ok_or("missing sr_365")?;
    assert_close(
        sr_365 / sr_252,
        (365.0_f64 / 252.0).sqrt(),
        1e-13,
        "sr_scale",
    )?;
    Ok(())
}

#[test]
fn test_ledoit_wolf_identical_and_strict_dominance_closed_form() -> TestResult {
    let identical = [
        0.01, -0.02, 0.03, -0.01, 0.02, 0.0, 0.01, -0.01, 0.02, -0.015,
    ];
    let eq = ledoit_wolf_sharpe_diff(&identical, &identical, 252.0)?;
    assert_eq!(eq.delta_sr_raw, 0.0);
    assert_eq!(eq.delta_sr_ann, 0.0);
    assert_eq!(eq.se_nw_raw, 0.0);
    assert_eq!(eq.t_lw, 0.0);
    assert_eq!(eq.p_value_two_sided, 1.0);

    // Closed-form strict dominance:
    // strat = [5,5,-1,-1,3,1,3,1,2,2] -> mu=2, var_mle=4, sr=1.0
    // bench = [1,-1,1,-1,1,-1,1,-1,1,-1] -> mu=0, var_mle=1, sr=0.0
    // L=2, LRV(z) = 1.325, SE_NW = sqrt(0.1325), t_LW = 1 / sqrt(0.1325)
    let strat = [5.0, 5.0, -1.0, -1.0, 3.0, 1.0, 3.0, 1.0, 2.0, 2.0];
    let bench = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
    let res_252 = ledoit_wolf_sharpe_diff(&strat, &bench, 252.0)?;
    let res_365 = ledoit_wolf_sharpe_diff(&strat, &bench, 365.0)?;

    let expected_se = 0.1325_f64.sqrt();
    let expected_t = 1.0 / expected_se;
    let expected_p = 2.0 * normal_cdf(-expected_t)?;
    for &(res, d) in &[(&res_252, 252.0_f64), (&res_365, 365.0_f64)] {
        assert_eq!(res.n, 10);
        assert_eq!(res.lag, 2);
        assert_close(res.sr_strat_raw, 1.0, 1e-14, "sr_strat_raw")?;
        assert_close(res.sr_bench_raw, 0.0, 1e-14, "sr_bench_raw")?;
        assert_close(res.delta_sr_raw, 1.0, 1e-14, "delta_sr_raw")?;
        assert_close(res.se_nw_raw, expected_se, 1e-14, "se_nw_raw")?;
        assert_close(res.t_lw, expected_t, 1e-13, "t_lw")?;
        assert_close(res.p_value_two_sided, expected_p, 1e-14, "p_value")?;
        assert_close(res.delta_sr_ann, d.sqrt(), 1e-12, "delta_sr_ann")?;
        assert_close(res.se_nw_ann, expected_se * d.sqrt(), 1e-12, "se_nw_ann")?;
    }
    assert_close(res_252.t_lw, res_365.t_lw, 1e-15, "t_lw_cal_invariant")?;
    Ok(())
}

#[test]
fn test_effective_rank_neff_uniform_collapsed_and_mixed() -> TestResult {
    assert_close(
        effective_rank_neff(&[1.0, 1.0, 1.0, 1.0])?,
        4.0,
        1e-14,
        "uniform4",
    )?;
    assert_close(
        effective_rank_neff(&[4.0, 0.0, 0.0, 0.0])?,
        1.0,
        1e-14,
        "collapsed4",
    )?;
    assert_close(
        effective_rank_neff(&[2.0, 2.0, 0.0, 0.0])?,
        2.0,
        1e-14,
        "rank2",
    )?;
    // p = [0.75, 0.25] -> exp(-(0.75 ln 0.75 + 0.25 ln 0.25)) = 4 / 3^(3/4)
    assert_close(
        effective_rank_neff(&[3.0, 1.0])?,
        1.754_765_350_603_323_3,
        1e-14,
        "mixed_3_1",
    )?;
    Ok(())
}
