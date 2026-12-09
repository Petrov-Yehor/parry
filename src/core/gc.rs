use std::fs;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::core::model::SnapshotMeta;
use crate::core::snapshot::remove_snapshot_files;
use crate::core::store::Project;

/// Minimum number of newest snapshots that are always kept, regardless of
/// `keep` / `max_age_hours` (SPEC §9).
const MIN_KEEP: usize = 5;

/// Leftover snapshot directories (no readable `meta.json`) younger than this
/// are left alone — they may be a snapshot currently being written.
const LEFTOVER_GRACE_MS: u64 = 60 * 60 * 1000; // 1 hour

#[derive(Debug, Default)]
pub struct GcReport {
    pub removed: usize,
    pub kept: usize,
    pub skipped_locked: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Parse the leading `<epoch_ms>` prefix of a snapshot id like
/// `"1765218600123-4f9a2c"`. Returns `None` if the prefix is not a number.
fn parse_epoch_ms(id: &str) -> Option<u64> {
    let prefix = id.split('-').next()?;
    prefix.parse::<u64>().ok()
}

/// Sort key: prefer numeric epoch-ms, fall back to string ordering.
/// Read `<snapshot_dir>/meta.json` directly from a snapshot directory path.
fn meta_at(dir: &std::path::Path) -> Option<SnapshotMeta> {
    let bytes = fs::read(dir.join("meta.json")).ok()?;
    serde_json::from_slice(&bytes).ok()
}

fn sort_key(meta: &SnapshotMeta) -> (u64, String) {
    let epoch = parse_epoch_ms(&meta.id).unwrap_or(0);
    (epoch, meta.id.clone())
}

/// Enumerate existing snapshots (subdirs of `snapshots_dir()` with a readable
/// `meta.json`), newest first. Does not delete anything.
pub fn list_existing(project: &Project) -> Vec<SnapshotMeta> {
    let dir = project.snapshots_dir();
    let mut out: Vec<SnapshotMeta> = Vec::new();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        if let Some(meta) = meta_at(&path) {
            out.push(meta);
        }
    }
    out.sort_by_key(|m| std::cmp::Reverse(sort_key(m)));
    out
}

/// Best-effort removal of leftover snapshot directories that have no readable
/// `meta.json` and whose name's epoch-ms prefix is older than the grace period.
fn sweep_leftovers(project: &Project, now: u64) {
    let dir = project.snapshots_dir();
    let entries = match fs::read_dir(&dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        // Skip anything that has a readable meta.json — that's a real snapshot.
        if meta_at(&path).is_some() {
            continue;
        }
        let name = match path.file_name().and_then(|s| s.to_str()) {
            Some(n) => n,
            None => continue,
        };
        let epoch = match parse_epoch_ms(name) {
            Some(e) => e,
            None => continue,
        };
        if now.saturating_sub(epoch) > LEFTOVER_GRACE_MS {
            let _ = fs::remove_dir_all(&path);
        }
    }
}

pub fn gc(project: &Project, keep: usize, max_age_hours: u64) -> Result<GcReport> {
    // (1) Non-blocking exclusive lock. If busy — silently skip.
    let _guard = match project.lock_exclusive(true)? {
        Some(g) => g,
        None => {
            return Ok(GcReport {
                skipped_locked: true,
                ..Default::default()
            });
        }
    };

    let now = now_ms();
    let max_age_ms = max_age_hours.saturating_mul(3600).saturating_mul(1000);

    // (2) Enumerate real snapshots, newest first.
    let snapshots = list_existing(project);

    // (2b) Sweep unfinished leftovers (no readable meta.json, old enough).
    sweep_leftovers(project, now);
    crate::core::alert::sweep_pending(
        project,
        std::time::Duration::from_secs(max_age_hours.saturating_mul(3600)),
    );

    // (3) Retention. Named checkpoints are never deleted and are not counted
    // toward MIN_KEEP / keep; they are simply reported as kept.
    let mut report = GcReport {
        kept: snapshots.iter().filter(|m| m.name.is_some()).count(),
        ..Default::default()
    };
    for (index, meta) in snapshots.iter().filter(|m| m.name.is_none()).enumerate() {
        let epoch = parse_epoch_ms(&meta.id).unwrap_or(0);
        let age_ms = now.saturating_sub(epoch);

        let within_min = index < MIN_KEEP;
        let within_count = index < keep;
        let within_age = age_ms <= max_age_ms;

        let keep_this = within_min || (within_count && within_age);

        if keep_this {
            report.kept += 1;
        } else {
            remove_snapshot_files(project, meta);
            report.removed += 1;
        }
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::model::Event;
    use crate::core::snapshot::{create_snapshot_with, SnapshotOptions};
    use crate::core::store::Project;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn make_project() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("a.txt"), b"hello").unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        (store, root, project)
    }

    fn snap(project: &Project, msg: &str) -> SnapshotMeta {
        let ev = Event {
            cwd: project.root.clone(),
            agent: "test".to_string(),
            session_id: None,
            action: "manual".to_string(),
            command: Some(msg.to_string()),
            name: None,
        };
        let backend = ReflinkBackend;
        create_snapshot_with(project, &ev, &backend, &SnapshotOptions::default()).unwrap()
    }

    fn journal_lines(project: &Project) -> usize {
        let p = project.dir().join("journal.jsonl");
        match fs::read_to_string(&p) {
            Ok(s) => s.lines().filter(|l| !l.trim().is_empty()).count(),
            Err(_) => 0,
        }
    }

    #[test]
    fn gc_keeps_everything_when_limits_are_generous() {
        let (_s, _r, project) = make_project();
        for i in 0..8 {
            snap(&project, &format!("s{i}"));
        }
        let before = journal_lines(&project);
        let report = gc(&project, 200, 24).unwrap();
        assert!(!report.skipped_locked);
        assert_eq!(report.removed, 0);
        assert_eq!(report.kept, 8);
        assert_eq!(list_existing(&project).len(), 8);
        assert_eq!(journal_lines(&project), before);
    }

    #[test]
    fn gc_respects_minimum_five() {
        let (_s, _r, project) = make_project();
        for i in 0..8 {
            snap(&project, &format!("s{i}"));
        }
        let before = journal_lines(&project);
        let report = gc(&project, 3, 24).unwrap();
        assert_eq!(report.removed, 3);
        assert_eq!(report.kept, 5);
        assert_eq!(list_existing(&project).len(), 5);
        // Journal is append-only: line count unchanged.
        assert_eq!(journal_lines(&project), before);
    }

    #[test]
    fn gc_removes_old_snapshots_by_age() {
        let (_s, _r, project) = make_project();
        // Create one real snapshot to copy from.
        let base = snap(&project, "base");
        let base_dir = project.snapshots_dir().join(&base.id);
        assert!(base_dir.is_dir());

        // Create 7 "very old" snapshots by copying the base dir and rewriting
        // the id in meta.json to an ancient epoch-ms.
        for i in 0..7u64 {
            let old_id = format!("{}-aaaaaa", 1000 + i);
            let dst = project.snapshots_dir().join(&old_id);
            copy_dir_recursive(&base_dir, &dst);
            let meta_path = dst.join("meta.json");
            let text = fs::read_to_string(&meta_path).unwrap();
            let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
            v["id"] = serde_json::Value::String(old_id.clone());
            fs::write(&meta_path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        }

        // Now: 1 fresh + 7 old = 8 total. max_age=1h, keep=200.
        // Newest 5 kept (1 fresh + 4 old), 3 old removed.
        let report = gc(&project, 200, 1).unwrap();
        assert_eq!(report.kept, 5);
        assert_eq!(report.removed, 3);
        assert_eq!(list_existing(&project).len(), 5);
    }

    #[test]
    fn gc_removes_external_tree_dir() {
        let (_s, _r, project) = make_project();
        let ext = TempDir::new().unwrap();
        let opts = SnapshotOptions {
            force_exdev: true,
            external_base: Some(ext.path().to_path_buf()),
            ..Default::default()
        };
        let ev = Event {
            cwd: project.root.clone(),
            agent: "test".to_string(),
            session_id: None,
            action: "manual".to_string(),
            command: Some("ext".to_string()),
            name: None,
        };
        let backend = ReflinkBackend;
        let meta = create_snapshot_with(&project, &ev, &backend, &opts).unwrap();
        let ext_dir = meta
            .external_tree_dir
            .as_ref()
            .map(std::path::PathBuf::from)
            .expect("external_tree_dir should be set");
        assert!(ext_dir.exists());

        // Fill up to 6 snapshots so this one falls outside the newest-5 window.
        for i in 0..5 {
            snap(&project, &format!("s{i}"));
        }
        // Force the external snapshot to be the oldest by rewriting its id.
        let old_id = format!("{}-bbbbbb", 1000u64);
        let old_dir = project.snapshots_dir().join(&old_id);
        let cur_dir = project.snapshots_dir().join(&meta.id);
        copy_dir_recursive(&cur_dir, &old_dir);
        let meta_path = old_dir.join("meta.json");
        let text = fs::read_to_string(&meta_path).unwrap();
        let mut v: serde_json::Value = serde_json::from_str(&text).unwrap();
        v["id"] = serde_json::Value::String(old_id.clone());
        fs::write(&meta_path, serde_json::to_vec_pretty(&v).unwrap()).unwrap();
        // Remove the original (fresh) copy so only the "old" one remains.
        fs::remove_dir_all(&cur_dir).unwrap();

        let report = gc(&project, 200, 24).unwrap();
        assert!(report.removed >= 1);
        assert!(!ext_dir.exists(), "external tree dir should be removed");
    }

    #[test]
    fn gc_skips_when_locked() {
        let (_s, _r, project) = make_project();
        for i in 0..3 {
            snap(&project, &format!("s{i}"));
        }
        // Hold a non-blocking exclusive lock from a second open file description.
        let _held = project
            .lock_exclusive(false)
            .unwrap()
            .expect("lock acquired");
        let report = gc(&project, 1, 1).unwrap();
        assert!(report.skipped_locked);
        assert_eq!(report.removed, 0);
        assert_eq!(list_existing(&project).len(), 3);
    }

    #[test]
    fn gc_never_removes_named_checkpoints() {
        let (_s, _r, project) = make_project();
        // Create a named checkpoint snapshot.
        let ev = Event {
            cwd: project.root.clone(),
            agent: "manual".to_string(),
            session_id: None,
            action: "checkpoint".to_string(),
            command: None,
            name: Some("a".to_string()),
        };
        let cp = create_snapshot_with(&project, &ev, &ReflinkBackend, &SnapshotOptions::default())
            .unwrap();
        let cp_dir = project.snapshots_dir().join(&cp.id);
        assert!(cp_dir.join("meta.json").is_file());

        // Create 30 normal snapshots.
        for i in 0..30 {
            snap(&project, &format!("s{i}"));
        }

        let report = gc(&project, 10, 24).unwrap();
        assert!(!report.skipped_locked);

        // The named checkpoint survives.
        assert!(
            cp_dir.join("meta.json").is_file(),
            "named checkpoint must not be removed"
        );

        // Exactly 10 unnamed snapshots remain.
        let unnamed = list_existing(&project)
            .into_iter()
            .filter(|m| m.name.is_none())
            .count();
        assert_eq!(unnamed, 10);
    }

    fn copy_dir_recursive(src: &Path, dst: &Path) {
        fs::create_dir_all(dst).unwrap();
        for entry in fs::read_dir(src).unwrap().flatten() {
            let p = entry.path();
            let target = dst.join(entry.file_name());
            let ft = entry.file_type().unwrap();
            if ft.is_dir() {
                copy_dir_recursive(&p, &target);
            } else if ft.is_symlink() {
                let link = fs::read_link(&p).unwrap();
                #[cfg(unix)]
                std::os::unix::fs::symlink(&link, &target).unwrap();
                #[cfg(not(unix))]
                {
                    let _ = link;
                }
            } else {
                fs::copy(&p, &target).unwrap();
            }
        }
    }
}
