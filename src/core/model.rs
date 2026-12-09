//! Core data model: events, project metadata, snapshot metadata, journal entries.
//!
//! Field names and types mirror the JSON schemas in SPEC.md section 4 exactly.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// Current on-disk format version for all persisted JSON documents.
pub const FORMAT_VERSION: u32 = 1;

/// Returns the current UTC time formatted like `2026-12-08T18:30:00.123Z`.
pub fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A single agent action that triggers a snapshot.
///
/// This is an in-memory type only; it is not serialized directly.
#[derive(Debug, Clone)]
pub struct Event {
    pub cwd: PathBuf,
    pub agent: String,
    pub session_id: Option<String>,
    pub action: String,
    pub command: Option<String>,
    /// Checkpoint name (`action: "checkpoint"` only).
    pub name: Option<String>,
}

/// Contents of `project.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProjectMeta {
    pub format_version: u32,
    pub project_id: String,
    pub root_path: String,
    pub created_at: String,
}

/// Contents of `snapshots.noindex/<snapshot_id>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SnapshotMeta {
    pub format_version: u32,
    pub id: String,
    pub project_id: String,
    pub created_at: String,
    pub agent: String,
    pub session_id: Option<String>,
    pub action: String,
    pub command: Option<String>,
    pub backend: String,
    pub external_tree_dir: Option<String>,
    pub entries: Vec<String>,
    pub skipped: Vec<String>,
    pub duration_ms: u64,
    /// Checkpoint name (v0.3, optional; absent in older files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// A single line in `journal.jsonl`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct JournalEntry {
    pub v: u32,
    pub ts: String,
    pub project_id: String,
    pub snapshot_id: String,
    pub agent: String,
    pub session_id: Option<String>,
    pub action: String,
    pub command: Option<String>,
    /// Checkpoint name (v0.3, optional; absent in older lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// v0.5: the command ran WITHOUT a snapshot (e.g. "too large: …");
    /// `snapshot_id` is then empty. Optional; absent in older lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skipped: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshot_meta_roundtrip_spec_example() {
        let json = r#"{
            "format_version": 1,
            "id": "1765218600123-4f9a2c",
            "project_id": "a1b2c3d4e5f60718",
            "created_at": "2026-12-08T18:30:00.123Z",
            "agent": "claude-code",
            "session_id": "sess_abc123",
            "action": "bash",
            "command": "rm -rf src .env",
            "backend": "apfs_clone",
            "external_tree_dir": null,
            "entries": [".env", "Cargo.toml", "src"],
            "skipped": [" UnixSocket: .postgres.sock "],
            "duration_ms": 8
        }"#;

        let meta: SnapshotMeta = serde_json::from_str(json).expect("parse spec example");
        assert_eq!(meta.format_version, FORMAT_VERSION);
        assert_eq!(meta.id, "1765218600123-4f9a2c");
        assert_eq!(meta.project_id, "a1b2c3d4e5f60718");
        assert_eq!(meta.created_at, "2026-12-08T18:30:00.123Z");
        assert_eq!(meta.agent, "claude-code");
        assert_eq!(meta.session_id.as_deref(), Some("sess_abc123"));
        assert_eq!(meta.action, "bash");
        assert_eq!(meta.command.as_deref(), Some("rm -rf src .env"));
        assert_eq!(meta.backend, "apfs_clone");
        assert!(meta.external_tree_dir.is_none());
        assert_eq!(meta.entries, vec![".env", "Cargo.toml", "src"]);
        assert_eq!(meta.skipped, vec![" UnixSocket: .postgres.sock "]);
        assert_eq!(meta.duration_ms, 8);

        let reserialized = serde_json::to_string(&meta).expect("serialize");
        let reparsed: SnapshotMeta = serde_json::from_str(&reserialized).expect("reparse");
        assert_eq!(meta, reparsed);
    }

    #[test]
    fn journal_entry_roundtrip_spec_example() {
        let json = r#"{"v":1,"ts":"2026-12-08T18:30:00.123Z","project_id":"a1b2c3d4e5f60718","snapshot_id":"1765218600123-4f9a2c","agent":"claude-code","session_id":"sess_abc123","action":"bash","command":"rm -rf src .env"}"#;
        let entry: JournalEntry = serde_json::from_str(json).expect("parse journal line");
        assert_eq!(entry.v, FORMAT_VERSION);
        assert_eq!(entry.snapshot_id, "1765218600123-4f9a2c");
        let reserialized = serde_json::to_string(&entry).expect("serialize");
        let reparsed: JournalEntry = serde_json::from_str(&reserialized).expect("reparse");
        assert_eq!(entry, reparsed);
        assert!(entry.name.is_none());
        // Optional field is omitted when absent, written when present.
        assert!(!reserialized.contains("\"name\""));
        let named = r#"{"v":1,"ts":"t","project_id":"p","snapshot_id":"s","agent":"manual","session_id":null,"action":"checkpoint","command":null,"name":"a"}"#;
        let named: JournalEntry = serde_json::from_str(named).expect("parse named");
        assert_eq!(named.name.as_deref(), Some("a"));
    }

    #[test]
    fn project_meta_roundtrip_spec_example() {
        let json = r#"{
            "format_version": 1,
            "project_id": "a1b2c3d4e5f60718",
            "root_path": "/Users/egor/code/my-app",
            "created_at": "2026-12-08T18:30:00.123Z"
        }"#;
        let meta: ProjectMeta = serde_json::from_str(json).expect("parse project.json");
        assert_eq!(meta.format_version, FORMAT_VERSION);
        assert_eq!(meta.root_path, "/Users/egor/code/my-app");
        let reserialized = serde_json::to_string(&meta).expect("serialize");
        let reparsed: ProjectMeta = serde_json::from_str(&reserialized).expect("reparse");
        assert_eq!(meta, reparsed);
    }

    #[test]
    fn now_iso_has_expected_shape() {
        let s = now_iso();
        // e.g. 2026-12-08T18:30:00.123Z
        assert_eq!(s.len(), 24, "unexpected length: {s}");
        assert!(s.ends_with('Z'), "must end with Z: {s}");
        assert_eq!(&s[4..5], "-");
        assert_eq!(&s[7..8], "-");
        assert_eq!(&s[10..11], "T");
        assert_eq!(&s[13..14], ":");
        assert_eq!(&s[16..17], ":");
        assert_eq!(&s[19..20], ".");
    }
}
