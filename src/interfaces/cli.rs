use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::domain::error::DomainError;
use crate::domain::ports::ReportSink;
use crate::domain::stats::{t_crit_holm, FalsificationReport};

pub const CHASSIS_VERSION: &str = "v2.0-clean-core";
pub const M_CUM_BASE: usize = 170;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChassisInfo {
    pub version: String,
    pub m_cum_base: usize,
    pub t_crit_170: f64,
    pub health: String,
    pub dependencies: usize,
    pub max_file_lines: usize,
}

pub fn build_chassis_info() -> Result<ChassisInfo, DomainError> {
    let t_crit_170 = t_crit_holm(M_CUM_BASE)?;
    Ok(ChassisInfo {
        version: CHASSIS_VERSION.to_string(),
        m_cum_base: M_CUM_BASE,
        t_crit_170,
        health: "OK".to_string(),
        dependencies: 3,
        max_file_lines: 350,
    })
}

pub fn write_json_pretty<T: Serialize>(path: &Path, value: &T) -> Result<(), DomainError> {
    let json = serde_json::to_string_pretty(value)
        .map_err(|e| DomainError::Io(format!("json serialize failed: {e}")))?;
    let mut file = File::create(path)
        .map_err(|e| DomainError::Io(format!("create {}: {e}", path.display())))?;
    file.write_all(json.as_bytes())
        .and_then(|_| file.write_all(b"\n"))
        .map_err(|e| DomainError::Io(format!("write {}: {e}", path.display())))
}

pub struct JsonFileReportSink {
    pub path: PathBuf,
}

impl ReportSink for JsonFileReportSink {
    fn write_report(&mut self, report: &FalsificationReport) -> Result<(), DomainError> {
        write_json_pretty(&self.path, report)
    }
}

pub fn take_arg(args: &[String], idx: &mut usize, flag: &str) -> Result<String, DomainError> {
    *idx += 1;
    args.get(*idx)
        .cloned()
        .ok_or_else(|| DomainError::Cli(format!("missing value for {flag}")))
}

#[must_use]
pub fn fmt_opt(val: Option<f64>, prec: usize) -> String {
    match val {
        Some(v) => format!("{v:.prec$}"),
        None => "-".to_string(),
    }
}

pub fn run_cli<I, S>(args: I) -> Result<String, DomainError>
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw: Vec<String> = args.into_iter().map(Into::into).collect();
    if raw.len() < 2 {
        return Err(DomainError::Cli(usage_text()));
    }
    match raw[1].as_str() {
        "chassis-info" => run_chassis_info(&raw[2..]),
        "paper-live-ablation" => {
            crate::interfaces::cli_paper_live::run_paper_live_ablation(&raw[2..])
        }
        "-h" | "--help" | "help" => Ok(usage_text()),
        other => Err(DomainError::Cli(format!(
            "unknown subcommand '{other}'\n{}",
            usage_text()
        ))),
    }
}

fn usage_text() -> String {
    concat!(
        "Usage:\n",
        "  vortex-alfa chassis-info [--out <info.json>]\n",
        "  vortex-alfa paper-live-ablation --input <-|file.ndjson> --rtt-ms <f64> --out-jsonl <path> --summary-json <path> [--trades-jsonl <path>] [--tiers <csv>] [--vault-dir <dir>] [--max-secs <u64>] [--pulse-secs <u64>] [--no-post-close-telemetry|--post-close-telemetry]\n",
        "  vortex-alfa help",
    )
    .to_string()
}

fn run_chassis_info(args: &[String]) -> Result<String, DomainError> {
    let mut out: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" => out = Some(PathBuf::from(take_arg(args, &mut i, "--out")?)),
            flag => {
                return Err(DomainError::Cli(format!(
                    "unknown flag '{flag}' for chassis-info"
                )))
            }
        }
        i += 1;
    }
    let info = build_chassis_info()?;
    if let Some(path) = out.as_deref() {
        write_json_pretty(path, &info)?;
    }
    Ok(format_chassis_info(&info))
}

#[must_use]
pub fn format_chassis_info(info: &ChassisInfo) -> String {
    format!(
        "VORTEX-ALFA {} | M_cum_base={} | t_crit_170={} | deps={} | max_lines={} | health={}",
        info.version,
        info.m_cum_base,
        fmt_opt(Some(info.t_crit_170), 4),
        info.dependencies,
        info.max_file_lines,
        info.health,
    )
}
