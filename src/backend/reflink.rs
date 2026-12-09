use std::cell::RefCell;
use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use walkdir::WalkDir;

use crate::backend::Backend;

/// Resource limits for a single snapshot clone operation.
#[derive(Debug, Clone)]
pub struct Limits {
    pub max_files: u64,
    pub max_bytes: u64,
    pub max_duration: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_files: 20_000,
            max_bytes: 500 * 1024 * 1024,
            max_duration: Duration::from_secs(2),
        }
    }
}

/// Error returned when a resource limit is exceeded during cloning.
#[derive(Debug)]
pub struct LimitExceeded {
    msg: String,
}

impl fmt::Display for LimitExceeded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for LimitExceeded {}

struct BudgetState {
    limits: Limits,
    files: u64,
    bytes: u64,
    started: Instant,
}

thread_local! {
    static BUDGET: RefCell<Option<BudgetState>> = const { RefCell::new(None) };
}

struct BudgetGuard;

impl Drop for BudgetGuard {
    fn drop(&mut self) {
        BUDGET.with(|b| {
            *b.borrow_mut() = None;
        });
    }
}

/// Install a fresh budget for the duration of `f`, then always clear it
/// (even if `f` panics). Returns `f`'s value.
pub fn with_limits<T>(limits: Limits, f: impl FnOnce() -> T) -> T {
    BUDGET.with(|b| {
        *b.borrow_mut() = Some(BudgetState {
            limits,
            files: 0,
            bytes: 0,
            started: Instant::now(),
        });
    });
    let _guard = BudgetGuard;
    f()
}

/// Charge one regular file against the current budget (if any).
fn charge(bytes: u64) -> io::Result<()> {
    BUDGET.with(|b| {
        let mut slot = b.borrow_mut();
        let state = match slot.as_mut() {
            Some(s) => s,
            None => return Ok(()),
        };
        state.files += 1;
        state.bytes += bytes;

        if state.files > state.limits.max_files {
            return Err(limit_err(format!(
                "reflink snapshot limit exceeded: more than {} files",
                state.limits.max_files
            )));
        }
        if state.bytes > state.limits.max_bytes {
            return Err(limit_err(format!(
                "reflink snapshot limit exceeded: more than {} MiB",
                state.limits.max_bytes / (1024 * 1024)
            )));
        }
        if state.started.elapsed() >= state.limits.max_duration {
            return Err(limit_err(format!(
                "reflink snapshot limit exceeded: took longer than {:?}",
                state.limits.max_duration
            )));
        }
        Ok(())
    })
}

fn limit_err(msg: String) -> io::Error {
    io::Error::other(LimitExceeded { msg })
}

/// Returns true if `e` was produced by a resource-limit check.
pub fn is_limit_exceeded(e: &io::Error) -> bool {
    e.get_ref()
        .and_then(|i| i.downcast_ref::<LimitExceeded>())
        .is_some()
}

/// Portable backend: walks the tree and uses `reflink_or_copy` per file.
/// Works on Linux (btrfs/XFS), Windows (ReFS/Dev Drive) and as a fallback
/// on any filesystem (plain copy when reflink is unsupported).
pub struct ReflinkBackend;

impl Backend for ReflinkBackend {
    fn name(&self) -> &'static str {
        "reflink"
    }

    fn clone_entry(&self, src: &Path, dst: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
        let meta = fs::symlink_metadata(src)?;
        let ft = meta.file_type();

        // Symlink: recreate as symlink, never follow.
        if ft.is_symlink() {
            return recreate_symlink(src, dst);
        }

        // Regular file: charge budget, then reflink-or-copy.
        if ft.is_file() {
            charge(meta.len())?;
            return reflink_file(src, dst);
        }

        // Directory: walk and copy.
        if ft.is_dir() {
            return clone_dir(src, dst, skipped);
        }

        // Special top-level entry (socket/fifo/device): skip.
        if let Some(kind) = special_kind(&ft) {
            let name = top_level_name(src);
            skipped.push(format!("{kind}: {name}"));
            return Ok(());
        }

        // Unknown file type: treat as unsupported.
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("unsupported file type: {}", src.display()),
        ))
    }
}

fn top_level_name(src: &Path) -> String {
    src.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| src.display().to_string())
}

fn reflink_file(src: &Path, dst: &Path) -> io::Result<()> {
    reflink_copy::reflink_or_copy(src, dst)
        .map(|_| ())
        .map_err(io::Error::other)?;
    copy_mtime(src, dst);
    Ok(())
}

/// Give the copy the source's mtime (reflink/copy set "now"), so that diff
/// and the post-command alert do not see every restored file as changed.
/// Best effort: a failure only costs a content hash later.
fn copy_mtime(src: &Path, dst: &Path) {
    let Ok(mtime) = fs::metadata(src).and_then(|m| m.modified()) else {
        return;
    };
    let file = fs::File::options()
        .write(true)
        .open(dst)
        .or_else(|_| fs::File::open(dst));
    if let Ok(f) = file {
        let _ = f.set_modified(mtime);
    }
}

#[cfg(unix)]
fn recreate_symlink(src: &Path, dst: &Path) -> io::Result<()> {
    use std::os::unix::fs::symlink;
    let target = fs::read_link(src)?;
    symlink(target, dst)
}

#[cfg(not(unix))]
fn recreate_symlink(_src: &Path, _dst: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported on this platform",
    ))
}

#[cfg(unix)]
fn special_kind(ft: &fs::FileType) -> Option<&'static str> {
    use std::os::unix::fs::FileTypeExt;
    if ft.is_socket() {
        Some("UnixSocket")
    } else if ft.is_fifo() {
        Some("Fifo")
    } else if ft.is_block_device() {
        Some("BlockDevice")
    } else if ft.is_char_device() {
        Some("CharDevice")
    } else {
        None
    }
}

#[cfg(not(unix))]
fn special_kind(_ft: &fs::FileType) -> Option<&'static str> {
    None
}

fn clone_dir(src: &Path, dst: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
    fs::create_dir(dst)?;

    // Name of the top-level entry, used to prefix skipped nested entries.
    let top = top_level_name(src);

    // Collect directory permissions to apply AFTER the walk, deepest first,
    // so that read-only source dirs don't break copying of their children.
    let mut dir_perms: Vec<(PathBuf, fs::Permissions)> = Vec::new();

    let walker = WalkDir::new(src)
        .follow_links(false)
        .sort_by_file_name()
        .into_iter();

    for entry in walker {
        let entry = entry.map_err(walkdir_to_io)?;
        let path = entry.path();

        // Use std metadata (does not follow symlinks) instead of
        // `entry.metadata()` which returns `walkdir::Metadata`.
        let md = fs::symlink_metadata(path)?;
        let ft = md.file_type();

        // Skip the root itself: we already created `dst`.
        if path == src {
            dir_perms.push((dst.to_path_buf(), md.permissions()));
            continue;
        }

        let rel = path.strip_prefix(src).map_err(|e| {
            io::Error::other(format!("strip_prefix failed for {}: {e}", path.display()))
        })?;
        let target = dst.join(rel);

        if ft.is_dir() {
            fs::create_dir(&target)?;
            dir_perms.push((target, md.permissions()));
        } else if ft.is_symlink() {
            recreate_symlink(path, &target)?;
        } else if ft.is_file() {
            charge(md.len())?;
            reflink_file(path, &target)?;
        } else if let Some(kind) = special_kind(&ft) {
            let rel_str = rel.to_string_lossy();
            skipped.push(format!("{kind}: {top}/{rel_str}"));
        } else {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!("unsupported file type: {}", path.display()),
            ));
        }
    }

    // Apply directory permissions deepest-first.
    dir_perms.sort_by_key(|a| std::cmp::Reverse(a.0.components().count()));
    for (path, perms) in dir_perms {
        fs::set_permissions(&path, perms)?;
    }

    Ok(())
}

fn walkdir_to_io(err: walkdir::Error) -> io::Error {
    if let Some(io_err) = err.io_error() {
        io::Error::new(io_err.kind(), format!("walkdir: {io_err}"))
    } else {
        io::Error::other(format!("walkdir: {err}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    fn read(p: &Path) -> Vec<u8> {
        fs::read(p).expect("read file")
    }

    #[test]
    fn copies_nested_dir_with_files() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::write(src.join("top.txt"), b"top").unwrap();
        fs::write(src.join("a/mid.txt"), b"mid").unwrap();
        fs::write(src.join("a/b/deep.txt"), b"deep").unwrap();

        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        assert!(skipped.is_empty());
        assert_eq!(read(&dst.join("top.txt")), b"top");
        assert_eq!(read(&dst.join("a/mid.txt")), b"mid");
        assert_eq!(read(&dst.join("a/b/deep.txt")), b"deep");
    }

    #[test]
    fn preserves_symlinks_including_dangling() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("real.txt"), b"real").unwrap();
        std::os::unix::fs::symlink("real.txt", src.join("link.txt")).unwrap();
        std::os::unix::fs::symlink("does-not-exist", src.join("dangling")).unwrap();

        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        let link = fs::symlink_metadata(dst.join("link.txt")).unwrap();
        assert!(link.file_type().is_symlink());
        assert_eq!(
            fs::read_link(dst.join("link.txt")).unwrap(),
            PathBuf::from("real.txt")
        );

        let dangling = fs::symlink_metadata(dst.join("dangling")).unwrap();
        assert!(dangling.file_type().is_symlink());
        assert_eq!(
            fs::read_link(dst.join("dangling")).unwrap(),
            PathBuf::from("does-not-exist")
        );
    }

    #[test]
    fn skips_unix_socket_but_copies_other_files() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        let _listener = UnixListener::bind(src.join("app.sock")).unwrap();

        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        assert_eq!(read(&dst.join("keep.txt")), b"keep");
        assert!(!dst.join("app.sock").exists());
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].starts_with("UnixSocket: "));
        assert!(skipped[0].ends_with("app.sock"));
    }

    #[test]
    fn skipped_nested_socket_includes_top_and_rel_path() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("data")).unwrap();
        fs::write(src.join("data/keep.txt"), b"keep").unwrap();
        let _listener = UnixListener::bind(src.join("data/app.sock")).unwrap();

        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        assert_eq!(read(&dst.join("data/keep.txt")), b"keep");
        assert!(!dst.join("data/app.sock").exists());
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].starts_with("UnixSocket: "));
        // Must include the top-level entry name and the relative path.
        assert!(
            skipped[0].contains("src/data/"),
            "skipped entry should contain top/rel path, got: {}",
            skipped[0]
        );
        assert!(skipped[0].ends_with("data/app.sock"));
    }

    #[test]
    fn preserves_executable_bit() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        let script = src.join("run.sh");
        fs::write(&script, b"#!/bin/sh\necho hi\n").unwrap();
        let mut perms = fs::metadata(&script).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&script, perms).unwrap();

        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        let mode = fs::metadata(dst.join("run.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "executable bits must be preserved");
    }

    #[test]
    fn copies_single_top_level_file() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("single.txt");
        fs::write(&src, b"hello").unwrap();

        let dst = tmp.path().join("single-copy.txt");
        let backend = ReflinkBackend;
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst, &mut skipped).unwrap();

        assert!(skipped.is_empty());
        assert_eq!(read(&dst), b"hello");
    }

    fn make_ten_files(tmp: &Path) -> PathBuf {
        let src = tmp.join("src");
        fs::create_dir_all(&src).unwrap();
        for i in 0..10 {
            fs::write(src.join(format!("f{i}.txt")), b"x").unwrap();
        }
        src
    }

    #[test]
    fn limit_max_files_trips() {
        let tmp = tempdir().unwrap();
        let src = make_ten_files(tmp.path());
        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;

        let res = with_limits(
            Limits {
                max_files: 3,
                ..Default::default()
            },
            || {
                let mut skipped = Vec::new();
                backend.clone_entry(&src, &dst, &mut skipped)
            },
        );
        let err = res.expect_err("should exceed max_files");
        assert!(
            is_limit_exceeded(&err),
            "err should be LimitExceeded: {err}"
        );
        assert!(err.to_string().contains("limit exceeded"));
    }

    #[test]
    fn limit_max_bytes_trips() {
        let tmp = tempdir().unwrap();
        let src = make_ten_files(tmp.path());
        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;

        let res = with_limits(
            Limits {
                max_bytes: 1,
                ..Default::default()
            },
            || {
                let mut skipped = Vec::new();
                backend.clone_entry(&src, &dst, &mut skipped)
            },
        );
        let err = res.expect_err("should exceed max_bytes");
        assert!(is_limit_exceeded(&err));
    }

    #[test]
    fn limit_max_duration_trips() {
        let tmp = tempdir().unwrap();
        let src = make_ten_files(tmp.path());
        let dst = tmp.path().join("dst");
        let backend = ReflinkBackend;

        let res = with_limits(
            Limits {
                max_duration: Duration::ZERO,
                ..Default::default()
            },
            || {
                let mut skipped = Vec::new();
                backend.clone_entry(&src, &dst, &mut skipped)
            },
        );
        let err = res.expect_err("should exceed max_duration");
        assert!(is_limit_exceeded(&err));
    }

    #[test]
    fn generous_limits_ok_and_budget_cleared_after() {
        let tmp = tempdir().unwrap();
        let src = make_ten_files(tmp.path());
        let backend = ReflinkBackend;

        let dst1 = tmp.path().join("dst1");
        with_limits(Limits::default(), || {
            let mut skipped = Vec::new();
            backend.clone_entry(&src, &dst1, &mut skipped).unwrap();
        });
        assert_eq!(fs::read_dir(&dst1).unwrap().count(), 10);

        // After with_limits returns, no budget is installed: a clone with
        // tiny limits would fail, but with no budget it must succeed.
        let dst2 = tmp.path().join("dst2");
        let mut skipped = Vec::new();
        backend.clone_entry(&src, &dst2, &mut skipped).unwrap();
        assert_eq!(fs::read_dir(&dst2).unwrap().count(), 10);
    }
}
