//! OpenAI Codex CLI adapter (PreToolUse hook in ~/.codex/hooks.json).
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::adapter::claude::{
    backup_if_exists, quote_bin, read_settings, write_settings, InstallOutcome,
};
use crate::adapter::Adapter;
use crate::core::model::Event;

pub const MARKER: &str = "hook --agent codex";
pub const EVENT: &str = "PreToolUse";
pub const MATCHER: &str = "Bash";

pub struct CodexAdapter;

impl Adapter for CodexAdapter {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn parse_event(&self, stdin: &str) -> Result<Event> {
        let trimmed = stdin.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("empty stdin for Codex hook"));
        }
        let value: Value = serde_json::from_str(trimmed).context("parse Codex hook JSON")?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("Codex hook JSON is not an object"))?;

        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("missing cwd in Codex hook JSON"))?;

        let session_id = obj
            .get("session_id")
            .and_then(Value::as_str)
            .map(str::to_string);
        let command = obj
            .get("tool_input")
            .and_then(Value::as_object)
            .and_then(|ti| ti.get("command"))
            .and_then(Value::as_str)
            .map(str::to_string);

        Ok(Event {
            cwd,
            agent: "codex".into(),
            session_id,
            action: "bash".into(),
            command,
            name: None,
        })
    }
}

pub fn default_path() -> PathBuf {
    let base = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            dirs::home_dir()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".codex")
        });
    base.join("hooks.json")
}

pub fn hook_command(bin: &Path) -> String {
    format!("{} {}", quote_bin(bin), MARKER)
}

fn is_ours(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(MARKER))
}

fn is_bash_group(g: &Value) -> bool {
    g.get("matcher").and_then(Value::as_str) == Some(MATCHER)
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
        .ok_or_else(|| anyhow!("Codex hooks.json root is not an object"))?;

    let hooks = root_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!({}));
    let hooks_obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow!("Codex hooks.json \"hooks\" is not an object"))?;

    let arr = hooks_obj
        .entry(EVENT.to_string())
        .or_insert_with(|| json!([]));
    let arr = arr
        .as_array_mut()
        .ok_or_else(|| anyhow!("Codex hooks.json \"{EVENT}\" is not an array"))?;

    let desired = hook_command(bin);

    // Find (or create) the Bash matcher group.
    let group_idx = arr.iter().position(is_bash_group);
    let group_idx = match group_idx {
        Some(i) => i,
        None => {
            arr.push(json!({ "matcher": MATCHER, "hooks": [] }));
            arr.len() - 1
        }
    };

    let group = arr
        .get_mut(group_idx)
        .ok_or_else(|| anyhow!("Codex hooks.json Bash group missing"))?;
    let group_obj = group
        .as_object_mut()
        .ok_or_else(|| anyhow!("Codex hooks.json Bash group is not an object"))?;
    let inner = group_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!([]));
    let inner = inner
        .as_array_mut()
        .ok_or_else(|| anyhow!("Codex hooks.json Bash group \"hooks\" is not an array"))?;

    let outcome = if let Some(entry) = inner.iter_mut().find(|h| is_ours(h)) {
        let current = entry.get("command").and_then(Value::as_str);
        if current == Some(desired.as_str()) {
            return Ok(InstallOutcome::AlreadyInstalled);
        }
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("command".to_string(), json!(desired));
        } else {
            *entry = json!({ "type": "command", "command": desired });
        }
        InstallOutcome::Updated
    } else {
        inner.push(json!({ "type": "command", "command": desired }));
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
                // Drop our entries from every group, then drop empty groups.
                for group in arr.iter_mut() {
                    if let Some(inner) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                        let inner_before = inner.len();
                        inner.retain(|h| !is_ours(h));
                        if inner.len() != inner_before {
                            changed = true;
                        }
                    }
                }
                arr.retain(|g| {
                    !(is_bash_group(g)
                        && g.get("hooks")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.is_empty()))
                });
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
            .is_some_and(|arr| {
                arr.iter().any(|g| {
                    is_bash_group(g)
                        && g.get("hooks")
                            .and_then(Value::as_array)
                            .is_some_and(|inner| inner.iter().any(is_ours))
                })
            }),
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
            "session_id": "sess-1",
            "cwd": "/tmp/proj",
            "hook_event_name": "PreToolUse",
            "tool_name": "Bash",
            "tool_use_id": "tu-1",
            "tool_input": {"command": "rm -rf build"}
        }"#;
        let ev = CodexAdapter.parse_event(json).expect("parse");
        assert_eq!(ev.agent, "codex");
        assert_eq!(ev.cwd, PathBuf::from("/tmp/proj"));
        assert_eq!(ev.session_id.as_deref(), Some("sess-1"));
        assert_eq!(ev.command.as_deref(), Some("rm -rf build"));
        assert_eq!(ev.action, "bash");
        assert!(ev.name.is_none());
    }

    #[test]
    fn parse_event_missing_cwd_is_err() {
        let json = r#"{"session_id":"s","tool_input":{"command":"ls"}}"#;
        assert!(CodexAdapter.parse_event(json).is_err());
        assert!(CodexAdapter.parse_event("").is_err());
        assert!(CodexAdapter.parse_event("[]").is_err());
    }

    #[test]
    fn install_creates_file_with_exact_shape() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        let bin = Path::new("/b/parry");
        let outcome = install(&path, bin).expect("install");
        assert_eq!(outcome, InstallOutcome::Installed);
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["matcher"], json!(MATCHER));
        let inner = arr[0]["hooks"].as_array().expect("inner");
        assert_eq!(inner.len(), 1);
        assert_eq!(inner[0]["type"], json!("command"));
        assert_eq!(
            inner[0]["command"].as_str(),
            Some("/b/parry hook --agent codex")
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
    fn install_with_different_bin_updates_in_place() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        install(&path, Path::new("/b/parry")).expect("first");
        let outcome = install(&path, Path::new("/c/parry")).expect("second");
        assert_eq!(outcome, InstallOutcome::Updated);
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        let inner = arr[0]["hooks"].as_array().expect("inner");
        assert_eq!(inner.len(), 1);
        assert_eq!(
            inner[0]["command"].as_str(),
            Some("/c/parry hook --agent codex")
        );
    }

    #[test]
    fn install_and_uninstall_preserve_foreign_keys_and_groups() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        write(
            &path,
            r#"{"description":"my hooks","hooks":{"PreToolUse":[{"matcher":"^apply_patch$","hooks":[{"type":"command","command":"./p.sh"}]}]}}"#,
        );
        install(&path, Path::new("/b/parry")).expect("install");
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(value["description"], json!("my hooks"));
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 2);
        assert!(arr.iter().any(|g| g["matcher"] == json!("^apply_patch$")));
        assert!(arr.iter().any(|g| g["matcher"] == json!(MATCHER)));

        assert!(uninstall(&path).expect("uninstall"));
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(value["description"], json!("my hooks"));
        let arr = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["matcher"], json!("^apply_patch$"));
        assert_eq!(arr[0]["hooks"][0]["command"], json!("./p.sh"));
    }

    #[test]
    fn uninstall_twice_second_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("hooks.json");
        install(&path, Path::new("/b/parry")).expect("install");
        assert!(uninstall(&path).expect("first"));
        assert!(!uninstall(&path).expect("second"));
    }
}
