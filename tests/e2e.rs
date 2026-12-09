#![cfg(unix)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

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

fn project_dirs(store: &Path) -> Vec<PathBuf> {
    let projects = store.join("projects");
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(&projects) {
        for e in rd.flatten() {
            if e.path().is_dir() {
                out.push(e.path());
            }
        }
    }
    out
}

fn latest_snapshot_id(store: &Path) -> String {
    let dirs = project_dirs(store);
    assert_eq!(
        dirs.len(),
        1,
        "expected exactly one project dir, got {:?}",
        dirs
    );
    let journal = dirs[0].join("journal.jsonl");
    let text = fs::read_to_string(&journal).expect("read journal");
    let last = text
        .lines()
        .rfind(|l| !l.trim().is_empty())
        .expect("journal has at least one line");
    let v: serde_json::Value = serde_json::from_str(last).expect("parse journal line");
    v.get("snapshot_id")
        .and_then(|x| x.as_str())
        .expect("snapshot_id field")
        .to_string()
}

fn journal_line_count(store: &Path) -> usize {
    let dirs = project_dirs(store);
    assert_eq!(dirs.len(), 1);
    let text = fs::read_to_string(dirs[0].join("journal.jsonl")).expect("read journal");
    text.lines().filter(|l| !l.trim().is_empty()).count()
}

fn copy_dir(src: &Path, dst: &Path) {
    let status = Command::new("cp")
        .arg("-R")
        .arg(src)
        .arg(dst)
        .status()
        .expect("spawn cp");
    assert!(status.success(), "cp -R failed");
}

fn assert_same_tree(a: &Path, b: &Path) {
    let out = Command::new("diff")
        .arg("-r")
        .arg("-x")
        .arg(".git")
        .arg("-x")
        .arg("node_modules")
        .arg(a)
        .arg(b)
        .output()
        .expect("spawn diff");
    assert!(
        out.status.success(),
        "trees differ:\n{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

fn make_project() -> TempDir {
    let td = TempDir::new().expect("tempdir");
    let root = td.path().canonicalize().expect("canonicalize");

    fs::create_dir_all(root.join(".git")).unwrap();
    fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    fs::create_dir_all(root.join("src/nested/deep")).unwrap();
    fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    fs::write(root.join("src/nested/deep/file.txt"), "hello\n").unwrap();
    fs::write(root.join("src/nested/b.bin"), [0u8, 1, 2, 0xff, 0x00]).unwrap();

    std::os::unix::fs::symlink("src", root.join("link")).unwrap();

    fs::write(root.join(".env"), "SECRET=1\n").unwrap();
    fs::write(root.join("README.md"), "# readme\n").unwrap();

    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::write(
        root.join("node_modules/pkg/index.js"),
        "module.exports={}\n",
    )
    .unwrap();

    td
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

// ---------------------------------------------------------------------------
// (1) full_cycle
// ---------------------------------------------------------------------------

#[test]
fn full_cycle() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    let orig_td = TempDir::new().unwrap();
    let orig = orig_td.path().join("orig");
    copy_dir(&proj, &orig);

    hook(store.path(), &proj, "rm -rf src .env");
    let id = latest_snapshot_id(store.path());

    fs::remove_dir_all(proj.join("src")).unwrap();
    fs::remove_file(proj.join(".env")).unwrap();
    fs::write(proj.join("junk.txt"), "junk\n").unwrap();
    fs::write(proj.join(".git/HEAD"), "ref: changed\n").unwrap();

    let out = run_ok(
        au(store.path())
            .arg("restore")
            .arg(&id)
            .arg("--project")
            .arg(&proj),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Pre-restore snapshot"),
        "restore stdout should mention pre-restore snapshot, got: {}",
        stdout
    );

    assert!(
        !proj.join("junk.txt").exists(),
        "junk.txt should be removed"
    );
    assert_same_tree(&proj, &orig);

    let head = fs::read_to_string(proj.join(".git/HEAD")).unwrap();
    assert!(
        head.contains("ref: changed"),
        ".git must be untouched, got: {}",
        head
    );

    let list = run_ok(au(store.path()).arg("list").arg("--project").arg(&proj));
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("pre-restore"),
        "list should show a pre-restore entry, got: {}",
        list_out
    );
}

// ---------------------------------------------------------------------------
// (2) selective_restore
// ---------------------------------------------------------------------------

#[test]
fn selective_restore() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    run_ok(
        au(store.path())
            .arg("snapshot")
            .arg("-m")
            .arg("x")
            .arg("--project")
            .arg(&proj),
    );
    let id = latest_snapshot_id(store.path());

    fs::remove_file(proj.join(".env")).unwrap();
    fs::write(proj.join("src/main.rs"), "changed\n").unwrap();

    run_ok(
        au(store.path())
            .arg("restore")
            .arg(&id)
            .arg(".env")
            .arg("--project")
            .arg(&proj),
    );

    assert_eq!(fs::read_to_string(proj.join(".env")).unwrap(), "SECRET=1\n");
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "changed\n"
    );

    // Rejections
    let bad1 = au(store.path())
        .arg("restore")
        .arg(&id)
        .arg("../outside")
        .arg("--project")
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!bad1.status.success(), "restore ../outside must fail");

    let bad2 = au(store.path())
        .arg("restore")
        .arg(&id)
        .arg(".git")
        .arg("--project")
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!bad2.status.success(), "restore .git must fail");

    let bad3 = au(store.path())
        .arg("restore")
        .arg(&id)
        .arg(".git/HEAD")
        .arg("--project")
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!bad3.status.success(), "restore .git/HEAD must fail");

    // Project unchanged by failures
    assert_eq!(fs::read_to_string(proj.join(".env")).unwrap(), "SECRET=1\n");
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "changed\n"
    );
    assert_eq!(
        fs::read_to_string(proj.join(".git/HEAD")).unwrap(),
        "ref: refs/heads/main\n"
    );
}

// ---------------------------------------------------------------------------
// (3) hook_is_failsafe
// ---------------------------------------------------------------------------

fn run_hook_raw(store: &Path, args: &[&str], stdin_data: &str) -> std::process::Output {
    let mut child = au(store)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parry hook");
    {
        let stdin = child.stdin.as_mut().unwrap();
        stdin.write_all(stdin_data.as_bytes()).unwrap();
    }
    child.wait_with_output().expect("wait")
}

#[test]
fn hook_is_failsafe() {
    let store = TempDir::new().unwrap();

    let cases: Vec<(Vec<&str>, &str)> = vec![
        (vec!["hook", "--agent", "claude-code"], ""),
        (vec!["hook", "--agent", "claude-code"], "{bad json"),
        (
            vec!["hook", "--agent", "claude-code"],
            r#"{"tool_name":"Bash"}"#,
        ),
        (
            vec!["hook", "--agent", "claude-code"],
            r#"{"cwd":"/definitely/not/exist"}"#,
        ),
        (vec!["hook", "--agent", "nope"], "{}"),
        (vec!["hook"], "{}"),
        (vec!["hook", "--bogus"], "{}"),
    ];

    for (args, stdin_data) in cases {
        let out = run_hook_raw(store.path(), &args, stdin_data);
        assert_eq!(
            out.status.code(),
            Some(0),
            "args={:?} stdin={:?} must exit 0; stderr={}",
            args,
            stdin_data,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "args={:?} stdin={:?} stdout must be empty, got: {}",
            args,
            stdin_data,
            String::from_utf8_lossy(&out.stdout)
        );
    }

    let log = store.path().join("logs/parry.log");
    assert!(log.exists(), "logs/parry.log must exist");
    let meta = fs::metadata(&log).unwrap();
    assert!(meta.len() > 0, "logs/parry.log must be non-empty");
}

// ---------------------------------------------------------------------------
// (4) hook_from_subdir_uses_git_root
// ---------------------------------------------------------------------------

#[test]
fn hook_from_subdir_uses_git_root() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    let sub = proj.join("src/nested");

    hook(store.path(), &sub, "echo from-subdir");

    assert_eq!(journal_line_count(store.path()), 1);

    let list = run_ok(au(store.path()).arg("list").arg("--project").arg(&proj));
    let list_out = String::from_utf8_lossy(&list.stdout);
    assert!(
        list_out.contains("echo from-subdir"),
        "list should contain command text, got: {}",
        list_out
    );
}

// ---------------------------------------------------------------------------
// (5) install_uninstall
// ---------------------------------------------------------------------------

#[test]
fn install_uninstall() {
    let td = TempDir::new().unwrap();
    let settings = td.path().join("settings.json");
    let original = json!({
        "model": "x",
        "permissions": { "allow": ["Bash(ls)"] },
        "hooks": {
            "PreToolUse": [
                { "matcher": "Write", "hooks": [ { "type": "command", "command": "/bin/foreign-write" } ] },
                { "matcher": "Bash",  "hooks": [ { "type": "command", "command": "/bin/foreign-bash" } ] }
            ],
            "PostToolUse": [
                { "matcher": "*", "hooks": [ { "type": "command", "command": "/bin/post" } ] }
            ]
        }
    });
    let original_bytes = serde_json::to_vec_pretty(&original).unwrap();
    fs::write(&settings, &original_bytes).unwrap();

    run_ok(
        au(td.path())
            .arg("install")
            .arg("claude-code")
            .arg("--settings")
            .arg(&settings)
            .arg("--bin")
            .arg("/opt/test/parry"),
    );

    let bak = td.path().join("settings.json.parry.bak");
    assert!(bak.exists(), "backup must exist");
    assert_eq!(
        fs::read(&bak).unwrap(),
        original_bytes,
        "backup must equal original"
    );

    let text = fs::read_to_string(&settings).unwrap();
    assert!(
        text.contains("/opt/test/parry hook --agent claude-code"),
        "our hook must be present"
    );
    assert!(text.contains("/bin/foreign-write"));
    assert!(text.contains("/bin/foreign-bash"));
    assert!(text.contains("/bin/post"));

    // Second install: no duplicate
    run_ok(
        au(td.path())
            .arg("install")
            .arg("claude-code")
            .arg("--settings")
            .arg(&settings)
            .arg("--bin")
            .arg("/opt/test/parry"),
    );
    let text2 = fs::read_to_string(&settings).unwrap();
    let count = text2.matches("hook --agent claude-code").count();
    assert_eq!(
        count, 4,
        "exactly one hook per event expected, got {}",
        count
    );
    assert_eq!(
        fs::read(&bak).unwrap(),
        original_bytes,
        "backup must be unchanged after second install"
    );

    // Uninstall
    run_ok(
        au(td.path())
            .arg("uninstall")
            .arg("claude-code")
            .arg("--settings")
            .arg(&settings),
    );
    let final_text = fs::read_to_string(&settings).unwrap();
    assert!(
        !final_text.contains("hook --agent claude-code"),
        "our hook must be removed"
    );
    let final_val: serde_json::Value = serde_json::from_str(&final_text).unwrap();
    assert_eq!(
        final_val, original,
        "settings must equal original after uninstall"
    );
}

// ---------------------------------------------------------------------------
// (6) exdev_branch (library level)
// ---------------------------------------------------------------------------

#[test]
fn exdev_branch() {
    use parry::backend::reflink::ReflinkBackend;
    use parry::core::gc::gc;
    use parry::core::model::Event;
    use parry::core::restore::restore_with;
    use parry::core::snapshot::{create_snapshot_with, tree_dir, SnapshotOptions};
    use parry::core::store::Project;

    let store_td = TempDir::new().unwrap();
    let root_td = TempDir::new().unwrap();
    let ext_td = TempDir::new().unwrap();

    let root = root_td.path().canonicalize().unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.txt"), "a\n").unwrap();
    fs::write(root.join("src/b.txt"), "b\n").unwrap();

    let project = Project::open_in(store_td.path(), &root).expect("open project");

    let ev = Event {
        cwd: root.clone(),
        agent: "test".to_string(),
        session_id: None,
        action: "test".to_string(),
        command: None,
        name: None,
    };
    let opts = SnapshotOptions {
        force_exdev: true,
        external_base: Some(ext_td.path().to_path_buf()),
        ..Default::default()
    };
    let meta = create_snapshot_with(&project, &ev, &ReflinkBackend, &opts).expect("snapshot");

    // meta.json and journal.jsonl live under store_tmp
    let snap_dir = project.snapshots_dir().join(&meta.id);
    assert!(snap_dir.join("meta.json").exists(), "meta.json under store");
    assert!(
        project.dir().join("journal.jsonl").exists(),
        "journal.jsonl under store"
    );

    // external_tree_dir points into ext_tmp and exists
    let ext = meta
        .external_tree_dir
        .as_ref()
        .expect("external_tree_dir set");
    assert!(
        Path::new(ext).starts_with(ext_td.path())
            || Path::new(ext).starts_with(ext_td.path().canonicalize().unwrap()),
        "external_tree_dir should be under ext_tmp, got {}",
        ext
    );
    assert!(Path::new(ext).exists(), "external tree dir must exist");

    // local snap dir has no 'tree'
    assert!(
        !snap_dir.join("tree").exists(),
        "local snap dir must not contain 'tree' when EXDEV"
    );

    // Delete a file, restore brings it back
    fs::remove_file(root.join("src/a.txt")).unwrap();
    restore_with(&project, &meta.id, &[], &ReflinkBackend, false).expect("restore");
    assert_eq!(fs::read_to_string(root.join("src/a.txt")).unwrap(), "a\n");

    // Create 5 more normal snapshots
    for _ in 0..5 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        create_snapshot_with(&project, &ev, &ReflinkBackend, &SnapshotOptions::default())
            .expect("snapshot");
    }

    let journal_before = journal_line_count(store_td.path());

    // gc with keep=1: min-5 rule keeps 5 newest, so the external (oldest) is removed
    let report = gc(&project, 1, 24).expect("gc");
    assert!(
        report.removed >= 1,
        "gc should remove at least the external snapshot"
    );

    assert!(
        !Path::new(ext).exists(),
        "external snapshot dir should be removed by gc"
    );

    let journal_after = journal_line_count(store_td.path());
    assert_eq!(
        journal_before, journal_after,
        "journal is append-only; gc must not rewrite it"
    );

    // Silence unused import warning for tree_dir if not used elsewhere
    let _ = tree_dir;
}

// ---------------------------------------------------------------------------
// (7) gc_cli
// ---------------------------------------------------------------------------

#[test]
fn gc_cli() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    for i in 0..7 {
        std::thread::sleep(std::time::Duration::from_millis(2));
        run_ok(
            au(store.path())
                .arg("snapshot")
                .arg("-m")
                .arg(format!("s{}", i))
                .arg("--project")
                .arg(&proj),
        );
    }

    let out = run_ok(
        au(store.path())
            .arg("gc")
            .arg("--keep")
            .arg("1")
            .arg("--project")
            .arg(&proj),
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Removed 2"),
        "gc output should contain 'Removed 2', got: {}",
        stdout
    );

    let list = run_ok(au(store.path()).arg("list").arg("--project").arg(&proj));
    let list_out = String::from_utf8_lossy(&list.stdout);
    let lines = list_out
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with("ID"))
        .count();
    assert_eq!(lines, 5, "list should show 5 snapshots, got: {}", list_out);
}

// ---------------------------------------------------------------------------
// (8) doctor_and_diff
// ---------------------------------------------------------------------------

#[test]
fn doctor_and_diff() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    let doc = run_ok(au(store.path()).arg("doctor").arg("--project").arg(&proj));
    let doc_out = String::from_utf8_lossy(&doc.stdout);
    assert!(
        doc_out.contains(&store.path().to_string_lossy().to_string()),
        "doctor should print store path, got: {}",
        doc_out
    );

    run_ok(
        au(store.path())
            .arg("snapshot")
            .arg("-m")
            .arg("d")
            .arg("--project")
            .arg(&proj),
    );
    let id = latest_snapshot_id(store.path());

    fs::remove_file(proj.join("README.md")).unwrap();

    let diff = run_ok(
        au(store.path())
            .arg("diff")
            .arg(&id)
            .arg("--project")
            .arg(&proj),
    );
    let diff_out = String::from_utf8_lossy(&diff.stdout);
    assert!(
        diff_out
            .lines()
            .any(|l| l.starts_with("D ") && l.contains("README.md")),
        "diff should print 'D README.md', got: {}",
        diff_out
    );
    assert!(
        diff_out.to_lowercase().contains("summary") || diff_out.contains("1 "),
        "diff should print a summary, got: {}",
        diff_out
    );
}

// ---------------------------------------------------------------------------
// (9) hook refuses overly broad roots
// ---------------------------------------------------------------------------

#[test]
fn hook_refuses_broad_roots() {
    let store = TempDir::new().unwrap();
    hook(store.path(), Path::new("/tmp"), "rm -rf x");
    let log = fs::read_to_string(store.path().join("logs/parry.log")).expect("parry.log");
    assert!(
        log.contains("too broad"),
        "log should explain the refusal, got: {log}"
    );
    assert!(
        !store.path().join("projects").exists()
            || fs::read_dir(store.path().join("projects"))
                .unwrap()
                .next()
                .is_none(),
        "no project must be created for a refused root"
    );
}

// ---------------------------------------------------------------------------
// v0.2: parry undo, ID prefixes, hook skips own commands
// ---------------------------------------------------------------------------

fn undo(store: &Path, proj: &Path, args: &[&str]) -> std::process::Output {
    au(store)
        .arg("undo")
        .args(args)
        .arg("--project")
        .arg(proj)
        .output()
        .expect("spawn undo")
}

#[test]
fn undo_without_id_restores_last_snapshot() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    let orig = TempDir::new().unwrap();
    let orig_p = orig.path().join("orig");
    copy_dir(&proj, &orig_p);

    hook(store.path(), &proj, "rm -rf src .env");
    fs::remove_dir_all(proj.join("src")).unwrap();
    fs::remove_file(proj.join(".env")).unwrap();
    fs::write(proj.join("junk.txt"), "x").unwrap();

    let out = undo(store.path(), &proj, &[]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_same_tree(&orig_p, &proj);

    // Undo skips the pre-restore snapshot: a second undo goes to the same hook snapshot.
    fs::write(proj.join("junk2.txt"), "y").unwrap();
    assert!(undo(store.path(), &proj, &["~1"]).status.success());
    assert_same_tree(&orig_p, &proj);
}

#[test]
fn undo_tilde_n_goes_back_n_snapshots() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    fs::write(proj.join("state.txt"), "A").unwrap();
    hook(store.path(), &proj, "step1");
    fs::write(proj.join("state.txt"), "B").unwrap();
    hook(store.path(), &proj, "step2");
    fs::write(proj.join("state.txt"), "C").unwrap();

    assert!(undo(store.path(), &proj, &["~2"]).status.success());
    assert_eq!(fs::read_to_string(proj.join("state.txt")).unwrap(), "A");
    // Only 2 hook snapshots + pre-restore: ~3 must not exist.
    let out = undo(store.path(), &proj, &["~3"]);
    assert!(!out.status.success());
}

#[test]
fn undo_by_path_restores_only_those_paths() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    hook(store.path(), &proj, "rm .env");
    fs::remove_file(proj.join(".env")).unwrap();
    fs::write(proj.join("src/main.rs"), "changed after snapshot\n").unwrap();

    let out = undo(store.path(), &proj, &[".env"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(fs::read_to_string(proj.join(".env")).unwrap(), "SECRET=1\n");
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "changed after snapshot\n"
    );
}

#[test]
fn id_prefix_unique_ambiguous_and_too_short() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    hook(store.path(), &proj, "one");
    hook(store.path(), &proj, "two");
    let id = latest_snapshot_id(store.path());

    let diff = |arg: &str| {
        au(store.path())
            .arg("diff")
            .arg(arg)
            .arg("--project")
            .arg(&proj)
            .output()
            .unwrap()
    };
    // Unique prefix (full id minus last char) works.
    assert!(diff(&id[..id.len() - 1]).status.success());
    // Common 8-digit epoch prefix is ambiguous and lists candidates.
    let amb = diff(&id[..8]);
    assert!(!amb.status.success());
    let err = String::from_utf8_lossy(&amb.stderr);
    assert!(err.contains("ambiguous") && err.contains(&id), "{err}");
    // Shorter than 4 characters is rejected.
    let short = diff(&id[..3]);
    assert!(!short.status.success());
    assert!(String::from_utf8_lossy(&short.stderr).contains("too short"));
}

#[test]
fn hook_skips_parry_commands_but_not_chained_ones() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    hook(store.path(), &proj, "parry undo");
    hook(store.path(), &proj, "/usr/local/bin/parry restore latest");
    hook(store.path(), &proj, "\"/opt/My Tools/parry\" undo ~2");
    assert!(
        project_dirs(store.path()).is_empty(),
        "parry commands must not snapshot"
    );

    hook(store.path(), &proj, "ls && parry undo && rm -rf src");
    assert_eq!(journal_line_count(store.path()), 1);
}

// ---------------------------------------------------------------------------
// v0.2: PostToolUse warning
// ---------------------------------------------------------------------------

fn pre_with_id(store: &Path, cwd: &Path, command: &str, tool_use_id: &str) {
    let payload = json!({
        "cwd": cwd.to_string_lossy(), "session_id": "t", "tool_name": "Bash",
        "tool_use_id": tool_use_id, "tool_input": { "command": command }
    });
    let out = pipe(
        au(store).args(["hook", "--agent", "claude-code"]),
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

fn pipe(cmd: &mut Command, input: &str) -> std::process::Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    child.wait_with_output().unwrap()
}

fn post(store: &Path, cwd: &Path, tool_use_id: &str, budget_ms: Option<&str>) -> String {
    let payload = json!({
        "cwd": cwd.to_string_lossy(), "session_id": "t", "tool_name": "Bash",
        "tool_use_id": tool_use_id, "tool_input": { "command": "x" },
        "tool_response": { "stdout": "", "stderr": "", "interrupted": false, "isImage": false }
    });
    let mut cmd = au(store);
    cmd.args(["hook", "--agent", "claude-code", "--event", "post"]);
    if let Some(b) = budget_ms {
        cmd.env("PARRY_ALERT_BUDGET_MS", b);
    }
    let out = pipe(&mut cmd, &payload.to_string());
    assert_eq!(out.status.code(), Some(0), "post hook must exit 0");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn post_hook_alerts_on_env_deletion() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    pre_with_id(store.path(), &proj, "rm .env", "toolu_01");
    fs::remove_file(proj.join(".env")).unwrap();

    let out = post(store.path(), &proj, "toolu_01", None);
    let v: serde_json::Value = serde_json::from_str(out.trim()).expect("stdout is JSON");
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(
        msg.starts_with("⚠️ Parry:") && msg.contains(".env") && msg.contains("parry undo"),
        "{msg}"
    );
}

#[test]
fn post_hook_silent_when_harmless_over_budget_or_unknown_id() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    // Harmless: only a new file appears.
    pre_with_id(store.path(), &proj, "touch new", "toolu_a");
    fs::write(proj.join("new.txt"), "x").unwrap();
    assert_eq!(post(store.path(), &proj, "toolu_a", None), "");

    // Destructive, but the time budget is 0 ms -> silent.
    pre_with_id(store.path(), &proj, "rm .env", "toolu_b");
    fs::remove_file(proj.join(".env")).unwrap();
    assert_eq!(post(store.path(), &proj, "toolu_b", Some("0")), "");

    // No snapshot linked to this tool_use_id -> silent.
    assert_eq!(post(store.path(), &proj, "toolu_unknown", None), "");
    // Garbage payload -> silent, exit 0.
    let out = pipe(
        au(store.path()).args(["hook", "--agent", "claude-code", "--event", "post"]),
        "{bad",
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stdout.is_empty());
}

#[test]
fn install_adds_post_hook_idempotently_and_uninstall_removes_both() {
    let td = TempDir::new().unwrap();
    let settings = td.path().join("settings.json");
    fs::write(
        &settings,
        r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/opt/old/au hook --agent claude-code"},{"type":"command","command":"/bin/foreign"}]}],
            "PostToolUse":[{"matcher":"*","hooks":[{"type":"command","command":"/bin/foreign-post"}]}]}}"#,
    )
    .unwrap();
    for _ in 0..2 {
        run_ok(
            au(td.path())
                .args(["install", "claude-code", "--settings"])
                .arg(&settings)
                .args(["--bin", "/opt/parry"]),
        );
    }
    let text = fs::read_to_string(&settings).unwrap();
    assert_eq!(text.matches("hook --agent claude-code").count(), 4);
    assert!(text.contains("/opt/parry hook --agent claude-code --event post"));
    assert!(text.contains("/opt/parry hook --agent claude-code --event prompt"));
    assert!(text.contains("PostToolUseFailure"));
    assert!(!text.contains("/opt/old/au"));
    assert!(text.contains("/bin/foreign\"") && text.contains("/bin/foreign-post"));

    run_ok(
        au(td.path())
            .args(["uninstall", "claude-code", "--settings"])
            .arg(&settings),
    );
    let text = fs::read_to_string(&settings).unwrap();
    assert!(!text.contains("hook --agent"));
    assert!(text.contains("/bin/foreign\"") && text.contains("/bin/foreign-post"));
}

#[test]
fn post_hook_alerts_for_post_tool_use_failure_payload() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    pre_with_id(store.path(), &proj, "rm .env; false", "toolu_fail");
    fs::remove_file(proj.join(".env")).unwrap();

    // PostToolUseFailure payload: `error` instead of `tool_response`.
    let payload = json!({
        "cwd": proj.to_string_lossy(), "session_id": "t", "tool_name": "Bash",
        "hook_event_name": "PostToolUseFailure", "tool_use_id": "toolu_fail",
        "tool_input": { "command": "rm .env; false" },
        "error": "Exit code 1", "is_interrupt": false
    });
    let out = pipe(
        au(store.path()).args(["hook", "--agent", "claude-code", "--event", "post"]),
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("stdout is JSON");
    assert!(v["systemMessage"].as_str().unwrap().contains(".env"));
}

// ---------------------------------------------------------------------------
// v0.3: checkpoints and switch
// ---------------------------------------------------------------------------

fn parry_ok(store: &Path, proj: &Path, args: &[&str]) -> String {
    let out = run_ok(au(store).args(args).arg("--project").arg(proj));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn parry_err(store: &Path, proj: &Path, args: &[&str]) -> String {
    let out = au(store)
        .args(args)
        .arg("--project")
        .arg(proj)
        .output()
        .expect("spawn");
    assert!(
        !out.status.success(),
        "expected failure for {:?}, got success; stdout={}",
        args,
        String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// True if `checkpoint list` output has a row whose NAME column is `name`.
fn has_checkpoint(list: &str, name: &str) -> bool {
    list.lines()
        .skip(1)
        .any(|l| l.split_whitespace().next() == Some(name))
}

#[test]
fn checkpoint_switch_roundtrip() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    parry_ok(store.path(), &root, &["checkpoint", "a", "-m", "first"]);
    let exp_td = TempDir::new().unwrap();
    let expected_a = exp_td.path().join("a");
    copy_dir(&root, &expected_a);

    fs::write(root.join("src/main.rs"), "fn main() { changed }\n").unwrap();
    fs::remove_file(root.join("README.md")).unwrap();
    fs::write(root.join(".env"), "SECRET=2\n").unwrap();
    fs::write(root.join("extra.txt"), "extra\n").unwrap();

    parry_ok(store.path(), &root, &["checkpoint", "b"]);
    let expected_b = exp_td.path().join("b");
    copy_dir(&root, &expected_b);

    // Disk equals b, so switching to a must not auto-save.
    let out = parry_ok(store.path(), &root, &["switch", "a"]);
    assert!(
        !out.contains("saved it as checkpoint"),
        "switch to a should not auto-save, got: {out}"
    );
    assert_same_tree(&root, &expected_a);

    parry_ok(store.path(), &root, &["switch", "b"]);
    assert_same_tree(&root, &expected_b);

    // Dirty state: switch to a must auto-save first.
    fs::write(root.join("junk.txt"), "junk\n").unwrap();
    let out = parry_ok(store.path(), &root, &["switch", "a"]);
    assert!(
        out.contains("saved it as checkpoint auto-"),
        "switch from dirty state should auto-save, got: {out}"
    );
    assert_same_tree(&root, &expected_a);

    let list = parry_ok(store.path(), &root, &["checkpoint", "list"]);
    assert!(has_checkpoint(&list, "a"), "list should contain a: {list}");
    assert!(has_checkpoint(&list, "b"), "list should contain b: {list}");
    assert!(
        list.lines().skip(1).any(|l| l.starts_with("auto-")),
        "list should contain auto- checkpoint: {list}"
    );
    assert!(list.contains("first"), "list should contain note: {list}");

    let diff = parry_ok(store.path(), &root, &["diff", "a"]);
    assert!(
        diff.contains("No changes."),
        "diff a should show no changes, got: {diff}"
    );
}

#[test]
fn checkpoint_name_errors() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    let err = parry_err(store.path(), &root, &["checkpoint", "Bad Name"]);
    assert!(
        err.contains("invalid checkpoint name"),
        "expected invalid name error, got: {err}"
    );

    parry_ok(store.path(), &root, &["checkpoint", "a"]);
    let err = parry_err(store.path(), &root, &["checkpoint", "a"]);
    assert!(
        err.contains("already exists"),
        "expected already-exists error, got: {err}"
    );

    parry_ok(store.path(), &root, &["checkpoint", "a", "--force"]);

    let err = parry_err(store.path(), &root, &["switch", "nope"]);
    assert!(
        err.contains("no checkpoint named"),
        "expected no-checkpoint error, got: {err}"
    );

    parry_ok(store.path(), &root, &["checkpoint", "rm", "a"]);
    let list = parry_ok(store.path(), &root, &["checkpoint", "list"]);
    assert!(
        list.contains("No checkpoints."),
        "list should be empty, got: {list}"
    );
}

#[test]
fn gc_keeps_checkpoints_after_300_snapshots() {
    use parry::core::model::Event;
    use parry::core::snapshot::create_snapshot;
    use parry::core::store::Project;

    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    parry_ok(store.path(), &root, &["checkpoint", "a"]);
    parry_ok(store.path(), &root, &["checkpoint", "b"]);

    let project = Project::open_in(store.path(), &root).expect("open project");
    let ev = Event {
        cwd: root.clone(),
        agent: "test".to_string(),
        session_id: None,
        action: "bash".to_string(),
        command: None,
        name: None,
    };
    for _ in 0..300 {
        create_snapshot(&project, &ev).expect("snapshot");
    }

    run_ok(
        au(store.path())
            .arg("gc")
            .arg("--keep")
            .arg("200")
            .arg("--max-age")
            .arg("24")
            .arg("--project")
            .arg(&root),
    );

    let list = parry_ok(store.path(), &root, &["checkpoint", "list"]);
    assert!(
        has_checkpoint(&list, "a"),
        "checkpoint a must survive gc: {list}"
    );
    assert!(
        has_checkpoint(&list, "b"),
        "checkpoint b must survive gc: {list}"
    );
    let unnamed = parry::core::gc::list_existing(&project)
        .into_iter()
        .filter(|m| m.name.is_none())
        .count();
    assert_eq!(unnamed, 200, "gc must trim ordinary snapshots to --keep");

    parry_ok(store.path(), &root, &["switch", "a"]);
}

// ---------------------------------------------------------------------------
// v0.3: negative memory (tombstones + UserPromptSubmit hook)
// ---------------------------------------------------------------------------

fn prompt_hook(store: &Path, cwd: &Path) -> std::process::Output {
    let payload = json!({"session_id":"t","cwd": cwd.to_string_lossy(),"hook_event_name":"UserPromptSubmit","prompt":"hi"});
    let out = run_hook_raw(
        store,
        &["hook", "--agent", "claude-code", "--event", "prompt"],
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    out
}

fn tombstones_out(store: &Path, proj: &Path, extra: &[&str]) -> String {
    let out = run_ok(
        au(store)
            .arg("tombstones")
            .args(extra)
            .arg("--project")
            .arg(proj),
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Agent runs a destructive command (pre hook snapshot), then the user undoes it.
fn break_and_undo(store: &Path, root: &Path, command: &str, undo_args: &[&str]) {
    hook(store, root, command);
    fs::remove_dir_all(root.join("src")).unwrap();
    let _ = fs::remove_file(root.join(".env"));
    let out = undo(store, root, undo_args);
    assert!(
        out.status.success(),
        "undo failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn undo_records_tombstone_and_prompt_hook_tells_once() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    break_and_undo(
        store.path(),
        &root,
        "rm -rf src .env",
        &["-r", "wrong folder"],
    );

    let listed = tombstones_out(store.path(), &root, &[]);
    assert!(
        listed.contains("rm -rf src .env"),
        "tombstones should list the command, got: {listed}"
    );
    assert!(
        listed.contains("wrong folder"),
        "tombstones should list the reason, got: {listed}"
    );

    let first = prompt_hook(store.path(), &root);
    let v: serde_json::Value =
        serde_json::from_slice(&first.stdout).expect("prompt hook stdout is JSON");
    assert_eq!(
        v["hookSpecificOutput"]["hookEventName"].as_str(),
        Some("UserPromptSubmit")
    );
    let ctx = v["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .expect("additionalContext is a string");
    assert!(ctx.contains("rm -rf src .env"), "ctx: {ctx}");
    assert!(ctx.contains("deleted"), "ctx: {ctx}");
    assert!(ctx.contains("wrong folder"), "ctx: {ctx}");
    assert!(
        ctx.contains("Do not repeat them without asking."),
        "ctx: {ctx}"
    );
    assert!(
        ctx.chars().count() <= 600,
        "ctx must be <= 600 chars, got {}: {ctx}",
        ctx.chars().count()
    );

    let second = prompt_hook(store.path(), &root);
    assert!(
        second.stdout.is_empty(),
        "second prompt hook must be silent, got: {}",
        String::from_utf8_lossy(&second.stdout)
    );
}

#[test]
fn prompt_hook_silent_without_records_and_for_old_ones() {
    // (a) No tombstones.jsonl at all: silent and no project created.
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    let out = prompt_hook(store.path(), &root);
    assert!(
        out.stdout.is_empty(),
        "prompt hook must be silent without records, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert!(
        project_dirs(store.path()).is_empty(),
        "prompt hook must not create a project"
    );

    // (b) A fresh record is told once; an old record is ignored.
    break_and_undo(store.path(), &root, "rm -rf src", &[]);
    let first = prompt_hook(store.path(), &root);
    assert!(
        !first.stdout.is_empty(),
        "prompt hook should tell about the fresh rollback"
    );

    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let records = dirs[0].join("tombstones.jsonl");
    let mut f = fs::OpenOptions::new()
        .append(true)
        .open(&records)
        .expect("open tombstones.jsonl for append");
    f.write_all(
        b"{\"v\":1,\"ts\":\"2020-01-01T00:00:00.000Z\",\"undone_to\":\"x\",\"commands\":[\"old cmd\"],\"changed\":{\"deleted\":1,\"modified\":0,\"added\":0}}\n",
    )
    .expect("append old tombstone");
    drop(f);

    let second = prompt_hook(store.path(), &root);
    assert!(
        second.stdout.is_empty(),
        "old records must not be told, got: {}",
        String::from_utf8_lossy(&second.stdout)
    );
}

#[test]
fn prompt_hook_exit_0_on_garbage() {
    let store = TempDir::new().unwrap();
    for stdin in ["not json", "{}", ""] {
        let out = run_hook_raw(
            store.path(),
            &["hook", "--agent", "claude-code", "--event", "prompt"],
            stdin,
        );
        assert_eq!(
            out.status.code(),
            Some(0),
            "stdin={:?} must exit 0; stderr={}",
            stdin,
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            out.stdout.is_empty(),
            "stdin={:?} stdout must be empty, got: {}",
            stdin,
            String::from_utf8_lossy(&out.stdout)
        );
    }
}

#[test]
fn tombstone_masks_secrets_and_clear() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let root = proj_td.path().canonicalize().unwrap();

    break_and_undo(
        store.path(),
        &root,
        "export API_KEY=sk-live-123 && rm -rf src",
        &[],
    );

    let listed = tombstones_out(store.path(), &root, &[]);
    assert!(
        !listed.contains("sk-live-123"),
        "tombstones output must not leak the secret, got: {listed}"
    );
    assert!(
        listed.contains("API_KEY=***"),
        "tombstones output must mask the secret, got: {listed}"
    );

    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let records = fs::read_to_string(dirs[0].join("tombstones.jsonl")).expect("read tombstones");
    assert!(
        !records.contains("sk-live-123"),
        "tombstones.jsonl must not contain the secret, got: {records}"
    );

    let cleared = tombstones_out(store.path(), &root, &["clear"]);
    assert!(
        cleared.contains("Removed 1"),
        "clear should report one removed record, got: {cleared}"
    );

    let after = tombstones_out(store.path(), &root, &[]);
    assert!(
        after.contains("No rollbacks recorded."),
        "tombstones should be empty after clear, got: {after}"
    );
}

// ---------------------------------------------------------------------------
// v0.3: parry brief
// ---------------------------------------------------------------------------

#[test]
fn brief_text_and_json() {
    let store = TempDir::new().unwrap();
    let td = make_project();
    let root = td.path().canonicalize().unwrap();
    hook(
        store.path(),
        &root,
        "export API_KEY=sk-live-9 && rm -rf src",
    );
    fs::remove_dir_all(root.join("src")).unwrap();

    let brief = |extra: &[&str]| {
        au(store.path())
            .arg("brief")
            .args(extra)
            .arg("--project")
            .arg(&root)
            .output()
            .unwrap()
    };

    let out = brief(&[]);
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(text.contains("Parry brief: project"), "{text}");
    assert!(text.contains("export API_KEY=*** && rm -rf src"), "{text}");
    assert!(text.contains("D src/main.rs"), "{text}");
    assert!(!text.contains("sk-live-9"), "{text}");
    assert!(text.trim_end().chars().count() <= 1500);

    let out = brief(&["--json"]);
    assert!(out.status.success());
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(v["deleted_total"].as_u64().unwrap() >= 1, "{v}");
    assert!(v["commands"][0].as_str().unwrap().contains("API_KEY=***"));
    assert!(!String::from_utf8_lossy(&out.stdout).contains("sk-live-9"));

    let out = brief(&["--since", "~1"]);
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("D src/main.rs"));

    assert!(!brief(&["--since", "abc"]).status.success());
}

// ---------------------------------------------------------------------------
// v0.4: other agents and parry wrap
// ---------------------------------------------------------------------------

#[test]
fn cursor_hook_snapshots_and_always_allows() {
    let store = TempDir::new().unwrap();
    let td = make_project();
    let root = td.path().canonicalize().unwrap();

    let payload = json!({
        "conversation_id": "c1",
        "generation_id": "g1",
        "hook_event_name": "beforeShellExecution",
        "command": "rm -rf src",
        "cwd": root.to_string_lossy(),
        "workspace_roots": [root.to_string_lossy()]
    });
    let out = run_hook_raw(
        store.path(),
        &["hook", "--agent", "cursor"],
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "{\"permission\":\"allow\"}"
    );
    assert_eq!(journal_line_count(store.path()), 1);
    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let journal = fs::read_to_string(dirs[0].join("journal.jsonl")).expect("read journal");
    assert!(journal.contains("\"agent\":\"cursor\""), "{journal}");
    assert!(journal.contains("rm -rf src"), "{journal}");

    // Garbage stdin: still exit 0 and still allow.
    let out = run_hook_raw(store.path(), &["hook", "--agent", "cursor"], "not json");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "{\"permission\":\"allow\"}"
    );
}

#[test]
fn gemini_hook_snapshots_and_prints_empty_json() {
    let store = TempDir::new().unwrap();
    let td = make_project();
    let root = td.path().canonicalize().unwrap();

    let payload = json!({
        "session_id": "s",
        "cwd": root.to_string_lossy(),
        "hook_event_name": "BeforeTool",
        "timestamp": "2026-12-09T00:00:00Z",
        "tool_name": "run_shell_command",
        "tool_input": { "command": "rm -rf src" }
    });
    let out = run_hook_raw(
        store.path(),
        &["hook", "--agent", "gemini"],
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
    assert_eq!(journal_line_count(store.path()), 1);
    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let journal = fs::read_to_string(dirs[0].join("journal.jsonl")).expect("read journal");
    assert!(journal.contains("\"agent\":\"gemini\""), "{journal}");

    let out = run_hook_raw(store.path(), &["hook", "--agent", "gemini"], "not json");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "{}");
}

#[test]
fn codex_hook_snapshots_silently() {
    let store = TempDir::new().unwrap();
    let td = make_project();
    let root = td.path().canonicalize().unwrap();

    let payload = json!({
        "session_id": "s",
        "cwd": root.to_string_lossy(),
        "hook_event_name": "PreToolUse",
        "tool_name": "Bash",
        "tool_use_id": "t1",
        "tool_input": { "command": "rm -rf src" }
    });
    let out = run_hook_raw(
        store.path(),
        &["hook", "--agent", "codex"],
        &payload.to_string(),
    );
    assert_eq!(out.status.code(), Some(0));
    assert!(
        out.stdout.is_empty(),
        "codex hook stdout must be empty, got: {}",
        String::from_utf8_lossy(&out.stdout)
    );
    assert_eq!(journal_line_count(store.path()), 1);
    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let journal = fs::read_to_string(dirs[0].join("journal.jsonl")).expect("read journal");
    assert!(journal.contains("\"agent\":\"codex\""), "{journal}");
}

#[test]
fn install_other_agents_idempotent() {
    for (target, file) in [
        ("cursor", "hooks.json"),
        ("gemini", "settings.json"),
        ("codex", "hooks.json"),
    ] {
        let td = TempDir::new().unwrap();
        let settings = td.path().join(file);

        for _ in 0..2 {
            run_ok(
                au(td.path())
                    .args(["install", target, "--settings"])
                    .arg(&settings)
                    .args(["--bin", "/opt/parry"]),
            );
        }
        let text = fs::read_to_string(&settings).expect("read settings");
        let needle = format!("/opt/parry hook --agent {}", target);
        assert_eq!(
            text.matches(&needle).count(),
            1,
            "exactly one hook for {} expected, got: {}",
            target,
            text
        );

        run_ok(
            au(td.path())
                .args(["uninstall", target, "--settings"])
                .arg(&settings),
        );
        let text = fs::read_to_string(&settings).expect("read settings");
        assert!(
            !text.contains("hook --agent"),
            "hook must be removed for {}, got: {}",
            target,
            text
        );
    }

    // aider is not supported: install must fail and point at `parry wrap`.
    let store = TempDir::new().unwrap();
    let out = au(store.path())
        .args(["install", "aider"])
        .output()
        .expect("spawn install aider");
    assert!(!out.status.success(), "install aider must fail");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("parry wrap"), "stderr: {err}");
}

#[test]
fn wrap_runs_command_keeps_exit_code_and_warns() {
    let store = TempDir::new().unwrap();
    let td = make_project();
    let root = td.path().canonicalize().unwrap();

    // (a) Exit code is preserved and the command is journaled as wrap:<cmd>.
    let out = au(store.path())
        .args(["wrap", "--project"])
        .arg(&root)
        .args(["--", "sh", "-c", "exit 7"])
        .output()
        .expect("spawn wrap");
    assert_eq!(out.status.code(), Some(7), "wrap must keep exit code");
    let dirs = project_dirs(store.path());
    assert_eq!(dirs.len(), 1);
    let journal = fs::read_to_string(dirs[0].join("journal.jsonl")).expect("read journal");
    assert!(journal.contains("\"agent\":\"wrap:sh\""), "{journal}");

    // (b) stdin/stdout are passed through.
    let mut child = au(store.path())
        .args(["wrap", "--project"])
        .arg(&root)
        .args(["--", "cat"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wrap cat");
    child.stdin.as_mut().unwrap().write_all(b"hello\n").unwrap();
    let out = child.wait_with_output().expect("wait wrap cat");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(String::from_utf8_lossy(&out.stdout), "hello\n");

    // (c) Destructive command warns on stderr, and undo restores the file.
    let out = au(store.path())
        .args(["wrap", "--project"])
        .arg(&root)
        .args(["--", "rm", ".env"])
        .current_dir(&root)
        .output()
        .expect("spawn wrap rm");
    assert_eq!(out.status.code(), Some(0));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("Parry"), "stderr: {err}");
    assert!(err.contains(".env"), "stderr: {err}");

    run_ok(au(store.path()).args(["undo", "--project"]).arg(&root));
    assert!(root.join(".env").exists(), ".env must be restored by undo");
}

// ---------------------------------------------------------------------------
// v0.5: doctor (real clone probe, store permissions, no side effects)
// ---------------------------------------------------------------------------

#[test]
fn doctor_reports_method_and_leaves_no_trace() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    let before: Vec<_> = fs::read_dir(&proj)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();

    let doc = run_ok(au(store.path()).arg("doctor").arg("--project").arg(&proj));
    let out = String::from_utf8_lossy(&doc.stdout);
    assert!(out.contains("Snapshot method: "), "{out}");
    assert!(!out.contains("Snapshot method: unknown"), "{out}");
    #[cfg(unix)]
    assert!(out.contains("Store permissions: 0700 (ok)"), "{out}");
    assert!(out.contains("Hook claude-code: "), "{out}");
    assert!(out.contains("Snapshots: 0"), "{out}");

    let after: Vec<_> = fs::read_dir(&proj)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before.len(), after.len(), "probe file left in project");
    assert!(
        !store.path().join("projects").exists()
            || fs::read_dir(store.path().join("projects")).unwrap().count() == 0,
        "doctor must not create a project in the store"
    );
}

// ---------------------------------------------------------------------------
// v0.5 A2: copy backend over the limit -> no snapshot, one warning, honest undo
// ---------------------------------------------------------------------------

/// Pre hook with the copy backend and a low file limit; returns stdout.
fn hook_limited(store: &Path, cwd: &Path, command: &str, max_files: Option<&str>) -> String {
    let mut cmd = au(store);
    cmd.env("PARRY_BACKEND", "copy");
    if let Some(n) = max_files {
        cmd.env("PARRY_MAX_FILES", n);
    }
    let mut child = cmd
        .args(["hook", "--agent", "claude-code"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn parry hook");
    let payload = json!({
        "cwd": cwd.to_string_lossy(),
        "session_id": "big",
        "tool_name": "Bash",
        "tool_input": { "command": command }
    });
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(payload.to_string().as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "hook must always exit 0");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn too_large_hook_warns_once_and_undo_says_no_snapshot() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    let first = hook_limited(store.path(), &proj, "rm -rf src", Some("2"));
    let v: serde_json::Value = serde_json::from_str(first.trim()).expect("JSON warning");
    let msg = v["systemMessage"].as_str().unwrap();
    assert!(
        msg.contains("too large") && msg.contains("NOT protected"),
        "{msg}"
    );
    let second = hook_limited(store.path(), &proj, "rm .env", Some("2"));
    assert!(
        second.trim().is_empty(),
        "warn only once per session: {second}"
    );

    // No snapshot exists; journal has two NO SNAPSHOT lines.
    let snaps = fs::read_dir(store.path().join("projects"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    assert_eq!(
        fs::read_dir(snaps.join("snapshots.noindex"))
            .unwrap()
            .count(),
        0
    );
    let list = run_ok(au(store.path()).args(["list", "--project"]).arg(&proj));
    let list = String::from_utf8_lossy(&list.stdout);
    assert_eq!(list.matches("NO SNAPSHOT").count(), 2, "{list}");

    let undo = au(store.path())
        .args(["undo", "--project"])
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!undo.status.success());
    let err = String::from_utf8_lossy(&undo.stderr);
    assert!(
        err.contains("NO snapshot before the last 2 command"),
        "{err}"
    );
    assert!(err.contains("no snapshot to go back to"), "{err}");
    assert!(proj.join("src/main.rs").exists(), "nothing restored");
}

#[test]
fn too_large_after_real_snapshot_undo_refuses_by_default() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    // Small enough: a real snapshot via the copy backend.
    assert!(hook_limited(store.path(), &proj, "ls", None)
        .trim()
        .is_empty());
    let id = latest_snapshot_id(store.path());
    // Project "grew": next command is skipped.
    hook_limited(store.path(), &proj, "rm README.md", Some("2"));
    fs::remove_file(proj.join("README.md")).unwrap();

    let undo = au(store.path())
        .args(["undo", "--project"])
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!undo.status.success());
    let err = String::from_utf8_lossy(&undo.stderr);
    assert!(err.contains(&id) && err.contains("parry undo ~1"), "{err}");
    assert!(
        !proj.join("README.md").exists(),
        "default undo must not restore"
    );

    // Explicit ~1 proceeds, with a warning.
    let out = run_ok(
        au(store.path())
            .args(["undo", "~1", "--project"])
            .arg(&proj),
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("warning: Parry took NO snapshot"));
    assert!(proj.join("README.md").exists());
}

// ---------------------------------------------------------------------------
// v0.5 A3: gc --older-than compacts the journal, keeps named checkpoints
// ---------------------------------------------------------------------------

#[test]
fn gc_older_than_compacts_journal_and_keeps_checkpoints() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();

    run_ok(
        au(store.path())
            .args(["checkpoint", "base", "--project"])
            .arg(&proj),
    );
    let pdir = fs::read_dir(store.path().join("projects"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let journal = pdir.join("journal.jsonl");
    // An old line of a snapshot that gc removed long ago, and an old skipped line.
    let mut text = fs::read_to_string(&journal).unwrap();
    text.push_str(r#"{"v":1,"ts":"2020-01-01T00:00:00.000Z","project_id":"x","snapshot_id":"1577836800000-aaaaaa","agent":"claude-code","session_id":null,"action":"bash","command":"rm -rf old"}"#);
    text.push('\n');
    text.push_str(r#"{"v":1,"ts":"2020-01-01T00:00:00.000Z","project_id":"x","snapshot_id":"","agent":"claude-code","session_id":null,"action":"bash","command":"ls","skipped":"too large: x"}"#);
    text.push('\n');
    fs::write(&journal, text).unwrap();

    let out = run_ok(
        au(store.path())
            .args(["gc", "--older-than", "30d", "--project"])
            .arg(&proj),
    );
    let out = String::from_utf8_lossy(&out.stdout);
    assert!(out.contains("journal lines removed 2"), "{out}");
    let left = fs::read_to_string(&journal).unwrap();
    assert_eq!(left.lines().count(), 1, "{left}");
    assert!(left.contains("\"name\":\"base\""), "{left}");
    let cps = run_ok(
        au(store.path())
            .args(["checkpoint", "list", "--project"])
            .arg(&proj),
    );
    assert!(String::from_utf8_lossy(&cps.stdout).contains("base"));

    let bad = au(store.path())
        .args(["gc", "--older-than", "30", "--project"])
        .arg(&proj)
        .output()
        .unwrap();
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("bad --older-than"));
}

// ---------------------------------------------------------------------------
// v0.5 B1: parry try (copy-on-write sandbox, macOS APFS)
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
fn try_id(store: &Path) -> String {
    let out = run_ok(au(store).args(["try", "list"]));
    String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap()
        .to_string()
}

#[cfg(target_os = "macos")]
#[test]
fn try_returns_exit_code_and_apply_moves_only_changes() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    fs::create_dir_all(proj.join("target")).unwrap();
    fs::write(proj.join("target/out"), "bin").unwrap();
    let readme_mtime = fs::metadata(proj.join("README.md"))
        .unwrap()
        .modified()
        .unwrap();

    let out = au(store.path())
        .args(["try", "--project"])
        .arg(&proj)
        .args([
            "--",
            "sh",
            "-c",
            "echo fixed > src/main.rs; echo n > new.txt; echo T > target/out; exit 7",
        ])
        .current_dir(&proj)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(7), "exit code passes through");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("M src/main.rs") && err.contains("A new.txt"),
        "{err}"
    );
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "fn main() {}\n",
        "project untouched before apply"
    );

    let id = try_id(store.path());
    let ap = run_ok(
        au(store.path())
            .args(["try", "apply", &id, "--project"])
            .arg(&proj),
    );
    let ap = String::from_utf8_lossy(&ap.stdout);
    assert!(ap.contains("Written: 2"), "{ap}");
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "fixed\n"
    );
    assert_eq!(fs::read_to_string(proj.join("new.txt")).unwrap(), "n\n");
    assert_eq!(
        fs::read_to_string(proj.join("target/out")).unwrap(),
        "bin",
        "excluded dirs are not applied"
    );
    assert_eq!(
        fs::metadata(proj.join("README.md"))
            .unwrap()
            .modified()
            .unwrap(),
        readme_mtime,
        "unchanged file untouched"
    );

    // The pre-apply snapshot makes the apply undoable.
    run_ok(au(store.path()).args(["undo", "--project"]).arg(&proj));
    assert_eq!(
        fs::read_to_string(proj.join("src/main.rs")).unwrap(),
        "fn main() {}\n"
    );
    assert!(!proj.join("new.txt").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn try_discard_removes_sandbox() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    let out = au(store.path())
        .args(["try", "--project"])
        .arg(&proj)
        .args(["--", "true"])
        .current_dir(&proj)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));
    let id = try_id(store.path());
    assert!(store.path().join("tries").join(&id).is_dir());
    run_ok(au(store.path()).args(["try", "discard", &id]));
    assert!(!store.path().join("tries").join(&id).exists());
    let list = run_ok(au(store.path()).args(["try", "list"]));
    assert!(String::from_utf8_lossy(&list.stdout).contains("No sandboxes."));
    let bad = au(store.path())
        .args(["try", "discard", "../../etc"])
        .output()
        .unwrap();
    assert!(!bad.status.success());
}

// ---------------------------------------------------------------------------
// v0.5 C1: parry list --json (read by the menu-bar app)
// ---------------------------------------------------------------------------

#[test]
fn list_json_has_snapshots_and_skipped_lines() {
    let store = TempDir::new().unwrap();
    let proj_td = make_project();
    let proj = proj_td.path().canonicalize().unwrap();
    hook(store.path(), &proj, "rm -rf src");
    hook_limited(store.path(), &proj, "ls", Some("1"));

    let out = run_ok(
        au(store.path())
            .args(["list", "--json", "--project"])
            .arg(&proj),
    );
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).expect("valid JSON");
    assert_eq!(v["project"].as_str().unwrap(), proj.to_string_lossy());
    let rows = v["snapshots"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "{v}");
    assert!(
        rows[0]["id"].is_null()
            && rows[0]["skipped"]
                .as_str()
                .unwrap()
                .starts_with("too large")
    );
    assert_eq!(rows[1]["command"], "rm -rf src");
    assert_eq!(rows[1]["agent"], "claude-code");
    assert!(rows[1]["id"].as_str().unwrap().len() > 10);

    let one = run_ok(
        au(store.path())
            .args(["list", "--json", "--limit", "1", "--project"])
            .arg(&proj),
    );
    let v: serde_json::Value = serde_json::from_slice(&one.stdout).unwrap();
    assert_eq!(v["snapshots"].as_array().unwrap().len(), 1);
}
