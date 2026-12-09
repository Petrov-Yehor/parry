#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

use serde_json::json;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn au(store: &Path) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_parry"));
    cmd.env("PARRY_STORE", store);
    cmd.env("PARRY_NO_TRASH", "1");
    cmd
}

fn sqlite3_available() -> bool {
    Command::new("sqlite3")
        .arg("--version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

fn sqlite3(db: &Path, sql: &str) -> std::process::Output {
    Command::new("sqlite3")
        .arg(db)
        .arg(sql)
        .output()
        .expect("spawn sqlite3")
}

fn sqlite3_ok(db: &Path, sql: &str) -> String {
    let out = sqlite3(db, sql);
    assert!(
        out.status.success(),
        "sqlite3 failed: sql={:?}\nstdout={}\nstderr={}",
        sql,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

fn hook(store: &Path, cwd: &Path, command: &str) {
    let mut child = au(store)
        .arg("hook")
        .arg("--agent")
        .arg("claude-code")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parry hook");

    let payload = json!({
        "cwd": cwd.to_string_lossy(),
        "session_id": "t",
        "tool_name": "Bash",
        "tool_input": { "command": command }
    });
    {
        let stdin = child.stdin.as_mut().expect("stdin");
        stdin
            .write_all(payload.to_string().as_bytes())
            .expect("write stdin");
    }
    let out = child.wait_with_output().expect("wait parry hook");
    assert_eq!(
        out.status.code(),
        Some(0),
        "hook must exit 0; stderr={}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stdout.is_empty(),
        "hook stdout must be empty, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
}

fn run_ok(cmd: &mut Command) -> std::process::Output {
    let out = cmd.output().expect("spawn");
    assert!(
        out.status.success(),
        "command failed: status={:?}\nstdout={}\nstderr={}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn make_project() -> TempDir {
    let td = TempDir::new().expect("tempdir");
    let root = td.path().canonicalize().expect("canonicalize");

    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.txt"), "a\n").unwrap();

    td
}

/// Find the newest snapshot's tree dir in the store, honouring external_tree_dir.
fn latest_snapshot_tree(store: &Path) -> PathBuf {
    let projects = store.join("projects");
    let mut snap_dirs: Vec<PathBuf> = Vec::new();
    for proj in fs::read_dir(&projects).expect("read projects").flatten() {
        let snaps = proj.path().join("snapshots.noindex");
        if let Ok(rd) = fs::read_dir(&snaps) {
            for e in rd.flatten() {
                if e.path().is_dir() {
                    snap_dirs.push(e.path());
                }
            }
        }
    }
    assert!(!snap_dirs.is_empty(), "no snapshot dirs found in store");
    snap_dirs.sort();
    let snap = snap_dirs.last().unwrap().clone();

    let meta_text = fs::read_to_string(snap.join("meta.json")).expect("read meta.json");
    let meta: serde_json::Value = serde_json::from_str(&meta_text).expect("parse meta.json");
    if let Some(ext) = meta.get("external_tree_dir").and_then(|v| v.as_str()) {
        return PathBuf::from(ext);
    }
    snap.join("tree")
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

#[test]
fn sqlite_wal_snapshot_restore_integrity() {
    if !sqlite3_available() {
        eprintln!("SKIP sqlite_wal_snapshot_restore_integrity: sqlite3 CLI not available");
        return;
    }

    let iters: usize = std::env::var("PARRY_SQLITE_ITERS")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(5);

    let initial_rows = 3usize;
    let mut ok = 0usize;
    let mut with_wal = 0usize;
    let mut with_shm = 0usize;

    for i in 0..iters {
        let store = TempDir::new().unwrap();
        let proj_td = make_project();
        let proj = proj_td.path().canonicalize().unwrap();
        let db = proj.join("dev.sqlite");

        // Create WAL-mode DB with initial rows.
        sqlite3_ok(
            &db,
            "PRAGMA journal_mode=WAL; \
             CREATE TABLE t(id INTEGER PRIMARY KEY, v TEXT); \
             INSERT INTO t(v) VALUES ('a'),('b'),('c');",
        );

        // Writer child: keep inserting until stop-file appears.
        let stop = proj.join(".stop-writer");
        // One long-lived sqlite3 connection (like a real app holding the DB open),
        // so the -wal/-shm files stay live while the snapshot is taken.
        let writer_script = format!(
            "(echo 'PRAGMA busy_timeout=5000;'; \
              while [ ! -f {stop} ]; do \
                echo \"INSERT INTO t(v) VALUES (hex(randomblob(200)));\"; sleep 0.002; \
              done) | sqlite3 {db} >/dev/null 2>&1",
            stop = shell_quote(&stop),
            db = shell_quote(&db),
        );
        let mut writer = Command::new("bash")
            .arg("-c")
            .arg(&writer_script)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn writer");

        // Let the writer get going.
        thread::sleep(Duration::from_millis(150));

        // Snapshot while the writer is running.
        hook(store.path(), &proj, "rm -rf dev.sqlite");

        // Give the writer a moment, then stop it.
        thread::sleep(Duration::from_millis(50));
        fs::write(&stop, "stop").unwrap();
        let status = writer.wait().expect("wait writer");
        assert!(status.success(), "writer exited with {:?}", status);

        // Inspect the snapshot tree for -wal / -shm.
        let tree = latest_snapshot_tree(store.path());
        if tree.join("dev.sqlite-wal").exists() {
            with_wal += 1;
        }
        if tree.join("dev.sqlite-shm").exists() {
            with_shm += 1;
        }

        // Simulate disaster: remove the DB and its sidecars.
        for name in ["dev.sqlite", "dev.sqlite-wal", "dev.sqlite-shm"] {
            let p = proj.join(name);
            if p.exists() {
                fs::remove_file(&p).unwrap();
            }
        }

        // Restore.
        run_ok(
            au(store.path())
                .arg("restore")
                .arg("latest")
                .arg("--project")
                .arg(&proj),
        );

        // Integrity check.
        let integrity = sqlite3_ok(&db, "PRAGMA integrity_check;");
        assert_eq!(
            integrity, "ok",
            "iteration {}: integrity_check returned {:?}",
            i, integrity
        );

        let count: usize = sqlite3_ok(&db, "SELECT count(*) FROM t;")
            .parse()
            .expect("parse count");
        assert!(
            count >= initial_rows,
            "iteration {}: expected >= {} rows, got {}",
            i,
            initial_rows,
            count
        );

        ok += 1;
    }

    eprintln!(
        "SQLITE_WAL RESULT: iters={} ok={} with_wal={} with_shm={}",
        iters, ok, with_wal, with_shm
    );
    assert_eq!(ok, iters, "not all iterations passed");
}

/// Minimal single-quote shell escaping for embedding paths in `bash -c`.
fn shell_quote(p: &Path) -> String {
    let s = p.to_string_lossy();
    let mut out = String::with_capacity(s.len() + 2);
    out.push('\'');
    for c in s.chars() {
        if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    out.push('\'');
    out
}
