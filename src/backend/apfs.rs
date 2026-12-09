// apfs backend (macOS) — fast recursive clone via clonefile(2).

use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};

use super::reflink::ReflinkBackend;
use super::Backend;

/// `CLONE_NOFOLLOW` from `<sys/clonefile.h>`.
/// libc 0.2.191 exposes `clonefile` but not this constant.
const CLONE_NOFOLLOW: u32 = 0x0001;

pub struct ApfsBackend;

impl Backend for ApfsBackend {
    fn name(&self) -> &'static str {
        "apfs_clone"
    }

    fn clone_entry(&self, src: &Path, dst: &Path, skipped: &mut Vec<String>) -> io::Result<()> {
        // Inspect the entry without following symlinks.
        let meta = std::fs::symlink_metadata(src)?;
        let ft = meta.file_type();

        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| src.display().to_string());

        if ft.is_socket() {
            skipped.push(format!("UnixSocket: {name}"));
            return Ok(());
        }
        if ft.is_fifo() {
            skipped.push(format!("Fifo: {name}"));
            return Ok(());
        }
        if ft.is_block_device() || ft.is_char_device() {
            skipped.push(format!("Device: {name}"));
            return Ok(());
        }

        let src_c = CString::new(src.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "src path contains NUL"))?;
        let dst_c = CString::new(dst.as_os_str().as_bytes())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "dst path contains NUL"))?;

        // SAFETY: both pointers are valid NUL-terminated C strings that live
        // for the duration of the call.
        let rc = unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), CLONE_NOFOLLOW) };
        if rc == 0 {
            return Ok(());
        }

        let err = io::Error::last_os_error();
        let code = err.raw_os_error();

        // ENOTSUP / EOPNOTSUPP: filesystem doesn't support clonefile
        // (exFAT, network volumes, etc.). Clean up any partial dst and
        // fall back to the reflink backend, which also handles directories
        // that contain sockets (clonefile may reject those).
        if code == Some(libc::ENOTSUP) || code == Some(libc::EOPNOTSUPP) {
            cleanup_partial(dst);
            return ReflinkBackend.clone_entry(src, dst, skipped);
        }

        // Everything else (including EXDEV) is returned unchanged so the
        // caller can inspect raw_os_error().
        Err(err)
    }
}

fn cleanup_partial(dst: &Path) {
    match std::fs::symlink_metadata(dst) {
        Ok(m) => {
            let ft = m.file_type();
            let res = if ft.is_dir() {
                std::fs::remove_dir_all(dst)
            } else {
                std::fs::remove_file(dst)
            };
            if let Err(e) = res {
                if e.kind() != io::ErrorKind::NotFound {
                    // Best-effort cleanup; ignore.
                }
            }
        }
        Err(_) => {
            // Nothing to clean up.
        }
    }
}

/// Return the filesystem type name for `path` (e.g. `"apfs"`, `"hfs"`,
/// `"exfat"`), as reported by `statfs(2)`.
pub fn fs_type_name(path: &Path) -> io::Result<String> {
    let st = statfs_for(path)?;
    // SAFETY: f_fstypename is a NUL-terminated C string inside the struct.
    let c = unsafe { CStr::from_ptr(st.f_fstypename.as_ptr()) };
    Ok(c.to_string_lossy().into_owned())
}

/// Return the mount point of the filesystem containing `path`.
pub fn mount_point(path: &Path) -> io::Result<PathBuf> {
    let st = statfs_for(path)?;
    // SAFETY: f_mntonname is a NUL-terminated C string inside the struct.
    let c = unsafe { CStr::from_ptr(st.f_mntonname.as_ptr()) };
    Ok(PathBuf::from(c.to_string_lossy().into_owned()))
}

fn statfs_for(path: &Path) -> io::Result<libc::statfs> {
    let c = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: statfs is a plain-old-data struct; zeroed is a valid initial
    // value and statfs(2) fills it in on success.
    let mut st: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is a valid NUL-terminated C string; st is a valid pointer.
    let rc = unsafe { libc::statfs(c.as_ptr(), &mut st) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;
    use std::os::unix::net::UnixListener;
    use tempfile::tempdir;

    fn backend() -> ApfsBackend {
        ApfsBackend
    }

    #[test]
    fn clones_nested_dir_with_identical_contents() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("a/b")).unwrap();
        fs::write(src.join("a/b/file.txt"), b"hello").unwrap();
        fs::write(src.join("top.txt"), b"top").unwrap();

        let dst = tmp.path().join("dst");
        let mut skipped = Vec::new();
        backend().clone_entry(&src, &dst, &mut skipped).unwrap();

        assert!(skipped.is_empty(), "unexpected skipped: {skipped:?}");
        assert_eq!(fs::read(dst.join("a/b/file.txt")).unwrap(), b"hello");
        assert_eq!(fs::read(dst.join("top.txt")).unwrap(), b"top");
    }

    #[test]
    fn clones_symlink_as_symlink() {
        let tmp = tempdir().unwrap();
        let target = tmp.path().join("target.txt");
        fs::write(&target, b"data").unwrap();
        let link = tmp.path().join("link");
        symlink(&target, &link).unwrap();

        let dst = tmp.path().join("dst_link");
        let mut skipped = Vec::new();
        backend().clone_entry(&link, &dst, &mut skipped).unwrap();

        assert!(skipped.is_empty());
        let m = fs::symlink_metadata(&dst).unwrap();
        assert!(m.file_type().is_symlink(), "dst should be a symlink");
        assert_eq!(fs::read_link(&dst).unwrap(), target);
    }

    #[test]
    fn socket_top_level_goes_to_skipped() {
        let tmp = tempdir().unwrap();
        let sock_path = tmp.path().join("test.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let dst = tmp.path().join("dst_sock");
        let mut skipped = Vec::new();
        backend()
            .clone_entry(&sock_path, &dst, &mut skipped)
            .unwrap();

        assert!(!dst.exists(), "socket must not be cloned");
        assert_eq!(skipped.len(), 1);
        assert!(
            skipped[0].starts_with("UnixSocket: "),
            "unexpected skipped entry: {}",
            skipped[0]
        );
        assert!(skipped[0].contains("test.sock"));
    }

    #[test]
    fn dir_with_nested_socket_does_not_fail_snapshot() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("data");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("keep.txt"), b"keep").unwrap();
        let sock_path = src.join("live.sock");
        let _listener = UnixListener::bind(&sock_path).unwrap();

        let dst = tmp.path().join("dst_data");
        let mut skipped = Vec::new();
        backend().clone_entry(&src, &dst, &mut skipped).unwrap();

        assert_eq!(fs::read(dst.join("keep.txt")).unwrap(), b"keep");
        // clonefile(2) clones a nested socket node as an inert fs entry (it is
        // not connected to anything), so `skipped` may be empty here. The
        // invariant is only that a live socket never fails the snapshot.
    }

    #[test]
    fn fs_type_name_returns_non_empty() {
        let tmp = tempdir().unwrap();
        let name = fs_type_name(tmp.path()).unwrap();
        assert!(!name.is_empty(), "fs type name should not be empty");
    }

    #[test]
    fn mount_point_is_existing_absolute_dir() {
        let tmp = tempdir().unwrap();
        let mp = mount_point(tmp.path()).unwrap();
        assert!(mp.is_absolute(), "mount point should be absolute: {mp:?}");
        assert!(mp.is_dir(), "mount point should be a directory: {mp:?}");
    }

    #[test]
    fn cloning_onto_existing_dst_errors() {
        let tmp = tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("f.txt"), b"x").unwrap();

        let dst = tmp.path().join("dst");
        fs::create_dir_all(&dst).unwrap();

        let mut skipped = Vec::new();
        let res = backend().clone_entry(&src, &dst, &mut skipped);
        assert!(res.is_err(), "cloning onto existing dst must fail");
    }
}
