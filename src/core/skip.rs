//! Handling for commands that ran WITHOUT a snapshot because the project is
//! too large for the copy backend (see `crate::backend::reflink::Limits`).

use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use anyhow::Result;

use crate::backend::reflink;
use crate::core::journal;
use crate::core::model::{now_iso, Event, JournalEntry};
use crate::core::snapshot::read_meta;
use crate::core::store::Project;

/// True if the snapshot error was caused by the copy-backend limits.
pub fn is_too_large(err: &anyhow::Error) -> bool {
    for cause in err.chain() {
        if let Some(io_err) = cause.downcast_ref::<std::io::Error>() {
            if reflink::is_limit_exceeded(io_err) {
                return true;
            }
        }
        if cause.to_string().contains("limit exceeded") {
            return true;
        }
    }
    false
}

/// Append a journal line for a command that ran without a snapshot.
pub fn record(project: &Project, ev: &Event, detail: &str) -> Result<()> {
    let entry = JournalEntry {
        v: 1,
        ts: now_iso(),
        project_id: project.id.clone(),
        snapshot_id: String::new(),
        agent: ev.agent.clone(),
        session_id: ev.session_id.clone(),
        action: ev.action.clone(),
        command: ev.command.clone(),
        name: ev.name.clone(),
        skipped: Some(format!("too large: {detail}")),
    };
    journal::append(project, &entry)
}

fn marker_path(project: &Project) -> PathBuf {
    project.dir().join("skip.warned")
}

/// One warning per agent session.
///
/// The marker file holds the session id (`"-"` when `None`). Returns `true`
/// (and rewrites the marker) when:
/// - the marker is missing, or
/// - its trimmed content differs from the session id, or
/// - `session_id` is `None` and the marker's mtime is older than 3600 s.
pub fn should_warn(project: &Project, session_id: Option<&str>) -> bool {
    let path = marker_path(project);
    let want = session_id.unwrap_or("-");

    let existing = std::fs::read_to_string(&path).ok();
    let should = match existing {
        None => true,
        Some(content) => {
            let content = content.trim();
            if content != want {
                true
            } else if session_id.is_none() {
                // Same "-" marker: only re-warn if it is stale.
                match std::fs::metadata(&path).and_then(|m| m.modified()) {
                    Ok(mtime) => match SystemTime::now().duration_since(mtime) {
                        Ok(age) => age > Duration::from_secs(3600),
                        Err(_) => true,
                    },
                    Err(_) => true,
                }
            } else {
                false
            }
        }
    };

    if should {
        let _ = std::fs::write(&path, want);
    }
    should
}

/// Warning text shown to the user (and injected into agent context).
pub fn warning_text(detail: &str) -> String {
    format!(
        "⚠️ Parry: this project is too large to snapshot by copying ({detail}). \
         This command and the next ones are NOT protected by Parry. \
         Run `parry doctor` for details."
    )
}

/// Journal entries with `skipped.is_some()` that come AFTER the newest real
/// snapshot, oldest first.
pub fn skipped_since_latest(project: &Project) -> Vec<JournalEntry> {
    let entries = journal::read_all(project).unwrap_or_default();
    let mut collected: Vec<JournalEntry> = Vec::new();

    for e in entries.into_iter().rev() {
        if e.skipped.is_some() {
            collected.push(e);
            continue;
        }
        if !e.snapshot_id.is_empty()
            && e.action != "pre-restore"
            && read_meta(project, &e.snapshot_id).is_ok()
        {
            break;
        }
    }

    collected.reverse();
    collected
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::{Limits, ReflinkBackend};
    use crate::core::snapshot::{create_snapshot, create_snapshot_with, SnapshotOptions};
    use crate::core::store::Project;
    use std::fs;
    use tempfile::tempdir;

    fn make_project() -> (tempfile::TempDir, Project) {
        let tmp = tempdir().unwrap();
        let store = tmp.path().join("store");
        let root = tmp.path().join("root");
        fs::create_dir_all(&store).unwrap();
        fs::create_dir_all(&root).unwrap();
        let project = Project::open_in(&store, &root).expect("open project");
        (tmp, project)
    }

    fn ev(cmd: &str) -> Event {
        Event {
            cwd: PathBuf::from("."),
            agent: "claude-code".to_string(),
            session_id: Some("s1".to_string()),
            action: "bash".to_string(),
            command: Some(cmd.to_string()),
            name: None,
        }
    }

    #[test]
    fn record_writes_skipped_line() {
        let (_tmp, project) = make_project();
        record(&project, &ev("rm -rf src"), "more than 5 files").unwrap();

        let entries = journal::read_all(&project).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].snapshot_id, "");
        assert_eq!(
            entries[0].skipped.as_deref(),
            Some("too large: more than 5 files")
        );
    }

    #[test]
    fn should_warn_once_per_session() {
        let (_tmp, project) = make_project();
        assert!(should_warn(&project, Some("s1")));
        assert!(!should_warn(&project, Some("s1")));
        assert!(should_warn(&project, Some("s2")));
    }

    #[test]
    fn skipped_since_latest_cases() {
        let (_tmp, project) = make_project();

        // Empty journal.
        assert!(skipped_since_latest(&project).is_empty());

        // Two skips, oldest first.
        record(&project, &ev("first"), "d1").unwrap();
        record(&project, &ev("second"), "d2").unwrap();
        let got = skipped_since_latest(&project);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].command.as_deref(), Some("first"));
        assert_eq!(got[1].command.as_deref(), Some("second"));

        // A real snapshot resets the window.
        create_snapshot(&project, &ev("snap")).unwrap();
        assert!(skipped_since_latest(&project).is_empty());

        // One skip after the snapshot.
        record(&project, &ev("third"), "d3").unwrap();
        let got = skipped_since_latest(&project);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].command.as_deref(), Some("third"));
    }

    #[test]
    fn is_too_large_detects_limit() {
        let (_tmp, project) = make_project();
        for i in 0..3 {
            fs::write(project.root.join(format!("f{i}.txt")), b"x").unwrap();
        }

        let err = create_snapshot_with(
            &project,
            &ev("x"),
            &ReflinkBackend,
            &SnapshotOptions {
                limits: Some(Limits {
                    max_files: 1,
                    ..Default::default()
                }),
                ..Default::default()
            },
        )
        .expect_err("should exceed max_files");

        assert!(is_too_large(&err), "expected limit error, got: {err}");
        assert!(!is_too_large(&anyhow::anyhow!("disk full")));
    }
}
