use std::path::{Path, PathBuf};

use crate::backend::CloneProbe;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BinStatus {
    Same,
    Different,
    Missing,
}

#[derive(Debug, Clone)]
pub struct HookInfo {
    pub agent: &'static str,
    pub config: PathBuf,
    pub binaries: Vec<(String, BinStatus)>, // empty binaries = not installed
}

#[derive(Debug, Clone)]
pub struct Report {
    pub version: String,
    pub store: PathBuf,
    pub store_mode: Option<u32>, // permission bits & 0o777, None on non-unix or error
    pub store_writable: bool,
    pub project_root: Option<PathBuf>,
    pub fs_type: Option<String>,
    pub probe: Result<CloneProbe, String>, // Err = probe could not run (text)
    pub hooks: Vec<HookInfo>,
    pub path_parry: Option<(PathBuf, BinStatus)>, // first `parry` found on PATH
    pub cargo_bin_on_path: bool,
}

/// Binary paths our hooks call in an agent config file: walk the parsed JSON
/// (serde_json::Value, recursively through objects and arrays), for every string
/// value containing " hook --agent <agent>" take the part before " hook --agent",
/// trim spaces and surrounding double/single quotes. Unparseable JSON -> empty vec.
/// Deduplicate, keep order.
pub fn hook_binaries(config_text: &str, agent: &str) -> Vec<String> {
    let value: serde_json::Value = match serde_json::from_str(config_text) {
        Ok(v) => v,
        Err(_) => return Vec::new(),
    };
    let needle = format!(" hook --agent {agent}");
    let mut out: Vec<String> = Vec::new();
    collect_hook_binaries(&value, &needle, &mut out);
    out
}

fn collect_hook_binaries(value: &serde_json::Value, needle: &str, out: &mut Vec<String>) {
    match value {
        serde_json::Value::String(s) => {
            if let Some(idx) = s.find(needle) {
                let bin = s[..idx].trim().trim_matches(|c| c == '"' || c == '\'');
                let bin = bin.to_string();
                if !out.contains(&bin) {
                    out.push(bin);
                }
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_hook_binaries(item, needle, out);
            }
        }
        serde_json::Value::Object(map) => {
            for (_k, v) in map {
                collect_hook_binaries(v, needle, out);
            }
        }
        _ => {}
    }
}

/// Same / Different / Missing compared with `exe` (both canonicalized with
/// std::fs::canonicalize; bin missing -> Missing; exe None or canonicalize error
/// of exe -> Different).
pub fn bin_status(bin: &Path, exe: Option<&Path>) -> BinStatus {
    let bin_canon = match std::fs::canonicalize(bin) {
        Ok(p) => p,
        Err(_) => return BinStatus::Missing,
    };
    let exe = match exe {
        Some(e) => e,
        None => return BinStatus::Different,
    };
    match std::fs::canonicalize(exe) {
        Ok(exe_canon) if exe_canon == bin_canon => BinStatus::Same,
        _ => BinStatus::Different,
    }
}

/// First directory in `path_var` (std::env::split_paths) containing a file named `name`.
pub fn find_on_path(path_var: &std::ffi::OsStr, name: &str) -> Option<PathBuf> {
    for dir in std::env::split_paths(path_var) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Build the hooks list for the four agents.
pub fn collect_hooks() -> Vec<HookInfo> {
    let exe = std::env::current_exe().ok();
    let agents: [(&'static str, PathBuf); 4] = [
        (
            "claude-code",
            crate::adapter::claude::default_settings_path(),
        ),
        ("cursor", crate::adapter::cursor::default_path()),
        ("gemini", crate::adapter::gemini::default_path()),
        ("codex", crate::adapter::codex::default_path()),
    ];
    let mut hooks = Vec::new();
    for (agent, config) in agents {
        let binaries = match std::fs::read_to_string(&config) {
            Ok(text) => hook_binaries(&text, agent)
                .into_iter()
                .map(|bin| {
                    let status = bin_status(Path::new(&bin), exe.as_deref());
                    (bin, status)
                })
                .collect(),
            Err(_) => Vec::new(),
        };
        hooks.push(HookInfo {
            agent,
            config,
            binaries,
        });
    }
    hooks
}

/// Human-readable report, one fact per line.
pub fn render(r: &Report) -> String {
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!("Parry version: {}", r.version));
    lines.push(format!("Store: {}", r.store.display()));

    match r.store_mode {
        Some(0o700) => lines.push("Store permissions: 0700 (ok)".to_string()),
        Some(m) => lines.push(format!(
            "Store permissions: {m:04o} — WARNING: expected 0700 (snapshots contain secrets such as .env). Fix: chmod 700 '{}'",
            r.store.display()
        )),
        None => lines.push("Store permissions: unknown".to_string()),
    }

    lines.push(format!(
        "Store writable: {}",
        if r.store_writable { "yes" } else { "no" }
    ));

    match &r.project_root {
        Some(root) => lines.push(format!("Project root: {}", root.display())),
        None => lines.push("Project root: none (not inside a project)".to_string()),
    }

    lines.push(format!(
        "Filesystem: {}",
        r.fs_type.as_deref().unwrap_or("unknown")
    ));

    match &r.probe {
        Ok(CloneProbe::Clone(k)) => lines.push(format!(
            "Snapshot method: {k} (copy-on-write: instant, no extra disk space)"
        )),
        Ok(CloneProbe::Copy { reason }) => lines.push(format!(
            "Snapshot method: COPY — clones are not supported on this filesystem ({reason}). Snapshots will be full copies: slower and use disk space. Projects over 20000 files or 500 MB (or taking over 2 s to copy) are not snapshotted."
        )),
        Err(e) => lines.push(format!("Snapshot method: unknown ({e})")),
    }

    for hook in &r.hooks {
        if hook.binaries.is_empty() {
            lines.push(format!("Hook {}: not installed", hook.agent));
        } else {
            for (bin, status) in &hook.binaries {
                let line = match status {
                    BinStatus::Same => format!(
                        "Hook {}: installed ({}) -> {}",
                        hook.agent,
                        hook.config.display(),
                        bin
                    ),
                    BinStatus::Different => format!(
                        "Hook {}: installed ({}) -> {} — a DIFFERENT parry binary than this one; run `parry install {}` to update",
                        hook.agent,
                        hook.config.display(),
                        bin,
                        hook.agent
                    ),
                    BinStatus::Missing => format!(
                        "Hook {}: installed ({}) -> {} — binary NOT FOUND; run `parry install {}`",
                        hook.agent,
                        hook.config.display(),
                        bin,
                        hook.agent
                    ),
                };
                lines.push(line);
            }
        }
    }

    match &r.path_parry {
        Some((p, BinStatus::Same)) => {
            lines.push(format!("parry on PATH: {} (this binary)", p.display()))
        }
        Some((p, _)) => lines.push(format!(
            "parry on PATH: {} — a DIFFERENT binary than this one (check `parry --version`)",
            p.display()
        )),
        None => lines.push("parry on PATH: not found".to_string()),
    }

    lines.push(format!(
        "~/.cargo/bin on PATH: {}",
        if r.cargo_bin_on_path { "yes" } else { "no" }
    ));

    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_report(probe: Result<CloneProbe, String>) -> Report {
        Report {
            version: "0.5.0".to_string(),
            store: PathBuf::from("/s"),
            store_mode: Some(0o700),
            store_writable: true,
            project_root: Some(PathBuf::from("/p")),
            fs_type: Some("apfs".to_string()),
            probe,
            hooks: Vec::new(),
            path_parry: None,
            cargo_bin_on_path: true,
        }
    }

    #[test]
    fn render_clone() {
        let r = base_report(Ok(CloneProbe::Clone("clonefile")));
        let text = render(&r);
        assert!(text.contains("Snapshot method: clonefile"));
        assert!(!text.contains("COPY"));
    }

    #[test]
    fn render_copy() {
        let mut r = base_report(Ok(CloneProbe::Copy {
            reason: "Operation not supported".to_string(),
        }));
        r.fs_type = Some("ext4".to_string());
        let text = render(&r);
        assert!(text.contains("COPY"));
        assert!(text.contains("Operation not supported"));
        assert!(text.contains("slower"));
        assert!(text.contains("500 MB"));
    }

    #[test]
    fn render_unknown() {
        let r = base_report(Err("No such file".to_string()));
        let text = render(&r);
        assert!(text.contains("Snapshot method: unknown"));
    }

    #[test]
    fn render_mode_warning() {
        let mut r = base_report(Ok(CloneProbe::Clone("clonefile")));
        r.store_mode = Some(0o755);
        let text = render(&r);
        assert!(text.contains("0755"));
        assert!(text.contains("WARNING"));
        assert!(text.contains("chmod 700"));
    }

    #[test]
    fn hook_binaries_claude() {
        let text = r#"{"hooks":{"PreToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/u/.cargo/bin/parry hook --agent claude-code"}]}],"PostToolUse":[{"matcher":"Bash","hooks":[{"type":"command","command":"/u/.cargo/bin/parry hook --agent claude-code --event post"}]}]}}"#;
        assert_eq!(
            hook_binaries(text, "claude-code"),
            vec!["/u/.cargo/bin/parry".to_string()]
        );
        assert!(hook_binaries(text, "cursor").is_empty());
    }

    #[test]
    fn hook_binaries_quoted() {
        let text = r#"{"hooks":{"beforeShellExecution":[{"command":"\"/a b/parry\" hook --agent cursor"}]}}"#;
        assert_eq!(
            hook_binaries(text, "cursor"),
            vec!["/a b/parry".to_string()]
        );
    }

    #[test]
    fn hook_binaries_bad_json() {
        assert!(hook_binaries("not json", "claude-code").is_empty());
    }

    #[test]
    fn bin_status_cases() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("parry");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(bin_status(&file, Some(&file)), BinStatus::Same);

        let other = dir.path().join("other");
        std::fs::write(&other, b"y").unwrap();
        assert_eq!(bin_status(&file, Some(&other)), BinStatus::Different);

        let missing = dir.path().join("missing");
        assert_eq!(bin_status(&missing, Some(&file)), BinStatus::Missing);
    }

    #[test]
    fn render_hooks() {
        let mut r = base_report(Ok(CloneProbe::Clone("clonefile")));
        r.hooks = vec![
            HookInfo {
                agent: "claude-code",
                config: PathBuf::from("/c.json"),
                binaries: vec![("/u/parry".to_string(), BinStatus::Different)],
            },
            HookInfo {
                agent: "cursor",
                config: PathBuf::from("/cur.json"),
                binaries: Vec::new(),
            },
        ];
        let text = render(&r);
        assert!(text.contains("DIFFERENT"));
        assert!(text.contains("Hook cursor: not installed"));
    }

    #[test]
    fn find_on_path_finds_first() {
        let first = tempfile::tempdir().unwrap();
        let second = tempfile::tempdir().unwrap();
        let file = second.path().join("parry");
        std::fs::write(&file, b"x").unwrap();
        let joined = std::env::join_paths([first.path(), second.path()]).unwrap();
        let found = find_on_path(&joined, "parry");
        assert_eq!(found, Some(file));
    }
}
