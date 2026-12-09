//! `parry diff` — compare a snapshot's tree against the current project state.
//!
//! See SPEC.md §6. The comparison is done by building two `BTreeMap`s of
//! relative path -> `Node` (one for the snapshot, one for the current disk
//! state) and then walking them in lockstep.

use std::collections::BTreeMap;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use anyhow::Result;
use sha2::{Digest, Sha256};
use walkdir::WalkDir;

use crate::core::config::{is_excluded, Config};
use crate::core::model::SnapshotMeta;
use crate::core::snapshot::tree_dir;
use crate::core::store::Project;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Change {
    pub kind: ChangeKind,
    /// Relative to project root, always with `/` separators.
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum NodeKind {
    File,
    Dir,
    Symlink(PathBuf),
}

#[derive(Debug, Clone)]
struct Node {
    kind: NodeKind,
    size: u64,
    mtime: SystemTime,
}

/// Compare the snapshot `meta` against the current state of `project.root`.
pub fn diff(project: &Project, meta: &SnapshotMeta) -> Result<Vec<Change>> {
    let cfg = Config::load(&project.store);
    let snap = build_snapshot_side(project, meta)?;
    let cur = build_current_side(project, &cfg)?;

    let mut out: Vec<Change> = Vec::new();

    // Union of keys, in sorted order.
    let mut keys: Vec<&String> = snap.keys().chain(cur.keys()).collect();
    keys.sort();
    keys.dedup();

    for key in keys {
        match (snap.get(key), cur.get(key)) {
            (Some(s), None) => {
                // Only in snapshot.
                if !matches!(s.kind, NodeKind::Dir) || is_empty_dir_on_side(s, key, &snap) {
                    out.push(Change {
                        kind: ChangeKind::Deleted,
                        path: key.clone(),
                    });
                }
            }
            (None, Some(c)) => {
                // Only on disk.
                if !matches!(c.kind, NodeKind::Dir) || is_empty_dir_on_side(c, key, &cur) {
                    out.push(Change {
                        kind: ChangeKind::Added,
                        path: key.clone(),
                    });
                }
            }
            (Some(s), Some(c)) => {
                if nodes_differ(
                    s,
                    c,
                    &snap_path(project, meta, key),
                    &project.root.join(key),
                ) {
                    out.push(Change {
                        kind: ChangeKind::Modified,
                        path: key.clone(),
                    });
                }
            }
            (None, None) => unreachable!(),
        }
    }

    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(&b.kind)));
    Ok(out)
}

/// Compare two directory trees (e.g. a sandbox base and its working copy).
///
/// Top-level names excluded by `cfg` (see `is_excluded`: `.git`, `target`,
/// `node_modules`, …) are ignored on BOTH sides. Everything else is walked
/// like the current side of `diff` (symlinks not followed, special files not
/// opened). Result semantics:
/// - `Deleted`  = only in `old_root`
/// - `Added`    = only in `new_root`
/// - `Modified` = in both but `nodes_differ(old, new, old_root.join(key), new_root.join(key))`
///
/// Directories are reported only when empty on their side (same rule as
/// `diff`). The result is sorted like `diff`.
pub fn diff_dirs(old_root: &Path, new_root: &Path, cfg: &Config) -> Result<Vec<Change>> {
    let old = build_side(old_root, cfg);
    let new = build_side(new_root, cfg);

    let mut out: Vec<Change> = Vec::new();

    let mut keys: Vec<&String> = old.keys().chain(new.keys()).collect();
    keys.sort();
    keys.dedup();

    for key in keys {
        match (old.get(key), new.get(key)) {
            (Some(s), None) => {
                if !matches!(s.kind, NodeKind::Dir) || is_empty_dir_on_side(s, key, &old) {
                    out.push(Change {
                        kind: ChangeKind::Deleted,
                        path: key.clone(),
                    });
                }
            }
            (None, Some(c)) => {
                if !matches!(c.kind, NodeKind::Dir) || is_empty_dir_on_side(c, key, &new) {
                    out.push(Change {
                        kind: ChangeKind::Added,
                        path: key.clone(),
                    });
                }
            }
            (Some(s), Some(c)) => {
                if nodes_differ(s, c, &old_root.join(key), &new_root.join(key)) {
                    out.push(Change {
                        kind: ChangeKind::Modified,
                        path: key.clone(),
                    });
                }
            }
            (None, None) => unreachable!(),
        }
    }

    out.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(&b.kind)));
    Ok(out)
}

fn snap_path(project: &Project, meta: &SnapshotMeta, rel: &str) -> PathBuf {
    tree_dir(project, meta).join(rel)
}

/// True if `node` is a directory and no other key in `side` starts with
/// `key + "/"` (i.e. it has no children in that side's map).
fn is_empty_dir_on_side(node: &Node, key: &str, side: &BTreeMap<String, Node>) -> bool {
    if !matches!(node.kind, NodeKind::Dir) {
        return false;
    }
    let prefix = format!("{}/", key);
    // BTreeMap is sorted; find the first key >= prefix and check it starts with prefix.
    match side.range(prefix.clone()..).next() {
        Some((k, _)) => !k.starts_with(&prefix),
        None => true,
    }
}

fn nodes_differ(s: &Node, c: &Node, snap_abs: &Path, cur_abs: &Path) -> bool {
    // Kind mismatch (including symlink target change) => Modified.
    match (&s.kind, &c.kind) {
        (NodeKind::File, NodeKind::File) => {}
        (NodeKind::Dir, NodeKind::Dir) => return false,
        (NodeKind::Symlink(a), NodeKind::Symlink(b)) => return a != b,
        _ => return true,
    }

    // Both are regular files.
    if s.size != c.size {
        return true;
    }
    if s.mtime == c.mtime {
        return false;
    }
    // Same size, different mtime: compare content hashes.
    match (hash_file(snap_abs), hash_file(cur_abs)) {
        (Ok(a), Ok(b)) => a != b,
        // Any IO error while hashing => report as Modified (per spec).
        _ => true,
    }
}

fn hash_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut f = fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    Ok(out)
}

fn build_snapshot_side(project: &Project, meta: &SnapshotMeta) -> Result<BTreeMap<String, Node>> {
    let mut map = BTreeMap::new();
    let tree = tree_dir(project, meta);
    for name in &meta.entries {
        let top = tree.join(name);
        walk_into(&top, name, &mut map);
    }
    Ok(map)
}

fn build_current_side(project: &Project, cfg: &Config) -> Result<BTreeMap<String, Node>> {
    Ok(build_side(&project.root, cfg))
}

/// Build a `BTreeMap` of relative path -> `Node` for the tree rooted at
/// `root`, skipping top-level names excluded by `cfg`.
fn build_side(root: &Path, cfg: &Config) -> BTreeMap<String, Node> {
    let mut map = BTreeMap::new();
    let rd = match fs::read_dir(root) {
        Ok(rd) => rd,
        Err(_) => return map,
    };
    for entry in rd.flatten() {
        let name = match entry.file_name().into_string() {
            Ok(n) => n,
            Err(_) => continue,
        };
        if is_excluded(&name, cfg) {
            continue;
        }
        let top = root.join(&name);
        walk_into(&top, &name, &mut map);
    }
    map
}

/// Walk `top` (which corresponds to relative path `rel_top`) and insert every
/// node (including `top` itself) into `map`. Uses `std::fs::symlink_metadata`
/// for classification; never follows symlinks; never opens special files.
fn walk_into(top: &Path, rel_top: &str, map: &mut BTreeMap<String, Node>) {
    // Insert the top-level node itself.
    if let Some(node) = node_for(top) {
        map.insert(rel_top.to_string(), node);
    }

    // If it's not a directory, we're done.
    let is_dir = matches!(fs::symlink_metadata(top).map(|m| m.file_type()), Ok(ft) if ft.is_dir());
    if !is_dir {
        return;
    }

    for entry in WalkDir::new(top).follow_links(false).min_depth(1) {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => continue,
        };
        let path = entry.path();
        let rel = match path.strip_prefix(top) {
            Ok(r) => r,
            Err(_) => continue,
        };
        let rel_str = match rel.to_str() {
            Some(s) => s.replace('\\', "/"),
            None => continue,
        };
        let full_rel = if rel_str.is_empty() {
            rel_top.to_string()
        } else {
            format!("{}/{}", rel_top, rel_str)
        };
        if let Some(node) = node_for(path) {
            map.insert(full_rel, node);
        }
    }
}

fn node_for(path: &Path) -> Option<Node> {
    let md = fs::symlink_metadata(path).ok()?;
    let ft = md.file_type();
    let kind = if ft.is_symlink() {
        let target = fs::read_link(path).ok()?;
        NodeKind::Symlink(target)
    } else if ft.is_dir() {
        NodeKind::Dir
    } else if ft.is_file() {
        NodeKind::File
    } else {
        // Sockets, FIFOs, devices: never opened, not restorable, ignored by diff.
        return None;
    };
    let size = md.len();
    let mtime = md.modified().unwrap_or(SystemTime::UNIX_EPOCH);
    Some(Node { kind, size, mtime })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::model::Event;
    use crate::core::snapshot::create_snapshot_with;
    use std::io::Write;
    use std::time::Duration;
    use tempfile::TempDir;

    fn setup() -> (TempDir, TempDir, Project) {
        let store = TempDir::new().unwrap();
        let proj = TempDir::new().unwrap();
        let project = Project::open_in(store.path(), proj.path()).unwrap();
        (store, proj, project)
    }

    fn snap(project: &Project, action: &str) -> SnapshotMeta {
        let ev = Event {
            cwd: project.root.clone(),
            agent: "test".to_string(),
            session_id: None,
            action: action.to_string(),
            command: None,
            name: None,
        };
        create_snapshot_with(project, &ev, &ReflinkBackend, &Default::default()).unwrap()
    }

    fn write(path: &Path, data: &[u8]) {
        if let Some(p) = path.parent() {
            fs::create_dir_all(p).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(data).unwrap();
    }

    #[test]
    fn no_changes_is_empty() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let meta = snap(&project, "bash");
        let changes = diff(&project, &meta).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }

    #[test]
    fn deleted_file() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let meta = snap(&project, "bash");
        fs::remove_file(project.root.join("a.txt")).unwrap();
        let changes = diff(&project, &meta).unwrap();
        assert_eq!(
            changes,
            vec![Change {
                kind: ChangeKind::Deleted,
                path: "a.txt".to_string()
            }]
        );
    }

    #[test]
    fn added_file_and_new_top_level() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let meta = snap(&project, "bash");
        write(&project.root.join("b.txt"), b"new");
        write(&project.root.join("sub/c.txt"), b"nested");
        let changes = diff(&project, &meta).unwrap();
        assert_eq!(
            changes,
            vec![
                Change {
                    kind: ChangeKind::Added,
                    path: "b.txt".to_string()
                },
                Change {
                    kind: ChangeKind::Added,
                    path: "sub/c.txt".to_string()
                },
            ]
        );
    }

    #[test]
    fn modified_different_size() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let meta = snap(&project, "bash");
        write(&project.root.join("a.txt"), b"hello world");
        let changes = diff(&project, &meta).unwrap();
        assert_eq!(
            changes,
            vec![Change {
                kind: ChangeKind::Modified,
                path: "a.txt".to_string()
            }]
        );
    }

    #[test]
    fn modified_same_size_different_content() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"aaaa");
        let meta = snap(&project, "bash");
        write(&project.root.join("a.txt"), b"bbbb");
        // Force a later mtime so the hash path is exercised.
        let f = fs::OpenOptions::new()
            .write(true)
            .open(project.root.join("a.txt"))
            .unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        f.set_modified(later).unwrap();
        drop(f);
        let changes = diff(&project, &meta).unwrap();
        assert_eq!(
            changes,
            vec![Change {
                kind: ChangeKind::Modified,
                path: "a.txt".to_string()
            }]
        );
    }

    #[test]
    fn same_size_only_mtime_changed_identical_content_not_reported() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"aaaa");
        let meta = snap(&project, "bash");
        let f = fs::OpenOptions::new()
            .write(true)
            .open(project.root.join("a.txt"))
            .unwrap();
        let later = SystemTime::now() + Duration::from_secs(5);
        f.set_modified(later).unwrap();
        drop(f);
        let changes = diff(&project, &meta).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }

    #[test]
    fn symlink_retargeted() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"a");
        write(&project.root.join("b.txt"), b"b");
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.txt", project.root.join("link")).unwrap();
        #[cfg(not(unix))]
        return;
        let meta = snap(&project, "bash");
        fs::remove_file(project.root.join("link")).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("b.txt", project.root.join("link")).unwrap();
        let changes = diff(&project, &meta).unwrap();
        assert_eq!(
            changes,
            vec![Change {
                kind: ChangeKind::Modified,
                path: "link".to_string()
            }]
        );
    }

    #[test]
    fn excluded_dirs_ignored() {
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        fs::create_dir_all(project.root.join(".git")).unwrap();
        write(&project.root.join(".git/HEAD"), b"ref: x");
        fs::create_dir_all(project.root.join("node_modules")).unwrap();
        write(&project.root.join("node_modules/x.js"), b"1");
        let meta = snap(&project, "bash");
        // Mutate excluded dirs.
        write(&project.root.join(".git/HEAD"), b"ref: y");
        write(&project.root.join("node_modules/x.js"), b"2");
        let changes = diff(&project, &meta).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }

    #[cfg(unix)]
    #[test]
    fn unix_socket_does_not_hang() {
        use std::os::unix::net::UnixListener;
        let (_s, _p, project) = setup();
        write(&project.root.join("a.txt"), b"hello");
        let _listener = UnixListener::bind(project.root.join("s.sock")).unwrap();
        let meta = snap(&project, "bash");
        let changes = diff(&project, &meta).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }

    #[test]
    fn diff_dirs_reports_add_modify_delete() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        write(&old.path().join("a.txt"), b"1");
        write(&old.path().join("b.txt"), b"x");
        write(&old.path().join("src/c.txt"), b"c");
        write(&new.path().join("a.txt"), b"2");
        write(&new.path().join("src/c.txt"), b"c");
        write(&new.path().join("d.txt"), b"new");

        let cfg = Config::default();
        let changes = diff_dirs(old.path(), new.path(), &cfg).unwrap();
        let pairs: Vec<(ChangeKind, &str)> =
            changes.iter().map(|c| (c.kind, c.path.as_str())).collect();
        assert_eq!(
            pairs,
            vec![
                (ChangeKind::Modified, "a.txt"),
                (ChangeKind::Deleted, "b.txt"),
                (ChangeKind::Added, "d.txt"),
            ]
        );
    }

    #[test]
    fn diff_dirs_ignores_excluded_and_git() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        write(&old.path().join("x.txt"), b"same");
        write(&new.path().join("x.txt"), b"same");
        write(&new.path().join(".git/HEAD"), b"ref: x");
        write(&new.path().join("target/out.bin"), b"bin");
        write(&new.path().join("node_modules/m/i.js"), b"1");

        let cfg = Config::default();
        let changes = diff_dirs(old.path(), new.path(), &cfg).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }

    #[test]
    fn diff_dirs_identical_is_empty() {
        let old = tempfile::tempdir().unwrap();
        let new = tempfile::tempdir().unwrap();
        for root in [old.path(), new.path()] {
            write(&root.join("a.txt"), b"hello");
            write(&root.join("sub/b.txt"), b"world");
        }

        let cfg = Config::default();
        let changes = diff_dirs(old.path(), new.path(), &cfg).unwrap();
        assert!(changes.is_empty(), "expected empty, got {:?}", changes);
    }
}
