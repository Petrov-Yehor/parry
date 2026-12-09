//! Post-command warning: quick comparison of a snapshot with the disk.
//!
//! Never inspects the command text. Compares only sizes/existence (no hashing)
//! under a hard time budget; on timeout the caller stays silent.

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::Result;
use walkdir::WalkDir;

use crate::core::config::Config;
use crate::core::model::SnapshotMeta;
use crate::core::snapshot::tree_dir;
use crate::core::store::Project;

/// Default time budget of the post-command check.
pub const DEFAULT_BUDGET: Duration = Duration::from_millis(300);

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub deleted: usize,
    pub modified: usize,
    /// Sensitive files that were deleted (relative paths).
    pub sensitive_deleted: Vec<String>,
    /// Sensitive files that were emptied (relative paths).
    pub sensitive_zeroed: Vec<String>,
}

/// `.env*`, `*.db`, `*.sqlite*`, `*.pem`, `*.key` (by file name only).
pub fn is_sensitive(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with(".env")
        || n.ends_with(".db")
        || n.contains(".sqlite")
        || n.ends_with(".pem")
        || n.ends_with(".key")
}

/// Compare the snapshot tree with the disk. `None` if the budget ran out.
pub fn quick_check(project: &Project, meta: &SnapshotMeta, budget: Duration) -> Option<Summary> {
    let start = Instant::now();
    let tree = tree_dir(project, meta);
    let mut s = Summary::default();
    let mut tick = 0u32;
    for name in &meta.entries {
        for item in WalkDir::new(tree.join(name)).follow_links(false) {
            tick += 1;
            if tick % 64 == 0 && start.elapsed() > budget {
                return None;
            }
            let item = match item {
                Ok(i) => i,
                Err(_) => continue,
            };
            let ft = item.file_type();
            if ft.is_dir() || !(ft.is_file() || ft.is_symlink()) {
                continue;
            }
            let rel = match item.path().strip_prefix(&tree) {
                Ok(r) => r,
                Err(_) => continue,
            };
            let snap_len = item.metadata().map(|m| m.len()).unwrap_or(0);
            let base = rel
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let sensitive = ft.is_file() && is_sensitive(&base);
            match fs::symlink_metadata(project.root.join(rel)) {
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    s.deleted += 1;
                    if sensitive {
                        s.sensitive_deleted.push(rel.to_string_lossy().into_owned());
                    }
                }
                Err(_) => {}
                Ok(m) => {
                    if ft.is_file() && m.is_file() && m.len() != snap_len {
                        s.modified += 1;
                        if sensitive && m.len() == 0 {
                            s.sensitive_zeroed.push(rel.to_string_lossy().into_owned());
                        }
                    }
                }
            }
        }
    }
    if start.elapsed() > budget {
        return None;
    }
    Some(s)
}

fn files_word(n: usize) -> &'static str {
    if n == 1 {
        "file"
    } else {
        "files"
    }
}

/// Warning text, or `None` when the command looks harmless.
pub fn warning(s: &Summary, cfg: &Config) -> Option<String> {
    let sensitive = !s.sensitive_deleted.is_empty() || !s.sensitive_zeroed.is_empty();
    if !sensitive && s.deleted + s.modified < cfg.alert_threshold {
        return None;
    }
    let body = if sensitive {
        let mut parts: Vec<String> = Vec::new();
        if !s.sensitive_deleted.is_empty() {
            parts.push(format!("deleted {}", list_names(&s.sensitive_deleted)));
        }
        if !s.sensitive_zeroed.is_empty() {
            parts.push(format!("emptied {}", list_names(&s.sensitive_zeroed)));
        }
        let named = s.sensitive_deleted.len() + s.sensitive_zeroed.len();
        let other = (s.deleted + s.modified).saturating_sub(named);
        let mut text = parts.join(", ");
        if other > 0 {
            text.push_str(&format!(" and {} other {}", other, files_word(other)));
        }
        text
    } else {
        match (s.deleted, s.modified) {
            (d, 0) => format!("deleted {} {}", d, files_word(d)),
            (0, m) => format!("modified {} {}", m, files_word(m)),
            (d, m) => format!("deleted {} and modified {} {}", d, m, files_word(m)),
        }
    };
    Some(format!(
        "⚠️ Parry: last command {body}. Undo: parry undo"
    ))
}

fn list_names(paths: &[String]) -> String {
    let names: Vec<&str> = paths.iter().take(3).map(String::as_str).collect();
    let rest = paths.len() - names.len();
    let mut out = names.join(", ");
    if rest > 0 {
        out.push_str(&format!(" (+{rest})"));
    }
    out
}

// ---------------------------------------------------------------------------
// tool_use_id -> snapshot_id links (<project>/pending/<tool_use_id>)
// ---------------------------------------------------------------------------

fn pending_dir(project: &Project) -> std::path::PathBuf {
    project.dir().join("pending")
}

/// Only `[A-Za-z0-9_-]`, 1..=128 chars: the id becomes a file name.
fn valid_tool_use_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn remember(project: &Project, tool_use_id: &str, snapshot_id: &str) -> Result<()> {
    if !valid_tool_use_id(tool_use_id) {
        anyhow::bail!("unusable tool_use_id");
    }
    let dir = pending_dir(project);
    fs::create_dir_all(&dir)?;
    crate::core::store::write_atomic(&dir.join(tool_use_id), snapshot_id.as_bytes())
}

/// Snapshot id linked to `tool_use_id` (link is consumed).
pub fn take(project: &Project, tool_use_id: &str) -> Option<String> {
    if !valid_tool_use_id(tool_use_id) {
        return None;
    }
    let path = pending_dir(project).join(tool_use_id);
    let id = fs::read_to_string(&path).ok()?;
    let _ = fs::remove_file(&path);
    let id = id.trim().to_string();
    (!id.is_empty()).then_some(id)
}

/// Remove links older than `max_age` (called from gc).
pub fn sweep_pending(project: &Project, max_age: Duration) {
    sweep_dir(&pending_dir(project), max_age);
}

fn sweep_dir(dir: &Path, max_age: Duration) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let old = e
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|age| age > max_age);
        if old {
            let _ = fs::remove_file(e.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::model::Event;
    use crate::core::snapshot::create_snapshot_with;
    use tempfile::tempdir;

    fn setup() -> (tempfile::TempDir, tempfile::TempDir, Project, SnapshotMeta) {
        let store = tempdir().unwrap();
        let root = tempdir().unwrap();
        let r = root.path();
        fs::write(r.join(".env"), "SECRET=1").unwrap();
        fs::create_dir_all(r.join("src")).unwrap();
        for i in 0..12 {
            fs::write(r.join("src").join(format!("f{i}.txt")), "data").unwrap();
        }
        let project = Project::open_in(store.path(), r).unwrap();
        let ev = Event {
            cwd: project.root.clone(),
            agent: "t".into(),
            session_id: None,
            action: "bash".into(),
            command: None,
        };
        let meta =
            create_snapshot_with(&project, &ev, &ReflinkBackend, &Default::default()).unwrap();
        (store, root, project, meta)
    }

    #[test]
    fn deleting_env_alerts() {
        let (_s, root, project, meta) = setup();
        fs::remove_file(root.path().join(".env")).unwrap();
        let sum = quick_check(&project, &meta, DEFAULT_BUDGET).unwrap();
        let msg = warning(&sum, &Config::default()).unwrap();
        assert!(
            msg.contains("deleted .env") && msg.contains("parry undo"),
            "{msg}"
        );
    }

    #[test]
    fn zeroed_key_alerts_and_mass_delete_alerts() {
        let (_s, root, project, meta) = setup();
        fs::write(root.path().join(".env"), "").unwrap();
        let sum = quick_check(&project, &meta, DEFAULT_BUDGET).unwrap();
        assert!(warning(&sum, &Config::default())
            .unwrap()
            .contains("emptied .env"));
        fs::write(root.path().join(".env"), "SECRET=1").unwrap();
        fs::remove_dir_all(root.path().join("src")).unwrap();
        let sum = quick_check(&project, &meta, DEFAULT_BUDGET).unwrap();
        assert_eq!(sum.deleted, 12);
        assert!(warning(&sum, &Config::default())
            .unwrap()
            .contains("deleted 12 files"));
    }

    #[test]
    fn harmless_command_no_alert() {
        let (_s, root, project, meta) = setup();
        fs::write(root.path().join("new.txt"), "x").unwrap();
        fs::remove_file(root.path().join("src/f0.txt")).unwrap();
        let sum = quick_check(&project, &meta, DEFAULT_BUDGET).unwrap();
        assert!(warning(&sum, &Config::default()).is_none());
    }

    #[test]
    fn zero_budget_gives_none() {
        let (_s, _r, project, meta) = setup();
        assert!(quick_check(&project, &meta, Duration::ZERO).is_none());
    }

    #[test]
    fn remember_take_roundtrip_and_rejects_bad_ids() {
        let (_s, _r, project, meta) = setup();
        remember(&project, "toolu_01-AB", &meta.id).unwrap();
        assert_eq!(take(&project, "toolu_01-AB"), Some(meta.id.clone()));
        assert_eq!(take(&project, "toolu_01-AB"), None);
        assert!(remember(&project, "../evil", &meta.id).is_err());
        assert_eq!(take(&project, "../evil"), None);
    }

    #[test]
    fn plural_forms() {
        assert_eq!(files_word(1), "file");
        assert_eq!(files_word(2), "files");
        assert_eq!(files_word(11), "files");
    }
}
