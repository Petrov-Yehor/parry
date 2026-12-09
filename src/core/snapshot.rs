use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Instant;

use anyhow::{anyhow, Context, Result};

use crate::backend::reflink::{self, Limits};
use crate::backend::{self, Backend};
use crate::core::config::{is_excluded, Config};
use crate::core::journal;
use crate::core::model::{now_iso, Event, JournalEntry, SnapshotMeta};
use crate::core::store::{new_snapshot_id, write_atomic, Project};

/// Options for snapshot creation. The two fields are test hooks; production
/// callers should use `SnapshotOptions::default()`.
#[derive(Default, Clone)]
pub struct SnapshotOptions {
    /// Simulate an EXDEV error on the first clone into the local tree,
    /// forcing the external-tree code path.
    pub force_exdev: bool,
    /// Use this directory as the volume root instead of
    /// `backend::volume_root(&project.root)` when relocating the tree.
    pub external_base: Option<PathBuf>,
    /// Resource limits for the reflink backend. `None` means
    /// `Limits::default()`.
    pub limits: Option<Limits>,
}

/// Create a snapshot using the auto-selected backend and default options.
pub fn create_snapshot(project: &Project, ev: &Event) -> Result<SnapshotMeta> {
    let backend = backend::select(&project.root);
    create_snapshot_with(project, ev, &*backend, &SnapshotOptions::default())
}

/// Create a snapshot with an explicit backend and options.
pub fn create_snapshot_with(
    project: &Project,
    ev: &Event,
    backend: &dyn Backend,
    opts: &SnapshotOptions,
) -> Result<SnapshotMeta> {
    let started = Instant::now();
    let cfg = Config::load(&project.store);
    let id = new_snapshot_id();
    let snap_dir = project.snapshot_dir(&id);
    let local_tree = snap_dir.join("tree");

    // Collect top-level entries, filtered and sorted.
    let mut names: Vec<String> = Vec::new();
    let rd = fs::read_dir(&project.root)
        .with_context(|| format!("read_dir {}", project.root.display()))?;
    for entry in rd {
        let entry = entry.with_context(|| "read_dir entry")?;
        let name = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(_) => continue, // non-UTF8 name: skip silently
        };
        if is_excluded(&name, &cfg) {
            continue;
        }
        names.push(name);
    }
    names.sort();

    // Prepare local snapshot dir.
    fs::create_dir_all(&local_tree)
        .with_context(|| format!("create_dir_all {}", local_tree.display()))?;

    let limits = opts.limits.clone().unwrap_or_default();

    // Run the entire cloning work (first pass + possible EXDEV redo) under
    // the reflink budget. The APFS backend does not call `charge`, so it is
    // unaffected by the budget.
    let clone_result = reflink::with_limits(limits, || {
        clone_all(project, backend, opts, &names, &local_tree, &snap_dir)
    });

    let (entries, skipped, external_tree_dir) = match clone_result {
        Ok(v) => v,
        Err(e) => {
            // Clean up local snap dir and any external dir (best-effort).
            let _ = fs::remove_dir_all(&snap_dir);
            return Err(e);
        }
    };

    let duration_ms = started.elapsed().as_millis() as u64;
    let created_at = now_iso();

    let meta = SnapshotMeta {
        format_version: 1,
        id: id.clone(),
        project_id: project.id.clone(),
        created_at: created_at.clone(),
        agent: ev.agent.clone(),
        session_id: ev.session_id.clone(),
        action: ev.action.clone(),
        command: ev.command.clone(),
        backend: backend.name().to_string(),
        external_tree_dir: external_tree_dir
            .as_ref()
            .map(|p| p.to_string_lossy().into_owned()),
        entries,
        skipped,
        duration_ms,
        name: ev.name.clone(),
    };

    // Write meta.json atomically.
    let meta_path = snap_dir.join("meta.json");
    let meta_bytes = serde_json::to_vec_pretty(&meta).context("serialize meta.json")?;
    if let Err(e) = write_atomic(&meta_path, &meta_bytes) {
        let _ = fs::remove_dir_all(&snap_dir);
        if let Some(ext) = &external_tree_dir {
            if let Some(parent) = ext.parent() {
                let _ = fs::remove_dir_all(parent);
            }
        }
        return Err(e.context("write meta.json"));
    }

    // Append journal entry only after meta.json is safely on disk.
    let je = JournalEntry {
        v: 1,
        ts: created_at,
        project_id: project.id.clone(),
        snapshot_id: id.clone(),
        agent: ev.agent.clone(),
        session_id: ev.session_id.clone(),
        action: ev.action.clone(),
        command: ev.command.clone(),
        name: ev.name.clone(),
        skipped: None,
    };
    if let Err(e) = journal::append(project, &je) {
        let _ = fs::remove_dir_all(&snap_dir);
        if let Some(ext) = &external_tree_dir {
            if let Some(parent) = ext.parent() {
                let _ = fs::remove_dir_all(parent);
            }
        }
        return Err(e.context("append journal"));
    }

    Ok(meta)
}

/// Perform the first-pass clone into the local tree, and if EXDEV is hit,
/// relocate to the project's volume and redo. Returns the collected
/// `(entries, skipped, external_tree_dir)` on success.
fn clone_all(
    project: &Project,
    backend: &dyn Backend,
    opts: &SnapshotOptions,
    names: &[String],
    local_tree: &std::path::Path,
    snap_dir: &std::path::Path,
) -> Result<(Vec<String>, Vec<String>, Option<PathBuf>)> {
    let mut skipped: Vec<String> = Vec::new();
    let mut entries: Vec<String> = Vec::new();
    let mut external_tree_dir: Option<PathBuf> = None;
    let mut force_exdev_pending = opts.force_exdev;

    // First pass: clone into local tree.
    let mut first_pass_err: Option<anyhow::Error> = None;
    for name in names {
        let src = project.root.join(name);
        let dst = local_tree.join(name);
        let res = if force_exdev_pending {
            force_exdev_pending = false;
            Err(io::Error::from_raw_os_error(libc::EXDEV))
        } else {
            backend.clone_entry(&src, &dst, &mut skipped)
        };
        match res {
            Ok(()) => entries.push(name.clone()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                // Entry vanished between read_dir and clone: skip silently.
            }
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                first_pass_err = Some(anyhow!(e).context("EXDEV during clone"));
                break;
            }
            Err(e) => {
                first_pass_err = Some(anyhow!(e).context(format!("clone {}", name)));
                break;
            }
        }
    }

    // If we hit EXDEV, relocate the tree to the project's volume and redo.
    if let Some(err) = first_pass_err {
        let is_exdev = err
            .downcast_ref::<io::Error>()
            .and_then(|e| e.raw_os_error())
            .map(|c| c == libc::EXDEV)
            .unwrap_or(false);

        if !is_exdev {
            // Non-EXDEV error: abort, clean up.
            let _ = fs::remove_dir_all(snap_dir);
            return Err(err);
        }

        // Clean up partial local tree.
        if local_tree.exists() {
            let _ = fs::remove_dir_all(local_tree);
        }
        skipped.clear();
        entries.clear();

        // Determine external base.
        let base: PathBuf = if let Some(b) = &opts.external_base {
            b.clone()
        } else {
            match backend::volume_root(&project.root) {
                Some(vr) if fs::create_dir_all(vr.join(".parry.noindex")).is_ok() => vr,
                _ => project.root.clone(),
            }
        };

        let ext_tree = base
            .join(".parry.noindex")
            .join(&project.id)
            .join(snap_dir.file_name().unwrap_or_default())
            .join("tree");
        if let Err(e) = fs::create_dir_all(&ext_tree) {
            let _ = fs::remove_dir_all(snap_dir);
            return Err(
                anyhow!(e).context(format!("create external tree dir {}", ext_tree.display()))
            );
        }

        // Redo all clones into external tree.
        for name in names {
            let src = project.root.join(name);
            let dst = ext_tree.join(name);
            match backend.clone_entry(&src, &dst, &mut skipped) {
                Ok(()) => entries.push(name.clone()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => {
                    let _ = fs::remove_dir_all(snap_dir);
                    let _ = fs::remove_dir_all(ext_tree.parent().unwrap_or(&ext_tree));
                    return Err(anyhow!(e).context(format!("clone {} (external)", name)));
                }
            }
        }

        external_tree_dir = Some(ext_tree);
    }

    Ok((entries, skipped, external_tree_dir))
}

/// Read `meta.json` for a snapshot.
pub fn read_meta(project: &Project, id: &str) -> Result<SnapshotMeta> {
    let path = project.snapshot_dir(id).join("meta.json");
    let bytes = fs::read(&path).with_context(|| format!("read {}", path.display()))?;
    let meta: SnapshotMeta =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(meta)
}

/// Return the tree directory for a snapshot (external if set, else local).
pub fn tree_dir(project: &Project, meta: &SnapshotMeta) -> PathBuf {
    if let Some(ext) = &meta.external_tree_dir {
        PathBuf::from(ext)
    } else {
        project.snapshot_dir(&meta.id).join("tree")
    }
}

/// Best-effort removal of a snapshot's files (local dir and external dir).
/// Never panics.
pub fn remove_snapshot_files(project: &Project, meta: &SnapshotMeta) {
    let snap_dir = project.snapshot_dir(&meta.id);
    let _ = fs::remove_dir_all(&snap_dir);
    if let Some(ext) = &meta.external_tree_dir {
        let ext_path = PathBuf::from(ext);
        if let Some(parent) = ext_path.parent() {
            let _ = fs::remove_dir_all(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::model::Event;
    use crate::core::store::Project;
    use std::fs;
    use std::io;
    use std::os::unix::fs::symlink;
    use std::path::Path;
    use tempfile::TempDir;

    fn make_project() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let r = root.path();

        // .git/ with a file
        fs::create_dir_all(r.join(".git")).unwrap();
        fs::write(r.join(".git/HEAD"), b"ref: refs/heads/main\n").unwrap();
        // node_modules/x
        fs::create_dir_all(r.join("node_modules")).unwrap();
        fs::write(r.join("node_modules/x"), b"x").unwrap();
        // target/y
        fs::create_dir_all(r.join("target")).unwrap();
        fs::write(r.join("target/y"), b"y").unwrap();
        // .env, .env.local
        fs::write(r.join(".env"), b"SECRET=1\n").unwrap();
        fs::write(r.join(".env.local"), b"LOCAL=1\n").unwrap();
        // src/a/b.txt
        fs::create_dir_all(r.join("src/a")).unwrap();
        fs::write(r.join("src/a/b.txt"), b"hello").unwrap();
        // symlink link -> src
        symlink("src", r.join("link")).unwrap();
        // README.md
        fs::write(r.join("README.md"), b"# readme\n").unwrap();

        let project = Project::open_in(store.path(), r).unwrap();
        (store, root, project)
    }

    fn ev() -> Event {
        Event {
            cwd: PathBuf::from("/tmp"),
            agent: "claude-code".to_string(),
            session_id: Some("sess_abc".to_string()),
            action: "bash".to_string(),
            command: Some("rm -rf src".to_string()),
            name: None,
        }
    }

    #[test]
    fn snapshot_basic() {
        let (_store, _root, project) = make_project();
        let meta = create_snapshot(&project, &ev()).unwrap();

        assert_eq!(
            meta.entries,
            vec![
                ".env".to_string(),
                ".env.local".to_string(),
                "README.md".to_string(),
                "link".to_string(),
                "src".to_string(),
            ]
        );
        assert_eq!(meta.format_version, 1);
        assert_eq!(meta.project_id, project.id);
        assert!(meta.external_tree_dir.is_none());

        // meta.json readable and equals returned meta
        let read = read_meta(&project, &meta.id).unwrap();
        assert_eq!(read.id, meta.id);
        assert_eq!(read.entries, meta.entries);
        assert_eq!(read.created_at, meta.created_at);

        // journal has exactly one line referencing the id
        let lines = journal::read_all(&project).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].snapshot_id, meta.id);

        // tree contents
        let tree = tree_dir(&project, &meta);
        assert_eq!(fs::read(tree.join(".env")).unwrap(), b"SECRET=1\n");
        let link_meta = fs::symlink_metadata(tree.join("link")).unwrap();
        assert!(link_meta.file_type().is_symlink());
        assert!(!tree.join(".git").exists());
        assert!(!tree.join("node_modules").exists());
        assert!(!tree.join("target").exists());
    }

    #[test]
    fn snapshot_exdev_relocates_tree() {
        let (_store, _root, project) = make_project();
        let ext = TempDir::new().unwrap();
        let opts = SnapshotOptions {
            force_exdev: true,
            external_base: Some(ext.path().to_path_buf()),
            ..Default::default()
        };
        let backend = backend::select(&project.root);
        let meta = create_snapshot_with(&project, &ev(), &*backend, &opts).unwrap();

        // meta.json and journal in central store
        let read = read_meta(&project, &meta.id).unwrap();
        assert_eq!(read.id, meta.id);
        let lines = journal::read_all(&project).unwrap();
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].snapshot_id, meta.id);

        // external_tree_dir set and starts with ext path
        let ext_dir = meta.external_tree_dir.as_ref().expect("external_tree_dir");
        assert!(
            Path::new(ext_dir).starts_with(ext.path()),
            "{} not under {}",
            ext_dir,
            ext.path().display()
        );
        assert!(Path::new(ext_dir).join(".env").exists());
        assert!(Path::new(ext_dir).join("src/a/b.txt").exists());

        // local snap_dir/tree absent
        let local_tree = project.snapshot_dir(&meta.id).join("tree");
        assert!(!local_tree.exists());

        // tree_dir returns external path
        assert_eq!(tree_dir(&project, &meta), PathBuf::from(ext_dir));
    }

    struct BoomBackend;

    impl Backend for BoomBackend {
        fn name(&self) -> &'static str {
            "boom"
        }
        fn clone_entry(
            &self,
            _src: &Path,
            _dst: &Path,
            _skipped: &mut Vec<String>,
        ) -> io::Result<()> {
            Err(io::Error::other("boom"))
        }
    }

    #[test]
    fn snapshot_atomic_on_backend_error() {
        let (_store, _root, project) = make_project();
        let backend = BoomBackend;
        let res = create_snapshot_with(&project, &ev(), &backend, &SnapshotOptions::default());
        assert!(res.is_err());

        // journal has no lines
        let lines = journal::read_all(&project).unwrap();
        assert!(lines.is_empty());

        // snapshots_dir has no subdirs
        let sd = project.snapshots_dir();
        if sd.exists() {
            let count = fs::read_dir(&sd).unwrap().count();
            assert_eq!(count, 0, "snapshots_dir should be empty");
        }
    }

    fn make_many_files_project() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let root = TempDir::new().unwrap();
        let r = root.path();
        fs::create_dir_all(r.join("a")).unwrap();
        fs::create_dir_all(r.join("b")).unwrap();
        for i in 0..10 {
            fs::write(r.join(format!("a/f{i}.txt")), b"x").unwrap();
            fs::write(r.join(format!("b/f{i}.txt")), b"x").unwrap();
        }
        let project = Project::open_in(store.path(), r).unwrap();
        (store, root, project)
    }

    #[test]
    fn snapshot_aborts_on_limit_exceeded() {
        let (_store, _root, project) = make_many_files_project();
        let opts = SnapshotOptions {
            limits: Some(Limits {
                max_files: 5,
                ..Default::default()
            }),
            ..Default::default()
        };
        let res = create_snapshot_with(&project, &ev(), &ReflinkBackend, &opts);
        let err = res.expect_err("should exceed limit");
        assert!(
            format!("{err:#}").to_lowercase().contains("limit exceeded"),
            "err should mention limit exceeded, got: {err}"
        );

        // journal empty
        let lines = journal::read_all(&project).unwrap();
        assert!(lines.is_empty(), "journal must be empty");

        // snapshots_dir has no subdirs
        let sd = project.snapshots_dir();
        if sd.exists() {
            let count = fs::read_dir(&sd).unwrap().count();
            assert_eq!(count, 0, "snapshots_dir should be empty");
        }

        // A following normal snapshot succeeds.
        let meta = create_snapshot_with(
            &project,
            &ev(),
            &ReflinkBackend,
            &SnapshotOptions::default(),
        )
        .expect("normal snapshot after limit failure");
        assert_eq!(meta.entries.len(), 2);
    }

    #[test]
    fn snapshot_aborts_on_limit_exceeded_exdev() {
        let (_store, _root, project) = make_many_files_project();
        let ext = TempDir::new().unwrap();
        let opts = SnapshotOptions {
            force_exdev: true,
            external_base: Some(ext.path().to_path_buf()),
            limits: Some(Limits {
                max_files: 5,
                ..Default::default()
            }),
        };
        let res = create_snapshot_with(&project, &ev(), &ReflinkBackend, &opts);
        let err = res.expect_err("should exceed limit");
        assert!(
            format!("{err:#}").to_lowercase().contains("limit exceeded"),
            "err should mention limit exceeded, got: {err}"
        );

        // journal empty
        let lines = journal::read_all(&project).unwrap();
        assert!(lines.is_empty(), "journal must be empty");

        // external base contains no leftover snapshot dir
        let noindex = ext.path().join(".parry.noindex");
        if noindex.exists() {
            let project_dir = noindex.join(&project.id);
            if project_dir.exists() {
                let count = fs::read_dir(&project_dir).unwrap().count();
                assert_eq!(count, 0, "external project dir should be empty");
            }
        }
    }
}
