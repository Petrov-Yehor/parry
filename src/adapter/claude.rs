use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, Context, Result};
use serde_json::{json, Value};

use crate::adapter::Adapter;
use crate::core::model::Event;
use crate::core::store::write_atomic;

pub const HOOK_MARKER: &str = "hook --agent claude-code";

pub struct ClaudeAdapter;

impl Adapter for ClaudeAdapter {
    fn name(&self) -> &'static str {
        "claude-code"
    }

    fn parse_event(&self, stdin: &str) -> Result<Event> {
        let trimmed = stdin.trim();
        if trimmed.is_empty() {
            return Err(anyhow!("empty stdin: expected Claude Code hook JSON"));
        }
        let value: Value = serde_json::from_str(trimmed)
            .with_context(|| "failed to parse Claude Code hook JSON")?;
        let obj = value
            .as_object()
            .ok_or_else(|| anyhow!("Claude Code hook JSON must be an object"))?;

        let cwd = obj
            .get("cwd")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| anyhow!("missing required field 'cwd' in Claude Code hook JSON"))?;

        let session_id = obj
            .get("session_id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let tool_name = obj.get("tool_name").and_then(|v| v.as_str());

        let command = obj
            .get("tool_input")
            .and_then(|v| v.as_object())
            .and_then(|m| m.get("command"))
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let action = match tool_name {
            Some(t) if !t.is_empty() => t.to_lowercase(),
            _ => "bash".to_string(),
        };

        Ok(Event {
            cwd: PathBuf::from(cwd),
            agent: "claude-code".to_string(),
            session_id,
            action,
            command,
            name: None,
        })
    }
}

pub fn default_settings_path() -> PathBuf {
    dirs::home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(".claude")
        .join("settings.json")
}

pub fn hook_command(bin: &Path) -> String {
    format!("{} {}", quote_bin(bin), HOOK_MARKER)
}

/// The binary path, double-quoted if it contains whitespace or quotes.
pub(crate) fn quote_bin(bin: &Path) -> String {
    let raw = bin.to_string_lossy();
    let needs_quoting = raw
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\'');
    let bin_str = if needs_quoting {
        let escaped = raw.replace('"', "\\\"");
        format!("\"{}\"", escaped)
    } else {
        raw.into_owned()
    };
    bin_str
}

#[derive(Debug, PartialEq, Eq)]
pub enum InstallOutcome {
    Installed,
    Updated,
    AlreadyInstalled,
}

fn backup_path(settings: &Path) -> PathBuf {
    let file_name = settings
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "settings.json".to_string());
    let backup_name = format!("{}.parry.bak", file_name);
    match settings.parent() {
        Some(parent) => parent.join(backup_name),
        None => PathBuf::from(backup_name),
    }
}

pub(crate) fn read_settings(settings: &Path) -> Result<Option<(Value, Vec<u8>)>> {
    match fs::read(settings) {
        Ok(bytes) => {
            let value: Value = serde_json::from_slice(&bytes)
                .with_context(|| format!("invalid JSON in {}", settings.display()))?;
            if !value.is_object() {
                return Err(anyhow!(
                    "settings file {} must contain a JSON object at the root",
                    settings.display()
                ));
            }
            Ok(Some((value, bytes)))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("failed to read {}", settings.display())),
    }
}

pub(crate) fn write_settings(settings: &Path, value: &Value) -> Result<()> {
    if let Some(parent) = settings.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    let mut bytes =
        serde_json::to_vec_pretty(value).with_context(|| "failed to serialize settings JSON")?;
    bytes.push(b'\n');
    write_atomic(settings, &bytes)
        .with_context(|| format!("failed to write {}", settings.display()))?;
    Ok(())
}

pub(crate) fn backup_if_exists(settings: &Path, original: &[u8]) -> Result<()> {
    let bak = backup_path(settings);
    if let Some(parent) = bak.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .with_context(|| format!("failed to create {}", parent.display()))?;
        }
    }
    fs::write(&bak, original)
        .with_context(|| format!("failed to write backup {}", bak.display()))?;
    Ok(())
}

fn command_contains_marker(cmd: &str) -> bool {
    cmd.contains(HOOK_MARKER)
}

/// Events we hook and their matcher. `UserPromptSubmit` has no matcher
/// support (docs: a matcher there is silently ignored), so its group is
/// written without a `matcher` key.
const EVENTS: [(&str, Option<&str>); 4] = [
    ("PreToolUse", Some("Bash")),
    ("PostToolUse", Some("Bash")),
    ("PostToolUseFailure", Some("Bash")),
    ("UserPromptSubmit", None),
];

/// Command line for an event: Pre has no suffix, UserPromptSubmit adds
/// `--event prompt`, Post and PostToolUseFailure add `--event post`.
pub fn hook_command_for(bin: &Path, event: &str) -> String {
    let base = hook_command(bin);
    match event {
        "PreToolUse" => base,
        "UserPromptSubmit" => format!("{base} --event prompt"),
        _ => format!("{base} --event post"),
    }
}

/// True if a hook group belongs to `matcher` (`None`: a group without a
/// matcher, or with the match-all `""` / `"*"`).
fn group_matches(el: &Value, matcher: Option<&str>) -> bool {
    let m = el.get("matcher").and_then(|v| v.as_str());
    match matcher {
        Some(want) => m == Some(want),
        None => el.get("matcher").is_none() || m == Some("") || m == Some("*"),
    }
}

fn is_our_hook(h: &Value) -> bool {
    h.get("type").and_then(|v| v.as_str()) == Some("command")
        && command_contains_marker(h.get("command").and_then(|v| v.as_str()).unwrap_or(""))
}

/// Make sure `hooks.<event>` has our command in the group for `matcher`.
fn ensure_hook(
    hooks_obj: &mut serde_json::Map<String, Value>,
    event: &str,
    matcher: Option<&str>,
    desired: &str,
) -> Result<InstallOutcome> {
    let arr_val = hooks_obj
        .entry(event.to_string())
        .or_insert_with(|| json!([]));
    let arr = arr_val
        .as_array_mut()
        .ok_or_else(|| anyhow!("'hooks.{event}' in settings must be an array"))?;

    let idx = match arr.iter().position(|el| group_matches(el, matcher)) {
        Some(i) => i,
        None => {
            arr.push(match matcher {
                Some(m) => json!({ "matcher": m, "hooks": [] }),
                None => json!({ "hooks": [] }),
            });
            arr.len() - 1
        }
    };
    let group = arr[idx]
        .as_object_mut()
        .ok_or_else(|| anyhow!("'hooks.{event}' group must be a JSON object"))?;
    let list = group
        .entry("hooks".to_string())
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| anyhow!("'hooks.{event}' group 'hooks' must be an array"))?;

    match list.iter().position(is_our_hook) {
        Some(i) => {
            let obj = list[i]
                .as_object_mut()
                .ok_or_else(|| anyhow!("hook entry must be a JSON object"))?;
            if obj.get("command").and_then(|v| v.as_str()) == Some(desired) {
                return Ok(InstallOutcome::AlreadyInstalled);
            }
            obj.insert("command".to_string(), Value::String(desired.to_string()));
            Ok(InstallOutcome::Updated)
        }
        None => {
            list.push(json!({ "type": "command", "command": desired }));
            Ok(InstallOutcome::Installed)
        }
    }
}

/// Install (or update in place) our Pre, Post and PostToolUseFailure hooks. Replaces legacy
/// `au hook ...` entries; never touches foreign hooks.
pub fn install(settings: &Path, bin: &Path) -> Result<InstallOutcome> {
    let (mut root, original_bytes) = match read_settings(settings)? {
        Some((v, b)) => (v, Some(b)),
        None => (json!({}), None),
    };
    let root_obj = root
        .as_object_mut()
        .ok_or_else(|| anyhow!("settings root must be a JSON object"))?;
    let hooks_obj = root_obj
        .entry("hooks".to_string())
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| anyhow!("'hooks' in settings must be a JSON object"))?;

    let mut outcome = InstallOutcome::AlreadyInstalled;
    for (event, matcher) in EVENTS {
        match ensure_hook(hooks_obj, event, matcher, &hook_command_for(bin, event))? {
            InstallOutcome::Installed => outcome = InstallOutcome::Installed,
            InstallOutcome::Updated if outcome != InstallOutcome::Installed => {
                outcome = InstallOutcome::Updated
            }
            _ => {}
        }
    }
    if outcome == InstallOutcome::AlreadyInstalled {
        return Ok(outcome);
    }
    if let Some(bytes) = original_bytes.as_deref() {
        backup_if_exists(settings, bytes)?;
    }
    write_settings(settings, &root)?;
    Ok(outcome)
}

/// Remove only our hooks (both Pre and Post, both `au` and `parry` forms).
pub fn uninstall(settings: &Path) -> Result<bool> {
    let (mut root, original_bytes) = match read_settings(settings)? {
        Some(v) => v,
        None => return Ok(false),
    };
    let mut changed = false;
    if let Some(root_obj) = root.as_object_mut() {
        if let Some(hooks_obj) = root_obj.get_mut("hooks").and_then(|v| v.as_object_mut()) {
            for (event, matcher) in EVENTS {
                let Some(arr) = hooks_obj.get_mut(event).and_then(|v| v.as_array_mut()) else {
                    continue;
                };
                for el in arr.iter_mut() {
                    if let Some(list) = el.get_mut("hooks").and_then(|v| v.as_array_mut()) {
                        let before = list.len();
                        list.retain(|h| !is_our_hook(h));
                        if list.len() != before {
                            changed = true;
                        }
                    }
                }
                // Drop our-matcher groups we emptied.
                let before = arr.len();
                arr.retain(|el| {
                    !group_matches(el, matcher)
                        || el
                            .get("hooks")
                            .and_then(|v| v.as_array())
                            .is_none_or(|l| !l.is_empty())
                });
                if arr.len() != before {
                    changed = true;
                }
                if arr.is_empty() {
                    hooks_obj.remove(event);
                }
            }
            if hooks_obj.is_empty() {
                root_obj.remove("hooks");
            }
        }
    }
    if !changed {
        return Ok(false);
    }
    backup_if_exists(settings, &original_bytes)?;
    write_settings(settings, &root)?;
    Ok(true)
}

fn event_has_our_hook(value: &Value, event: &str, matcher: Option<&str>) -> bool {
    value
        .get("hooks")
        .and_then(|v| v.get(event))
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter()
                .filter(|el| group_matches(el, matcher))
                .filter_map(|el| el.get("hooks").and_then(|v| v.as_array()))
                .any(|l| l.iter().any(is_our_hook))
        })
}

/// True if all our hooks (Pre, Post, PostToolUseFailure, UserPromptSubmit) are present.
pub fn is_installed(settings: &Path) -> bool {
    let Ok(bytes) = fs::read(settings) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    EVENTS
        .iter()
        .all(|(e, m)| event_has_our_hook(&value, e, *m))
}

/// Per-event install status of our hooks: `(event, installed)`.
pub fn hook_status(settings: &Path) -> Vec<(&'static str, bool)> {
    let value = fs::read(settings)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
    EVENTS
        .iter()
        .map(|(e, m)| {
            (
                *e,
                value.as_ref().is_some_and(|v| event_has_our_hook(v, e, *m)),
            )
        })
        .collect()
}

/// True if `commands/parry.md` next to `settings` is ours.
pub fn command_installed(settings: &Path) -> bool {
    fs::read_to_string(command_path(settings)).is_ok_and(|t| t.contains(COMMAND_MARKER))
}

/// `tool_use_id` from a Claude Code hook payload (Pre or Post).
pub fn tool_use_id(stdin: &str) -> Option<String> {
    let v: Value = serde_json::from_str(stdin.trim()).ok()?;
    v.get("tool_use_id")?.as_str().map(str::to_string)
}

/// `cwd` from a hook payload.
pub fn payload_cwd(stdin: &str) -> Result<PathBuf> {
    let v: Value = serde_json::from_str(stdin.trim()).context("failed to parse hook JSON")?;
    v.get("cwd")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| anyhow!("missing required field 'cwd' in hook JSON"))
}

/// Marker proving that `commands/parry.md` is ours (safe to overwrite/delete).
pub const COMMAND_MARKER: &str =
    "<!-- parry-managed: do not edit; reinstall with `parry install claude-code` -->";

/// `<settings dir>/commands/parry.md` (for the default settings path: `~/.claude/commands/parry.md`).
pub fn command_path(settings: &Path) -> PathBuf {
    settings
        .parent()
        .unwrap_or_else(|| Path::new("."))
        .join("commands")
        .join("parry.md")
}

/// Text of the `/parry` slash command for the given binary.
/// Format: docs/research.md (frontmatter `description`, `argument-hint`,
/// `allowed-tools`; `!`-prefixed inline command output).
pub fn command_text(bin: &Path) -> String {
    let b = bin.to_string_lossy();
    let q = if b
        .chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\'')
    {
        format!("\"{}\"", b.replace('"', "\\\""))
    } else {
        b.into_owned()
    };
    format!(
        "---\n\
description: Show recent Parry snapshots and undo what the last agent command did\n\
argument-hint: [~N | paths to restore]\n\
allowed-tools: Bash({q} list *)\n\
---\n\
{COMMAND_MARKER}\n\
\n\
Parry takes a snapshot of the project before every Bash command. Recent snapshots (newest first):\n\
\n\
!`{q} list --limit 5`\n\
\n\
Show this list to the user in a short, readable form and say what each recent command did to the project if it is clear from the COMMAND column.\n\
\n\
Undoing is done with `{q} undo`:\n\
- `{q} undo` restores the project to the state before the last agent command;\n\
- `{q} undo ~2` goes two snapshots back;\n\
- `{q} undo .env src/main.rs` restores only the given paths from the last snapshot.\n\
\n\
Arguments the user passed to /parry: $ARGUMENTS\n\
\n\
IMPORTANT: ask the user for confirmation BEFORE running any undo, and say exactly which command you will run. Undo is safe (it first takes a pre-restore snapshot, so it can itself be undone), but it overwrites files in the working directory. Do not run an undo the user did not ask for.\n"
    )
}

/// Write `commands/parry.md`. A different file of the user's is backed up to
/// `parry.md.parry.bak`. Returns true if the file was written.
pub fn install_command(settings: &Path, bin: &Path) -> Result<bool> {
    let path = command_path(settings);
    let text = command_text(bin);
    match fs::read_to_string(&path) {
        Ok(existing) if existing == text => return Ok(false),
        Ok(existing) if !existing.contains(COMMAND_MARKER) => {
            let bak = path.with_file_name("parry.md.parry.bak");
            fs::write(&bak, existing)
                .with_context(|| format!("failed to write backup {}", bak.display()))?;
        }
        _ => {}
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    write_atomic(&path, text.as_bytes())
        .with_context(|| format!("failed to write {}", path.display()))?;
    Ok(true)
}

/// Delete `commands/parry.md` only if it is ours. Returns true if deleted.
pub fn uninstall_command(settings: &Path) -> Result<bool> {
    let path = command_path(settings);
    match fs::read_to_string(&path) {
        Ok(t) if t.contains(COMMAND_MARKER) => {
            fs::remove_file(&path)
                .with_context(|| format!("failed to remove {}", path.display()))?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn slash_command_install_backup_and_uninstall() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        let cmd = command_path(&settings);
        fs::create_dir_all(cmd.parent().unwrap()).unwrap();
        fs::write(&cmd, "my own parry command").unwrap();

        assert!(install_command(&settings, Path::new("/opt/parry")).unwrap());
        assert_eq!(
            fs::read_to_string(cmd.with_file_name("parry.md.parry.bak")).unwrap(),
            "my own parry command"
        );
        let text = fs::read_to_string(&cmd).unwrap();
        assert!(text.starts_with("---\ndescription:"));
        assert!(text.contains("allowed-tools: Bash(/opt/parry list *)"));
        assert!(text.contains("!`/opt/parry list --limit 5`"));
        // Idempotent; ours is overwritten without a new backup.
        assert!(!install_command(&settings, Path::new("/opt/parry")).unwrap());
        assert!(install_command(&settings, Path::new("/new/parry")).unwrap());
        assert_eq!(
            fs::read_to_string(cmd.with_file_name("parry.md.parry.bak")).unwrap(),
            "my own parry command"
        );
        assert!(uninstall_command(&settings).unwrap());
        assert!(!cmd.exists());
        // Foreign file is never deleted.
        fs::write(&cmd, "foreign").unwrap();
        assert!(!uninstall_command(&settings).unwrap());
        assert!(cmd.exists());
    }

    #[test]
    fn install_replaces_legacy_au_entry_and_uninstall_removes_both_forms() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(
            &settings,
            r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[
            {"type":"command","command":"/old/au hook --agent claude-code"}]}]}}"#,
        )
        .unwrap();
        install(&settings, &PathBuf::from("/new/parry")).unwrap();
        let text = fs::read_to_string(&settings).unwrap();
        // Exactly one entry per event; the legacy `au` one is replaced.
        assert_eq!(text.matches("hook --agent claude-code").count(), 4);
        let v: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            v["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "/new/parry hook --agent claude-code"
        );
        assert_eq!(
            v["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
            "/new/parry hook --agent claude-code --event post"
        );
        assert_eq!(
            v["hooks"]["PostToolUseFailure"][0]["hooks"][0]["command"],
            "/new/parry hook --agent claude-code --event post"
        );
        let ups = &v["hooks"]["UserPromptSubmit"][0];
        assert!(ups.get("matcher").is_none(), "no matcher: {ups}");
        assert_eq!(
            ups["hooks"][0]["command"],
            "/new/parry hook --agent claude-code --event prompt"
        );
        assert!(is_installed(&settings));
        assert_eq!(
            install(&settings, &PathBuf::from("/new/parry")).unwrap(),
            InstallOutcome::AlreadyInstalled
        );
        assert!(!text.contains("/old/au"));
        assert!(uninstall(&settings).unwrap());
        assert!(!fs::read_to_string(&settings)
            .unwrap()
            .contains("hook --agent"));
    }

    use super::*;
    use std::io::Write;
    use tempfile::TempDir;

    #[test]
    fn user_prompt_submit_foreign_hook_preserved() {
        let dir = tempfile::tempdir().unwrap();
        let settings = dir.path().join("settings.json");
        fs::write(
            &settings,
            r#"{"hooks":{"UserPromptSubmit":[{"hooks":[{"type":"command","command":"echo hi"}]}]}}"#,
        )
        .unwrap();
        install(&settings, &PathBuf::from("/p/parry")).unwrap();
        let v: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        let groups = v["hooks"]["UserPromptSubmit"].as_array().unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0]["hooks"].as_array().unwrap().len(), 2);
        assert!(uninstall(&settings).unwrap());
        let v: Value = serde_json::from_str(&fs::read_to_string(&settings).unwrap()).unwrap();
        assert_eq!(
            v["hooks"]["UserPromptSubmit"],
            serde_json::json!([{"hooks":[{"type":"command","command":"echo hi"}]}])
        );
        assert!(v["hooks"].get("PreToolUse").is_none());
    }

    fn write_file(path: &Path, contents: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).unwrap();
        }
        let mut f = fs::File::create(path).unwrap();
        f.write_all(contents.as_bytes()).unwrap();
    }

    fn read_file(path: &Path) -> String {
        fs::read_to_string(path).unwrap()
    }

    #[test]
    fn parse_event_happy_path() {
        let json = r#"{
            "cwd": "/Users/egor/code/app",
            "session_id": "sess_abc123",
            "tool_name": "Bash",
            "tool_input": { "command": "rm -rf src .env" }
        }"#;
        let ev = ClaudeAdapter.parse_event(json).unwrap();
        assert_eq!(ev.cwd, PathBuf::from("/Users/egor/code/app"));
        assert_eq!(ev.agent, "claude-code");
        assert_eq!(ev.session_id.as_deref(), Some("sess_abc123"));
        assert_eq!(ev.action, "bash");
        assert_eq!(ev.command.as_deref(), Some("rm -rf src .env"));
    }

    #[test]
    fn parse_event_missing_cwd_is_err() {
        let json = r#"{ "tool_name": "Bash" }"#;
        assert!(ClaudeAdapter.parse_event(json).is_err());
    }

    #[test]
    fn parse_event_bad_json_is_err() {
        assert!(ClaudeAdapter.parse_event("{bad json").is_err());
    }

    #[test]
    fn parse_event_empty_is_err() {
        assert!(ClaudeAdapter.parse_event("").is_err());
    }

    #[test]
    fn install_into_missing_file_creates_structure() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let bin = PathBuf::from("/usr/local/bin/parry");
        let outcome = install(&settings, &bin).unwrap();
        assert_eq!(outcome, InstallOutcome::Installed);
        let v: Value = serde_json::from_str(&read_file(&settings)).unwrap();
        let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1);
        assert_eq!(pre[0]["matcher"], "Bash");
        let hooks = pre[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["type"], "command");
        assert_eq!(
            hooks[0]["command"],
            "/usr/local/bin/parry hook --agent claude-code"
        );
        assert!(is_installed(&settings));
    }

    #[test]
    fn install_preserves_foreign_keys_and_backs_up() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let original = r#"{
  "model": "claude-sonnet-4",
  "permissions": { "allow": ["Bash(ls:*)"] },
  "hooks": {
    "PreToolUse": [
      { "matcher": "Write", "hooks": [ { "type": "command", "command": "echo write" } ] },
      { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo foreign" } ] }
    ],
    "PostToolUse": [
      { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo post" } ] }
    ]
  }
}"#;
        write_file(&settings, original);
        let bin = PathBuf::from("/opt/parry");
        let outcome = install(&settings, &bin).unwrap();
        assert_eq!(outcome, InstallOutcome::Installed);

        let bak = dir.path().join("settings.json.parry.bak");
        assert_eq!(read_file(&bak), original);

        let v: Value = serde_json::from_str(&read_file(&settings)).unwrap();
        assert_eq!(v["model"], "claude-sonnet-4");
        assert_eq!(v["permissions"]["allow"][0], "Bash(ls:*)");
        let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["matcher"], "Write");
        assert_eq!(pre[0]["hooks"][0]["command"], "echo write");
        assert_eq!(pre[1]["matcher"], "Bash");
        let bash_hooks = pre[1]["hooks"].as_array().unwrap();
        assert_eq!(bash_hooks.len(), 2);
        assert_eq!(bash_hooks[0]["command"], "echo foreign");
        assert_eq!(
            bash_hooks[1]["command"],
            "/opt/parry hook --agent claude-code"
        );
        let post = v["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(post[0]["hooks"][0]["command"], "echo post");
    }

    #[test]
    fn second_install_is_already_installed_no_duplicate() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let bin = PathBuf::from("/opt/parry");
        assert_eq!(install(&settings, &bin).unwrap(), InstallOutcome::Installed);
        let bytes_before = fs::read(&settings).unwrap();
        assert_eq!(
            install(&settings, &bin).unwrap(),
            InstallOutcome::AlreadyInstalled
        );
        let bytes_after = fs::read(&settings).unwrap();
        assert_eq!(bytes_before, bytes_after);
        let v: Value = serde_json::from_slice(&bytes_after).unwrap();
        let hooks = v["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
    }

    #[test]
    fn install_with_different_bin_updates_in_place() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        install(&settings, &PathBuf::from("/old/parry")).unwrap();
        let outcome = install(&settings, &PathBuf::from("/new/parry")).unwrap();
        assert_eq!(outcome, InstallOutcome::Updated);
        let v: Value = serde_json::from_str(&read_file(&settings)).unwrap();
        let hooks = v["hooks"]["PreToolUse"][0]["hooks"].as_array().unwrap();
        let ours: Vec<_> = hooks
            .iter()
            .filter(|h| {
                h.get("command")
                    .and_then(|v| v.as_str())
                    .map(|c| c.contains(HOOK_MARKER))
                    .unwrap_or(false)
            })
            .collect();
        assert_eq!(ours.len(), 1);
        assert_eq!(ours[0]["command"], "/new/parry hook --agent claude-code");
    }

    #[test]
    fn uninstall_removes_only_ours() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let original = r#"{
  "model": "claude-sonnet-4",
  "hooks": {
    "PreToolUse": [
      { "matcher": "Bash", "hooks": [
        { "type": "command", "command": "echo foreign" },
        { "type": "command", "command": "/opt/parry hook --agent claude-code" }
      ] }
    ],
    "PostToolUse": [
      { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo post" } ] }
    ]
  }
}"#;
        write_file(&settings, original);
        assert!(uninstall(&settings).unwrap());
        let v: Value = serde_json::from_str(&read_file(&settings)).unwrap();
        assert_eq!(v["model"], "claude-sonnet-4");
        let pre = v["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 1);
        let hooks = pre[0]["hooks"].as_array().unwrap();
        assert_eq!(hooks.len(), 1);
        assert_eq!(hooks[0]["command"], "echo foreign");
        let post = v["hooks"]["PostToolUse"].as_array().unwrap();
        assert_eq!(post[0]["hooks"][0]["command"], "echo post");
        assert!(!is_installed(&settings));
    }

    #[test]
    fn uninstall_without_our_hook_returns_false_and_unchanged() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let original = r#"{ "model": "x", "hooks": { "PreToolUse": [ { "matcher": "Bash", "hooks": [ { "type": "command", "command": "echo foreign" } ] } ] } }"#;
        write_file(&settings, original);
        let before = fs::read(&settings).unwrap();
        assert!(!uninstall(&settings).unwrap());
        let after = fs::read(&settings).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn install_on_invalid_json_is_err_and_unchanged() {
        let dir = TempDir::new().unwrap();
        let settings = dir.path().join("settings.json");
        let original = "{not valid json";
        write_file(&settings, original);
        let before = fs::read(&settings).unwrap();
        assert!(install(&settings, &PathBuf::from("/opt/parry")).is_err());
        let after = fs::read(&settings).unwrap();
        assert_eq!(before, after);
    }

    #[test]
    fn bin_path_with_space_is_quoted() {
        let cmd = hook_command(Path::new("/Users/egor/My Tools/parry"));
        assert_eq!(
            cmd,
            "\"/Users/egor/My Tools/parry\" hook --agent claude-code"
        );
    }
}
