//! `parry restore` — full and selective rollback with a mandatory pre-restore snapshot.
//!
//! See SPEC.md §6 and §3.1 (invariants 2 and 4).

use std::path::{Component, Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};

use crate::backend::{self, Backend};
use crate::core::config::{is_excluded, Config};
use crate::core::model::Event;
use crate::core::snapshot::{create_snapshot_with, read_meta, tree_dir, SnapshotOptions};
use crate::core::store::{log_error, short_hex6, Project};

/// Result of a successful `parry restore`.
#[derive(Debug, Default)]
pub struct RestoreReport {
    /// ID of the safety snapshot taken before any change.
    pub pre_restore_id: String,
    /// Relative paths that were removed (junk in full mode, or selective deletions).
    pub removed: Vec<String>,
    /// Relative paths that were restored from the snapshot.
    pub restored: Vec<String>,
}

/// Public entry point: uses the auto-selected backend and the system trash.
pub fn restore(project: &Project, snapshot_id: &str, paths: &[String]) -> Result<RestoreReport> {
    let backend = backend::select(&project.root);
    restore_with(project, snapshot_id, paths, &*backend, true)
}

/// Core implementation with injectable backend and trash toggle (for tests).
pub fn restore_with(
    project: &Project,
    snapshot_id: &str,
    paths: &[String],
    backend: &dyn Backend,
    use_trash: bool,
) -> Result<RestoreReport> {
    // (1) Load metadata, tree location and config.
    let meta = read_meta(project, snapshot_id)
        .with_context(|| format!("snapshot {snapshot_id} not found"))?;
    let tree = tree_dir(project, &meta);
    let cfg = Config::load(&project.store);

    // (2) Validate everything BEFORE any change.
    let validated: Vec<PathBuf> = if paths.is_empty() {
        // Full mode: every entry recorded in meta must exist in the snapshot tree.
        for name in &meta.entries {
            let src = tree.join(name);
            if std::fs::symlink_metadata(&src).is_err() {
                bail!("snapshot {snapshot_id} is incomplete: entry {name:?} missing from tree");
            }
        }
        Vec::new()
    } else {
        let mut out = Vec::with_capacity(paths.len());
        for raw in paths {
            out.push(validate_rel_path(raw, &cfg)?);
        }
        out
    };

    // (3) Exclusive lock (blocking).
    let _lock = project
        .lock_exclusive(false)?
        .ok_or_else(|| anyhow!("could not acquire project lock"))?;

    // (4) Pre-restore safety snapshot. If it fails, abort without touching anything.
    let pre_event = Event {
        cwd: project.root.clone(),
        agent: "parry".to_string(),
        session_id: None,
        action: "pre-restore".to_string(),
        command: Some(format!("parry restore {snapshot_id}")),
        name: None,
    };
    let pre_meta = create_snapshot_with(project, &pre_event, backend, &SnapshotOptions::default())
        .map_err(|e| {
            let msg = format!("pre-restore snapshot failed, nothing was changed: {e:#}");
            log_error(&project.store, &msg);
            anyhow!(msg)
        })?;

    let mut report = RestoreReport {
        pre_restore_id: pre_meta.id.clone(),
        ..Default::default()
    };

    // (5) Full mode.
    if validated.is_empty() {
        restore_full(project, &meta, &tree, &cfg, backend, use_trash, &mut report)?;
    } else {
        // (6) Selective mode.
        restore_selective(
            project,
            &tree,
            &cfg,
            &validated,
            backend,
            use_trash,
            &mut report,
        )?;
    }

    Ok(report)
}

// ---------------------------------------------------------------------------
// Full restore
// ---------------------------------------------------------------------------

fn restore_full(
    project: &Project,
    meta: &crate::core::model::SnapshotMeta,
    tree: &Path,
    cfg: &Config,
    backend: &dyn Backend,
    use_trash: bool,
    report: &mut RestoreReport,
) -> Result<()> {
    let root = &project.root;
    let entries: std::collections::HashSet<&str> =
        meta.entries.iter().map(|s| s.as_str()).collect();

    // Remove junk created after the snapshot (top-level, non-excluded, not in entries).
    let rd =
        std::fs::read_dir(root).with_context(|| format!("read project root {}", root.display()))?;
    for entry in rd {
        let entry = match entry {
            Ok(e) => e,
            Err(e) => {
                log_error(&project.store, &format!("read_dir entry error: {e:#}"));
                continue;
            }
        };
        let name_os = entry.file_name();
        let name = match name_os.to_str() {
            Some(s) => s.to_string(),
            None => continue, // never touch non-UTF-8 names
        };
        if is_excluded(&name, cfg) {
            continue;
        }
        if entries.contains(name.as_str()) {
            continue;
        }
        let target = root.join(&name);
        safe_remove(project, &target, use_trash)?;
        report.removed.push(name);
    }

    // Replace every recorded entry with its snapshot copy.
    for name in &meta.entries {
        let target = root.join(name);
        let src = tree.join(name);
        replace_entry(project, &target, &src, backend, use_trash, report)?;
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Selective restore
// ---------------------------------------------------------------------------

fn restore_selective(
    project: &Project,
    tree: &Path,
    cfg: &Config,
    validated: &[PathBuf],
    backend: &dyn Backend,
    use_trash: bool,
    report: &mut RestoreReport,
) -> Result<()> {
    let root = &project.root;
    let canon_root = std::fs::canonicalize(root)
        .with_context(|| format!("canonicalize project root {}", root.display()))?;

    for rel in validated {
        let target = root.join(rel);
        let src = tree.join(rel);

        // Security: the deepest existing ancestor of target.parent() must stay inside root.
        let parent = target.parent().unwrap_or(root);
        let deepest = deepest_existing_ancestor(parent);
        let canon_deepest = std::fs::canonicalize(&deepest).with_context(|| {
            format!(
                "canonicalize ancestor {} of {}",
                deepest.display(),
                rel.display()
            )
        })?;
        if !canon_deepest.starts_with(&canon_root) {
            bail!(
                "refusing to restore {:?}: parent resolves outside the project ({})",
                rel.display().to_string(),
                canon_deepest.display()
            );
        }

        // Security: a symlink inside the project must not lead into an excluded dir (.git, ...).
        if let Ok(rest) = canon_deepest.strip_prefix(&canon_root) {
            if let Some(Component::Normal(first)) = rest.components().next() {
                if is_excluded(&first.to_string_lossy(), cfg) {
                    bail!(
                        "refusing to restore {:?}: resolves into excluded directory {:?}",
                        rel.display().to_string(),
                        first
                    );
                }
            }
        }

        // Security: the source inside the snapshot must not escape the snapshot tree.
        let canon_tree = std::fs::canonicalize(tree)
            .with_context(|| format!("canonicalize snapshot tree {}", tree.display()))?;
        let src_parent = src.parent().unwrap_or(tree);
        let canon_src_anc = std::fs::canonicalize(deepest_existing_ancestor(src_parent))
            .with_context(|| format!("canonicalize snapshot ancestor of {}", src.display()))?;
        if !canon_src_anc.starts_with(&canon_tree) {
            bail!(
                "refusing to restore {:?}: snapshot path escapes the snapshot tree",
                rel.display().to_string()
            );
        }

        let src_exists = std::fs::symlink_metadata(&src).is_ok();
        let target_exists = std::fs::symlink_metadata(&target).is_ok();

        if src_exists {
            if let Some(p) = target.parent() {
                std::fs::create_dir_all(p)
                    .with_context(|| format!("create parent dirs for {}", target.display()))?;
            }
            replace_entry(project, &target, &src, backend, use_trash, report)?;
        } else if target_exists {
            safe_remove(project, &target, use_trash)?;
            report.removed.push(rel_to_string(rel));
        }
        // else: absent in both — nothing to do.
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Validate a user-supplied relative path. Returns a normalized relative PathBuf.
fn validate_rel_path(raw: &str, cfg: &Config) -> Result<PathBuf> {
    if raw.is_empty() {
        bail!("empty path is not allowed");
    }
    let p = Path::new(raw);
    if p.is_absolute() {
        bail!("absolute path is not allowed: {raw:?}");
    }
    // Windows drive prefix (e.g. "C:\...").
    if let Some(Component::Prefix(_)) = p.components().next() {
        bail!("path with a drive prefix is not allowed: {raw:?}");
    }

    let mut normalized = PathBuf::new();
    let mut first: Option<String> = None;
    for comp in p.components() {
        match comp {
            Component::ParentDir => {
                bail!("path must not contain '..': {raw:?}");
            }
            Component::CurDir => {
                // drop '.'
            }
            Component::Normal(os) => {
                let s = os
                    .to_str()
                    .ok_or_else(|| anyhow!("non-UTF-8 path component in {raw:?}"))?;
                if first.is_none() {
                    first = Some(s.to_string());
                }
                normalized.push(s);
            }
            Component::RootDir | Component::Prefix(_) => {
                bail!("path must be relative: {raw:?}");
            }
        }
    }

    let first = first.ok_or_else(|| anyhow!("path resolves to nothing: {raw:?}"))?;
    if is_excluded(&first, cfg) {
        bail!("refusing to restore excluded top-level entry {first:?} (from {raw:?})");
    }
    Ok(normalized)
}

/// Walk up from `p` until we find an existing path (inclusive of `p` itself).
fn deepest_existing_ancestor(p: &Path) -> PathBuf {
    let mut cur = p.to_path_buf();
    loop {
        if std::fs::symlink_metadata(&cur).is_ok() {
            return cur;
        }
        match cur.parent() {
            Some(parent) => cur = parent.to_path_buf(),
            None => return cur,
        }
    }
}

/// Replace `target` with a copy of `src` via a sibling temp + rename.
fn replace_entry(
    project: &Project,
    target: &Path,
    src: &Path,
    backend: &dyn Backend,
    use_trash: bool,
    report: &mut RestoreReport,
) -> Result<()> {
    guard_not_excluded(project, target)?;

    let parent = target
        .parent()
        .ok_or_else(|| anyhow!("target has no parent: {}", target.display()))?;
    let file_name = target
        .file_name()
        .ok_or_else(|| anyhow!("target has no file name: {}", target.display()))?
        .to_string_lossy()
        .into_owned();
    let tmp = parent.join(format!(".parry-restore-{}-{}", short_hex6(), file_name));

    // Clone into the temp sibling first; the original stays untouched on failure.
    let mut skipped: Vec<String> = Vec::new();
    if let Err(e) = backend.clone_entry(src, &tmp, &mut skipped) {
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e).with_context(|| {
            format!(
                "clone {} -> {} failed; original left untouched",
                src.display(),
                tmp.display()
            )
        });
    }

    // Remove the old target (if any), then move the temp into place.
    if std::fs::symlink_metadata(target).is_ok() {
        if let Err(e) = safe_remove(project, target, use_trash) {
            let _ = std::fs::remove_file(&tmp);
            let _ = std::fs::remove_dir_all(&tmp);
            return Err(e).with_context(|| {
                format!(
                    "remove old {} failed; original left untouched",
                    target.display()
                )
            });
        }
    }
    std::fs::rename(&tmp, target)
        .with_context(|| format!("rename {} -> {} failed", tmp.display(), target.display()))?;

    report.restored.push(rel_to_string(
        target.strip_prefix(&project.root).unwrap_or(target),
    ));
    Ok(())
}

/// Remove a file, symlink or directory. Never follows symlinks.
fn safe_remove(project: &Project, path: &Path, use_trash: bool) -> Result<()> {
    guard_not_excluded(project, path)?;

    let md = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("symlink_metadata {}", path.display())),
    };

    if use_trash
        && std::env::var_os("PARRY_NO_TRASH").is_none()
        && std::env::var_os("AU_NO_TRASH").is_none()
    {
        match trash::delete(path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                eprintln!(
                    "parry: warning: trash failed for {} ({e}); falling back to permanent removal",
                    path.display()
                );
            }
        }
    }

    let ft = md.file_type();
    if ft.is_dir() {
        std::fs::remove_dir_all(path)
            .with_context(|| format!("remove_dir_all {}", path.display()))?;
    } else {
        // Files and symlinks (symlink_metadata means we don't follow the link).
        std::fs::remove_file(path).with_context(|| format!("remove_file {}", path.display()))?;
    }
    Ok(())
}

/// Invariant guard: never touch an excluded top-level entry.
fn guard_not_excluded(project: &Project, path: &Path) -> Result<()> {
    let rel = match path.strip_prefix(&project.root) {
        Ok(r) => r,
        Err(_) => return Ok(()), // not under root (e.g. temp sibling) — nothing to guard
    };
    let first = match rel.components().next() {
        Some(Component::Normal(os)) => os.to_string_lossy().into_owned(),
        _ => return Ok(()),
    };
    let cfg = Config::load(&project.store);
    if is_excluded(&first, &cfg) {
        debug_assert!(false, "attempted to touch excluded entry {first:?}");
        bail!("refusing to touch excluded top-level entry {first:?}");
    }
    Ok(())
}

fn rel_to_string(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::journal;
    use crate::core::snapshot::{create_snapshot_with, SnapshotOptions};
    use crate::core::store::Project;
    use std::fs;
    use std::os::unix::fs::symlink;
    use tempfile::TempDir;

    fn make_project() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        (store, root, project)
    }

    fn write(p: &Path, s: &str) {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        fs::write(p, s).unwrap();
    }

    fn read(p: &Path) -> String {
        fs::read_to_string(p).unwrap()
    }

    fn snapshot(project: &Project, backend: &dyn Backend) -> String {
        let ev = Event {
            cwd: project.root.clone(),
            agent: "test".into(),
            session_id: None,
            action: "bash".into(),
            command: Some("test".into()),
            name: None,
        };
        create_snapshot_with(project, &ev, backend, &SnapshotOptions::default())
            .unwrap()
            .id
    }

    /// Recursively compare two trees: same set of relative paths, same file
    /// contents, same symlink targets. Skips top-level `skip` names.
    fn assert_trees_equal(a: &Path, b: &Path, skip: &[&str]) {
        let mut a_paths = collect(a, skip);
        let mut b_paths = collect(b, skip);
        a_paths.sort();
        b_paths.sort();
        assert_eq!(a_paths, b_paths, "relative path sets differ");
        for rel in &a_paths {
            let pa = a.join(rel);
            let pb = b.join(rel);
            let ma = fs::symlink_metadata(&pa).unwrap();
            let mb = fs::symlink_metadata(&pb).unwrap();
            if ma.file_type().is_symlink() {
                assert!(mb.file_type().is_symlink(), "{rel} type mismatch");
                assert_eq!(
                    fs::read_link(&pa).unwrap(),
                    fs::read_link(&pb).unwrap(),
                    "{rel} symlink target mismatch"
                );
            } else if ma.is_file() {
                assert!(mb.is_file(), "{rel} type mismatch");
                assert_eq!(
                    fs::read(&pa).unwrap(),
                    fs::read(&pb).unwrap(),
                    "{rel} content mismatch"
                );
            } else if ma.is_dir() {
                assert!(mb.is_dir(), "{rel} type mismatch");
            }
        }
    }

    fn collect(root: &Path, skip: &[&str]) -> Vec<String> {
        let mut out = Vec::new();
        fn walk(base: &Path, cur: &Path, skip: &[&str], out: &mut Vec<String>) {
            let rd = match fs::read_dir(cur) {
                Ok(r) => r,
                Err(_) => return,
            };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if cur == base && skip.iter().any(|s| *s == name) {
                    continue;
                }
                let p = e.path();
                let rel = p.strip_prefix(base).unwrap().to_string_lossy().into_owned();
                out.push(rel);
                let md = fs::symlink_metadata(&p).unwrap();
                if md.is_dir() {
                    walk(base, &p, skip, out);
                }
            }
        }
        walk(root, root, skip, &mut out);
        out
    }

    fn journal_lines(project: &Project) -> Vec<crate::core::model::JournalEntry> {
        journal::read_all(project).unwrap_or_default()
    }

    // (a) TASK scenario: full restore.
    #[test]
    fn full_restore_restores_everything_except_git() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join(".git/HEAD"), "ref: refs/heads/main\n");
        write(&r.join("src/a/b.txt"), "b");
        write(&r.join("src/main.rs"), "fn main(){}");
        symlink("src", r.join("link")).unwrap();
        write(&r.join(".env"), "SECRET=1");
        write(&r.join("README.md"), "# hi");

        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        // Mutate the project.
        fs::remove_dir_all(r.join("src")).unwrap();
        fs::remove_file(r.join(".env")).unwrap();
        write(&r.join("junk.txt"), "junk");
        write(&r.join(".git/HEAD"), "MODIFIED\n");

        let report = restore_with(&project, &id, &[], &backend, false).unwrap();

        // .git/HEAD must keep the MODIFIED content.
        assert_eq!(read(&r.join(".git/HEAD")), "MODIFIED\n");
        // junk.txt gone.
        assert!(!r.join("junk.txt").exists());
        // Everything else matches the snapshot tree.
        let meta = read_meta(&project, &id).unwrap();
        let tree = tree_dir(&project, &meta);
        assert_trees_equal(r, &tree, &[".git"]);
        // Report + journal.
        assert!(!report.pre_restore_id.is_empty());
        let lines = journal_lines(&project);
        assert!(lines.iter().any(|e| e.action == "pre-restore"));
        assert!(lines.iter().any(|e| e.snapshot_id == report.pre_restore_id));
    }

    // (b) Selective restore of .env only.
    #[test]
    fn selective_restore_only_touches_requested_path() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join(".env"), "SECRET=1");
        write(&r.join("src/main.rs"), "original");

        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        fs::remove_file(r.join(".env")).unwrap();
        write(&r.join("src/main.rs"), "changed");

        let report = restore_with(&project, &id, &[".env".to_string()], &backend, false).unwrap();

        assert_eq!(read(&r.join(".env")), "SECRET=1");
        assert_eq!(read(&r.join("src/main.rs")), "changed");
        assert!(report.restored.iter().any(|p| p == ".env"));
    }

    // (c) Rejections leave project and journal untouched.
    #[test]
    fn rejects_unsafe_paths_without_side_effects() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join("a.txt"), "a");
        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);
        let before = journal_lines(&project).len();

        for bad in [
            "../outside",
            "/etc/passwd",
            ".git",
            ".git/HEAD",
            "node_modules/x",
        ] {
            let res = restore_with(&project, &id, &[bad.to_string()], &backend, false);
            assert!(res.is_err(), "expected error for {bad:?}");
        }
        assert_eq!(
            journal_lines(&project).len(),
            before,
            "no snapshot should be created"
        );
        assert_eq!(read(&r.join("a.txt")), "a");
    }

    // (d) Selective path absent in snapshot but present on disk is removed.
    #[test]
    fn selective_removes_file_not_in_snapshot() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join("src/main.rs"), "m");
        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        write(&r.join("src/new.txt"), "new");
        let report =
            restore_with(&project, &id, &["src/new.txt".to_string()], &backend, false).unwrap();

        assert!(!r.join("src/new.txt").exists());
        assert!(report.removed.iter().any(|p| p == "src/new.txt"));
    }

    // (e) Pre-restore snapshot failure aborts without touching the project.
    struct FailingBackend;
    impl Backend for FailingBackend {
        fn name(&self) -> &'static str {
            "failing"
        }
        fn clone_entry(
            &self,
            _src: &Path,
            _dst: &Path,
            _skipped: &mut Vec<String>,
        ) -> std::io::Result<()> {
            Err(std::io::Error::other("simulated clone failure"))
        }
    }

    #[test]
    fn pre_restore_failure_aborts() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join("a.txt"), "a");
        let real = ReflinkBackend;
        let id = snapshot(&project, &real);

        write(&r.join("junk.txt"), "junk");

        let res = restore_with(&project, &id, &[], &FailingBackend, false);
        assert!(res.is_err());
        assert!(
            r.join("junk.txt").exists(),
            "junk must survive aborted restore"
        );
        assert_eq!(read(&r.join("a.txt")), "a");
    }

    // (f) Restore from an external-tree snapshot.
    #[test]
    fn restore_from_external_tree_snapshot() {
        let (_store, root, project) = make_project();
        let ext = TempDir::new().unwrap();
        let r = root.path();
        write(&r.join("a.txt"), "a");
        write(&r.join("src/b.txt"), "b");

        let backend = ReflinkBackend;
        let ev = Event {
            cwd: project.root.clone(),
            agent: "test".into(),
            session_id: None,
            action: "bash".into(),
            command: Some("test".into()),
            name: None,
        };
        let opts = SnapshotOptions {
            force_exdev: true,
            external_base: Some(ext.path().to_path_buf()),
            ..Default::default()
        };
        let id = create_snapshot_with(&project, &ev, &backend, &opts)
            .unwrap()
            .id;

        fs::remove_file(r.join("a.txt")).unwrap();
        fs::remove_dir_all(r.join("src")).unwrap();

        restore_with(&project, &id, &[], &backend, false).unwrap();
        assert_eq!(read(&r.join("a.txt")), "a");
        assert_eq!(read(&r.join("src/b.txt")), "b");
    }

    // (g) Selective restore through a symlinked parent pointing outside is rejected.
    #[test]
    fn selective_rejects_symlink_escape() {
        let (_store, root, project) = make_project();
        let outside = TempDir::new().unwrap();
        let r = root.path();
        write(&r.join("a.txt"), "a");
        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        // Create a symlink inside the project pointing outside.
        symlink(outside.path(), r.join("escape")).unwrap();

        let res = restore_with(
            &project,
            &id,
            &["escape/whatever.txt".to_string()],
            &backend,
            false,
        );
        assert!(res.is_err(), "symlink escape must be rejected");
    }

    #[test]
    fn selective_rejects_symlink_into_git() {
        let (_store, root, project) = make_project();
        let r = root.path();
        write(&r.join(".git/HEAD"), "ref: x");
        write(&r.join("a.txt"), "a");
        symlink(".git", r.join("link")).unwrap();
        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        let res = restore_with(&project, &id, &["link/HEAD".to_string()], &backend, false);
        assert!(res.is_err(), "symlink into .git must be rejected");
        assert_eq!(fs::read_to_string(r.join(".git/HEAD")).unwrap(), "ref: x");
    }

    #[test]
    fn selective_rejects_snapshot_symlink_escape() {
        let (_store, root, project) = make_project();
        let r = root.path();
        let other = TempDir::new().unwrap();
        write(&other.path().join("secret.txt"), "secret");
        write(&r.join("a.txt"), "a");
        symlink(other.path(), r.join("outl")).unwrap();
        let backend = ReflinkBackend;
        let id = snapshot(&project, &backend);

        fs::remove_file(r.join("outl")).unwrap();
        fs::create_dir(r.join("outl")).unwrap();
        let res = restore_with(
            &project,
            &id,
            &["outl/secret.txt".to_string()],
            &backend,
            false,
        );
        assert!(res.is_err(), "snapshot symlink escape must be rejected");
        assert!(!r.join("outl/secret.txt").exists());
    }
}
