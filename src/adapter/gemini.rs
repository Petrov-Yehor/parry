//! Gemini CLI adapter (BeforeTool hook in ~/.gemini/settings.json).
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::adapter::claude::{
    backup_if_exists, quote_bin, read_settings, write_settings, InstallOutcome,
};
use crate::adapter::Adapter;
use crate::core::model::Event;

pub const MARKER: &str = "hook --agent gemini";
pub const EVENT: &str = "BeforeTool";
pub const MATCHER: &str = "run_shell_command";
/// Printed on stdout by every pre hook run: Gemini parses stdout as JSON on exit 0.
pub const OK: &str = "{}";

pub struct GeminiAdapter;

impl Adapter for GeminiAdapter {
    fn name(&self) -> &'static str {
        "gemini"
    }

    fn pre_hook_stdout(&self) -> Option<&'static str> {
        Some(OK)
    }

    fn parse_event(&self, stdin: &str) -> Result<Event> {
        let trimmed = stdin.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("empty stdin for Gemini hook"));
        }
        let value: Value = serde_json::from_str(trimmed).context("parse Gemini hook JSON")?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("Gemini hook JSON is not an object"))?;

        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .ok_or_else(|| anyhow!("missing cwd in Gemini hook JSON"))?;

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
            agent: "gemini".into(),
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
        .join(".gemini")
        .join("settings.json")
}

pub fn hook_command(bin: &Path) -> String {
    format!("{} {}", quote_bin(bin), MARKER)
}

fn is_ours(h: &Value) -> bool {
    h.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(MARKER))
}

fn is_our_group(group: &Value) -> bool {
    group.get("matcher").and_then(Value::as_str) == Some(MATCHER)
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
        .ok_or_else(|| anyhow!("Gemini settings.json root is not an object"))?;

    let hooks = root_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!({}));
    let hooks_obj = hooks
        .as_object_mut()
        .ok_or_else(|| anyhow!("Gemini settings.json \"hooks\" is not an object"))?;

    let groups = hooks_obj
        .entry(EVENT.to_string())
        .or_insert_with(|| json!([]));
    let groups = groups
        .as_array_mut()
        .ok_or_else(|| anyhow!("Gemini settings.json \"{EVENT}\" is not an array"))?;

    let desired = hook_command(bin);

    let group = match groups.iter_mut().find(|g| is_our_group(g)) {
        Some(g) => g,
        None => {
            groups.push(json!({ "matcher": MATCHER, "hooks": [] }));
            groups
                .last_mut()
                .ok_or_else(|| anyhow!("failed to append Gemini hook group"))?
        }
    };

    let group_obj = group
        .as_object_mut()
        .ok_or_else(|| anyhow!("Gemini hook group is not an object"))?;
    let entries = group_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!([]));
    let entries = entries
        .as_array_mut()
        .ok_or_else(|| anyhow!("Gemini hook group \"hooks\" is not an array"))?;

    let outcome = if let Some(entry) = entries.iter_mut().find(|h| is_ours(h)) {
        let current = entry.get("command").and_then(Value::as_str);
        if current == Some(desired.as_str()) {
            return Ok(InstallOutcome::AlreadyInstalled);
        }
        if let Some(obj) = entry.as_object_mut() {
            obj.insert("command".to_string(), json!(desired));
        } else {
            *entry = json!({
                "name": "parry",
                "type": "command",
                "command": desired,
                "timeout": 10000
            });
        }
        InstallOutcome::Updated
    } else {
        entries.push(json!({
            "name": "parry",
            "type": "command",
            "command": desired,
            "timeout": 10000
        }));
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
            if let Some(groups) = hooks.get_mut(EVENT).and_then(Value::as_array_mut) {
                for group in groups.iter_mut() {
                    if let Some(entries) = group
                        .as_object_mut()
                        .and_then(|g| g.get_mut("hooks"))
                        .and_then(Value::as_array_mut)
                    {
                        let before = entries.len();
                        entries.retain(|h| !is_ours(h));
                        if entries.len() != before {
                            changed = true;
                        }
                    }
                }
                let before = groups.len();
                groups.retain(|g| {
                    let empty_ours = is_our_group(g)
                        && g.get("hooks")
                            .and_then(Value::as_array)
                            .is_some_and(|a| a.is_empty());
                    !empty_ours
                });
                if groups.len() != before {
                    changed = true;
                }
                if groups.is_empty() {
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
            .is_some_and(|groups| {
                groups
                    .iter()
                    .filter(|g| is_our_group(g))
                    .filter_map(|g| g.get("hooks").and_then(Value::as_array))
                    .any(|entries| entries.iter().any(is_ours))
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
            "hook_event_name": "BeforeTool",
            "timestamp": "2026-12-09T10:00:00Z",
            "tool_name": "run_shell_command",
            "tool_input": {"command": "rm -rf src"}
        }"#;
        let ev = GeminiAdapter.parse_event(json).expect("parse");
        assert_eq!(ev.agent, "gemini");
        assert_eq!(ev.cwd, PathBuf::from("/tmp/proj"));
        assert_eq!(ev.session_id.as_deref(), Some("sess-1"));
        assert_eq!(ev.command.as_deref(), Some("rm -rf src"));
        assert_eq!(ev.action, "bash");
        assert!(ev.name.is_none());
    }

    #[test]
    fn parse_event_missing_cwd_is_err() {
        let json = r#"{"tool_name":"run_shell_command","tool_input":{"command":"ls"}}"#;
        assert!(GeminiAdapter.parse_event(json).is_err());
        assert!(GeminiAdapter.parse_event("not json").is_err());
        assert!(GeminiAdapter.parse_event("").is_err());
        assert!(GeminiAdapter.parse_event("[]").is_err());
    }

    #[test]
    fn install_creates_file_with_expected_shape() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let bin = Path::new("/b/parry");
        let outcome = install(&path, bin).expect("install");
        assert_eq!(outcome, InstallOutcome::Installed);
        let content = fs::read_to_string(&path).expect("read");
        let value: Value = serde_json::from_str(&content).expect("parse");
        let groups = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["matcher"], json!(MATCHER));
        let entries = groups[0]["hooks"].as_array().expect("entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["name"], json!("parry"));
        assert_eq!(entries[0]["type"], json!("command"));
        assert_eq!(
            entries[0]["command"].as_str(),
            Some("/b/parry hook --agent gemini")
        );
        assert_eq!(entries[0]["timeout"], json!(10000));
    }

    #[test]
    fn install_twice_is_already_installed() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        let bin = Path::new("/b/parry");
        install(&path, bin).expect("first");
        let outcome = install(&path, bin).expect("second");
        assert_eq!(outcome, InstallOutcome::AlreadyInstalled);
    }

    #[test]
    fn install_with_different_bin_updates() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        install(&path, Path::new("/b/parry")).expect("first");
        let outcome = install(&path, Path::new("/c/parry")).expect("second");
        assert_eq!(outcome, InstallOutcome::Updated);
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        let groups = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(groups.len(), 1);
        let entries = groups[0]["hooks"].as_array().expect("entries");
        assert_eq!(entries.len(), 1);
        assert_eq!(
            entries[0]["command"].as_str(),
            Some("/c/parry hook --agent gemini")
        );
    }

    #[test]
    fn install_preserves_foreign_group_and_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        write(
            &path,
            r#"{"theme":"dark","hooks":{"BeforeTool":[{"matcher":"write_file","hooks":[{"type":"command","command":"./x.sh"}]}]}}"#,
        );
        install(&path, Path::new("/b/parry")).expect("install");
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(value["theme"], json!("dark"));
        let groups = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().any(|g| g["matcher"] == json!("write_file")));
        assert!(groups.iter().any(|g| g["matcher"] == json!(MATCHER)));
    }

    #[test]
    fn uninstall_removes_ours_and_preserves_foreign() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        write(
            &path,
            r#"{"theme":"dark","hooks":{"BeforeTool":[{"matcher":"write_file","hooks":[{"type":"command","command":"./x.sh"}]}]}}"#,
        );
        install(&path, Path::new("/b/parry")).expect("install");
        assert!(uninstall(&path).expect("uninstall"));
        let value: Value =
            serde_json::from_str(&fs::read_to_string(&path).expect("read")).expect("parse");
        assert_eq!(value["theme"], json!("dark"));
        let groups = value["hooks"][EVENT].as_array().expect("array");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["matcher"], json!("write_file"));
        assert_eq!(groups[0]["hooks"][0]["command"], json!("./x.sh"));
    }

    #[test]
    fn uninstall_twice_second_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        install(&path, Path::new("/b/parry")).expect("install");
        assert!(uninstall(&path).expect("first"));
        assert!(!uninstall(&path).expect("second"));
    }

    #[test]
    fn uninstall_missing_file_returns_false() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("settings.json");
        assert!(!uninstall(&path).expect("uninstall"));
    }
}
