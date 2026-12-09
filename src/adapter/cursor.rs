//! Cursor adapter (beforeShellExecution hook in ~/.cursor/hooks.json).
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::adapter::claude::{
    backup_if_exists, quote_bin, read_settings, write_settings, InstallOutcome,
};
use crate::adapter::Adapter;
use crate::core::model::Event;

pub const MARKER: &str = "hook --agent cursor";
pub const EVENT: &str = "beforeShellExecution";
/// Printed on stdout by every pre hook run: Cursor blocks the command on missing/invalid JSON.
pub const ALLOW: &str = r#"{"permission":"allow"}"#;

pub struct CursorAdapter;

impl Adapter for CursorAdapter {
    fn name(&self) -> &'static str {
        "cursor"
    }

    fn pre_hook_stdout(&self) -> Option<&'static str> {
        Some(ALLOW)
    }

    fn parse_event(&self, stdin: &str) -> Result<Event> {
        let trimmed = stdin.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("empty stdin for Cursor hook"));
        }
        let value: Value = serde_json::from_str(trimmed).context("parse Cursor hook JSON")?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("Cursor hook JSON is not an object"))?;

        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                obj.get("workspace_roots")
                    .and_then(Value::as_array)
                    .and_then(|roots| {
                        roots
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::trim)
                            .find(|s| !s.is_empty())
                            .map(PathBuf::from)
                    })
            })
            .ok_or_else(|| anyhow!("missing cwd in Cursor hook JSON"))?;

        let session_id = obj
            .get("conversation_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let command = obj
            .get("command")
            .and_then(Value::as_str)
            .map(str::to_string);

        Ok(Event {
            cwd,
            agent: "cursor".into(),
            session_id,
            action: "bash".into(),
            command,
            name: None,
        })
    }
}

pub fn default_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".cursor")
        .join("hooks.json")
}

pub fn hook_command(bin: &Path) -> String {
    format!("{} {}", quote_bin(bin), MARKER)
}

fn is_ours(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(MARKER))
}

pub fn install(path: &Path, bin: &Path) -> Result<InstallOutcome> {
    let existing = read_settings(path)?;
    let original_bytes = existing.as_ref().map(|(_, b)| b.clone());
    let mut root = match existing {
        Some((value, _)) => value,
        None => json!({}),
    };

    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("Cursor hooks.json root is not an object"))?;

    if !root_obj.contains_key("version") {
        root_obj.insert("version".to_string(), json!(1));
    }

    let hooks = root_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!({}));
    let hooks_obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow!("Cursor hooks.json \"hooks\" is not an object"))?;

    let arr = hooks_obj
        .entry(EVENT.to_string())
        .or_insert_with(|| json!([]));
    let arr = arr
        .as_array_mut()
        .ok_or_else(|| anyhow!("Cursor hooks.json \"{EVENT}\" is not an array"))?;

    let desired = hook_command(bin);
    let outcome = if let Some(entry) = arr.iter_mut().find(|h| is_ours(h)) {
        let current = entry.get("command").and_then(Value::as_str);
        if current == Some(desired.as_str()) {
            return Ok(InstallOutcome::AlreadyInstalled);
        }
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("command".to_string(), json!(desired));
        } else {
            *entry = json!({ "command": desired });
        }
        InstallOutcome::Updated
    } else {
        arr.push(json!({ "command": desired }));
        InstallOutcome::Installed
    };

    if let Some(bytes) = original_bytes.as_ref() {
        backup_if_exists(path, bytes)?;
    }
    write_settings(path, &root)?;
    Ok(outcome)
}

pub fn uninstall(path: &Path) -> Result<bool> {
    let existing = match read_settings(path)? {
        Some((value, bytes)) => (value, bytes),
        None => return Ok(false),
    };
    let (mut root, original_bytes) = existing;

    let mut changed = false;
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(hooks) = root_obj.get_mut("hooks").and_then(Value::as_object_mut) {
            if let Some(arr) = hooks.get_mut(EVENT).and_then(Value::as_array_mut) {
                let before = arr.len();
                arr.retain(|h| !is_ours(h));
                if arr.len() != before {
                    changed = true;
                }
                if arr.is_empty() {
                    hooks.remove(EVENT);
                }
            }
            if hooks.is_empty() {
                root_obj.remove("hooks");
            }
        }
    }

    if !changed {
        return Ok(false);
    }

    backup_if_exists(path, &original_bytes)?;
    write_settings(path, &root)?;
    Ok(true)
}

pub fn is_installed(path: &Path) -> bool {
    match read_settings(path) {
        Ok(Some((value, _))) => value
            .get("hooks")
            .and_then(Value::as_object)
            .and_then(|h| h.get(EVENT))
            .and_then(Value::as_array)
            .is_some_and(|arr| arr.iter().any(is_ours)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create dir");
        }
        fs::write(path, content).expect("write file");
    }

    #[test]
    fn parse_event_happy_path() {
        let json = r#"{
            "command": "rm -rf build",
            "cwd": "/tmp/proj",
            "conversation_id": "conv-1",
            "workspace_roots": ["/tmp/proj"],
            "hook_event_name": "beforeShellExecution"
        }"#;
        let ev = CursorAdapter.parse_event(json).expect("parse");
        assert_eq!(ev.agent, "cursor");
        assert_eq!(ev.cwd, PathBuf::from("/tmp/proj"));
        assert_eq!(ev.session_id.as_deref(), Some("conv-1"));
        assert_eq!(ev.command.as_deref(), Some("rm -rf build"));
        assert_eq!(ev.action, "bash");
        assert!(ev.name.is_none());
    }

    #[test]
    fn parse_event_falls_back_to_workspace_roots() {
        let json = r#"{"command":"ls","workspace_roots":["/tmp/x"]}"#;
        let ev = CursorAdapter.parse_event(json).expect("parse");
        assert_eq!(ev.cwd, PathBuf::from("/tmp/x"));
    }

    #[test]
    fn parse_event_bad_json() {
        assert!(CursorAdapter.parse_event("not json").is_err());
        assert!(CursorAdapter.parse_event("").is_err());
        assert!(CursorAdapter.parse_event("[]").is_err());
    }

    #[test]
    fn install_creates_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        let bin = Path::new("/b/parry");
        let outcome = install(&path, bin).expect("install");
        assert_eq!(outcome, InstallOutcome::Installed);
        let content = fs::read_to_string(&path).expect("read");
        let value: Value = serde_json::from_str(&content).expect("parse");
        assert_eq!(value["version"], json!(1));
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(
            arr[0]["command"].as_str(),
            Some("/b/parry hook --agent cursor")
        );
    }

    #[test]
    fn install_twice_is_already_installed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        let bin = Path::new("/b/parry");
        install(&path, bin).expect("first");
        let outcome = install(&path, bin).expect("second");
        assert_eq!(outcome, InstallOutcome::AlreadyInstalled);
    }

    #[test]
    fn install_with_different_bin_updates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        install(&path, Path::new("/b/parry")).expect("first");
        let outcome = install(&path, Path::new("/c/parry")).expect("second");
        assert_eq!(outcome, InstallOutcome::Updated);
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(
            arr[0]["command"].as_str(),
            Some("/c/parry hook --agent cursor")
        );
    }

    #[test]
    fn install_preserves_foreign_entries_and_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        write(
            &path,
            r#"{"version":1,"hooks":{"beforeShellExecution":[{"command":"./audit.sh"}],"afterFileEdit":[{"command":"./fmt.sh"}]}}"#,
        );
        install(&path, Path::new("/b/parry")).expect("install");
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 2);
        assert!(arr.iter().any(|h| h["command"] == json!("./audit.sh")));
        assert!(arr
            .iter()
            .any(|h| h["command"] == json!("/b/parry hook --agent cursor")));
        assert_eq!(
            value["hooks"]["afterFileEdit"][0]["command"],
            json!("./fmt.sh")
        );
    }

    #[test]
    fn uninstall_removes_ours_and_preserves_foreign() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        write(
            &path,
            r#"{"version":1,"hooks":{"beforeShellExecution":[{"command":"./audit.sh"}],"afterFileEdit":[{"command":"./fmt.sh"}]}}"#,
        );
        install(&path, Path::new("/b/parry")).expect("install");
        assert!(uninstall(&path).expect("uninstall"));
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["command"], json!("./audit.sh"));
        assert_eq!(
            value["hooks"]["afterFileEdit"][0]["command"],
            json!("./fmt.sh")
        );
        assert_eq!(value["version"], json!(1));
    }

    #[test]
    fn uninstall_twice_second_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        install(&path, Path::new("/b/parry")).expect("install");
        assert!(uninstall(&path).expect("first"));
        assert!(!uninstall(&path).expect("second"));
    }

    #[test]
    fn uninstall_missing_file_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        assert!(!uninstall(&path).expect("uninstall"));
    }
}
