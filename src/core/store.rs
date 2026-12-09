use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::core::model::{now_iso, ProjectMeta, FORMAT_VERSION};

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Root of the on-disk store.
///
/// Priority:
/// 1. `PARRY_STORE` env var (legacy fallback: `AGENT_UNDO_STORE`), if non-empty.
/// 2. macOS: `~/Library/Application Support/Parry`.
/// 3. Windows: `%LOCALAPPDATA%\Parry`; otherwise `dirs::data_local_dir()/parry`.
///
/// If the legacy `AgentUndo` / `agent-undo` directory exists and the new one
/// does not, it is renamed on first call (migration, logged).
pub fn store_root() -> PathBuf {
    for var in ["PARRY_STORE", "AGENT_UNDO_STORE"] {
        if let Ok(v) = std::env::var(var) {
            if !v.is_empty() {
                return PathBuf::from(v);
            }
        }
    }

    let (new, old) = if cfg!(target_os = "macos") {
        match dirs::home_dir() {
            Some(home) => {
                let base = home.join("Library").join("Application Support");
                (base.join("Parry"), base.join("AgentUndo"))
            }
            None => return PathBuf::from(".parry"),
        }
    } else if cfg!(windows) {
        match dirs::data_local_dir() {
            Some(base) => (base.join("Parry"), base.join("AgentUndo")),
            None => return PathBuf::from(".parry"),
        }
    } else {
        match dirs::data_local_dir() {
            Some(base) => (base.join("parry"), base.join("agent-undo")),
            None => return PathBuf::from(".parry"),
        }
    };
    migrate_legacy_store(&old, &new);
    new
}

/// Snapshots hold secrets (.env, keys): make `dir` private to the user
/// (0700 on unix). Best-effort, errors ignored.
pub fn make_private(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(m) = fs::metadata(dir) {
            if m.permissions().mode() & 0o777 != 0o700 {
                let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

/// Rename `old` to `new` if `old` exists and `new` does not. Best-effort.
pub fn migrate_legacy_store(old: &Path, new: &Path) {
    if old.is_dir() && !new.exists() && fs::rename(old, new).is_ok() {
        log_error(
            new,
            &format!(
                "migrated legacy store {} -> {}",
                old.display(),
                new.display()
            ),
        );
    }
}

/// Find the project root: canonicalize `cwd`, then walk up ancestors looking
/// for a `.git` entry (directory OR file, to support worktrees). If none is
/// found, return the canonical `cwd`.
pub fn find_project_root(cwd: &Path) -> Result<PathBuf> {
    let canon = fs::canonicalize(cwd).with_context(|| format!("canonicalize {}", cwd.display()))?;

    for ancestor in canon.ancestors() {
        let git = ancestor.join(".git");
        if git.exists() {
            return Ok(ancestor.to_path_buf());
        }
    }

    Ok(canon)
}

/// First 16 hex chars of sha256(root string).
pub fn project_id(root: &Path) -> String {
    let mut hasher = Sha256::new();
    hasher.update(root.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    let mut out = String::with_capacity(16);
    for b in digest.iter().take(8) {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// 6 hex chars derived from (nanos, pid, counter) hashed with SHA-256.
pub fn short_hex6() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let ctr = COUNTER.fetch_add(1, Ordering::Relaxed) as u128;

    let mut hasher = Sha256::new();
    hasher.update(nanos.to_le_bytes());
    hasher.update(pid.to_le_bytes());
    hasher.update(ctr.to_le_bytes());
    let digest = hasher.finalize();

    let mut out = String::with_capacity(6);
    for b in digest.iter().take(3) {
        out.push_str(&format!("{:02x}", b));
    }
    out
}

/// `<unix_epoch_ms>-<6 hex>`.
pub fn new_snapshot_id() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    format!("{}-{}", ms, short_hex6())
}

/// Returns a reason string if `root` is too broad to snapshot safely:
/// the home directory, `/`, `/tmp`, `/var`, `/Users`, `/Volumes`, or a bare
/// volume `/Volumes/<disk>` (also their `/private/...` canonical forms).
/// Sub-directories of these are allowed.
pub fn unsafe_root_reason(root: &Path) -> Option<String> {
    let canon = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());

    let mut blocked: Vec<PathBuf> = vec![PathBuf::from("/")];
    if let Some(home) = dirs::home_dir() {
        blocked.push(home);
    }
    for p in [
        "/tmp",
        "/var",
        "/Users",
        "/Volumes",
        "/private",
        "/private/tmp",
        "/private/var",
    ] {
        blocked.push(PathBuf::from(p));
        if let Ok(c) = fs::canonicalize(p) {
            blocked.push(c);
        }
    }
    for b in &blocked {
        if &canon == b || root == b.as_path() {
            return Some(format!("{} is too broad to snapshot", canon.display()));
        }
    }
    // Bare mounted volume: /Volumes/<disk>
    let comps: Vec<_> = canon.components().collect();
    if comps.len() == 3 && canon.starts_with("/Volumes") {
        return Some(format!(
            "{} is a whole volume, too broad to snapshot",
            canon.display()
        ));
    }
    None
}

/// A project handle bound to a store.
pub struct Project {
    pub store: PathBuf,
    pub root: PathBuf,
    pub id: String,
}

impl Project {
    /// Open a project using the default store root.
    pub fn open(root: &Path) -> Result<Project> {
        let store = store_root();
        Self::open_in(&store, root)
    }

    /// Open a project in an explicit store root (used by tests).
    pub fn open_in(store: &Path, root: &Path) -> Result<Project> {
        let id = project_id(root);
        let project = Project {
            store: store.to_path_buf(),
            root: root.to_path_buf(),
            id,
        };

        fs::create_dir_all(&project.store)
            .with_context(|| format!("create store {}", project.store.display()))?;
        make_private(&project.store);
        fs::create_dir_all(project.store.join("logs")).with_context(|| "create logs dir")?;
        fs::create_dir_all(project.dir())
            .with_context(|| format!("create project dir {}", project.dir().display()))?;
        fs::create_dir_all(project.snapshots_dir()).with_context(|| "create snapshots dir")?;

        // Best-effort: exclude store from Time Machine on macOS.
        #[cfg(target_os = "macos")]
        {
            set_backup_exclude(&project.store);
        }

        let project_json = project.dir().join("project.json");
        if !project_json.exists() {
            let meta = ProjectMeta {
                format_version: FORMAT_VERSION,
                project_id: project.id.clone(),
                root_path: project.root.to_string_lossy().to_string(),
                created_at: now_iso(),
            };
            let bytes = serde_json::to_vec_pretty(&meta).context("serialize project.json")?;
            write_atomic(&project_json, &bytes)?;
        }

        Ok(project)
    }

    pub fn dir(&self) -> PathBuf {
        self.store.join("projects").join(&self.id)
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.dir().join("snapshots.noindex")
    }

    pub fn snapshot_dir(&self, id: &str) -> PathBuf {
        self.snapshots_dir().join(id)
    }

    pub fn journal_path(&self) -> PathBuf {
        self.dir().join("journal.jsonl")
    }

    pub fn lock_path(&self) -> PathBuf {
        self.dir().join(".lock")
    }

    pub fn log_path(&self) -> PathBuf {
        self.store.join("logs").join("parry.log")
    }

    /// Acquire an exclusive advisory lock on `.lock`.
    ///
    /// If `nonblocking` is true and the lock is held elsewhere, returns
    /// `Ok(None)`. On non-unix platforms, returns a guard without locking.
    pub fn lock_exclusive(&self, nonblocking: bool) -> Result<Option<LockGuard>> {
        let path = self.lock_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).ok();
        }
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("open lock {}", path.display()))?;

        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let fd = file.as_raw_fd();
            let mut op = libc::LOCK_EX;
            if nonblocking {
                op |= libc::LOCK_NB;
            }
            let rc = unsafe { libc::flock(fd, op) };
            if rc != 0 {
                let err = std::io::Error::last_os_error();
                if nonblocking && err.raw_os_error() == Some(libc::EWOULDBLOCK) {
                    return Ok(None);
                }
                return Err(anyhow::anyhow!("flock failed: {}", err));
            }
        }

        #[cfg(not(unix))]
        {
            let _ = nonblocking;
        }

        Ok(Some(LockGuard { file }))
    }
}

/// Holds an flock; unlocks on drop.
pub struct LockGuard {
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            let fd = self.file.as_raw_fd();
            unsafe {
                libc::flock(fd, libc::LOCK_UN);
            }
        }
    }
}

/// Write `bytes` to `path` atomically: write to a unique `.tmp` sibling,
/// fsync, then rename over the target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("no parent for {}", path.display()))?;
    fs::create_dir_all(parent).ok();

    let file_name = path
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let tmp_name = format!("{}.{}.tmp", file_name, short_hex6());
    let tmp_path = parent.join(tmp_name);

    {
        let mut f = File::create(&tmp_path)
            .with_context(|| format!("create tmp {}", tmp_path.display()))?;
        f.write_all(bytes)
            .with_context(|| format!("write tmp {}", tmp_path.display()))?;
        f.sync_all().ok();
    }

    fs::rename(&tmp_path, path)
        .with_context(|| format!("rename {} -> {}", tmp_path.display(), path.display()))?;
    Ok(())
}

/// Append a log line to `<store>/logs/parry.log`. Never panics, never returns
/// an error.
pub fn log_error(store: &Path, msg: &str) {
    let logs = store.join("logs");
    if fs::create_dir_all(&logs).is_err() {
        return;
    }
    let path = logs.join("parry.log");
    let line = format!("{} {}\n", now_iso(), msg);
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
}

#[cfg(target_os = "macos")]
fn set_backup_exclude(path: &Path) {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = match CString::new(path.as_os_str().as_bytes()) {
        Ok(c) => c,
        Err(_) => return,
    };
    let name = b"com.apple.metadata:com_apple_backup_excludeItem\0";
    let value = b"com.apple.backupd";
    unsafe {
        libc::setxattr(
            c_path.as_ptr(),
            name.as_ptr() as *const libc::c_char,
            value.as_ptr() as *const libc::c_void,
            value.len(),
            0,
            0,
        );
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    #[test]
    fn open_in_makes_store_private() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        fs::create_dir_all(&store).unwrap();
        fs::set_permissions(&store, fs::Permissions::from_mode(0o755)).unwrap();
        let root = tmp.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        Project::open_in(&store, &root).unwrap();
        let mode = fs::metadata(&store).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }

    #[test]
    fn migrate_renames_legacy_store_only_when_new_absent() {
        let td = tempfile::tempdir().unwrap();
        let old = td.path().join("AgentUndo");
        let new = td.path().join("Parry");
        fs::create_dir_all(old.join("projects")).unwrap();
        migrate_legacy_store(&old, &new);
        assert!(new.join("projects").is_dir());
        assert!(!old.exists());
        assert!(new.join("logs/parry.log").exists());
        // Both exist -> untouched.
        fs::create_dir_all(&old).unwrap();
        migrate_legacy_store(&old, &new);
        assert!(old.is_dir());
    }

    use super::*;
    use crate::core::journal;
    use crate::core::model::JournalEntry;

    fn is_hex(s: &str) -> bool {
        !s.is_empty() && s.chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn project_id_is_16_hex_and_deterministic() {
        let p = Path::new("/tmp/some/project");
        let a = project_id(p);
        let b = project_id(p);
        assert_eq!(a, b);
        assert_eq!(a.len(), 16);
        assert!(is_hex(&a));
    }

    #[test]
    fn find_project_root_with_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        let sub = root.join("a").join("b");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(root.join(".git")).unwrap();

        let found = find_project_root(&sub).unwrap();
        let expected = fs::canonicalize(&root).unwrap();
        assert_eq!(found, expected);
    }

    #[test]
    fn find_project_root_with_git_file() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("proj");
        let sub = root.join("x");
        fs::create_dir_all(&sub).unwrap();
        fs::write(root.join(".git"), b"gitdir: /elsewhere\n").unwrap();

        let found = find_project_root(&sub).unwrap();
        let expected = fs::canonicalize(&root).unwrap();
        assert_eq!(found, expected);
    }

    #[test]
    fn find_project_root_falls_back_to_cwd() {
        let tmp = tempfile::tempdir().unwrap();
        let cwd = tmp.path().join("plain");
        fs::create_dir_all(&cwd).unwrap();

        let found = find_project_root(&cwd).unwrap();
        let expected = fs::canonicalize(&cwd).unwrap();
        assert_eq!(found, expected);
    }

    #[test]
    fn open_in_creates_project_json_and_does_not_overwrite() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let root = tmp.path().join("proj");
        fs::create_dir_all(&root).unwrap();

        let p1 = Project::open_in(&store, &root).unwrap();
        let pj = p1.dir().join("project.json");
        assert!(pj.exists());
        let first = fs::read(&pj).unwrap();

        // Second open must not overwrite.
        let p2 = Project::open_in(&store, &root).unwrap();
        let second = fs::read(&pj).unwrap();
        assert_eq!(first, second);
        assert_eq!(p1.id, p2.id);
    }

    #[test]
    fn nonblocking_lock_returns_none_while_held() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let root = tmp.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        let p = Project::open_in(&store, &root).unwrap();

        let guard = p.lock_exclusive(true).unwrap();
        assert!(guard.is_some());

        let second = p.lock_exclusive(true).unwrap();
        assert!(second.is_none());

        drop(guard);

        let third = p.lock_exclusive(true).unwrap();
        assert!(third.is_some());
    }

    #[test]
    fn journal_append_and_read_all_roundtrip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let root = tmp.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        let p = Project::open_in(&store, &root).unwrap();

        let e1 = JournalEntry {
            v: FORMAT_VERSION,
            ts: now_iso(),
            project_id: p.id.clone(),
            snapshot_id: new_snapshot_id(),
            agent: "claude-code".to_string(),
            session_id: Some("sess_1".to_string()),
            action: "bash".to_string(),
            command: Some("ls".to_string()),
            name: None,
            skipped: None,
        };
        let e2 = JournalEntry {
            v: FORMAT_VERSION,
            ts: now_iso(),
            project_id: p.id.clone(),
            snapshot_id: new_snapshot_id(),
            agent: "claude-code".to_string(),
            session_id: None,
            action: "bash".to_string(),
            command: Some("rm -rf src".to_string()),
            name: Some("before-rm".to_string()),
            skipped: None,
        };

        journal::append(&p, &e1).unwrap();
        journal::append(&p, &e2).unwrap();

        // Inject a garbage line.
        {
            let mut f = OpenOptions::new()
                .append(true)
                .open(p.journal_path())
                .unwrap();
            f.write_all(b"not json\n\n").unwrap();
        }

        let all = journal::read_all(&p).unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].snapshot_id, e1.snapshot_id);
        assert_eq!(all[1].snapshot_id, e2.snapshot_id);
    }

    #[test]
    fn read_all_missing_file_returns_empty() {
        let tmp = tempfile::tempdir().unwrap();
        let store = tmp.path().join("store");
        let root = tmp.path().join("proj");
        fs::create_dir_all(&root).unwrap();
        let p = Project::open_in(&store, &root).unwrap();

        let all = journal::read_all(&p).unwrap();
        assert!(all.is_empty());
    }

    #[test]
    fn write_atomic_leaves_no_tmp_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("out.json");
        write_atomic(&path, b"hello").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"hello");

        let leftovers: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "tmp files left: {:?}", leftovers);
    }

    #[test]
    fn unsafe_root_blocks_broad_dirs_but_allows_subdirs() {
        for p in [
            "/",
            "/tmp",
            "/var",
            "/Users",
            "/Volumes",
            "/Volumes/SomeDisk",
            "/private/tmp",
        ] {
            assert!(
                unsafe_root_reason(Path::new(p)).is_some(),
                "{p} must be blocked"
            );
        }
        if let Some(home) = dirs::home_dir() {
            assert!(unsafe_root_reason(&home).is_some());
            assert!(unsafe_root_reason(&home.join("some-project")).is_none());
        }
        assert!(unsafe_root_reason(Path::new("/tmp/myproj")).is_none());
        assert!(unsafe_root_reason(Path::new("/var/www/site")).is_none());
        assert!(unsafe_root_reason(Path::new("/Users/someone/code")).is_none());
        assert!(unsafe_root_reason(Path::new("/Volumes/DevSSD/app")).is_none());
        let td = tempfile::tempdir().unwrap();
        assert!(unsafe_root_reason(td.path()).is_none());
    }
}
