use std::fs::{self, OpenOptions};
use std::io::Write;

use anyhow::{Context, Result};

use crate::core::model::JournalEntry;
use crate::core::store::Project;

/// Append one journal entry as a single JSON line.
///
/// The line is written with a single `write_all` call and `sync_data` is
/// called afterwards, so a partially written line is unlikely to be observed.
pub fn append(project: &Project, entry: &JournalEntry) -> Result<()> {
    let path = project.journal_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).ok();
    }

    let mut line = serde_json::to_vec(entry).context("serialize journal entry")?;
    line.push(b'\n');

    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .with_context(|| format!("open journal {}", path.display()))?;
    f.write_all(&line)
        .with_context(|| format!("write journal {}", path.display()))?;
    f.sync_data().ok();
    Ok(())
}

/// Read all journal entries. Blank or unparseable lines are skipped.
/// Returns an empty vector if the file does not exist.
pub fn read_all(project: &Project) -> Result<Vec<JournalEntry>> {
    let path = project.journal_path();
    if !path.exists() {
        return Ok(Vec::new());
    }

    let data = fs::read(&path).with_context(|| format!("read journal {}", path.display()))?;

    let mut out = Vec::new();
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        // Trim trailing CR for safety.
        let line = if line.last() == Some(&b'\r') {
            &line[..line.len() - 1]
        } else {
            line
        };
        if line.is_empty() {
            continue;
        }
        match serde_json::from_slice::<JournalEntry>(line) {
            Ok(e) => out.push(e),
            Err(_) => continue,
        }
    }
    Ok(out)
}
