//! Global configuration: exclusion list and gc limits.
//!
//! Loaded from `<store>/config.json`. Missing or malformed files fall back to
//! defaults and never panic.

use std::path::Path;

use serde::{Deserialize, Serialize};

/// Default top-level names that are never snapshotted.
///
/// Matches SPEC.md section 5 step 2 exactly, plus `.parry.noindex`
/// (SPEC.md section 4: "always in the system exclusion list").
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".git",
    ".parry.noindex",
    ".agent-undo.noindex",
    "node_modules",
    ".venv",
    "venv",
    "target",
    "build",
    "dist",
    ".next",
    ".nuxt",
    ".turbo",
    "DerivedData",
    "Pods",
    ".gradle",
    "__pycache__",
    ".pytest_cache",
    ".mypy_cache",
];

fn default_keep() -> usize {
    200
}

fn default_alert_threshold() -> usize {
    10
}

fn default_max_age_hours() -> u64 {
    24
}

/// Global configuration stored in `<store>/config.json`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Config {
    #[serde(default)]
    pub exclude: Vec<String>,
    #[serde(default = "default_keep")]
    pub keep: usize,
    #[serde(default = "default_max_age_hours")]
    pub max_age_hours: u64,
    /// Post-command warning fires when at least this many files were deleted/changed.
    #[serde(default = "default_alert_threshold")]
    pub alert_threshold: usize,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            exclude: Vec::new(),
            keep: default_keep(),
            max_age_hours: default_max_age_hours(),
            alert_threshold: default_alert_threshold(),
        }
    }
}

impl Config {
    /// Loads `<store>/config.json`. Missing or malformed file yields defaults.
    pub fn load(store: &Path) -> Config {
        let path = store.join("config.json");
        match std::fs::read_to_string(&path) {
            Ok(contents) => serde_json::from_str::<Config>(&contents).unwrap_or_default(),
            Err(_) => Config::default(),
        }
    }
}

/// Returns true if `name` is a default exclusion or listed in `cfg.exclude`.
pub fn is_excluded(name: &str, cfg: &Config) -> bool {
    if DEFAULT_EXCLUDES.contains(&name) {
        return true;
    }
    cfg.exclude.iter().any(|e| e == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_excluded_git_is_true() {
        let cfg = Config::default();
        assert!(is_excluded(".git", &cfg));
    }

    #[test]
    fn is_excluded_env_is_false() {
        let cfg = Config::default();
        assert!(!is_excluded(".env", &cfg));
    }

    #[test]
    fn is_excluded_env_local_is_false() {
        let cfg = Config::default();
        assert!(!is_excluded(".env.local", &cfg));
    }

    #[test]
    fn is_excluded_node_modules_is_true() {
        let cfg = Config::default();
        assert!(is_excluded("node_modules", &cfg));
    }

    #[test]
    fn is_excluded_custom_entry() {
        let mut cfg = Config::default();
        cfg.exclude.push("my-cache".to_string());
        assert!(is_excluded("my-cache", &cfg));
        assert!(!is_excluded("other", &cfg));
    }

    #[test]
    fn config_default_values() {
        let cfg = Config::default();
        assert_eq!(cfg.keep, 200);
        assert_eq!(cfg.max_age_hours, 24);
        assert!(cfg.exclude.is_empty());
    }

    #[test]
    fn config_load_missing_file_returns_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        let cfg = Config::load(dir.path());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn config_load_bad_file_returns_default() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.json"), b"not json").expect("write");
        let cfg = Config::load(dir.path());
        assert_eq!(cfg, Config::default());
    }

    #[test]
    fn config_load_partial_file_uses_defaults() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("config.json"), br#"{"keep": 5}"#).expect("write");
        let cfg = Config::load(dir.path());
        assert_eq!(cfg.keep, 5);
        assert_eq!(cfg.max_age_hours, 24);
        assert!(cfg.exclude.is_empty());
    }

    #[test]
    fn config_load_full_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(
            dir.path().join("config.json"),
            br#"{"exclude":["foo"],"keep":10,"max_age_hours":48}"#,
        )
        .expect("write");
        let cfg = Config::load(dir.path());
        assert_eq!(cfg.exclude, vec!["foo".to_string()]);
        assert_eq!(cfg.keep, 10);
        assert_eq!(cfg.max_age_hours, 48);
    }
}
