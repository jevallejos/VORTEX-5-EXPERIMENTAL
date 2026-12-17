use std::error::Error;
use std::fs;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use vortex_alfa::domain::error::DomainError;
use vortex_alfa::domain::fees::{leg_fee_e8, FeeSchedule};
use vortex_alfa::domain::ledger::EquityLedgerE8;
use vortex_alfa::domain::normal_dist::{normal_cdf, normal_inv_cdf};
use vortex_alfa::domain::portfolio_metrics::{
    compute_equity_metrics, effective_rank_neff, ledoit_wolf_sharpe_diff,
};
use vortex_alfa::domain::ports::ReportSink;
use vortex_alfa::domain::stats::{
    evaluate_hypothesis_batch, newey_west, FalsificationReport, GateVerdict, HypothesisCellInput,
    Moments4,
};
use vortex_alfa::domain::types::{
    BookTop, Bps, Candle, NotionalE8, PriceE8, QtyE8, SymbolId, TimestampNs, SCALE_E8,
};
use vortex_alfa::domain::volatility::{garman_klass_var, garman_klass_vol, CausalGkEwma};
use vortex_alfa::interfaces::cli::{
    fmt_opt, run_cli, ChassisInfo, JsonFileReportSink, CHASSIS_VERSION, M_CUM_BASE,
};

type TestResult = Result<(), Box<dyn Error>>;

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Result<Self, Box<dyn Error>> {
        let id = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "vortex_alfa_clean_{prefix}_{}_{}",
            std::process::id(),
            id
        ));
        if path.exists() {
            fs::remove_dir_all(&path)?;
        }
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

fn px(v: f64) -> Result<PriceE8, DomainError> {
    PriceE8::new((v * (SCALE_E8 as f64)).round() as i64)
}

fn qty(v: f64) -> Result<QtyE8, DomainError> {
    QtyE8::new((v * (SCALE_E8 as f64)).round() as i64)
}

#[test]
fn test_reject_non_finite_across_all_core_components() -> TestResult {
    let mut gk = CausalGkEwma::new(5, 252.0)?;
    let valid10 = [
        0.01, -0.02, 0.03, -0.01, 0.02, 0.01, -0.01, 0.02, -0.02, 0.01,
    ];

    for &bad in &[f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(matches!(Bps::new(bad), Err(DomainError::NonFiniteBps)));
        assert!(matches!(
            Moments4::compute(&[1.0, 2.0, bad, 4.0, 5.0]),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            newey_west(&[1.0, 2.0, bad, 4.0, 5.0]),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            normal_inv_cdf(bad),
            Err(DomainError::InvalidStatParam(_))
        ));
        assert!(matches!(
            garman_klass_var(bad, 110.0, 95.0, 105.0),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            garman_klass_vol(100.0, bad, 95.0, 105.0),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            gk.update(100.0, 110.0, bad, 105.0),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            CausalGkEwma::new(5, bad),
            Err(DomainError::InvalidStatParam(_))
        ));
        assert!(matches!(
            compute_equity_metrics(&[100.0, bad, 102.0], 252.0),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            compute_equity_metrics(&[100.0, 101.0, 102.0], bad),
            Err(DomainError::InvalidStatParam(_))
        ));

        let mut bad_vec = valid10;
        bad_vec[4] = bad;
        assert!(matches!(
            ledoit_wolf_sharpe_diff(&bad_vec, &valid10, 252.0),
            Err(DomainError::NonFiniteValue(_))
        ));
        assert!(matches!(
            ledoit_wolf_sharpe_diff(&valid10, &valid10, bad),
            Err(DomainError::InvalidStatParam(_))
        ));
        assert!(matches!(
            effective_rank_neff(&[1.0, bad, 1.0]),
            Err(DomainError::NonFiniteValue(_))
        ));
    }

    assert!(matches!(
        normal_cdf(f64::NAN),
        Err(DomainError::NonFiniteValue(_))
    ));
    assert_eq!(normal_cdf(f64::INFINITY)?, 1.0);
    assert_eq!(normal_cdf(f64::NEG_INFINITY)?, 0.0);
    Ok(())
}

#[test]
fn test_zero_variance_never_passes_or_nans() -> TestResult {
    let const_pos = vec![5.0_f64; 10];
    let const_zero = vec![0.0_f64; 10];
    assert_eq!(Moments4::compute(&const_pos)?, None);
    assert_eq!(newey_west(&const_pos)?, None);
    assert_eq!(Moments4::compute(&const_zero)?, None);
    assert_eq!(newey_west(&const_zero)?, None);

    let cells = vec![
        HypothesisCellInput {
            hypothesis: "ConstPos".to_string(),
            horizon: "bar1".to_string(),
            returns_bps: const_pos,
        },
        HypothesisCellInput {
            hypothesis: "ConstZero".to_string(),
            horizon: "bar1".to_string(),
            returns_bps: const_zero,
        },
    ];
    let summary = evaluate_hypothesis_batch(&cells, &FeeSchedule::bybit_vip0())?;
    for c in &summary.cells {
        assert_ne!(c.verdict, GateVerdict::Pass);
        assert!(matches!(
            c.verdict,
            GateVerdict::Fail | GateVerdict::InsufficientSample
        ));
        assert!(c.dsr.is_none());
        assert!(c.t_nw.is_none());
        if let Some(m) = c.mean_bps {
            assert!(m.is_finite());
        }
    }
    Ok(())
}

#[test]
fn test_volatility_and_portfolio_metrics_guards() -> TestResult {
    // Volatility guards
    assert!(matches!(
        garman_klass_var(0.0, 100.0, 0.0, 100.0),
        Err(DomainError::InvalidCandle(_))
    ));
    assert!(matches!(
        garman_klass_var(100.0, 104.0, 95.0, 105.0),
        Err(DomainError::InvalidCandle(_))
    ));
    assert!(matches!(
        garman_klass_var(100.0, 105.0, 101.0, 102.0),
        Err(DomainError::InvalidCandle(_))
    ));
    assert!(matches!(
        CausalGkEwma::new(0, 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        CausalGkEwma::new(10, 0.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        CausalGkEwma::new(10, -365.0),
        Err(DomainError::InvalidStatParam(_))
    ));

    // Equity metrics guards
    assert!(matches!(
        compute_equity_metrics(&[100.0], 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        compute_equity_metrics(&[100.0, 0.0, 102.0], 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        compute_equity_metrics(&[100.0, 105.0], 0.0),
        Err(DomainError::InvalidStatParam(_))
    ));

    // Strictly monotonic equity: 0% drawdown -> calmar=None, 0 downside -> sortino=None, constant return -> sharpe=None
    let steady = compute_equity_metrics(&[100.0, 101.0, 102.01, 103.0301], 252.0)?;
    assert_eq!(steady.max_drawdown_pct, 0.0);
    assert_eq!(steady.calmar_ratio, None);
    assert_eq!(steady.sortino_raw, None);
    assert_eq!(steady.ann_sharpe_raw, None);

    // Ledoit-Wolf guards
    let v10 = [1.0, -1.0, 2.0, -2.0, 1.0, -1.0, 2.0, -2.0, 1.0, -1.0];
    let v9 = [1.0; 9];
    assert!(matches!(
        ledoit_wolf_sharpe_diff(&v10, &v10[..9], 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        ledoit_wolf_sharpe_diff(&v9, &v9, 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));
    let flat10 = [2.0; 10];
    assert!(matches!(
        ledoit_wolf_sharpe_diff(&flat10, &v10, 252.0),
        Err(DomainError::InvalidStatParam(_))
    ));

    // Effective rank guards
    assert!(matches!(
        effective_rank_neff(&[]),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        effective_rank_neff(&[1.0, -0.01]),
        Err(DomainError::InvalidStatParam(_))
    ));
    assert!(matches!(
        effective_rank_neff(&[0.0, 0.0]),
        Err(DomainError::InvalidStatParam(_))
    ));
    Ok(())
}

#[test]
fn test_dust_notional_crossed_book_and_invalid_ohlc_rejected() -> TestResult {
    let dust = NotionalE8::from_price_qty(px(1.0)?, qty(0.001)?, 10_000_000);
    assert!(matches!(
        dust,
        Err(DomainError::DustNotional {
            notional_e8: 100_000,
            min_notional_e8: 10_000_000
        })
    ));

    let crossed = BookTop::new(px(100.5)?, px(100.0)?, qty(1.0)?, qty(1.0)?);
    assert!(matches!(crossed, Err(DomainError::CrossedBook { .. })));

    let sym = SymbolId(1);
    let ts = TimestampNs::new(1_000)?;
    let bad_high = Candle::new(
        sym,
        ts,
        px(100.0)?,
        px(104.0)?,
        px(95.0)?,
        px(105.0)?,
        10.0,
        Bps::ZERO,
    );
    assert!(matches!(bad_high, Err(DomainError::InvalidCandle(_))));

    let bad_low = Candle::new(
        sym,
        ts,
        px(100.0)?,
        px(105.0)?,
        px(101.0)?,
        px(102.0)?,
        10.0,
        Bps::ZERO,
    );
    assert!(matches!(bad_low, Err(DomainError::InvalidCandle(_))));
    Ok(())
}

#[test]
fn test_equity_ledger_10000_trades_zero_drift() -> TestResult {
    let initial_e8 = 100_000_i128 * SCALE_E8;
    let mut ledger = EquityLedgerE8::new(initial_e8)?;
    let vip0 = FeeSchedule::bybit_vip0();
    let notional = NotionalE8::new(1_000_000_003)?;

    let entry_fee = leg_fee_e8(notional, vip0.taker_bps)?;
    let exit_fee = leg_fee_e8(notional, vip0.maker_bps)?;

    let mut expected_equity = initial_e8;
    for i in 0..10_000_i128 {
        let gross_pnl = if i % 2 == 0 {
            50_000_000 + (i % 97)
        } else {
            -40_000_000 - (i % 53)
        };
        let funding_cost = if i % 3 == 0 {
            125_000
        } else if i % 3 == 1 {
            -75_000
        } else {
            0
        };
        let net = ledger.record_trade(gross_pnl, entry_fee, exit_fee, funding_cost)?;
        expected_equity += gross_pnl - entry_fee - exit_fee - funding_cost;
        assert_eq!(net, gross_pnl - entry_fee - exit_fee - funding_cost);
    }

    assert_eq!(ledger.trade_count(), 10_000);
    assert_eq!(ledger.drift_e8(), Ok(0));
    assert_eq!(ledger.current_equity_e8(), expected_equity);
    Ok(())
}

#[test]
fn test_cli_chassis_info_end_to_end() -> TestResult {
    assert_eq!(fmt_opt(None, 4), "-");
    assert_eq!(fmt_opt(Some(4.01754), 4), "4.0175");

    let dir = TempDirGuard::new("cli")?;
    let info_json = dir.path.join("chassis_info.json");
    let info_str = info_json
        .to_str()
        .ok_or("non-utf8 temp path for chassis_info.json")?;

    let out_text = run_cli(["vortex-alfa", "chassis-info", "--out", info_str])?;
    assert!(out_text.contains(CHASSIS_VERSION));
    assert!(out_text.contains(&format!("M_cum_base={M_CUM_BASE}")));
    assert!(out_text.contains("t_crit_170="));
    assert!(out_text.contains("health=OK"));

    let parsed: ChassisInfo = serde_json::from_str(&fs::read_to_string(&info_json)?)?;
    assert_eq!(parsed.version, CHASSIS_VERSION);
    assert_eq!(parsed.m_cum_base, M_CUM_BASE);
    assert_eq!(parsed.health, "OK");
    assert_eq!(parsed.dependencies, 3);
    assert_eq!(parsed.max_file_lines, 350);
    assert!(parsed.t_crit_170 > 3.9 && parsed.t_crit_170 < 4.2);

    // Exercise JsonFileReportSink implementing ReportSink
    let report_json = dir.path.join("report.json");
    let mut sink = JsonFileReportSink {
        path: report_json.clone(),
    };
    sink.write_report(&FalsificationReport {
        track: CHASSIS_VERSION.to_string(),
        events_processed: 0,
        m_hypotheses: M_CUM_BASE,
        t_crit: parsed.t_crit_170,
        sr_cross_std_vip0: None,
        sr_cross_std_diag: None,
        vip0_cells: Vec::new(),
        diag_zero_cells: Vec::new(),
    })?;
    assert!(fs::read_to_string(&report_json)?.contains(CHASSIS_VERSION));

    // CLI error handling
    assert!(matches!(run_cli(["vortex-alfa"]), Err(DomainError::Cli(_))));
    assert!(matches!(
        run_cli(["vortex-alfa", "unknown-cmd"]),
        Err(DomainError::Cli(_))
    ));
    assert!(matches!(
        run_cli(["vortex-alfa", "chassis-info", "--out"]),
        Err(DomainError::Cli(_))
    ));

    // Subprocess end-to-end binary verification
    let output = Command::new(env!("CARGO_BIN_EXE_vortex-alfa"))
        .arg("chassis-info")
        .output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains(CHASSIS_VERSION));
    assert!(stdout.contains("health=OK"));
    Ok(())
}
