//! Negative memory (v0.3): what the user rolled back, told to the agent once.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::core::diff::{Change, ChangeKind};
use crate::core::journal;
use crate::core::model::now_iso;
use crate::core::redact::{sanitize_command, MAX_COMMAND_CHARS};
use crate::core::store::{write_atomic, Project};

/// Maximum number of characters in the context text handed to the agent.
pub const CONTEXT_LIMIT: usize = 600;

const MAX_COMMANDS: usize = 20;
const MAX_COMMANDS_IN_TEXT: usize = 3;
const COMMAND_TEXT_LIMIT: usize = 80;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changed {
    pub deleted: usize,
    pub modified: usize,
    pub added: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub v: u32,
    pub ts: String,
    pub undone_to: String,
    pub commands: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub changed: Changed,
}

pub fn path(project: &Project) -> PathBuf {
    project.dir().join("tombstones.jsonl")
}

fn cursor_path(project: &Project) -> PathBuf {
    project.dir().join("tombstones.cursor")
}

/// Commands recorded in the journal from the first entry with `snapshot_id`
/// (inclusive) to the end, excluding pre-restore/checkpoint/manual actions.
/// Sanitized and capped to the last `MAX_COMMANDS`.
pub fn commands_since(project: &Project, snapshot_id: &str) -> Vec<String> {
    let entries = match journal::read_all(project) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let start = match entries.iter().position(|e| e.snapshot_id == snapshot_id) {
        Some(p) => p,
        None => return Vec::new(),
    };

    let mut out: Vec<String> = Vec::new();
    for e in &entries[start..] {
        if matches!(e.action.as_str(), "pre-restore" | "checkpoint" | "manual") {
            continue;
        }
        if let Some(cmd) = e.command.as_deref() {
            if !cmd.trim().is_empty() {
                out.push(sanitize_command(cmd, MAX_COMMAND_CHARS));
            }
        }
    }
    if out.len() > MAX_COMMANDS {
        let drop = out.len() - MAX_COMMANDS;
        out.drain(0..drop);
    }
    out
}

/// Count changes, optionally restricted to the given paths (a path matches
/// itself and any descendant).
pub fn count_changes(changes: &[Change], paths: &[String]) -> Changed {
    let normalized: Vec<String> = paths
        .iter()
        .map(|p| {
            let mut s = p.as_str();
            if let Some(stripped) = s.strip_prefix("./") {
                s = stripped;
            }
            let s = s.strip_suffix('/').unwrap_or(s);
            s.to_string()
        })
        .filter(|s| !s.is_empty())
        .collect();

    let mut out = Changed::default();
    for ch in changes {
        let matches = if normalized.is_empty() {
            true
        } else {
            normalized
                .iter()
                .any(|p| ch.path == *p || ch.path.starts_with(&format!("{}/", p)))
        };
        if !matches {
            continue;
        }
        match ch.kind {
            ChangeKind::Added => out.added += 1,
            ChangeKind::Modified => out.modified += 1,
            ChangeKind::Deleted => out.deleted += 1,
        }
    }
    out
}

/// Append a tombstone record and return it.
pub fn record(
    project: &Project,
    undone_to: &str,
    commands: Vec<String>,
    reason: Option<String>,
    changed: Changed,
) -> Result<Tombstone> {
    let reason = reason.and_then(|r| {
        let s = sanitize_command(&r, MAX_COMMAND_CHARS);
        if s.trim().is_empty() {
            None
        } else {
            Some(s)
        }
    });

    let t = Tombstone {
        v: 1,
        ts: now_iso(),
        undone_to: undone_to.to_string(),
        commands,
        reason,
        changed,
    };

    let p = path(project);
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent).ok();
    }
    let mut line = serde_json::to_vec(&t).context("serialize tombstone")?;
    line.push(b'\n');
    let mut f = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&p)
        .with_context(|| format!("open tombstones {}", p.display()))?;
    f.write_all(&line)
        .with_context(|| format!("write tombstones {}", p.display()))?;
    f.sync_data().ok();
    Ok(t)
}

/// Read all valid tombstone records in file order.
pub fn read_all(project: &Project) -> Vec<Tombstone> {
    let p = path(project);
    let data = match fs::read(&p) {
        Ok(d) => d,
        Err(_) => return Vec::new(),
    };
    let mut out = Vec::new();
    for line in data.split(|b| *b == b'\n') {
        if line.is_empty() {
            continue;
        }
        let line = if line.last() == Some(&b'\r') {
            &line[..line.len() - 1]
        } else {
            line
        };
        if line.is_empty() {
            continue;
        }
        if let Ok(t) = serde_json::from_slice::<Tombstone>(line) {
            out.push(t);
        }
    }
    out
}

/// Remove all tombstones and reset the cursor. Returns the number removed.
pub fn clear(project: &Project) -> Result<usize> {
    let n = read_all(project).len();
    for p in [path(project), cursor_path(project)] {
        match fs::remove_file(&p) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(anyhow::Error::from(e).context(format!("remove {}", p.display())));
            }
        }
    }
    Ok(n)
}

fn read_cursor(project: &Project) -> usize {
    let p = cursor_path(project);
    match fs::read_to_string(&p) {
        Ok(s) => s.trim().parse::<usize>().unwrap_or(0),
        Err(_) => 0,
    }
}

fn write_cursor(project: &Project, n: usize) {
    let p = cursor_path(project);
    let _ = write_atomic(&p, n.to_string().as_bytes());
}

/// Return up to `max` fresh tombstones (not yet handed out, not older than
/// `max_age`), advancing the cursor so each record is returned at most once.
pub fn take_fresh(
    project: &Project,
    now: DateTime<Utc>,
    max_age: Duration,
    max: usize,
) -> Vec<Tombstone> {
    let all = read_all(project);
    let len = all.len();
    let mut cursor = read_cursor(project);
    if cursor > len {
        cursor = 0;
    }

    let max_age_secs = max_age.as_secs() as i64;
    let future_slack = chrono::Duration::seconds(60);

    let mut candidates: Vec<Tombstone> = Vec::new();
    for t in &all[cursor..] {
        let ts = match DateTime::parse_from_rfc3339(&t.ts) {
            Ok(d) => d.with_timezone(&Utc),
            Err(_) => continue,
        };
        if ts > now + future_slack {
            continue;
        }
        let age = now.signed_duration_since(ts);
        if age.num_seconds() > max_age_secs {
            continue;
        }
        candidates.push(t.clone());
    }

    if candidates.len() > max {
        let drop = candidates.len() - max;
        candidates.drain(0..drop);
    }

    if len != cursor {
        write_cursor(project, len);
    }

    candidates
}

fn counts_text(c: &Changed) -> String {
    let mut s = format!("deleted {}, modified {}", c.deleted, c.modified);
    if c.added > 0 {
        s.push_str(&format!(", added {}", c.added));
    }
    s
}

fn reason_text(r: &Option<String>) -> String {
    match r {
        Some(s) if !s.trim().is_empty() => format!(" Reason: \"{}\".", s),
        _ => String::new(),
    }
}

fn commands_text(cmds: &[String]) -> String {
    let shown: Vec<String> = cmds
        .iter()
        .take(MAX_COMMANDS_IN_TEXT)
        .map(|c| format!("\"{}\"", sanitize_command(c, COMMAND_TEXT_LIMIT)))
        .collect();
    let mut s = shown.join(", ");
    if cmds.len() > MAX_COMMANDS_IN_TEXT {
        s.push_str(&format!(" and {} more", cmds.len() - MAX_COMMANDS_IN_TEXT));
    }
    s
}

/// Build the context text handed to the agent, or `None` if `items` is empty.
///
/// Every line gets an equal share of `CONTEXT_LIMIT`; when a line is too long
/// its description is shortened, but the closing instruction is always kept.
pub fn context_text(items: &[Tombstone]) -> Option<String> {
    if items.is_empty() {
        return None;
    }
    let n = items.len();
    let budget = CONTEXT_LIMIT.saturating_sub(n - 1) / n;
    let mut lines: Vec<String> = Vec::with_capacity(n);
    for t in items {
        let counts = counts_text(&t.changed);
        let reason = reason_text(&t.reason);
        let (body, tail) = if t.commands.is_empty() {
            (
                format!("Parry: the user rolled back the project files to an earlier snapshot ({counts}).{reason}"),
                " Do not redo these changes without asking.",
            )
        } else {
            (
                format!(
                    "Parry: the user rolled back your earlier command(s) {} ({counts}).{reason}",
                    commands_text(&t.commands)
                ),
                " Do not repeat them without asking.",
            )
        };
        let room = budget.saturating_sub(tail.chars().count());
        let body = if body.chars().count() > room {
            let mut cut: String = body.chars().take(room.saturating_sub(1)).collect();
            cut.push('…');
            cut
        } else {
            body
        };
        lines.push(format!("{body}{tail}"));
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::diff::ChangeKind;
    use crate::core::model::JournalEntry;
    use tempfile::TempDir;

    fn setup() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        (store, root, project)
    }

    fn append_entry(project: &Project, snapshot_id: &str, action: &str, command: Option<&str>) {
        let e = JournalEntry {
            v: 1,
            ts: now_iso(),
            project_id: project.id.clone(),
            snapshot_id: snapshot_id.to_string(),
            agent: "claude-code".to_string(),
            session_id: None,
            action: action.to_string(),
            command: command.map(|s| s.to_string()),
            name: None,
            skipped: None,
        };
        journal::append(project, &e).unwrap();
    }

    #[test]
    fn commands_since_filters_and_masks() {
        let (_s, _r, project) = setup();
        append_entry(&project, "s0", "bash", Some("echo before"));
        append_entry(&project, "s1", "bash", Some("export API_KEY=abc"));
        append_entry(&project, "s1", "pre-restore", Some("ignored"));
        append_entry(&project, "s1", "bash", Some("rm -rf src"));
        let cmds = commands_since(&project, "s1");
        assert_eq!(cmds, vec!["export API_KEY=***", "rm -rf src"]);
    }

    #[test]
    fn commands_since_unknown_snapshot_is_empty() {
        let (_s, _r, project) = setup();
        append_entry(&project, "s1", "bash", Some("ls"));
        assert!(commands_since(&project, "nope").is_empty());
    }

    #[test]
    fn count_changes_with_and_without_paths() {
        let changes = vec![
            Change {
                kind: ChangeKind::Deleted,
                path: "src/a.rs".to_string(),
            },
            Change {
                kind: ChangeKind::Modified,
                path: "srcx/b".to_string(),
            },
            Change {
                kind: ChangeKind::Added,
                path: "README.md".to_string(),
            },
        ];
        let all = count_changes(&changes, &[]);
        assert_eq!(
            all,
            Changed {
                deleted: 1,
                modified: 1,
                added: 1
            }
        );
        let scoped = count_changes(&changes, &["src".to_string()]);
        assert_eq!(
            scoped,
            Changed {
                deleted: 1,
                modified: 0,
                added: 0
            }
        );
    }

    #[test]
    fn record_and_read_all_roundtrip() {
        let (_s, _r, project) = setup();
        let t = record(
            &project,
            "snap-1",
            vec!["rm -rf src".to_string()],
            None,
            Changed {
                deleted: 2,
                modified: 0,
                added: 0,
            },
        )
        .unwrap();
        assert_eq!(t.v, 1);
        let all = read_all(&project);
        assert_eq!(all.len(), 1);
        assert_eq!(all[0], t);
        let raw = fs::read_to_string(path(&project)).unwrap();
        assert!(!raw.contains("\"reason\""), "raw: {raw}");
    }

    #[test]
    fn take_fresh_returns_once() {
        let (_s, _r, project) = setup();
        record(
            &project,
            "s1",
            vec!["rm -rf src".to_string()],
            None,
            Changed::default(),
        )
        .unwrap();
        let now = Utc::now();
        let first = take_fresh(&project, now, Duration::from_secs(7200), 3);
        assert_eq!(first.len(), 1);
        let second = take_fresh(&project, now, Duration::from_secs(7200), 3);
        assert!(second.is_empty());
    }

    #[test]
    fn take_fresh_skips_old_records() {
        let (_s, _r, project) = setup();
        let old_ts = (Utc::now() - chrono::Duration::hours(3)).to_rfc3339();
        let t = Tombstone {
            v: 1,
            ts: old_ts,
            undone_to: "s1".to_string(),
            commands: vec![],
            reason: None,
            changed: Changed::default(),
        };
        let mut line = serde_json::to_vec(&t).unwrap();
        line.push(b'\n');
        fs::write(path(&project), &line).unwrap();
        let got = take_fresh(&project, Utc::now(), Duration::from_secs(7200), 3);
        assert!(got.is_empty());
    }

    #[test]
    fn take_fresh_keeps_last_max() {
        let (_s, _r, project) = setup();
        for i in 0..5 {
            record(
                &project,
                &format!("s{i}"),
                vec![format!("cmd{i}")],
                None,
                Changed::default(),
            )
            .unwrap();
        }
        let got = take_fresh(&project, Utc::now(), Duration::from_secs(7200), 3);
        assert_eq!(got.len(), 3);
        assert_eq!(got[0].undone_to, "s2");
        assert_eq!(got[1].undone_to, "s3");
        assert_eq!(got[2].undone_to, "s4");
    }

    #[test]
    fn clear_removes_and_resets_cursor() {
        let (_s, _r, project) = setup();
        record(
            &project,
            "s1",
            vec!["a".to_string()],
            None,
            Changed::default(),
        )
        .unwrap();
        let _ = take_fresh(&project, Utc::now(), Duration::from_secs(7200), 3);
        let n = clear(&project).unwrap();
        assert_eq!(n, 1);
        assert!(!path(&project).exists());
        assert!(!cursor_path(&project).exists());

        record(
            &project,
            "s2",
            vec!["b".to_string()],
            None,
            Changed::default(),
        )
        .unwrap();
        let got = take_fresh(&project, Utc::now(), Duration::from_secs(7200), 3);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].undone_to, "s2");
    }

    #[test]
    fn context_text_empty_is_none() {
        assert!(context_text(&[]).is_none());
    }

    #[test]
    fn context_text_contains_expected_fragments() {
        let t = Tombstone {
            v: 1,
            ts: now_iso(),
            undone_to: "s1".to_string(),
            commands: vec!["rm -rf src .env".to_string()],
            reason: None,
            changed: Changed {
                deleted: 2,
                modified: 0,
                added: 0,
            },
        };
        let text = context_text(&[t]).unwrap();
        assert!(text.contains("rm -rf src .env"), "text: {text}");
        assert!(text.contains("deleted 2, modified 0"), "text: {text}");
        assert!(
            text.contains("Do not repeat them without asking."),
            "text: {text}"
        );
    }

    #[test]
    fn context_text_is_bounded() {
        let long_cmd = "x".repeat(200);
        let long_reason = "r".repeat(200);
        let items: Vec<Tombstone> = (0..3)
            .map(|_| Tombstone {
                v: 1,
                ts: now_iso(),
                undone_to: "s1".to_string(),
                commands: vec![long_cmd.clone(); 20],
                reason: Some(long_reason.clone()),
                changed: Changed {
                    deleted: 1,
                    modified: 1,
                    added: 1,
                },
            })
            .collect();
        let text = context_text(&items).unwrap();
        assert!(
            text.chars().count() <= CONTEXT_LIMIT,
            "len: {}",
            text.chars().count()
        );
        assert_eq!(text.lines().count(), 3);
        for line in text.lines() {
            assert!(
                line.ends_with("Do not repeat them without asking."),
                "{line}"
            );
        }
    }
}
