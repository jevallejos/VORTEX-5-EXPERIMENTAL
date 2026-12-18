use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::application::ablation_runner::{AblationRunner, AblationSummary, ClosedTradeRecord};
use crate::application::ablation_telemetry::{write_jsonl_buffered, write_jsonl_line};
use crate::domain::error::DomainError;
use crate::domain::signals::ablation_types::{CapitalTier, LiveEvent};
use crate::domain::types::SCALE_E8;
use crate::infrastructure::live_ndjson_reader::LiveNdjsonReader;
use crate::interfaces::cli::{take_arg, write_json_pretty};

pub const DEFAULT_TIERS_CSV: &str = "100,200,1000,2000";

#[derive(Clone, Debug)]
struct PaperLiveConfig {
    input: String,
    rtt_ms: f64,
    out_jsonl: PathBuf,
    summary_json: PathBuf,
    trades_jsonl: Option<PathBuf>,
    tiers: Vec<CapitalTier>,
    vault_dir: Option<PathBuf>,
    max_secs: Option<u64>,
    pulse_secs: u64,
    post_close_telemetry: bool,
}

fn parse_args(args: &[String]) -> Result<PaperLiveConfig, DomainError> {
    let mut input: Option<String> = None;
    let mut rtt_ms: f64 = 4.0;
    let mut out_jsonl: Option<PathBuf> = None;
    let mut summary_json: Option<PathBuf> = None;
    let mut trades_jsonl: Option<PathBuf> = None;
    let mut tiers = CapitalTier::parse_tiers_csv(DEFAULT_TIERS_CSV)?;
    let mut vault_dir: Option<PathBuf> = None;
    let mut max_secs: Option<u64> = None;
    let mut pulse_secs: u64 = 30;
    let mut post_close_telemetry = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--input" => input = Some(take_arg(args, &mut i, "--input")?),
            "--rtt-ms" => {
                let raw = take_arg(args, &mut i, "--rtt-ms")?;
                let parsed = raw
                    .parse::<f64>()
                    .map_err(|_| DomainError::Cli(format!("invalid --rtt-ms '{raw}'")))?;
                if !parsed.is_finite() || parsed < 0.0 {
                    return Err(DomainError::Cli(format!(
                        "--rtt-ms must be finite and >= 0: {raw}"
                    )));
                }
                rtt_ms = parsed;
            }
            "--out-jsonl" => {
                out_jsonl = Some(PathBuf::from(take_arg(args, &mut i, "--out-jsonl")?));
            }
            "--summary-json" => {
                summary_json = Some(PathBuf::from(take_arg(args, &mut i, "--summary-json")?));
            }
            "--trades-jsonl" => {
                trades_jsonl = Some(PathBuf::from(take_arg(args, &mut i, "--trades-jsonl")?));
            }
            "--tiers" => {
                let raw = take_arg(args, &mut i, "--tiers")?;
                tiers = CapitalTier::parse_tiers_csv(&raw)?;
            }
            "--vault-dir" => {
                vault_dir = Some(PathBuf::from(take_arg(args, &mut i, "--vault-dir")?));
            }
            "--max-secs" => {
                let raw = take_arg(args, &mut i, "--max-secs")?;
                let parsed = raw
                    .parse::<u64>()
                    .map_err(|_| DomainError::Cli(format!("invalid --max-secs '{raw}'")))?;
                max_secs = Some(parsed);
            }
            "--pulse-secs" => {
                let raw = take_arg(args, &mut i, "--pulse-secs")?;
                pulse_secs = raw
                    .parse::<u64>()
                    .map_err(|_| DomainError::Cli(format!("invalid --pulse-secs '{raw}'")))?;
            }
            "--no-post-close-telemetry" => post_close_telemetry = false,
            "--post-close-telemetry" => post_close_telemetry = true,
            flag => {
                return Err(DomainError::Cli(format!(
                    "unknown flag '{flag}' for paper-live-ablation"
                )));
            }
        }
        i += 1;
    }

    let input = input.ok_or_else(|| DomainError::Cli("missing required --input".to_string()))?;
    let out_jsonl =
        out_jsonl.ok_or_else(|| DomainError::Cli("missing required --out-jsonl".to_string()))?;
    let summary_json = summary_json
        .ok_or_else(|| DomainError::Cli("missing required --summary-json".to_string()))?;

    Ok(PaperLiveConfig {
        input,
        rtt_ms,
        out_jsonl,
        summary_json,
        trades_jsonl,
        tiers,
        vault_dir,
        max_secs,
        pulse_secs,
        post_close_telemetry,
    })
}

fn ensure_parent_dir(path: &Path) -> Result<(), DomainError> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| DomainError::Io(format!("mkdir {}: {e}", parent.display())))?;
        }
    }
    Ok(())
}

pub fn run_paper_live_ablation(args: &[String]) -> Result<String, DomainError> {
    let cfg = parse_args(args)?;
    ensure_parent_dir(&cfg.out_jsonl)?;
    ensure_parent_dir(&cfg.summary_json)?;

    let mut reader = LiveNdjsonReader::open(&cfg.input)?;
    let out_file = File::create(&cfg.out_jsonl)
        .map_err(|e| DomainError::Io(format!("create {}: {e}", cfg.out_jsonl.display())))?;
    let mut pulse_writer = BufWriter::new(out_file);
    let mut trades_writer = match cfg.trades_jsonl.as_deref() {
        Some(path) => {
            ensure_parent_dir(path)?;
            let f = File::create(path)
                .map_err(|e| DomainError::Io(format!("create {}: {e}", path.display())))?;
            Some(BufWriter::new(f))
        }
        None => None,
    };

    let mut runner = AblationRunner::with_tiers(cfg.rtt_ms, cfg.pulse_secs, &cfg.tiers);
    if let Some(dir) = cfg.vault_dir.as_deref() {
        runner.enable_vaults_with_options(dir, cfg.post_close_telemetry)?;
    }
    let wall_start = Instant::now();
    let mut pulses_written: u64 = 0;

    while let Some(ev) = reader.next_event()? {
        if let LiveEvent::FeederStatus {
            recv_ns,
            ref status,
            ref detail,
            feeder_rss_kib,
            ..
        } = ev
        {
            runner.record_feeder_status_rss(recv_ns, status, detail, feeder_rss_kib)?;
        } else {
            let mut on_trade = |tr: &ClosedTradeRecord| -> Result<(), DomainError> {
                if let Some(tw) = trades_writer.as_mut() {
                    write_jsonl_buffered(tw, tr, "trade")?;
                }
                Ok(())
            };
            if let Some(pulse) = runner.process_event_with(&ev, &mut on_trade)? {
                write_jsonl_line(&mut pulse_writer, &pulse, "pulse")?;
                if let Some(tw) = trades_writer.as_mut() {
                    tw.flush()
                        .map_err(|e| DomainError::Io(format!("flush trades: {e}")))?;
                }
                pulses_written = pulses_written.saturating_add(1);
            }
        }
        if cfg
            .max_secs
            .is_some_and(|m| wall_start.elapsed().as_secs() >= m)
        {
            break;
        }
    }
    pulse_writer
        .flush()
        .map_err(|e| DomainError::Io(format!("flush {}: {e}", cfg.out_jsonl.display())))?;

    let summary = runner.finish_with(reader.malformed_lines(), &mut |tr| {
        if let Some(tw) = trades_writer.as_mut() {
            write_jsonl_buffered(tw, tr, "trade")?;
        }
        Ok(())
    })?;
    if let Some(tw) = trades_writer.as_mut() {
        tw.flush()
            .map_err(|e| DomainError::Io(format!("flush trades: {e}")))?;
    }
    write_json_pretty(&cfg.summary_json, &summary)?;
    Ok(format_summary(&summary, pulses_written, &cfg.summary_json))
}

fn format_summary(s: &AblationSummary, pulses: u64, summary_path: &Path) -> String {
    let e8 = SCALE_E8 as f64;
    let mut lines = Vec::with_capacity(s.portfolios.len() + 2);
    lines.push(format!(
        "VORTEX-5-EXPERIMENTAL {} | M_cum_v5={} | rtt_ms={:.2} | events={} | specs={} | bybit(book={},trade={},fund={}) | binance(bbo={},trade={}) | bad_lines={} | pulses={} | max_abs_drift_e8={}",
        s.classification,
        s.m_cum_v5,
        s.rtt_ms,
        s.events_total,
        s.specs_loaded,
        s.bybit_book_events,
        s.bybit_trade_events,
        s.bybit_funding_events,
        s.binance_bbo_events,
        s.binance_trade_events,
        s.malformed_lines,
        pulses,
        s.global_max_abs_drift_e8,
    ));
    for p in &s.portfolios {
        lines.push(format!(
            "  {} [{:?}]: wallet=${:.4} | mtm=${:.4} | net=${:.4} | trades={} | wr={:.1}% | liq={} | q_abort={} | vetoes={} | drift_e8={}",
            p.arm.as_str(),
            p.tier,
            (p.wallet_e8 as f64) / e8,
            (p.equity_mtm_e8 as f64) / e8,
            (p.realized_net_e8 as f64) / e8,
            p.trades_closed,
            p.win_rate * 100.0,
            p.liquidations_count,
            p.queue_aborts_count,
            p.veto_breakdown.total(),
            p.max_abs_drift_e8,
        ));
    }
    lines.push(format!("summary_json={}", summary_path.display()));
    lines.join("\n")
}
