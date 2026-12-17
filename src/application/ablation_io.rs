use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

use crate::domain::error::DomainError;

/// Opens an append/overwrite buffered JSONL writer.
pub fn open_jsonl(path: &Path) -> Result<BufWriter<File>, DomainError> {
    File::create(path)
        .map(BufWriter::new)
        .map_err(|e| DomainError::Io(format!("create {}: {e}", path.display())))
}

/// Opens `[trades, events, regime_1m, open_snap_15m]` buffered JSONL writers for one arm vault.
pub fn open_vault_writers(dir: &Path) -> Result<[BufWriter<File>; 4], DomainError> {
    fs::create_dir_all(dir)
        .map_err(|e| DomainError::Io(format!("mkdir {}: {e}", dir.display())))?;
    Ok([
        open_jsonl(&dir.join("trades.jsonl"))?,
        open_jsonl(&dir.join("events.jsonl"))?,
        open_jsonl(&dir.join("regime_1m.jsonl"))?,
        open_jsonl(&dir.join("open_snap_15m.jsonl"))?,
    ])
}

/// Serializes one JSONL record into a buffered writer without flushing per line.
pub fn write_jsonl_buffered<T: Serialize>(
    w: &mut BufWriter<File>,
    val: &T,
    ctx: &str,
) -> Result<(), DomainError> {
    serde_json::to_writer(&mut *w, val).map_err(|e| DomainError::Io(format!("ser {ctx}: {e}")))?;
    w.write_all(b"\n")
        .map_err(|e| DomainError::Io(format!("write {ctx}: {e}")))
}

/// Serializes one JSONL record and flushes immediately (used for pulse/critical sinks).
pub fn write_jsonl_line<T: Serialize>(
    w: &mut BufWriter<File>,
    val: &T,
    ctx: &str,
) -> Result<(), DomainError> {
    write_jsonl_buffered(w, val, ctx)?;
    w.flush()
        .map_err(|e| DomainError::Io(format!("flush {ctx}: {e}")))
}

/// Flushes all per-arm JSONL writers cleanly (called on pulse & EOF).
pub fn flush_writers(writers: &mut [BufWriter<File>]) -> Result<(), DomainError> {
    for w in writers {
        w.flush().map_err(|e| DomainError::Io(e.to_string()))?;
    }
    Ok(())
}

/// Atomically writes pretty-printed JSON using a `.tmp` sibling and bounded rename retries.
pub fn write_json_pretty_atomic<T: Serialize>(path: &Path, val: &T) -> Result<(), DomainError> {
    let json = serde_json::to_string_pretty(val)
        .map_err(|e| DomainError::Io(format!("ser {}: {e}", path.display())))?;
    let tmp = PathBuf::from(format!("{}.tmp", path.display()));
    let mut f = File::create(&tmp)
        .map_err(|e| DomainError::Io(format!("create {}: {e}", tmp.display())))?;
    f.write_all(json.as_bytes())
        .and_then(|_| f.write_all(b"\n"))
        .and_then(|_| f.flush())
        .map_err(|e| DomainError::Io(format!("write {}: {e}", tmp.display())))?;
    drop(f);
    for attempt in 0..10u64 {
        let Err(e) = fs::rename(&tmp, path) else {
            return Ok(());
        };
        let retry = matches!(
            e.kind(),
            std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::WouldBlock
        ) || matches!(e.raw_os_error(), Some(5 | 32));
        if retry && attempt < 9 {
            std::thread::sleep(std::time::Duration::from_millis((attempt + 1) * 2));
            continue;
        }
        let _ = fs::remove_file(&tmp);
        return Err(DomainError::Io(format!("rename {}: {e}", path.display())));
    }
    Ok(())
}
