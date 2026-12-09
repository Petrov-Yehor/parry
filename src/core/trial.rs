//! `parry try` — storage side of a copy-on-write sandbox of the whole project.
//!
//! Layout: `<store>/tries/<id>/try.json`, `<store>/tries/<id>/base/` (pristine
//! clone), `<store>/tries/<id>/tree/` (where the command runs).
//!
//! This module creates, reads, lists and discards tries, reports the changes
//! made inside `tree/`, and applies those changes back to the real project.

use std::path::{Component, Path, PathBuf};
#[cfg(target_os = "macos")]
use std::time::Instant;

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

use crate::core::config::Config;
use crate::core::diff::{self, Change, ChangeKind};
#[cfg(target_os = "macos")]
use crate::core::model::now_iso;
#[cfg(target_os = "macos")]
use crate::core::store::new_snapshot_id;
use crate::core::store::{write_atomic, Project};

/// Contents of `tries/<id>/try.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TryMeta {
    pub id: String,
    pub project_root: String,
    pub created_at: String,
    pub command: String,
    /// cwd relative to the project root, `""` for the root, `/` separators.
    pub cwd_rel: String,
    /// Time for both clones, in milliseconds.
    pub clone_ms: u64,
    #[serde(default)]
    pub exit_code: Option<i32>,
}

/// Result of `apply`.
#[derive(Debug, Default)]
pub struct ApplyReport {
    /// Id of the pre-apply snapshot (empty when nothing was applied).
    pub pre_apply_id: String,
    /// Paths written into the project (added or modified).
    pub written: Vec<String>,
    /// Paths removed from the project.
    pub removed: Vec<String>,
}

/// `<store>/tries`.
pub fn tries_dir(store: &Path) -> PathBuf {
    store.join("tries")
}

/// A try id is 1..=64 chars of ASCII digits, `a`-`f` and `-`.
/// This prevents path traversal via ids read from disk or the CLI.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c) || c == '-')
}

/// `<store>/tries/<id>`, validating `id` first.
pub fn try_dir(store: &Path, id: &str) -> Result<PathBuf> {
    if !valid_id(id) {
        bail!("bad try id '{id}'");
    }
    Ok(tries_dir(store).join(id))
}

/// `<dir>/base` — the pristine clone.
pub fn base_dir(dir: &Path) -> PathBuf {
    dir.join("base")
}

/// `<dir>/tree` — where the command runs.
pub fn tree_dir(dir: &Path) -> PathBuf {
    dir.join("tree")
}

/// Clone the whole project root (including `.git`, `target`, `node_modules`)
/// twice, one `clonefile(2)` call each, and write `try.json`.
///
/// On any clone error the partially created `tries/<id>` is removed and a
/// clear error is returned.
pub fn create(store: &Path, project_root: &Path, cwd_rel: &str, command: &str) -> Result<TryMeta> {
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (store, project_root, cwd_rel, command);
        bail!("parry try is only supported on macOS (APFS) in this version");
    }

    #[cfg(target_os = "macos")]
    {
        let id = new_snapshot_id();
        let dir = try_dir(store, &id)?;

        std::fs::create_dir_all(tries_dir(store))
            .with_context(|| format!("create {}", tries_dir(store).display()))?;
        std::fs::create_dir(&dir).with_context(|| format!("create {}", dir.display()))?;

        let base = base_dir(&dir);
        let tree = tree_dir(&dir);

        let started = Instant::now();
        let result = (|| -> Result<()> {
            clone_dir(project_root, &base)?;
            clone_dir(project_root, &tree)?;
            Ok(())
        })();
        let clone_ms = started.elapsed().as_millis() as u64;

        if let Err(e) = result {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }

        let meta = TryMeta {
            id: id.clone(),
            project_root: project_root.to_string_lossy().to_string(),
            created_at: now_iso(),
            command: command.to_string(),
            cwd_rel: cwd_rel.to_string(),
            clone_ms,
            exit_code: None,
        };

        if let Err(e) = write_meta(store, &meta) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
        }

        Ok(meta)
    }
}

#[cfg(target_os = "macos")]
fn clone_dir(src: &Path, dst: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_src = CString::new(src.as_os_str().as_bytes())
        .with_context(|| format!("path contains NUL: {}", src.display()))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .with_context(|| format!("path contains NUL: {}", dst.display()))?;

    // CLONE_NOFOLLOW = 0x0001: do not follow a symlink at the source.
    let rc = unsafe { libc::clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0x0001) };
    if rc == 0 {
        return Ok(());
    }

    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EXDEV) => bail!(
            "parry try: the project is on a different volume than the Parry store; \
             copy-on-write clones only work within one volume"
        ),
        Some(code) if code == libc::ENOTSUP || code == libc::EOPNOTSUPP => bail!(
            "parry try needs copy-on-write clones (APFS); this filesystem does not support them"
        ),
        _ => Err(err).with_context(|| format!("clonefile {} -> {}", src.display(), dst.display())),
    }
}

/// Read `tries/<id>/try.json`.
pub fn read_meta(store: &Path, id: &str) -> Result<TryMeta> {
    let dir = try_dir(store, id)?;
    let path = dir.join("try.json");
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            bail!("no such try '{id}'")
        }
        Err(e) => {
            return Err(e).with_context(|| format!("read {}", path.display()));
        }
    };
    let meta: TryMeta =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(meta)
}

/// Write `tries/<id>/try.json` atomically.
pub fn write_meta(store: &Path, meta: &TryMeta) -> Result<()> {
    let dir = try_dir(store, &meta.id)?;
    std::fs::create_dir_all(&dir).with_context(|| format!("create {}", dir.display()))?;
    let bytes = serde_json::to_vec_pretty(meta).context("serialize try.json")?;
    write_atomic(&dir.join("try.json"), &bytes)
}

/// All tries, newest first (sorted by id descending). Unreadable ones skipped.
pub fn list(store: &Path) -> Vec<TryMeta> {
    let dir = tries_dir(store);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(_) => return Vec::new(),
    };

    let mut ids: Vec<String> = Vec::new();
    for entry in rd.flatten() {
        let name = match entry.file_name().into_string() {
            Ok(n) => n,
            Err(_) => continue,
        };
        if valid_id(&name) {
            ids.push(name);
        }
    }
    ids.sort();
    ids.reverse();

    let mut out = Vec::new();
    for id in ids {
        if let Ok(meta) = read_meta(store, &id) {
            out.push(meta);
        }
    }
    out
}

/// Remove `tries/<id>` entirely.
pub fn discard(store: &Path, id: &str) -> Result<()> {
    let dir = try_dir(store, id)?;
    if !dir.exists() {
        bail!("no such try '{id}'");
    }
    std::fs::remove_dir_all(&dir).with_context(|| format!("remove {}", dir.display()))?;
    Ok(())
}

/// Changes made by the command: `diff_dirs(base, tree, cfg)`.
pub fn changes(store: &Path, id: &str) -> Result<Vec<Change>> {
    let dir = try_dir(store, id)?;
    if !dir.exists() {
        bail!("no such try '{id}'");
    }
    let cfg = Config::load(store);
    diff::diff_dirs(&base_dir(&dir), &tree_dir(&dir), &cfg)
}

/// Transfer the command's changes (`changes(store, id)`: base -> tree) into
/// the real project. Only changed paths are touched; `.git` and excluded
/// top-level dirs are never touched (`diff_dirs` already ignores them).
pub fn apply(project: &Project, id: &str, force: bool) -> Result<ApplyReport> {
    let dir = try_dir(&project.store, id)?;
    let meta = read_meta(&project.store, id)?;
    if meta.project_root != project.root.to_string_lossy() {
        bail!("try {id} belongs to another project: {}", meta.project_root);
    }

    let changes = changes(&project.store, id)?;
    if changes.is_empty() {
        return Ok(ApplyReport::default());
    }

    // Safety: every path must be relative and contain only Normal components.
    for c in &changes {
        let p = Path::new(&c.path);
        let safe = !p.is_absolute()
            && p.components()
                .all(|comp| matches!(comp, Component::Normal(_)));
        if !safe {
            bail!("unsafe path in try: {}", c.path);
        }
        // Never write through a symlinked parent (it may point outside the project).
        if symlinked_parent(&project.root, p) {
            bail!(
                "unsafe path in try (a parent folder is a symlink in the project): {}",
                c.path
            );
        }
    }

    // Conflict detection: compare the project's current node with the base
    // node at the same path.
    let base = base_dir(&dir);
    let mut conflicts: Vec<String> = Vec::new();
    for c in &changes {
        let proj_node = project.root.join(&c.path);
        let base_node = base.join(&c.path);
        if !same_node(&proj_node, &base_node) {
            conflicts.push(c.path.clone());
        }
    }
    if !conflicts.is_empty() && !force {
        let shown: Vec<String> = conflicts.iter().take(10).cloned().collect();
        bail!(
            "the project changed since the try started; conflicting paths: {}. \
             Use --force to overwrite them.",
            shown.join(", ")
        );
    }

    let _guard = project.lock_exclusive(false)?;

    // Pre-apply snapshot must succeed; otherwise nothing is changed.
    let ev = crate::core::model::Event {
        cwd: project.root.clone(),
        agent: "parry".to_string(),
        session_id: None,
        action: "pre-apply".to_string(),
        command: Some(format!("parry try apply {id}")),
        name: None,
    };
    let snap = crate::core::snapshot::create_snapshot(project, &ev)
        .context("pre-apply snapshot failed; nothing changed")?;

    let mut report = ApplyReport {
        pre_apply_id: snap.id,
        written: Vec::new(),
        removed: Vec::new(),
    };

    let tree = tree_dir(&dir);
    for c in &changes {
        let src = tree.join(&c.path);
        let dst = project.root.join(&c.path);
        match c.kind {
            ChangeKind::Added | ChangeKind::Modified => {
                if std::fs::symlink_metadata(&dst).is_ok() {
                    remove_node(&dst)
                        .with_context(|| format!("remove existing {}", dst.display()))?;
                }
                if let Some(parent) = dst.parent() {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("create dirs {}", parent.display()))?;
                }
                let sm = std::fs::symlink_metadata(&src)
                    .with_context(|| format!("stat {}", src.display()))?;
                let ft = sm.file_type();
                if ft.is_symlink() {
                    let target = std::fs::read_link(&src)
                        .with_context(|| format!("read_link {}", src.display()))?;
                    #[cfg(unix)]
                    std::os::unix::fs::symlink(&target, &dst)
                        .with_context(|| format!("symlink {}", dst.display()))?;
                    #[cfg(not(unix))]
                    bail!("symlinks are not supported on this platform");
                } else if ft.is_dir() {
                    std::fs::create_dir_all(&dst)
                        .with_context(|| format!("create dir {}", dst.display()))?;
                } else {
                    std::fs::copy(&src, &dst)
                        .with_context(|| format!("copy {} -> {}", src.display(), dst.display()))?;
                }
                report.written.push(c.path.clone());
            }
            ChangeKind::Deleted => {
                if std::fs::symlink_metadata(&dst).is_ok() {
                    remove_node(&dst).with_context(|| format!("remove {}", dst.display()))?;
                    report.removed.push(c.path.clone());
                }
            }
        }
    }

    Ok(report)
}

/// Remove a node without following symlinks: dirs recursively, everything
/// else as a file.
fn remove_node(path: &Path) -> std::io::Result<()> {
    let sm = std::fs::symlink_metadata(path)?;
    if sm.file_type().is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// True if any proper ancestor of `rel` under `root` is a symlink.
fn symlinked_parent(root: &Path, rel: &Path) -> bool {
    let mut cur = root.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for comp in comps.iter().take(comps.len().saturating_sub(1)) {
        cur.push(comp);
        if std::fs::symlink_metadata(&cur).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

/// Compare two filesystem nodes without following symlinks.
///
/// - both missing -> true; one missing -> false
/// - different file type -> false
/// - symlinks -> compare link targets
/// - dirs -> true
/// - regular files -> equal length and equal bytes (files over 64 MiB:
///   compare length and modified time only)
/// - other (socket/fifo) -> true
fn same_node(a: &Path, b: &Path) -> bool {
    const BIG: u64 = 64 * 1024 * 1024;

    let ma = std::fs::symlink_metadata(a);
    let mb = std::fs::symlink_metadata(b);
    let (ma, mb) = match (ma, mb) {
        (Err(_), Err(_)) => return true,
        (Ok(x), Ok(y)) => (x, y),
        _ => return false,
    };

    let fa = ma.file_type();
    let fb = mb.file_type();
    if fa.is_symlink() != fb.is_symlink()
        || fa.is_dir() != fb.is_dir()
        || fa.is_file() != fb.is_file()
    {
        return false;
    }

    if fa.is_symlink() {
        return match (std::fs::read_link(a), std::fs::read_link(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        };
    }
    if fa.is_dir() {
        return true;
    }
    if fa.is_file() {
        if ma.len() != mb.len() {
            return false;
        }
        if ma.len() > BIG {
            return ma.modified().ok() == mb.modified().ok();
        }
        return match (std::fs::read(a), std::fs::read(b)) {
            (Ok(x), Ok(y)) => x == y,
            _ => false,
        };
    }
    // socket / fifo / other
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "macos")]
    use crate::core::diff::ChangeKind;
    #[cfg(target_os = "macos")]
    use std::fs;

    #[cfg(target_os = "macos")]
    fn write(path: &Path, data: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        fs::write(path, data).unwrap();
    }

    #[cfg(target_os = "macos")]
    fn setup() -> (tempfile::TempDir, tempfile::TempDir) {
        let store = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        write(&proj.path().join("a.txt"), b"a");
        write(&proj.path().join("src/b.txt"), b"b");
        write(&proj.path().join("target/big.bin"), b"t");
        (store, proj)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn create_clones_everything() {
        let (store, proj) = setup();
        let meta = create(store.path(), proj.path(), "", "echo hi").unwrap();

        let dir = try_dir(store.path(), &meta.id).unwrap();
        for root in [base_dir(&dir), tree_dir(&dir)] {
            assert!(
                root.join("a.txt").is_file(),
                "missing a.txt in {}",
                root.display()
            );
            assert!(
                root.join("src/b.txt").is_file(),
                "missing src/b.txt in {}",
                root.display()
            );
            assert!(
                root.join("target/big.bin").is_file(),
                "missing target/big.bin in {}",
                root.display()
            );
        }

        let read = read_meta(store.path(), &meta.id).unwrap();
        assert_eq!(read.command, "echo hi");
        assert_eq!(list(store.path()).len(), 1);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn changes_sees_only_command_edits() {
        let (store, proj) = setup();
        let meta = create(store.path(), proj.path(), "", "edit").unwrap();
        let dir = try_dir(store.path(), &meta.id).unwrap();
        let tree = tree_dir(&dir);

        write(&tree.join("a.txt"), b"A");
        fs::remove_file(tree.join("src/b.txt")).unwrap();
        write(&tree.join("new.txt"), b"n");
        // Excluded by config: must not show up in changes.
        write(&tree.join("target/big.bin"), b"changed");

        let changes = changes(store.path(), &meta.id).unwrap();
        let pairs: Vec<(ChangeKind, &str)> =
            changes.iter().map(|c| (c.kind, c.path.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                (ChangeKind::Modified, "a.txt"),
                (ChangeKind::Added, "new.txt"),
                (ChangeKind::Deleted, "src/b.txt"),
            ]
        );

        // The real project is untouched.
        assert_eq!(fs::read(proj.path().join("a.txt")).unwrap(), b"a");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn discard_removes_dir() {
        let (store, proj) = setup();
        let meta = create(store.path(), proj.path(), "", "x").unwrap();
        let dir = try_dir(store.path(), &meta.id).unwrap();
        assert!(dir.exists());

        discard(store.path(), &meta.id).unwrap();
        assert!(!dir.exists());
        assert!(discard(store.path(), &meta.id).is_err());
        assert!(list(store.path()).is_empty());
    }

    #[test]
    fn bad_ids_rejected() {
        let store = Path::new("/tmp/parry-test-store");
        assert!(try_dir(store, "../x").is_err());
        assert!(try_dir(store, "").is_err());
        assert!(valid_id("1765218600123-4f9a2c"));
    }

    #[cfg(target_os = "macos")]
    fn open_project(store: &Path, root: &Path) -> Project {
        let canon = fs::canonicalize(root).unwrap();
        Project::open_in(store, &canon).unwrap()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_transfers_only_changed() {
        let store = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path();
        write(&root.join("a.txt"), b"a");
        write(&root.join("keep.txt"), b"k");
        write(&root.join("src/b.txt"), b"b");

        let project = open_project(store.path(), root);
        let meta = create(store.path(), &project.root, "", "edit").unwrap();
        let dir = try_dir(store.path(), &meta.id).unwrap();
        let tree = tree_dir(&dir);

        write(&tree.join("a.txt"), b"A");
        fs::remove_file(tree.join("src/b.txt")).unwrap();
        write(&tree.join("new.txt"), b"n");

        let keep_before = fs::metadata(root.join("keep.txt")).unwrap();
        let keep_mtime = keep_before.modified().unwrap();

        let report = apply(&project, &meta.id, false).unwrap();

        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"A");
        assert!(!root.join("src/b.txt").exists());
        assert_eq!(fs::read(root.join("new.txt")).unwrap(), b"n");

        let keep_after = fs::metadata(root.join("keep.txt")).unwrap();
        assert_eq!(fs::read(root.join("keep.txt")).unwrap(), b"k");
        assert_eq!(keep_after.modified().unwrap(), keep_mtime);

        let mut written = report.written.clone();
        written.sort();
        assert_eq!(written, vec!["a.txt".to_string(), "new.txt".to_string()]);
        assert_eq!(report.removed, vec!["src/b.txt".to_string()]);

        assert!(!report.pre_apply_id.is_empty());
        let snap = crate::core::snapshot::read_meta(&project, &report.pre_apply_id).unwrap();
        assert_eq!(snap.action, "pre-apply");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_refuses_on_conflict() {
        let store = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path();
        write(&root.join("a.txt"), b"a");

        let project = open_project(store.path(), root);
        let meta = create(store.path(), &project.root, "", "edit").unwrap();
        let dir = try_dir(store.path(), &meta.id).unwrap();
        write(&tree_dir(&dir).join("a.txt"), b"A");

        // User edits the project after the try started.
        write(&root.join("a.txt"), b"user edit");

        let err = apply(&project, &meta.id, false).unwrap_err();
        assert!(
            format!("{err:#}").contains("a.txt"),
            "error should mention a.txt: {err:#}"
        );
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"user edit");

        apply(&project, &meta.id, true).unwrap();
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"A");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_no_changes_is_noop() {
        let store = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path();
        write(&root.join("a.txt"), b"a");

        let project = open_project(store.path(), root);
        let meta = create(store.path(), &project.root, "", "noop").unwrap();

        let report = apply(&project, &meta.id, false).unwrap();
        assert!(report.written.is_empty());
        assert!(report.removed.is_empty());
        assert!(report.pre_apply_id.is_empty());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_never_touches_git() {
        let store = tempfile::tempdir().unwrap();
        let proj = tempfile::tempdir().unwrap();
        let root = proj.path();
        write(&root.join(".git/HEAD"), b"ref");
        write(&root.join("a.txt"), b"a");

        let project = open_project(store.path(), root);
        let meta = create(store.path(), &project.root, "", "edit").unwrap();
        let dir = try_dir(store.path(), &meta.id).unwrap();
        let tree = tree_dir(&dir);
        write(&tree.join(".git/HEAD"), b"evil");
        write(&tree.join("a.txt"), b"A");

        apply(&project, &meta.id, false).unwrap();

        assert_eq!(fs::read(root.join(".git/HEAD")).unwrap(), b"ref");
        assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"A");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn apply_refuses_symlinked_parent() {
        let store = tempfile::tempdir().unwrap();
        let root_td = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root = root_td.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.txt"), "a").unwrap();
        let project = crate::core::store::Project::open_in(store.path(), &root).unwrap();
        let meta = create(store.path(), &root, "", "x").unwrap();
        let tree = tree_dir(&try_dir(store.path(), &meta.id).unwrap());
        std::fs::write(tree.join("sub/y.txt"), "y").unwrap();
        // The user swaps `sub` for a symlink pointing outside the project.
        std::fs::remove_dir_all(root.join("sub")).unwrap();
        std::os::unix::fs::symlink(outside.path(), root.join("sub")).unwrap();
        let err = apply(&project, &meta.id, true).unwrap_err();
        assert!(format!("{err:#}").contains("symlink"), "{err:#}");
        assert!(!outside.path().join("y.txt").exists());
    }
}
