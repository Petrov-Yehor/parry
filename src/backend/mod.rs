pub mod reflink;

#[cfg(target_os = "macos")]
pub mod apfs;

use std::io;
use std::path::{Path, PathBuf};

use crate::backend::reflink::ReflinkBackend;

#[cfg(target_os = "macos")]
use crate::backend::apfs::ApfsBackend;

/// A backend knows how to make a fast copy of a single top-level entry
/// (file, directory or symlink) from the project into a snapshot tree.
pub trait Backend: Send + Sync {
    /// Stable identifier written into `meta.json` (`"backend"` field).
    fn name(&self) -> &'static str;

    /// Clone ONE top-level entry `src` (file, dir or symlink) to `dst`.
    ///
    /// `dst` must not exist yet; its parent directory must exist.
    ///
    /// Special files (socket, fifo, block/char device) are NOT copied:
    /// a human-readable string like `"UnixSocket: <relative name>"` is
    /// pushed into `skipped` instead. The name is relative to the
    /// top-level entry's parent, i.e. it includes the top-level name.
    ///
    /// Returns `std::io::Result<()>` so callers can inspect
    /// `raw_os_error()` (e.g. `EXDEV`).
    fn clone_entry(&self, src: &Path, dst: &Path, skipped: &mut Vec<String>) -> io::Result<()>;
}

/// Select the best backend for the given project root.
///
/// On macOS, prefer `ApfsBackend` when the project lives on an APFS
/// volume; otherwise fall back to `ReflinkBackend`. On other platforms
/// always use `ReflinkBackend`.
pub fn select(project_root: &Path) -> Box<dyn Backend> {
    #[cfg(target_os = "macos")]
    {
        if let Ok(fs) = apfs::fs_type_name(project_root) {
            if fs.eq_ignore_ascii_case("apfs") {
                return Box::new(ApfsBackend);
            }
        }
    }
    let _ = project_root;
    Box::new(ReflinkBackend)
}

/// Return the mount point of the filesystem containing `path`, if known.
///
/// Used to place `tree/` on the same volume as the project when the
/// central store lives on a different volume (`EXDEV` handling).
pub fn volume_root(path: &Path) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        apfs::mount_point(path).ok()
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = path;
        None
    }
}

/// How snapshots of a project will physically be made, found by a real trial clone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloneProbe {
    /// Copy-on-write clone works: "clonefile" (macOS APFS) or "reflink" (Linux btrfs/XFS, Windows ReFS).
    Clone(&'static str),
    /// Clones are not supported here; snapshots are full copies. `reason` is the OS error text.
    Copy { reason: String },
}

/// Trial clone: write a small temp file `.parry-probe-<pid>-<nanos>` into `src_dir`,
/// clone it to a file with the same name in `dst_dir`, remove both files (always,
/// ignore errors), and report.
///
/// On macOS uses `libc::clonefile(src, dst, CLONE_NOFOLLOW)`. On other platforms
/// uses `reflink_copy::reflink(src, dst)`.
///
/// If the clone fails with `EXDEV` (cross-volume; only checked on unix), retries
/// once with `dst` inside `src_dir` (name suffix `.clone`) — snapshots of such
/// projects are stored on the project's own volume.
///
/// `Ok(CloneProbe::Clone(..))` on success, `Ok(CloneProbe::Copy { .. })` on any
/// other clone error. If the temp file cannot even be created in `src_dir`,
/// returns `Err(io::Error)` (caller prints "unknown").
pub fn probe_clone(src_dir: &Path, dst_dir: &Path) -> io::Result<CloneProbe> {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let name = format!(".parry-probe-{}-{}", std::process::id(), nanos);

    let src = src_dir.join(&name);
    // Create the probe file; if this fails, the caller cannot probe at all.
    std::fs::write(&src, b"parry-probe")?;

    let mut dst = dst_dir.join(&name);
    let mut result = do_clone(&src, &dst);

    // Cross-volume: retry once with dst on the same volume as src.
    #[cfg(unix)]
    {
        if let Err(e) = &result {
            if e.raw_os_error() == Some(libc::EXDEV) {
                let _ = std::fs::remove_file(&dst);
                dst = src_dir.join(format!("{name}.clone"));
                result = do_clone(&src, &dst);
            }
        }
    }

    // Always clean up, ignore errors.
    let _ = std::fs::remove_file(&src);
    let _ = std::fs::remove_file(&dst);

    match result {
        Ok(()) => Ok(CloneProbe::Clone(clone_kind())),
        Err(e) => Ok(CloneProbe::Copy {
            reason: e.to_string(),
        }),
    }
}

fn clone_kind() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "clonefile"
    }
    #[cfg(not(target_os = "macos"))]
    {
        "reflink"
    }
}

#[cfg(target_os = "macos")]
fn do_clone(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;

    // CLONE_NOFOLLOW = 0x0001
    let rc = unsafe { libc::clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0x0001) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn do_clone(src: &Path, dst: &Path) -> io::Result<()> {
    reflink_copy::reflink(src, dst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_leaves_no_files() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();

        let res = probe_clone(src.path(), dst.path());
        assert!(res.is_ok(), "probe_clone returned Err: {res:?}");

        let src_count = std::fs::read_dir(src.path()).unwrap().count();
        let dst_count = std::fs::read_dir(dst.path()).unwrap().count();
        assert_eq!(src_count, 0, "src dir not empty after probe");
        assert_eq!(dst_count, 0, "dst dir not empty after probe");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn probe_on_apfs_tmp_is_clonefile() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();

        let fs = match crate::backend::apfs::fs_type_name(src.path()) {
            Ok(fs) => fs,
            Err(_) => return,
        };
        if !fs.eq_ignore_ascii_case("apfs") {
            return;
        }

        let res = probe_clone(src.path(), dst.path()).unwrap();
        assert_eq!(res, CloneProbe::Clone("clonefile"));
    }

    #[test]
    fn probe_errors_when_src_missing() {
        let base = tempfile::tempdir().unwrap();
        let src = base.path().join("missing");
        let dst = tempfile::tempdir().unwrap();

        let res = probe_clone(&src, dst.path());
        assert!(
            res.is_err(),
            "expected Err for missing src dir, got {res:?}"
        );
    }
}
