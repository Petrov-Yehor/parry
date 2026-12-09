//! Named checkpoints (v0.3): snapshots with action "checkpoint" and a name in meta.json.

use anyhow::{bail, Result};

use crate::backend::Backend;
use crate::core::model::{Event, SnapshotMeta};
use crate::core::snapshot::{create_snapshot_with, remove_snapshot_files, SnapshotOptions};
use crate::core::store::Project;

/// Names that collide with `parry checkpoint` subcommands.
pub const RESERVED: &[&str] = &["list", "rm", "help"];

/// Validate a checkpoint name: 1..=40 chars from `a-z 0-9 . _ -`, not reserved.
pub fn validate_name(name: &str) -> Result<()> {
    let len = name.chars().count();
    let ok_chars = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-'));
    if len == 0 || len > 40 || !ok_chars {
        bail!("invalid checkpoint name {name:?}: use 1-40 characters from a-z 0-9 . _ -");
    }
    if RESERVED.contains(&name) {
        bail!("checkpoint name {name:?} is reserved");
    }
    Ok(())
}

/// All named checkpoints, newest first.
pub fn list(project: &Project) -> Vec<SnapshotMeta> {
    crate::core::gc::list_existing(project)
        .into_iter()
        .filter(|m| m.action == "checkpoint" && m.name.is_some())
        .collect()
}

/// Find the newest checkpoint with the given name.
pub fn find(project: &Project, name: &str) -> Option<SnapshotMeta> {
    list(project)
        .into_iter()
        .find(|m| m.name.as_deref() == Some(name))
}

/// Create a checkpoint using the auto-selected backend.
pub fn create(
    project: &Project,
    name: &str,
    note: Option<String>,
    force: bool,
) -> Result<SnapshotMeta> {
    let backend = crate::backend::select(&project.root);
    create_with(project, name, note, force, &*backend)
}

/// Create a checkpoint with an explicit backend.
///
/// If a checkpoint with the same name exists and `force` is false, this
/// returns an error. With `force`, the new snapshot is created first and the
/// old one is removed only after the new one succeeded.
pub fn create_with(
    project: &Project,
    name: &str,
    note: Option<String>,
    force: bool,
    backend: &dyn Backend,
) -> Result<SnapshotMeta> {
    validate_name(name)?;
    let old = find(project, name);
    if old.is_some() && !force {
        bail!("checkpoint {name:?} already exists (use --force to overwrite)");
    }

    let ev = Event {
        cwd: project.root.clone(),
        agent: "manual".to_string(),
        session_id: None,
        action: "checkpoint".to_string(),
        command: note,
        name: Some(name.to_string()),
    };
    let meta = create_snapshot_with(project, &ev, backend, &SnapshotOptions::default())?;

    if let Some(old) = old {
        remove_snapshot_files(project, &old);
    }

    Ok(meta)
}

/// Remove the checkpoint with the given name.
pub fn remove(project: &Project, name: &str) -> Result<()> {
    let meta = match find(project, name) {
        Some(m) => m,
        None => bail!("no checkpoint named {name:?}"),
    };
    let _guard = project.lock_exclusive(false)?;
    remove_snapshot_files(project, &meta);
    Ok(())
}

/// Return the name of the newest checkpoint whose tree matches the current
/// disk state, if any. Errors during diff count as "not matching".
pub fn matching(project: &Project) -> Option<String> {
    for meta in list(project) {
        if let Ok(changes) = crate::core::diff::diff(project, &meta) {
            if changes.is_empty() {
                return meta.name;
            }
        }
    }
    None
}

/// Generate a fresh `auto-YYYYMMDD-HHMMSS` name, adding `-2`, `-3`, ... on
/// collision.
pub fn auto_name(project: &Project) -> String {
    let base = format!("auto-{}", chrono::Local::now().format("%Y%m%d-%H%M%S"));
    if find(project, &base).is_none() {
        return base;
    }
    let mut n: u32 = 2;
    loop {
        let candidate = format!("{base}-{n}");
        if find(project, &candidate).is_none() {
            return candidate;
        }
        n = n.saturating_add(1);
    }
}

/// Result of a `switch` operation.
pub struct SwitchReport {
    pub target_id: String,
    pub auto_saved: Option<String>,
    pub restore: crate::core::restore::RestoreReport,
}

/// Switch to a named checkpoint using the auto-selected backend.
pub fn switch(project: &Project, name: &str) -> Result<SwitchReport> {
    let backend = crate::backend::select(&project.root);
    switch_with(project, name, &*backend, true)
}

/// Switch to a named checkpoint with an explicit backend.
///
/// If the current disk state does not match any existing checkpoint, an
/// `auto-*` checkpoint is created first so the pre-switch state is not lost.
/// The project lock is taken by `restore_with`; we must not hold it here.
pub fn switch_with(
    project: &Project,
    name: &str,
    backend: &dyn Backend,
    use_trash: bool,
) -> Result<SwitchReport> {
    let target = match find(project, name) {
        Some(m) => m,
        None => bail!("no checkpoint named {name:?}"),
    };

    let auto_saved = if matching(project).is_none() {
        let n = auto_name(project);
        create_with(
            project,
            &n,
            Some(format!("before switch to {name}")),
            false,
            backend,
        )?;
        Some(n)
    } else {
        None
    };

    let restore = crate::core::restore::restore_with(project, &target.id, &[], backend, use_trash)?;

    Ok(SwitchReport {
        target_id: target.id,
        auto_saved,
        restore,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::store::Project;
    use std::fs;
    use tempfile::TempDir;

    fn setup() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        fs::write(root.path().join("a.txt"), b"hello").unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        (store, root, project)
    }

    #[test]
    fn validate_name_accepts_valid() {
        assert!(validate_name("a").is_ok());
        assert!(validate_name("v1.2_x-y").is_ok());
        let forty = "a".repeat(40);
        assert!(validate_name(&forty).is_ok());
    }

    #[test]
    fn validate_name_rejects_invalid() {
        assert!(validate_name("").is_err());
        let forty_one = "a".repeat(41);
        assert!(validate_name(&forty_one).is_err());
        assert!(validate_name("A").is_err());
        assert!(validate_name("a b").is_err());
        assert!(validate_name("a/b").is_err());
        assert!(validate_name("list").is_err());
        assert!(validate_name("rm").is_err());
    }

    #[test]
    fn create_twice_requires_force() {
        let (_s, _r, project) = setup();
        let first = create_with(&project, "a", None, false, &ReflinkBackend).unwrap();
        let err = create_with(&project, "a", None, false, &ReflinkBackend)
            .expect_err("second create without force must fail");
        assert!(format!("{err}").contains("already exists"));

        let second = create_with(&project, "a", None, true, &ReflinkBackend).unwrap();
        assert_ne!(first.id, second.id);

        let all = list(&project);
        let named: Vec<_> = all
            .iter()
            .filter(|m| m.name.as_deref() == Some("a"))
            .collect();
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].id, second.id);
    }

    #[test]
    fn remove_deletes_checkpoint() {
        let (_s, _r, project) = setup();
        create_with(&project, "a", None, false, &ReflinkBackend).unwrap();
        assert!(find(&project, "a").is_some());
        remove(&project, "a").unwrap();
        assert!(find(&project, "a").is_none());
    }

    #[test]
    fn matching_detects_current_state() {
        let (_s, _r, project) = setup();
        create_with(&project, "a", None, false, &ReflinkBackend).unwrap();
        assert_eq!(matching(&project).as_deref(), Some("a"));

        fs::write(project.root.join("new.txt"), b"new").unwrap();
        assert!(matching(&project).is_none());
    }
}
