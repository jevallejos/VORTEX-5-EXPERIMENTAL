use std::fs::File;
use std::io::{BufRead, BufReader};

use crate::domain::error::DomainError;
use crate::domain::signals::ablation_types::LiveEvent;

/// Streaming O(1)-RAM NDJSON reader reusing a single line buffer.
pub struct LiveNdjsonReader {
    reader: Box<dyn BufRead>,
    line_buf: String,
    lines_read: u64,
    events_parsed: u64,
    malformed_lines: u64,
}

impl LiveNdjsonReader {
    /// Opens `"-"` (stdin) or a filesystem path with buffered streaming I/O.
    pub fn open(input: &str) -> Result<Self, DomainError> {
        if input == "-" {
            return Ok(Self::from_buf_read(Box::new(BufReader::new(
                std::io::stdin(),
            ))));
        }
        let file = File::open(input).map_err(|e| DomainError::Io(format!("open {input}: {e}")))?;
        Ok(Self::from_buf_read(Box::new(BufReader::new(file))))
    }

    /// Constructs a reader from any boxed `BufRead` source (useful for deterministic tests).
    #[must_use]
    pub fn from_buf_read(reader: Box<dyn BufRead>) -> Self {
        Self {
            reader,
            line_buf: String::with_capacity(4096),
            lines_read: 0,
            events_parsed: 0,
            malformed_lines: 0,
        }
    }

    /// Reads and parses the next valid `LiveEvent`, skipping whitespace and malformed lines.
    pub fn next_event(&mut self) -> Result<Option<LiveEvent>, DomainError> {
        loop {
            self.line_buf.clear();
            let bytes = self
                .reader
                .read_line(&mut self.line_buf)
                .map_err(|e| DomainError::Io(format!("read_line: {e}")))?;
            if bytes == 0 {
                return Ok(None);
            }
            self.lines_read = self.lines_read.saturating_add(1);
            let trimmed = self.line_buf.trim();
            if trimmed.is_empty() {
                continue;
            }
            match serde_json::from_str::<LiveEvent>(trimmed) {
                Ok(ev) => {
                    self.events_parsed = self.events_parsed.saturating_add(1);
                    return Ok(Some(ev));
                }
                Err(_) => {
                    self.malformed_lines = self.malformed_lines.saturating_add(1);
                }
            }
        }
    }

    #[must_use]
    pub const fn lines_read(&self) -> u64 {
        self.lines_read
    }

    #[must_use]
    pub const fn events_parsed(&self) -> u64 {
        self.events_parsed
    }

    #[must_use]
    pub const fn malformed_lines(&self) -> u64 {
        self.malformed_lines
    }
}
