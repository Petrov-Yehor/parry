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
