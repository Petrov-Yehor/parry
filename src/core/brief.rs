//! `parry brief`: short deterministic hand-over text (recent agent commands,
//! file changes, rollbacks). No LLM involved.

use chrono::{DateTime, Utc};
use serde::Serialize;

use crate::core::diff::{diff, ChangeKind};
use crate::core::gc::list_existing;
use crate::core::journal;
use crate::core::model::SnapshotMeta;
use crate::core::redact::sanitize_command;
use crate::core::store::Project;
use crate::core::tombstone;

/// Maximum number of characters in the rendered text.
pub const TEXT_LIMIT: usize = 1500;
/// Maximum number of paths shown per change kind.
pub const MAX_PATHS: usize = 20;
/// Maximum number of agent commands shown.
pub const MAX_COMMANDS: usize = 10;
/// Maximum number of characters kept per command.
pub const COMMAND_CHARS: usize = 120;
/// Maximum number of rollbacks shown.
const MAX_ROLLBACKS: usize = 5;

const TRUNCATION_SUFFIX: &str = "\n…(truncated)";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Rollback {
    pub ts: String,
    pub undone_to: String,
    pub commands: Vec<String>,
    pub reason: Option<String>,
    pub deleted: usize,
    pub modified: usize,
    pub added: usize,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct Brief {
    /// Folder name of `project.root` only (never the full path).
    pub project: String,
    /// ISO time of the period start, format `%Y-%m-%dT%H:%M:%SZ`.
    pub since: String,
    /// Snapshot the file changes are compared against.
    pub base_snapshot: Option<String>,
    /// Last `MAX_COMMANDS` agent commands in the period, oldest first.
    pub commands: Vec<String>,
    pub commands_total: usize,
    /// First `MAX_PATHS` added paths, sorted.
    pub added: Vec<String>,
    /// First `MAX_PATHS` modified paths, sorted.
    pub modified: Vec<String>,
    /// First `MAX_PATHS` deleted paths, sorted.
    pub deleted: Vec<String>,
    pub added_total: usize,
    pub modified_total: usize,
    pub deleted_total: usize,
    /// Tombstones with `ts >= since`, at most the last `MAX_ROLLBACKS`.
    pub rollbacks: Vec<Rollback>,
}

fn parse_ts(s: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .ok()
        .map(|d| d.with_timezone(&Utc))
}

/// The oldest snapshot whose `created_at` is `>= since`, or `None`.
pub fn base_for(project: &Project, since: DateTime<Utc>) -> Option<SnapshotMeta> {
    let existing = list_existing(project); // newest first
    existing
        .into_iter()
        .rev()
        .find(|m| parse_ts(&m.created_at).map(|t| t >= since).unwrap_or(false))
}

fn project_name(project: &Project) -> String {
    project
        .root
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "project".to_string())
}

fn collect_commands(project: &Project, since: DateTime<Utc>) -> (Vec<String>, usize) {
    let entries = match journal::read_all(project) {
        Ok(v) => v,
        Err(_) => return (Vec::new(), 0),
    };
    let mut out: Vec<String> = Vec::new();
    for e in &entries {
        let ts = match parse_ts(&e.ts) {
            Some(t) => t,
            None => continue,
        };
        if ts < since {
            continue;
        }
        if matches!(e.action.as_str(), "pre-restore" | "checkpoint" | "manual") {
            continue;
        }
        if let Some(cmd) = e.command.as_deref() {
            if !cmd.trim().is_empty() {
                out.push(sanitize_command(cmd, COMMAND_CHARS));
            }
        }
    }
    let total = out.len();
    if out.len() > MAX_COMMANDS {
        let drop = out.len() - MAX_COMMANDS;
        out.drain(0..drop);
    }
    (out, total)
}

fn collect_changes(
    project: &Project,
    base: Option<&SnapshotMeta>,
) -> (Vec<String>, Vec<String>, Vec<String>, usize, usize, usize) {
    let mut added: Vec<String> = Vec::new();
    let mut modified: Vec<String> = Vec::new();
    let mut deleted: Vec<String> = Vec::new();

    if let Some(meta) = base {
        if let Ok(changes) = diff(project, meta) {
            for ch in changes {
                match ch.kind {
                    ChangeKind::Added => added.push(ch.path),
                    ChangeKind::Modified => modified.push(ch.path),
                    ChangeKind::Deleted => deleted.push(ch.path),
                }
            }
        }
    }

    added.sort();
    modified.sort();
    deleted.sort();

    let added_total = added.len();
    let modified_total = modified.len();
    let deleted_total = deleted.len();

    added.truncate(MAX_PATHS);
    modified.truncate(MAX_PATHS);
    deleted.truncate(MAX_PATHS);

    (
        added,
        modified,
        deleted,
        added_total,
        modified_total,
        deleted_total,
    )
}

fn collect_rollbacks(project: &Project, since: DateTime<Utc>) -> Vec<Rollback> {
    let all = tombstone::read_all(project);
    let mut out: Vec<Rollback> = Vec::new();
    for t in all {
        let ts = match parse_ts(&t.ts) {
            Some(t) => t,
            None => continue,
        };
        if ts < since {
            continue;
        }
        out.push(Rollback {
            ts: t.ts,
            undone_to: t.undone_to,
            commands: t
                .commands
                .iter()
                .map(|c| sanitize_command(c, COMMAND_CHARS))
                .collect(),
            reason: t.reason,
            deleted: t.changed.deleted,
            modified: t.changed.modified,
            added: t.changed.added,
        });
    }
    if out.len() > MAX_ROLLBACKS {
        let drop = out.len() - MAX_ROLLBACKS;
        out.drain(0..drop);
    }
    out
}

/// Build a `Brief` for the period starting at `since`, comparing files against
/// `base` (if any).
pub fn build(project: &Project, since: DateTime<Utc>, base: Option<&SnapshotMeta>) -> Brief {
    let (commands, commands_total) = collect_commands(project, since);
    let (added, modified, deleted, added_total, modified_total, deleted_total) =
        collect_changes(project, base);
    let rollbacks = collect_rollbacks(project, since);

    Brief {
        project: project_name(project),
        since: since.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        base_snapshot: base.map(|m| m.id.clone()),
        commands,
        commands_total,
        added,
        modified,
        deleted,
        added_total,
        modified_total,
        deleted_total,
        rollbacks,
    }
}

fn push_paths(lines: &mut Vec<String>, prefix: &str, paths: &[String], total: usize, word: &str) {
    for p in paths {
        lines.push(format!("{prefix}{p}"));
    }
    if total > paths.len() {
        lines.push(format!("  … and {} more {}", total - paths.len(), word));
    }
}

/// Render the brief as plain text, at most `TEXT_LIMIT` characters.
pub fn render_text(b: &Brief) -> String {
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!(
        "Parry brief: project {}, since {}",
        b.project, b.since
    ));

    if b.commands.is_empty() {
        lines.push("Agent commands: none.".to_string());
    } else {
        let suffix = if b.commands_total > b.commands.len() {
            ", last 10 shown"
        } else {
            ""
        };
        lines.push(format!(
            "Agent commands ({}, oldest first{}):",
            b.commands_total, suffix
        ));
        for c in &b.commands {
            lines.push(format!("- {}", c));
        }
    }

    if !b.rollbacks.is_empty() {
        lines.push("Rollbacks by the user:".to_string());
        for r in &b.rollbacks {
            let cmds = if r.commands.is_empty() {
                "no agent commands".to_string()
            } else {
                sanitize_command(&r.commands.join("; "), 200)
            };
            let reason = match &r.reason {
                Some(s) if !s.trim().is_empty() => format!(", reason: \"{}\"", s),
                _ => String::new(),
            };
            lines.push(format!(
                "- {}: undone to {}, {} (deleted {}, modified {}, added {}){}",
                r.ts, r.undone_to, cmds, r.deleted, r.modified, r.added, reason
            ));
        }
        lines.push("Do not repeat rolled-back commands without asking.".to_string());
    }

    match &b.base_snapshot {
        None => lines.push("Files: no snapshot in this period.".to_string()),
        Some(base) => {
            if b.added_total == 0 && b.modified_total == 0 && b.deleted_total == 0 {
                lines.push(format!("Files: no changes since snapshot {}.", base));
            } else {
                lines.push(format!(
                    "Files changed since snapshot {} ({} added, {} modified, {} deleted):",
                    base, b.added_total, b.modified_total, b.deleted_total
                ));
                push_paths(&mut lines, "D ", &b.deleted, b.deleted_total, "deleted");
                push_paths(&mut lines, "M ", &b.modified, b.modified_total, "modified");
                push_paths(&mut lines, "A ", &b.added, b.added_total, "added");
            }
        }
    }

    let text = lines.join("\n");
    if text.chars().count() <= TEXT_LIMIT {
        return text;
    }
    let keep = TEXT_LIMIT.saturating_sub(TRUNCATION_SUFFIX.chars().count());
    let mut out: String = text.chars().take(keep).collect();
    out.push_str(TRUNCATION_SUFFIX);
    out
}

/// Render the brief as pretty JSON (or `"{}"` on serialization error).
pub fn render_json(b: &Brief) -> String {
    serde_json::to_string_pretty(b).unwrap_or_else(|_| "{}".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::model::Event;
    use crate::core::snapshot::create_snapshot_with;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn setup() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        (store, root, project)
    }

    fn write(path: &Path, data: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    fn snap(project: &Project, cmd: &str) -> SnapshotMeta {
        let ev = Event {
            cwd: project.root.clone(),
            agent: "claude-code".to_string(),
            session_id: None,
            action: "bash".to_string(),
            command: Some(cmd.to_string()),
            name: None,
        };
        create_snapshot_with(project, &ev, &ReflinkBackend, &Default::default()).unwrap()
    }

    #[test]
    fn brief_lists_commands_changes_and_masks() {
        let (_s, _r, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        write(&project.root.join(".env"), b"SECRET=1");
        let _meta = snap(&project, "export API_KEY=sk-1 && rm a.txt");

        fs::remove_file(project.root.join("a.txt")).unwrap();
        write(&project.root.join("b.txt"), b"new");

        let since = Utc::now() - chrono::Duration::minutes(30);
        let base = base_for(&project, since);
        let brief = build(&project, since, base.as_ref());
        let text = render_text(&brief);

        assert!(
            text.contains("export API_KEY=*** && rm a.txt"),
            "text: {text}"
        );
        assert!(!text.contains("sk-1"), "text: {text}");
        assert!(text.contains("D a.txt"), "text: {text}");
        assert!(text.contains("A b.txt"), "text: {text}");
        assert!(
            text.contains("1 added, 0 modified, 1 deleted"),
            "text: {text}"
        );
    }

    #[test]
    fn brief_without_snapshots() {
        let (_s, _r, project) = setup();
        let since = Utc::now() - chrono::Duration::minutes(30);
        let base = base_for(&project, since);
        assert!(base.is_none());
        let brief = build(&project, since, base.as_ref());
        let text = render_text(&brief);
        assert!(text.contains("Agent commands: none."), "text: {text}");
        assert!(
            text.contains("Files: no snapshot in this period."),
            "text: {text}"
        );
    }

    #[test]
    fn brief_text_is_limited() {
        let (_s, _r, project) = setup();
        for i in 0..100 {
            write(&project.root.join(format!("f{:03}", i)), b"x");
        }
        let _meta = snap(&project, "initial");
        for i in 0..100 {
            fs::remove_file(project.root.join(format!("f{:03}", i))).unwrap();
        }
        let long_cmd = "x".repeat(300);
        for _ in 0..30 {
            let _ = snap(&project, &long_cmd);
        }

        let since = Utc::now() - chrono::Duration::hours(1);
        let base = base_for(&project, since);
        let brief = build(&project, since, base.as_ref());
        let text = render_text(&brief);

        assert!(
            text.chars().count() <= TEXT_LIMIT,
            "len: {}",
            text.chars().count()
        );
        assert!(
            text.contains("… and 80 more deleted") || text.ends_with("…(truncated)"),
            "text: {text}"
        );
        assert_eq!(brief.deleted.len(), MAX_PATHS);
        assert_eq!(brief.deleted_total, 100);
    }

    #[test]
    fn brief_json_roundtrip_fields() {
        let (_s, _r, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let _meta = snap(&project, "ls");
        let since = Utc::now() - chrono::Duration::minutes(30);
        let base = base_for(&project, since);
        let brief = build(&project, since, base.as_ref());
        let json = render_json(&brief);
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert!(v.get("commands").is_some(), "json: {json}");
        assert!(v.get("deleted_total").is_some(), "json: {json}");
        assert!(v.get("base_snapshot").is_some(), "json: {json}");
    }
}
