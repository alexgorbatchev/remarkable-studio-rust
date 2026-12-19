//! Append-only JSONL stroke journal for crash-safe persistence, undo/redo, and timelapse replay.

use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use remarkable_ink::{CanvasProfile, Orientation};
use serde::{Deserialize, Serialize};

use crate::dsl::GridBounds;
use crate::error::{Error, Result};

/// Session metadata written once when a canvas session is initialized.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub profile: CanvasProfile,
    pub orientation: Orientation,
    pub title: String,
    pub created_ms: u64,
}

/// One persisted journal record (either a painting DSL batch, undo, or redo).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum JournalEntry {
    /// Session initialization header (always the first record in `journal.jsonl`).
    Init { meta: SessionMeta },
    /// A committed painting DSL batch that advanced the canvas revision.
    Paint {
        rev: usize,
        ts_ms: u64,
        dsl: String,
        strokes_added: usize,
        bounds: Option<GridBounds>,
    },
    /// Rolled back `count` revisions.
    Undo {
        rev: usize,
        ts_ms: u64,
        count: usize,
    },
    /// Re-applied `count` previously undone revisions.
    Redo {
        rev: usize,
        ts_ms: u64,
        count: usize,
    },
}

/// Append-only JSONL journal stored at `<session_dir>/journal.jsonl`.
#[derive(Clone, Debug)]
pub struct Journal {
    path: PathBuf,
}

impl Journal {
    /// Returns the journal handle for `session_dir/journal.jsonl`.
    pub fn in_dir(session_dir: impl AsRef<Path>) -> Self {
        Self {
            path: session_dir.as_ref().join("journal.jsonl"),
        }
    }

    /// Returns the filesystem path of the JSONL file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Returns true if the journal file already exists on disk.
    pub fn exists(&self) -> bool {
        self.path.exists()
    }

    /// Appends one serialized entry followed by a newline and flushes to disk.
    pub fn append(&self, entry: &JournalEntry) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let line = serde_json::to_string(entry)?;
        let mut file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)?;
        writeln!(file, "{line}")?;
        file.flush()?;
        Ok(())
    }

    /// Reads and parses all journal records in order.
    pub fn read_all(&self) -> Result<Vec<JournalEntry>> {
        if !self.path.exists() {
            return Ok(Vec::new());
        }
        let file = fs::File::open(&self.path)?;
        let reader = BufReader::new(file);
        let mut out = Vec::new();
        for (idx, line) in reader.lines().enumerate() {
            let line = line?;
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            let entry: JournalEntry = serde_json::from_str(trimmed)
                .map_err(|e| Error::Journal(format!("line {}: {e}", idx + 1)))?;
            out.push(entry);
        }
        Ok(out)
    }
}

/// Current UNIX epoch timestamp in milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
