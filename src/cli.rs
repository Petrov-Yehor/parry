use std::path::PathBuf;

use anyhow::{anyhow, bail, Context, Result};
use clap::{Parser, Subcommand};

use crate::adapter;
use crate::adapter::claude::{self, InstallOutcome};
use crate::backend::select;
use crate::core::alert;
use crate::core::brief;
use crate::core::checkpoint;
use crate::core::config::Config;
use crate::core::diff::{diff, ChangeKind};
use crate::core::gc;
use crate::core::journal;
use crate::core::model::Event;
use crate::core::restore::restore;
use crate::core::skip;
use crate::core::snapshot::{create_snapshot, read_meta};
use crate::core::store::{
    find_project_root, log_error, project_id, store_root, unsafe_root_reason, Project,
};
use crate::core::tombstone;

#[derive(Parser, Debug)]
#[command(
    name = "parry",
    version,
    about = "Parry: time machine for AI agent actions"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Called by the agent (reads JSON from stdin, always exits 0)
    Hook {
        #[arg(long)]
        agent: String,
        /// `pre` (default): snapshot before the command; `post`: warn after it
        #[arg(long, default_value = "pre")]
        event: String,
    },
    /// List recent snapshots of the project
    List {
        #[arg(long)]
        project: Option<PathBuf>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Machine-readable output (used by the menu-bar app)
        #[arg(long)]
        json: bool,
    },
    /// Show differences between a snapshot and the current disk state
    Diff {
        snapshot_id: String,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Restore the project (or selected paths) from a snapshot
    Restore {
        snapshot_id: String,
        paths: Vec<String>,
        /// Why it was rolled back (told to the agent once)
        #[arg(short = 'r', long)]
        reason: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Undo the last agent command: restore the latest snapshot (`~N` = N-th back; or only given paths)
    Undo {
        /// `~N` (optional, first) and/or relative paths to restore
        args: Vec<String>,
        /// Why it was rolled back (told to the agent once)
        #[arg(short = 'r', long)]
        reason: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Take a manual snapshot
    Snapshot {
        #[arg(short = 'm', long)]
        message: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Terminal UI: snapshots, changed files, line diff, undo / restore / checkpoint
    Ui {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Snapshot, run a command (aider, scripts, …), then warn if it did damage
    Wrap {
        #[arg(long)]
        project: Option<PathBuf>,
        /// The command and its arguments (after `--`)
        #[arg(required = true, trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Run a command in a copy-on-write sandbox of the project (macOS APFS);
    /// or `apply` / `discard` / `list`
    #[command(args_conflicts_with_subcommands = true)]
    Try {
        #[command(subcommand)]
        sub: Option<TryCmd>,
        #[arg(long)]
        project: Option<PathBuf>,
        /// The command and its arguments (after `--`)
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        command: Vec<String>,
    },
    /// Create a named checkpoint (or `list` / `rm <name>`)
    #[command(args_conflicts_with_subcommands = true)]
    Checkpoint {
        #[command(subcommand)]
        sub: Option<CheckpointCmd>,
        /// Name: 1-40 characters from a-z 0-9 . _ -
        name: Option<String>,
        #[arg(short = 'm', long)]
        message: Option<String>,
        /// Overwrite an existing checkpoint with the same name
        #[arg(long)]
        force: bool,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Restore the whole project to a named checkpoint
    Switch {
        name: String,
        /// Why it was rolled back (told to the agent once)
        #[arg(short = 'r', long)]
        reason: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Rollbacks remembered for the agent (`tombstones clear` deletes them)
    #[command(args_conflicts_with_subcommands = true)]
    Tombstones {
        #[command(subcommand)]
        sub: Option<TombstonesCmd>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Short hand-over text for another model: recent agent commands, changed files, rollbacks
    Brief {
        /// Start of the period: `~N` (N-th snapshot back)
        #[arg(long, conflicts_with = "minutes")]
        since: Option<String>,
        /// Start of the period: M minutes ago (default 30)
        #[arg(long)]
        minutes: Option<u64>,
        /// Machine-readable JSON
        #[arg(long)]
        json: bool,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Install the agent hook
    Install {
        target: String,
        #[arg(long)]
        settings: Option<PathBuf>,
        #[arg(long)]
        bin: Option<PathBuf>,
    },
    /// Uninstall the agent hook
    Uninstall {
        target: String,
        #[arg(long)]
        settings: Option<PathBuf>,
    },
    /// Garbage-collect old snapshots
    Gc {
        #[arg(long)]
        keep: Option<usize>,
        #[arg(long)]
        max_age: Option<u64>,
        /// Remove snapshots and journal lines older than this (e.g. 30d, 12h,
        /// 90m). Named checkpoints and the newest 5 snapshots are kept.
        /// Without it, journal lines older than 30d are compacted.
        #[arg(long, value_name = "AGE")]
        older_than: Option<String>,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Diagnose the installation
    Doctor {
        #[arg(long)]
        project: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TryCmd {
    /// Copy the sandbox's changes into the project (a pre-apply snapshot is taken first)
    Apply {
        id: String,
        /// Overwrite paths that were changed in the project meanwhile
        #[arg(long)]
        force: bool,
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Delete a sandbox
    Discard { id: String },
    /// List sandboxes
    List,
}

#[derive(Subcommand, Debug)]
pub enum CheckpointCmd {
    /// List checkpoints
    List {
        #[arg(long)]
        project: Option<PathBuf>,
    },
    /// Delete a checkpoint
    Rm {
        name: String,
        #[arg(long)]
        project: Option<PathBuf>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TombstonesCmd {
    /// Delete all remembered rollbacks
    Clear {
        #[arg(long)]
        project: Option<PathBuf>,
    },
}

pub fn run(cli: Cli) -> Result<()> {
    match cli.command {
        Command::Hook { .. } => Ok(()),
        Command::List {
            project,
            limit,
            json,
        } => {
            if json {
                cmd_list_json(project, limit)
            } else {
                cmd_list(project, limit)
            }
        }
        Command::Diff {
            snapshot_id,
            project,
        } => cmd_diff(snapshot_id, project),
        Command::Restore {
            snapshot_id,
            paths,
            reason,
            project,
        } => cmd_restore(snapshot_id, paths, reason, project),
        Command::Undo {
            args,
            reason,
            project,
        } => cmd_undo(args, reason, project),
        Command::Snapshot { message, project } => cmd_snapshot(message, project),
        Command::Wrap { project, command } => cmd_wrap(command, project),
        Command::Try {
            sub,
            project,
            command,
        } => match sub {
            Some(TryCmd::Apply { id, force, project }) => cmd_try_apply(&id, force, project),
            Some(TryCmd::Discard { id }) => cmd_try_discard(&id),
            Some(TryCmd::List) => cmd_try_list(),
            None => cmd_try_run(command, project),
        },
        Command::Ui { project } => crate::tui::view::run(&open_project(project)?),
        Command::Checkpoint {
            sub,
            name,
            message,
            force,
            project,
        } => cmd_checkpoint(sub, name, message, force, project),
        Command::Switch {
            name,
            reason,
            project,
        } => cmd_switch(name, reason, project),
        Command::Tombstones { sub, project } => cmd_tombstones(sub, project),
        Command::Brief {
            since,
            minutes,
            json,
            project,
        } => cmd_brief(since, minutes, json, project),
        Command::Install {
            target,
            settings,
            bin,
        } => cmd_install(target, settings, bin),
        Command::Uninstall { target, settings } => cmd_uninstall(target, settings),
        Command::Gc {
            keep,
            max_age,
            older_than,
            project,
        } => cmd_gc(keep, max_age, older_than, project),
        Command::Doctor { project } => cmd_doctor(project),
    }
}

fn open_project(project: Option<PathBuf>) -> Result<Project> {
    let cwd = match project {
        Some(p) => p,
        None => std::env::current_dir().context("cannot determine current directory")?,
    };
    let root = find_project_root(&cwd)?;
    Project::open(&root)
}

/// Minimum length of an ID prefix.
const MIN_PREFIX: usize = 4;

/// Parse `~N` (N >= 1).
fn parse_back(input: &str) -> Option<usize> {
    let n: usize = input.strip_prefix('~')?.parse().ok()?;
    (n >= 1).then_some(n)
}

/// Resolve `latest`, `~N` (N-th snapshot back, `pre-restore` ones skipped),
/// an exact ID, a checkpoint name, or a unique ID prefix (at least 4 characters).
fn resolve_snapshot_id(project: &Project, input: &str) -> Result<String> {
    let existing = gc::list_existing(project);
    if input == "latest" {
        return existing
            .into_iter()
            .next()
            .map(|m| m.id)
            .ok_or_else(|| anyhow!("no snapshots available"));
    }
    if input.starts_with('~') {
        let n =
            parse_back(input).ok_or_else(|| anyhow!("bad '{}': expected ~N with N >= 1", input))?;
        let total = existing
            .iter()
            .filter(|m| m.action != "pre-restore")
            .count();
        return existing
            .into_iter()
            .filter(|m| m.action != "pre-restore")
            .nth(n - 1)
            .map(|m| m.id)
            .ok_or_else(|| anyhow!("only {total} snapshot(s) available, cannot go back {n}"));
    }
    let meta_path = project.snapshots_dir().join(input).join("meta.json");
    if meta_path.exists() {
        return Ok(input.to_string());
    }
    if let Some(m) = checkpoint::find(project, input) {
        return Ok(m.id);
    }
    if input.chars().count() < MIN_PREFIX {
        bail!(
            "snapshot ID prefix '{}' is too short (minimum {} characters)",
            input,
            MIN_PREFIX
        );
    }
    let matches: Vec<String> = existing
        .into_iter()
        .map(|m| m.id)
        .filter(|id| id.starts_with(input))
        .collect();
    match matches.len() {
        0 => Err(anyhow!("no snapshot matches '{}'", input)),
        1 => Ok(matches.into_iter().next().unwrap()),
        _ => Err(anyhow!(
            "ambiguous snapshot prefix '{}': matches {}",
            input,
            matches.join(", ")
        )),
    }
}

fn cmd_undo(args: Vec<String>, reason: Option<String>, project: Option<PathBuf>) -> Result<()> {
    let project = open_project(project)?;
    let explicit = args.first().is_some_and(|f| f.starts_with('~'));
    let (spec, paths) = match args.split_first() {
        Some((first, rest)) if first.starts_with('~') => (first.clone(), rest.to_vec()),
        _ => ("~1".to_string(), args),
    };
    let skipped = skip::skipped_since_latest(&project);
    if let Some(last) = skipped.last() {
        let msg = format!(
            "Parry took NO snapshot before the last {} command(s): {}. Last one: `{}`.",
            skipped.len(),
            last.skipped.as_deref().unwrap_or("too large"),
            truncate_command(last.command.as_deref().unwrap_or(""), 80)
        );
        if !explicit {
            match resolve_snapshot_id(&project, "~1") {
                Ok(id) => bail!(
                    "{msg}\nThe newest snapshot {id} is older than these commands: rolling back to it also undoes them.\nTo do it anyway: parry undo ~1"
                ),
                Err(_) => bail!("{msg}\nThere is no snapshot to go back to. See `parry doctor`."),
            }
        }
        eprintln!("warning: {msg}");
    }
    let id = resolve_snapshot_id(&project, &spec)?;
    println!("Undoing to snapshot {id}");
    print_restore(&project, &id, &paths, reason)
}

fn print_restore(
    project: &Project,
    id: &str,
    paths: &[String],
    reason: Option<String>,
) -> Result<()> {
    let report = restore_and_remember(project, id, paths, reason)?;
    println!("Pre-restore snapshot: {}", report.pre_restore_id);
    println!("Restored: {} entries", report.restored.len());
    println!("Removed: {} entries", report.removed.len());
    for p in &report.restored {
        println!("  restored {p}");
    }
    for p in &report.removed {
        println!("  removed  {p}");
    }
    Ok(())
}

/// Restore and remember what was rolled back (negative memory). A failure to
/// record never fails the restore itself: a warning goes to stderr.
pub(crate) fn restore_and_remember(
    project: &Project,
    id: &str,
    paths: &[String],
    reason: Option<String>,
) -> Result<crate::core::restore::RestoreReport> {
    let (commands, changed) = rollback_facts(project, id, paths);
    let report = restore(project, id, paths)?;
    remember_rollback(project, id, commands, reason, changed);
    Ok(report)
}

/// Agent commands being undone and what they changed (computed BEFORE the restore).
fn rollback_facts(
    project: &Project,
    id: &str,
    paths: &[String],
) -> (Vec<String>, tombstone::Changed) {
    let commands = tombstone::commands_since(project, id);
    let changed = read_meta(project, id)
        .ok()
        .and_then(|m| diff(project, &m).ok())
        .map(|c| tombstone::count_changes(&c, paths))
        .unwrap_or_default();
    (commands, changed)
}

fn remember_rollback(
    project: &Project,
    id: &str,
    commands: Vec<String>,
    reason: Option<String>,
    changed: tombstone::Changed,
) {
    if commands.is_empty() && changed == tombstone::Changed::default() {
        return; // nothing was rolled back: nothing to tell the agent
    }
    if let Err(e) = tombstone::record(project, id, commands, reason, changed) {
        eprintln!("warning: could not record the rollback for the agent: {e:#}");
    }
}

/// True if the command's FIRST word is the parry binary (by name or by
/// current_exe path). The only place where the command text is inspected
/// (SPEC 3.1 exception): `parry undo` run by the agent must not snapshot the
/// already-broken state.
pub fn is_own_command(cmd: &str) -> bool {
    is_own_command_in(cmd, None)
}

/// True if the command, after stripping leading environment assignments,
/// `env` wrappers, `sh|bash|zsh -c "…"` wrappers and `cargo run` invocations,
/// runs the parry binary. `cwd` is used to decide whether a bare
/// `cargo run` targets this project (its `Cargo.toml` has `name = "parry-cli"`).
/// Chains (`a && parry`) are NOT own commands: only the first program counts.
pub fn is_own_command_in(cmd: &str, cwd: Option<&std::path::Path>) -> bool {
    let words = shell_words(cmd, 64);
    is_own_words(&words, cwd, 0)
}

/// Maximum recursion depth for `sh -c "…"` unwrapping.
const MAX_DEPTH: usize = 3;

fn is_own_words(words: &[String], cwd: Option<&std::path::Path>, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    let mut i = 0usize;
    // 1. Leading NAME=value assignments.
    while i < words.len() && is_env_assignment(&words[i]) {
        i += 1;
    }
    if i >= words.len() {
        return false;
    }
    // 2. `env` wrapper.
    if is_program(&words[i], "env") {
        i += 1;
        loop {
            if i >= words.len() {
                return false;
            }
            let w = &words[i];
            if w == "--" {
                i += 1;
                break;
            } else if w == "-u" {
                i += 2;
            } else if matches!(w.as_str(), "-i" | "-" | "--ignore-environment")
                || w.starts_with("--unset=")
                || is_env_assignment(w)
            {
                i += 1;
            } else {
                break;
            }
        }
        if i >= words.len() {
            return false;
        }
    }
    // 3. `sh|bash|zsh -c "…"` wrapper.
    if is_program(&words[i], "sh") || is_program(&words[i], "bash") || is_program(&words[i], "zsh")
    {
        if i + 1 < words.len() && matches!(words[i + 1].as_str(), "-c" | "-lc" | "-ec") {
            if i + 2 >= words.len() {
                return false;
            }
            let inner = shell_words(&words[i + 2], 64);
            return is_own_words(&inner, cwd, depth + 1);
        }
        return false;
    }
    // 4. `cargo run` wrapper.
    if is_program(&words[i], "cargo") {
        return is_own_cargo_run(&words[i + 1..], cwd);
    }
    // 5. The program itself.
    is_parry_program(&words[i])
}

fn is_env_assignment(word: &str) -> bool {
    let Some(eq) = word.find('=') else {
        return false;
    };
    let name = &word[..eq];
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn is_program(word: &str, name: &str) -> bool {
    if word == name {
        return true;
    }
    std::path::Path::new(word)
        .file_name()
        .and_then(|n| n.to_str())
        == Some(name)
}

fn is_parry_program(word: &str) -> bool {
    let path = std::path::Path::new(word);
    if path.file_name().and_then(|n| n.to_str()) == Some("parry") {
        return true;
    }
    match (std::env::current_exe(), std::fs::canonicalize(path)) {
        (Ok(exe), Ok(p)) => std::fs::canonicalize(exe).map(|e| e == p).unwrap_or(false),
        _ => false,
    }
}

fn is_own_cargo_run(args: &[String], cwd: Option<&std::path::Path>) -> bool {
    let mut i = 0usize;
    // Optional `+toolchain`.
    if i < args.len() && args[i].starts_with('+') {
        i += 1;
    }
    if i >= args.len() {
        return false;
    }
    if args[i] != "run" && args[i] != "r" {
        return false;
    }
    i += 1;
    // Only look at words before a standalone `--`.
    let end = args[i..]
        .iter()
        .position(|w| w == "--")
        .map(|p| i + p)
        .unwrap_or(args.len());
    let mut saw_bin = false;
    let mut saw_pkg = false;
    let mut j = i;
    while j < end {
        let w = &args[j];
        if w == "--bin" {
            if j + 1 >= end {
                return false;
            }
            if args[j + 1] != "parry" {
                return false;
            }
            saw_bin = true;
            j += 2;
        } else if let Some(v) = w.strip_prefix("--bin=") {
            if v != "parry" {
                return false;
            }
            saw_bin = true;
            j += 1;
        } else if w == "-p" || w == "--package" {
            if j + 1 >= end {
                return false;
            }
            if args[j + 1] != "parry-cli" {
                return false;
            }
            saw_pkg = true;
            j += 2;
        } else if let Some(v) = w.strip_prefix("--package=") {
            if v != "parry-cli" {
                return false;
            }
            saw_pkg = true;
            j += 1;
        } else {
            j += 1;
        }
    }
    if saw_bin || saw_pkg {
        return true;
    }
    let Some(dir) = cwd else {
        return false;
    };
    match std::fs::read_to_string(dir.join("Cargo.toml")) {
        Ok(text) => text.lines().any(|l| l.trim() == "name = \"parry-cli\""),
        Err(_) => false,
    }
}

/// Split the start of a shell command into words. Splits on ASCII whitespace,
/// honours single and double quotes (quotes removed, a quoted span may contain
/// spaces and is part of the current word), stops at the first unquoted `;`,
/// `&`, `|` or newline, and returns at most `max` words.
fn shell_words(s: &str, max: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' | '"' => {
                in_word = true;
                let quote = c;
                for q in chars.by_ref() {
                    if q == quote {
                        break;
                    }
                    cur.push(q);
                }
            }
            // `$(…)` / `…` stay inside the current word (spaces included).
            '$' if chars.peek() == Some(&'(') => {
                in_word = true;
                cur.push(c);
                let mut depth = 0usize;
                for q in chars.by_ref() {
                    cur.push(q);
                    match q {
                        '(' => depth += 1,
                        ')' if depth <= 1 => break,
                        ')' => depth -= 1,
                        _ => {}
                    }
                }
            }
            '`' => {
                in_word = true;
                cur.push(c);
                for q in chars.by_ref() {
                    cur.push(q);
                    if q == '`' {
                        break;
                    }
                }
            }
            ';' | '&' | '|' | '\n' => break,
            c if c.is_ascii_whitespace() => {
                if in_word {
                    out.push(std::mem::take(&mut cur));
                    in_word = false;
                    if out.len() >= max {
                        return out;
                    }
                }
            }
            _ => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word && out.len() < max {
        out.push(cur);
    }
    out
}

fn truncate_command(cmd: &str, max: usize) -> String {
    let cleaned: String = cmd
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    if cleaned.chars().count() <= max {
        cleaned
    } else {
        let mut out: String = cleaned.chars().take(max).collect();
        out.push('…');
        out
    }
}

/// `parry list --json`: newest first, the same rows as the table (snapshots
/// that still exist and NO SNAPSHOT lines). Stable field names for clients.
fn cmd_list_json(project: Option<PathBuf>, limit: usize) -> Result<()> {
    let project = open_project(project)?;
    let mut rows: Vec<serde_json::Value> = Vec::new();
    for entry in journal::read_all(&project)?.into_iter().rev() {
        if rows.len() >= limit {
            break;
        }
        if entry.skipped.is_some() {
            rows.push(serde_json::json!({
                "id": null, "ts": entry.ts, "agent": entry.agent, "action": entry.action,
                "command": entry.command, "name": null, "entries": 0, "duration_ms": null,
                "skipped": entry.skipped,
            }));
            continue;
        }
        let Ok(meta) = read_meta(&project, &entry.snapshot_id) else {
            continue; // removed by gc
        };
        rows.push(serde_json::json!({
            "id": meta.id, "ts": entry.ts, "agent": meta.agent, "action": meta.action,
            "command": meta.command, "name": meta.name, "entries": meta.entries.len(),
            "duration_ms": meta.duration_ms, "skipped": null,
        }));
    }
    println!(
        "{}",
        serde_json::json!({ "project": project.root.to_string_lossy(), "snapshots": rows })
    );
    Ok(())
}

fn cmd_list(project: Option<PathBuf>, limit: usize) -> Result<()> {
    let project = open_project(project)?;
    let entries = journal::read_all(&project)?;
    let mut rows: Vec<(String, String, String, String, String, usize, String)> = Vec::new();
    for entry in entries.into_iter().rev() {
        if let Some(why) = &entry.skipped {
            // v0.5: the command ran without a snapshot (project too large).
            rows.push((
                "-".to_string(),
                entry.ts.clone(),
                entry.agent.clone(),
                "NO SNAPSHOT".to_string(),
                "-".to_string(),
                0,
                truncate_command(
                    &format!("{} [{why}]", entry.command.as_deref().unwrap_or("")),
                    60,
                ),
            ));
            if rows.len() >= limit {
                break;
            }
            continue;
        }
        let meta_path = project
            .snapshots_dir()
            .join(&entry.snapshot_id)
            .join("meta.json");
        if !meta_path.exists() {
            continue;
        }
        let (ms, n_entries, name) = match read_meta(&project, &entry.snapshot_id) {
            Ok(m) => (m.duration_ms, m.entries.len(), m.name),
            Err(_) => (0, 0, None),
        };
        let ms = if ms == 0 {
            "<1".to_string()
        } else {
            ms.to_string()
        };
        let action = match name {
            Some(n) => format!("checkpoint:{n}"),
            None => entry.action.clone(),
        };
        rows.push((
            entry.snapshot_id.clone(),
            entry.ts.clone(),
            entry.agent.clone(),
            action,
            ms,
            n_entries,
            truncate_command(entry.command.as_deref().unwrap_or(""), 60),
        ));
        if rows.len() >= limit {
            break;
        }
    }
    if rows.is_empty() {
        println!("No snapshots.");
        return Ok(());
    }
    let id_w = rows.iter().map(|r| r.0.len()).max().unwrap_or(2).max(2);
    let time_w = rows.iter().map(|r| r.1.len()).max().unwrap_or(4).max(4);
    let agent_w = rows.iter().map(|r| r.2.len()).max().unwrap_or(5).max(5);
    let action_w = rows.iter().map(|r| r.3.len()).max().unwrap_or(6).max(6);
    let ms_w = rows.iter().map(|r| r.4.len()).max().unwrap_or(2).max(2);
    println!(
        "{:<id_w$}  {:<time_w$}  {:<agent_w$}  {:<action_w$}  {:>ms_w$}  {:>7}  COMMAND",
        "ID",
        "TIME",
        "AGENT",
        "ACTION",
        "MS",
        "ENTRIES",
        id_w = id_w,
        time_w = time_w,
        agent_w = agent_w,
        action_w = action_w,
        ms_w = ms_w,
    );
    for (id, ts, agent, action, ms, n, cmd) in rows {
        println!(
            "{:<id_w$}  {:<time_w$}  {:<agent_w$}  {:<action_w$}  {:>ms_w$}  {:>7}  {}",
            id,
            ts,
            agent,
            action,
            ms,
            n,
            cmd,
            id_w = id_w,
            time_w = time_w,
            agent_w = agent_w,
            action_w = action_w,
            ms_w = ms_w,
        );
    }
    Ok(())
}

fn cmd_diff(snapshot_id: String, project: Option<PathBuf>) -> Result<()> {
    let project = open_project(project)?;
    let id = resolve_snapshot_id(&project, &snapshot_id)?;
    let meta = read_meta(&project, &id)?;
    let changes = diff(&project, &meta)?;
    if changes.is_empty() {
        println!("No changes.");
        return Ok(());
    }
    let mut added = 0usize;
    let mut modified = 0usize;
    let mut deleted = 0usize;
    for change in &changes {
        let (tag, path) = match change.kind {
            ChangeKind::Added => {
                added += 1;
                ("A", &change.path)
            }
            ChangeKind::Modified => {
                modified += 1;
                ("M", &change.path)
            }
            ChangeKind::Deleted => {
                deleted += 1;
                ("D", &change.path)
            }
        };
        println!("{} {}", tag, path);
    }
    println!(
        "{} added, {} modified, {} deleted",
        added, modified, deleted
    );
    Ok(())
}

fn cmd_restore(
    snapshot_id: String,
    paths: Vec<String>,
    reason: Option<String>,
    project: Option<PathBuf>,
) -> Result<()> {
    let project = open_project(project)?;
    let id = resolve_snapshot_id(&project, &snapshot_id)?;
    print_restore(&project, &id, &paths, reason)
}

fn cmd_snapshot(message: Option<String>, project: Option<PathBuf>) -> Result<()> {
    let project = open_project(project)?;
    let ev = Event {
        cwd: project.root.clone(),
        agent: "manual".to_string(),
        session_id: None,
        action: "manual".to_string(),
        command: message,
        name: None,
    };
    let meta = create_snapshot(&project, &ev)?;
    let backend = select(&project.root);
    println!(
        "Snapshot {} ({} entries, {} ms, backend {})",
        meta.id,
        meta.entries.len(),
        meta.duration_ms,
        backend.name()
    );
    Ok(())
}

/// `parry wrap -- cmd args…`: snapshot (agent `wrap:<program>`), run the command
/// with inherited stdin/stdout/stderr, then the same quick check as the post hook.
/// Parry problems never stop the command: they are reported on stderr. Exits with
/// the command's exit code (128 + signal if it was killed by a signal).
fn cmd_wrap(command: Vec<String>, project: Option<PathBuf>) -> Result<()> {
    let (program, args) = command
        .split_first()
        .ok_or_else(|| anyhow!("missing command after --"))?;
    let program_name = std::path::Path::new(program)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| program.clone());
    let snapshot = match open_project(project).and_then(|p| {
        if let Some(reason) = unsafe_root_reason(&p.root) {
            bail!("refusing to snapshot: {reason}");
        }
        let ev = Event {
            cwd: p.root.clone(),
            agent: format!("wrap:{program_name}"),
            session_id: None,
            action: "bash".to_string(),
            command: Some(command.join(" ")),
            name: None,
        };
        let meta = create_snapshot(&p, &ev)?;
        Ok((p, meta))
    }) {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!("parry: no snapshot taken ({e:#}); running the command anyway");
            None
        }
    };
    let status = std::process::Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("cannot run {program}"))?;
    if let Some((p, meta)) = snapshot {
        if let Some(summary) = alert::quick_check(&p, &meta, alert::DEFAULT_BUDGET) {
            if let Some(msg) = alert::warning(&summary, &Config::load(&p.store)) {
                eprintln!("{msg}");
            }
        }
    }
    std::process::exit(exit_code(&status));
}

fn cmd_try_run(command: Vec<String>, project: Option<PathBuf>) -> Result<()> {
    use crate::core::trial;
    if command.is_empty() {
        bail!("usage: parry try -- <command> [args...]");
    }
    let cwd = std::env::current_dir().context("current dir")?;
    let project = open_project(project)?;
    if let Some(r) = unsafe_root_reason(&project.root) {
        bail!("refusing to clone {}: {r}", project.root.display());
    }
    let cwd_rel = cwd
        .canonicalize()
        .ok()
        .and_then(|c| {
            c.strip_prefix(&project.root)
                .ok()
                .map(|r| r.to_string_lossy().replace('\\', "/"))
        })
        .unwrap_or_default();
    let meta = trial::create(&project.store, &project.root, &cwd_rel, &command.join(" "))?;
    let tree = trial::tree_dir(&trial::try_dir(&project.store, &meta.id)?);
    let run_dir = if cwd_rel.is_empty() {
        tree.clone()
    } else {
        tree.join(&cwd_rel)
    };
    let id = meta.id.clone();
    eprintln!(
        "parry try {id}: sandbox cloned in {} ms: {}",
        meta.clone_ms,
        run_dir.display()
    );
    let code = match std::process::Command::new(&command[0])
        .args(&command[1..])
        .current_dir(&run_dir)
        .status()
    {
        Ok(status) => exit_code(&status),
        Err(e) => {
            eprintln!("parry try: cannot run '{}': {e}", command[0]);
            127
        }
    };
    let mut meta = meta;
    meta.exit_code = Some(code);
    let _ = trial::write_meta(&project.store, &meta);

    // stdout belongs to the command: parry reports on stderr.
    let changes = trial::changes(&project.store, &id).unwrap_or_default();
    if changes.is_empty() {
        eprintln!("parry try {id}: no changes (exit code {code})");
    } else {
        eprintln!(
            "parry try {id}: {} change(s) (exit code {code}):",
            changes.len()
        );
        for c in changes.iter().take(50) {
            let k = match c.kind {
                ChangeKind::Added => "A",
                ChangeKind::Modified => "M",
                ChangeKind::Deleted => "D",
            };
            eprintln!("  {k} {}", c.path);
        }
        if changes.len() > 50 {
            eprintln!("  … and {} more", changes.len() - 50);
        }
    }
    eprintln!("Apply: parry try apply {id}    Discard: parry try discard {id}");
    std::process::exit(code);
}

fn cmd_try_apply(id: &str, force: bool, project: Option<PathBuf>) -> Result<()> {
    let project = open_project(project)?;
    let report = crate::core::trial::apply(&project, id, force)?;
    if report.written.is_empty() && report.removed.is_empty() {
        println!("Nothing to apply.");
        return Ok(());
    }
    println!("Pre-apply snapshot: {}", report.pre_apply_id);
    println!("Written: {}", report.written.len());
    for p in &report.written {
        println!("  written {p}");
    }
    println!("Removed: {}", report.removed.len());
    for p in &report.removed {
        println!("  removed {p}");
    }
    println!("Undo with: parry undo");
    Ok(())
}

fn cmd_try_discard(id: &str) -> Result<()> {
    crate::core::trial::discard(&store_root(), id)?;
    println!("Discarded {id}");
    Ok(())
}

fn cmd_try_list() -> Result<()> {
    let list = crate::core::trial::list(&store_root());
    if list.is_empty() {
        println!("No sandboxes.");
        return Ok(());
    }
    for m in list {
        println!(
            "{}  {}  exit={}  {}  {}",
            m.id,
            m.created_at,
            m.exit_code
                .map(|c| c.to_string())
                .unwrap_or_else(|| "-".to_string()),
            m.project_root,
            truncate_command(&m.command, 60)
        );
    }
    Ok(())
}

fn exit_code(status: &std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(sig) = status.signal() {
            return 128 + sig;
        }
    }
    1
}

fn cmd_checkpoint(
    sub: Option<CheckpointCmd>,
    name: Option<String>,
    message: Option<String>,
    force: bool,
    project: Option<PathBuf>,
) -> Result<()> {
    match sub {
        Some(CheckpointCmd::List { project }) => {
            let project = open_project(project)?;
            let items = checkpoint::list(&project);
            if items.is_empty() {
                println!("No checkpoints.");
                return Ok(());
            }
            let rows: Vec<(String, String, usize, String)> = items
                .into_iter()
                .map(|m| {
                    let name = m.name.clone().unwrap_or_default();
                    let note = truncate_command(m.command.as_deref().unwrap_or(""), 60);
                    (name, m.created_at, m.entries.len(), note)
                })
                .collect();
            let name_w = rows.iter().map(|r| r.0.len()).max().unwrap_or(4).max(4);
            let time_w = rows.iter().map(|r| r.1.len()).max().unwrap_or(4).max(4);
            let entries_w = rows
                .iter()
                .map(|r| r.2.to_string().len())
                .max()
                .unwrap_or(7)
                .max(7);
            println!(
                "{:<name_w$}  {:<time_w$}  {:>entries_w$}  NOTE",
                "NAME",
                "TIME",
                "ENTRIES",
                name_w = name_w,
                time_w = time_w,
                entries_w = entries_w,
            );
            for (name, time, entries, note) in rows {
                println!(
                    "{:<name_w$}  {:<time_w$}  {:>entries_w$}  {}",
                    name,
                    time,
                    entries,
                    note,
                    name_w = name_w,
                    time_w = time_w,
                    entries_w = entries_w,
                );
            }
            Ok(())
        }
        Some(CheckpointCmd::Rm { name, project }) => {
            let project = open_project(project)?;
            checkpoint::remove(&project, &name)?;
            println!("Removed checkpoint {name}");
            Ok(())
        }
        None => {
            let name = match name {
                Some(n) => n,
                None => bail!(
                    "missing checkpoint name (usage: parry checkpoint <NAME> [-m NOTE] | list | rm <NAME>)"
                ),
            };
            let project = open_project(project)?;
            let meta = checkpoint::create(&project, &name, message, force)?;
            println!(
                "Checkpoint {name} saved: snapshot {} ({} entries, {} ms)",
                meta.id,
                meta.entries.len(),
                meta.duration_ms
            );
            Ok(())
        }
    }
}

fn cmd_switch(name: String, reason: Option<String>, project: Option<PathBuf>) -> Result<()> {
    let project = open_project(project)?;
    let facts = checkpoint::find(&project, &name).map(|m| {
        let f = rollback_facts(&project, &m.id, &[]);
        (m.id, f)
    });
    let r = checkpoint::switch(&project, &name)?;
    if let Some((id, (commands, changed))) = facts {
        remember_rollback(&project, &id, commands, reason, changed);
    }
    if let Some(auto) = &r.auto_saved {
        println!("Current state was not in any checkpoint; saved it as checkpoint {auto}");
    }
    println!("Switched to checkpoint {name} (snapshot {})", r.target_id);
    println!("Pre-restore snapshot: {}", r.restore.pre_restore_id);
    println!("Restored: {} entries", r.restore.restored.len());
    println!("Removed: {} entries", r.restore.removed.len());
    Ok(())
}

fn cmd_brief(
    since: Option<String>,
    minutes: Option<u64>,
    json: bool,
    project: Option<PathBuf>,
) -> Result<()> {
    let project = open_project(project)?;
    let (start, base) = match since {
        Some(spec) => {
            if !spec.starts_with('~') {
                bail!("--since expects ~N (N-th snapshot back)");
            }
            let id = resolve_snapshot_id(&project, &spec)?;
            let meta = read_meta(&project, &id)?;
            let start = chrono::DateTime::parse_from_rfc3339(&meta.created_at)
                .map(|t| t.with_timezone(&chrono::Utc))
                .with_context(|| format!("bad created_at in snapshot {id}"))?;
            (start, Some(meta))
        }
        None => {
            let m = minutes.unwrap_or(30).min(10_000_000) as i64;
            let start = chrono::Utc::now() - chrono::Duration::minutes(m);
            (start, brief::base_for(&project, start))
        }
    };
    let b = brief::build(&project, start, base.as_ref());
    if json {
        println!("{}", brief::render_json(&b));
    } else {
        println!("{}", brief::render_text(&b));
    }
    Ok(())
}

fn cmd_tombstones(sub: Option<TombstonesCmd>, project: Option<PathBuf>) -> Result<()> {
    if let Some(TombstonesCmd::Clear { project }) = sub {
        let project = open_project(project)?;
        let n = tombstone::clear(&project)?;
        println!("Removed {n} rollback record(s)");
        return Ok(());
    }
    let project = open_project(project)?;
    let items = tombstone::read_all(&project);
    if items.is_empty() {
        println!("No rollbacks recorded.");
        return Ok(());
    }
    for t in items {
        let cmds = if t.commands.is_empty() {
            "(no agent commands)".to_string()
        } else {
            crate::core::redact::sanitize_command(&t.commands.join(" ; "), 100)
        };
        let reason = t
            .reason
            .as_deref()
            .map(|r| format!("  reason: \"{r}\""))
            .unwrap_or_default();
        println!(
            "{}  to {}  -{} ~{} +{}  {}{}",
            t.ts, t.undone_to, t.changed.deleted, t.changed.modified, t.changed.added, cmds, reason
        );
    }
    Ok(())
}

const TARGETS: &str = "claude-code, cursor, gemini, codex";

fn unsupported_target(target: &str) -> anyhow::Error {
    anyhow!("unsupported target '{target}' (supported: {TARGETS}; for other tools use `parry wrap -- <command>`)")
}

fn cmd_install(target: String, settings: Option<PathBuf>, bin: Option<PathBuf>) -> Result<()> {
    let bin_path = match bin {
        Some(p) => p,
        None => std::env::current_exe()
            .context("cannot determine current executable path")?
            .canonicalize()
            .context("cannot canonicalize current executable path")?,
    };
    let (settings_path, outcome) = match target.as_str() {
        "claude-code" => {
            let p = settings.unwrap_or_else(claude::default_settings_path);
            let o = claude::install(&p, &bin_path)?;
            (p, o)
        }
        "cursor" => {
            let p = settings.unwrap_or_else(adapter::cursor::default_path);
            let o = adapter::cursor::install(&p, &bin_path)?;
            (p, o)
        }
        "gemini" => {
            let p = settings.unwrap_or_else(adapter::gemini::default_path);
            let o = adapter::gemini::install(&p, &bin_path)?;
            (p, o)
        }
        "codex" => {
            let p = settings.unwrap_or_else(adapter::codex::default_path);
            let o = adapter::codex::install(&p, &bin_path)?;
            (p, o)
        }
        other => return Err(unsupported_target(other)),
    };
    let label = match outcome {
        InstallOutcome::Installed => "Installed",
        InstallOutcome::Updated => "Updated",
        InstallOutcome::AlreadyInstalled => "Already installed",
    };
    println!("{}: {}", label, settings_path.display());
    match target.as_str() {
        "codex" => println!("Codex runs user hooks only after you review and trust them: open Codex and run /hooks."),
        "gemini" => println!("Gemini CLI asks before running new hooks; check them with /hooks in Gemini CLI."),
        _ => {}
    }
    if target == "claude-code" && claude::install_command(&settings_path, &bin_path)? {
        println!(
            "Installed /parry command: {}",
            claude::command_path(&settings_path).display()
        );
    }
    Ok(())
}

fn cmd_uninstall(target: String, settings: Option<PathBuf>) -> Result<()> {
    let other = match target.as_str() {
        "claude-code" => None,
        "cursor" => {
            let p = settings
                .clone()
                .unwrap_or_else(adapter::cursor::default_path);
            Some((adapter::cursor::uninstall(&p)?, p))
        }
        "gemini" => {
            let p = settings
                .clone()
                .unwrap_or_else(adapter::gemini::default_path);
            Some((adapter::gemini::uninstall(&p)?, p))
        }
        "codex" => {
            let p = settings
                .clone()
                .unwrap_or_else(adapter::codex::default_path);
            Some((adapter::codex::uninstall(&p)?, p))
        }
        other => return Err(unsupported_target(other)),
    };
    if let Some((removed, p)) = other {
        if removed {
            println!("Removed: {}", p.display());
        } else {
            println!("Nothing to remove: {}", p.display());
        }
        return Ok(());
    }
    let settings_path = settings.unwrap_or_else(claude::default_settings_path);
    let removed = claude::uninstall(&settings_path)?;
    if claude::uninstall_command(&settings_path)? {
        println!(
            "Removed /parry command: {}",
            claude::command_path(&settings_path).display()
        );
    }
    if removed {
        println!("Removed: {}", settings_path.display());
    } else {
        println!("Nothing to remove: {}", settings_path.display());
    }
    Ok(())
}

fn cmd_gc(
    keep: Option<usize>,
    max_age: Option<u64>,
    older_than: Option<String>,
    project: Option<PathBuf>,
) -> Result<()> {
    let older_ms = match older_than.as_deref() {
        Some(t) => Some(gc::parse_age(t).ok_or_else(|| {
            anyhow!("bad --older-than '{t}': expected a number with d, h or m (e.g. 30d)")
        })?),
        None => None,
    };
    let project = open_project(project)?;
    let cfg = Config::load(&project.store);
    let snapshot_age_ms = match (older_ms, max_age) {
        (Some(ms), _) => ms,
        (None, h) => h.unwrap_or(cfg.max_age_hours).saturating_mul(3_600_000),
    };
    let journal_ms = older_ms.unwrap_or(gc::JOURNAL_DAYS_DEFAULT * 86_400_000);
    let report = gc::gc_with(
        &project,
        keep.unwrap_or(cfg.keep),
        snapshot_age_ms,
        journal_ms,
    )?;
    if report.skipped_locked {
        println!("Skipped: project is locked");
    } else {
        println!(
            "Removed {}, kept {}; journal lines removed {}",
            report.removed, report.kept, report.journal_removed
        );
    }
    Ok(())
}

fn cmd_doctor(project: Option<PathBuf>) -> Result<()> {
    use crate::core::doctor;
    let store = store_root();
    let writable = std::fs::create_dir_all(&store).is_ok() && {
        crate::core::store::make_private(&store);
        let probe = store.join(format!(".parry-doctor-{}", std::process::id()));
        let ok = std::fs::write(&probe, b"ok").is_ok();
        let _ = std::fs::remove_file(&probe);
        ok
    };
    #[cfg(unix)]
    let store_mode = {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(&store)
            .ok()
            .map(|m| m.permissions().mode() & 0o777)
    };
    #[cfg(not(unix))]
    let store_mode = None;

    let cwd = match project {
        Some(p) => p,
        None => std::env::current_dir().context("current dir")?,
    };
    let root = find_project_root(&cwd).ok();
    #[cfg(target_os = "macos")]
    let fs_type = root
        .as_deref()
        .and_then(|r| crate::backend::apfs::fs_type_name(r).ok());
    #[cfg(not(target_os = "macos"))]
    let fs_type: Option<String> = None;
    // Real trial clone from the project into the store (not a guess by FS name).
    let probe = match &root {
        None => Err("not inside a project".to_string()),
        Some(r) => match unsafe_root_reason(r) {
            Some(reason) => Err(format!("this folder is never snapshotted: {reason}")),
            None => crate::backend::probe_clone(r, &store).map_err(|e| e.to_string()),
        },
    };
    let exe = std::env::current_exe().ok();
    let path_parry = std::env::var_os("PATH")
        .and_then(|p| doctor::find_on_path(&p, "parry"))
        .map(|p| {
            let st = doctor::bin_status(&p, exe.as_deref());
            (p, st)
        });
    let cargo_bin_on_path = match (std::env::var_os("PATH"), dirs::home_dir()) {
        (Some(p), Some(h)) => std::env::split_paths(&p).any(|d| d == h.join(".cargo").join("bin")),
        _ => false,
    };
    let report = doctor::Report {
        version: env!("CARGO_PKG_VERSION").to_string(),
        store: store.clone(),
        store_mode,
        store_writable: writable,
        project_root: root.clone(),
        fs_type,
        probe,
        hooks: doctor::collect_hooks(),
        path_parry,
        cargo_bin_on_path,
    };
    print!("{}", doctor::render(&report));

    // Existing project only: doctor must not create one in the store.
    if let Some(r) = &root {
        if store.join("projects").join(project_id(r)).is_dir() {
            let p = Project::open_in(&store, r)?;
            println!("Snapshots: {}", gc::list_existing(&p).len());
        } else {
            println!("Snapshots: 0 (no history for this project yet)");
        }
    }
    println!(
        "Claude Code /parry command: {}",
        if claude::command_installed(&claude::default_settings_path()) {
            "yes"
        } else {
            "no"
        }
    );
    Ok(())
}

pub fn run_hook(agent: &str, event: &str, stdin_text: &str) {
    // Some agents need a JSON answer from the pre hook no matter what
    // happened (Cursor blocks the command on missing/invalid JSON).
    let answer = if event == "pre" {
        adapter::by_name(agent).and_then(|a| a.pre_hook_stdout())
    } else {
        None
    };
    run_hook_inner(agent, event, stdin_text);
    if let Some(a) = answer {
        println!("{a}");
    }
}

fn run_hook_inner(agent: &str, event: &str, stdin_text: &str) {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match event {
        "post" => try_post_hook(agent, stdin_text),
        "prompt" => try_prompt_hook(agent, stdin_text),
        _ => try_hook(agent, stdin_text),
    }));
    match result {
        Ok(Ok(())) => {}
        Ok(Err(e)) => {
            log_error(&store_root(), &format!("hook error: {:#}", e));
        }
        Err(_) => {
            log_error(&store_root(), "hook error: panic");
        }
    }
}

/// PostToolUse: warn (JSON `systemMessage` on stdout) if the command did a lot
/// of damage. Silent on any doubt (no link, over budget, errors -> log).
fn try_post_hook(agent: &str, stdin_text: &str) -> Result<()> {
    if agent != "claude-code" {
        return Err(anyhow!("unknown agent '{}'", agent));
    }
    let Some(tid) = claude::tool_use_id(stdin_text) else {
        return Ok(());
    };
    let root = find_project_root(&claude::payload_cwd(stdin_text)?)?;
    let project = Project::open(&root)?;
    let Some(snapshot_id) = alert::take(&project, &tid) else {
        return Ok(());
    };
    let meta = read_meta(&project, &snapshot_id)?;
    let budget = std::env::var("PARRY_ALERT_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map(std::time::Duration::from_millis)
        .unwrap_or(alert::DEFAULT_BUDGET);
    let Some(summary) = alert::quick_check(&project, &meta, budget) else {
        return Ok(());
    };
    if let Some(msg) = alert::warning(&summary, &Config::load(&project.store)) {
        println!("{}", serde_json::json!({ "systemMessage": msg }));
    }
    Ok(())
}

/// UserPromptSubmit: tell the agent, once, what the user rolled back.
/// Prints `{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"..."}}`
/// only when there is something to say.
fn try_prompt_hook(agent: &str, stdin_text: &str) -> Result<()> {
    if agent != "claude-code" {
        return Err(anyhow!("unknown agent '{}'", agent));
    }
    let root = find_project_root(&claude::payload_cwd(stdin_text)?)?;
    let store = store_root();
    // Never create a project just to say nothing.
    let records = store
        .join("projects")
        .join(project_id(&root))
        .join("tombstones.jsonl");
    if !records.exists() {
        return Ok(());
    }
    let project = Project::open_in(&store, &root)?;
    let items = tombstone::take_fresh(
        &project,
        chrono::Utc::now(),
        std::time::Duration::from_secs(2 * 3600),
        3,
    );
    if let Some(text) = tombstone::context_text(&items) {
        println!(
            "{}",
            serde_json::json!({
                "hookSpecificOutput": {
                    "hookEventName": "UserPromptSubmit",
                    "additionalContext": text
                }
            })
        );
    }
    Ok(())
}

/// Snapshot for the pre hook. Test/debug overrides: `PARRY_BACKEND=copy`
/// forces the copy (reflink-or-copy) backend, `PARRY_MAX_FILES=N` lowers its
/// file limit (default 20 000).
fn hook_snapshot(project: &Project, ev: &Event) -> Result<crate::core::model::SnapshotMeta> {
    use crate::backend::reflink::{Limits, ReflinkBackend};
    use crate::core::snapshot::{create_snapshot_with, SnapshotOptions};
    let max_files = std::env::var("PARRY_MAX_FILES")
        .ok()
        .and_then(|v| v.parse::<u64>().ok());
    let opts = SnapshotOptions {
        limits: max_files.map(|n| Limits {
            max_files: n,
            ..Default::default()
        }),
        ..Default::default()
    };
    if std::env::var("PARRY_BACKEND").is_ok_and(|v| v == "copy") {
        return create_snapshot_with(project, ev, &ReflinkBackend, &opts);
    }
    create_snapshot_with(project, ev, &*select(&project.root), &opts)
}

fn try_hook(agent: &str, stdin_text: &str) -> Result<()> {
    let adapter = adapter::by_name(agent).ok_or_else(|| anyhow!("unknown agent '{}'", agent))?;
    let ev = adapter.parse_event(stdin_text)?;
    if ev
        .command
        .as_deref()
        .is_some_and(|c| is_own_command_in(c, Some(&ev.cwd)))
    {
        return Ok(());
    }
    let root = find_project_root(&ev.cwd)?;

    if let Some(reason) = unsafe_root_reason(&root) {
        return Err(anyhow!("refusing to snapshot: {reason}"));
    }

    let project = Project::open(&root)?;
    let meta = match hook_snapshot(&project, &ev) {
        Ok(m) => m,
        Err(e) if skip::is_too_large(&e) => {
            // Not silent: one warning per session + a journal line, so that
            // `parry undo` can say honestly that there is no snapshot.
            let cause = e.root_cause().to_string();
            let detail = cause
                .strip_prefix("reflink snapshot limit exceeded: ")
                .unwrap_or(&cause);
            skip::record(&project, &ev, detail)?;
            if skip::should_warn(&project, ev.session_id.as_deref()) {
                let text = skip::warning_text(detail);
                if agent == "claude-code" {
                    println!("{}", serde_json::json!({ "systemMessage": text }));
                } else {
                    eprintln!("{text}");
                }
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    };
    if let Some(tid) = claude::tool_use_id(stdin_text) {
        if let Err(e) = alert::remember(&project, &tid, &meta.id) {
            log_error(
                &project.store,
                &format!("hook: cannot link tool_use_id: {e:#}"),
            );
        }
    }

    let count = journal::read_all(&project)?.len();
    if count > 0 && count.is_multiple_of(20) {
        if let Ok(exe) = std::env::current_exe() {
            let _ = std::process::Command::new(exe)
                .arg("gc")
                .arg("--project")
                .arg(&root)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::reflink::ReflinkBackend;
    use crate::core::snapshot::create_snapshot_with;
    use tempfile::tempdir;

    #[test]
    fn truncate_short_command_unchanged() {
        assert_eq!(truncate_command("ls -la", 60), "ls -la");
    }

    #[test]
    fn truncate_long_command_adds_ellipsis() {
        let long = "a".repeat(100);
        let out = truncate_command(&long, 10);
        assert_eq!(out.chars().count(), 11);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn truncate_replaces_newlines() {
        assert_eq!(truncate_command("a\nb\r\nc", 60), "a b  c");
    }

    fn make_project_with_snapshots(n: usize) -> (tempfile::TempDir, tempfile::TempDir, Project) {
        let store = tempdir().unwrap();
        let root = tempdir().unwrap();
        std::fs::write(root.path().join("a.txt"), b"hello").unwrap();
        let project = Project::open_in(store.path(), root.path()).unwrap();
        for _ in 0..n {
            let ev = Event {
                cwd: project.root.clone(),
                agent: "test".to_string(),
                session_id: None,
                action: "test".to_string(),
                command: None,
                name: None,
            };
            create_snapshot_with(&project, &ev, &ReflinkBackend, &Default::default()).unwrap();
        }
        (store, root, project)
    }

    #[test]
    fn resolve_exact_id() {
        let (_s, _r, project) = make_project_with_snapshots(1);
        let id = gc::list_existing(&project)[0].id.clone();
        assert_eq!(resolve_snapshot_id(&project, &id).unwrap(), id);
    }

    #[test]
    fn resolve_prefix_unique() {
        let (_s, _r, project) = make_project_with_snapshots(1);
        let id = gc::list_existing(&project)[0].id.clone();
        assert_eq!(
            resolve_snapshot_id(&project, &id[..id.len() - 1]).unwrap(),
            id
        );
    }

    #[test]
    fn resolve_ambiguous_prefix_errors() {
        let (_s, _r, project) = make_project_with_snapshots(2);
        // Ids share the leading digits of the epoch-ms timestamp.
        assert!(resolve_snapshot_id(&project, "1").is_err());
    }

    #[test]
    fn resolve_latest() {
        let (_s, _r, project) = make_project_with_snapshots(2);
        let newest = gc::list_existing(&project)[0].id.clone();
        assert_eq!(resolve_snapshot_id(&project, "latest").unwrap(), newest);
    }

    #[test]
    fn resolve_missing_errors() {
        let (_s, _r, project) = make_project_with_snapshots(1);
        assert!(resolve_snapshot_id(&project, "zzzzzzzz").is_err());
    }
}

#[cfg(test)]
mod v02_tests {
    use super::*;

    #[test]
    fn own_command_detection_is_first_word_only() {
        assert!(is_own_command("parry undo"));
        assert!(is_own_command("  /usr/local/bin/parry restore x"));
        assert!(is_own_command("\"/a b/parry\" undo"));
        assert!(!is_own_command("ls && parry undo"));
        assert!(is_own_command("PARRY_STORE=x parry undo"));
        assert!(!is_own_command("echo parry"));
        assert!(!is_own_command("parryx undo"));
        assert!(!is_own_command(""));
    }

    #[test]
    fn parse_back_accepts_only_positive_n() {
        assert_eq!(parse_back("~1"), Some(1));
        assert_eq!(parse_back("~12"), Some(12));
        assert_eq!(parse_back("~0"), None);
        assert_eq!(parse_back("~x"), None);
        assert_eq!(parse_back("3"), None);
    }

    #[test]
    fn own_command_variants() {
        // true
        assert!(is_own_command(
            "PARRY_STORE=$(mktemp -d) target/release/parry --help"
        ));
        assert!(is_own_command(
            "A=1 B='x y' /Users/me/proj/target/release/parry list"
        ));
        assert!(is_own_command("env PARRY_STORE=/tmp/s parry undo"));
        assert!(is_own_command("env -i HOME=/h ./target/debug/parry list"));
        assert!(is_own_command("/usr/bin/env -u FOO parry list"));
        assert!(is_own_command("sh -c 'parry undo -r test'"));
        assert!(is_own_command("bash -lc \"PARRY_STORE=x parry list\""));
        assert!(is_own_command("cargo run --bin parry -- undo"));
        assert!(is_own_command(
            "cargo +1.88 run --release --bin=parry -- list"
        ));
        assert!(is_own_command("cargo r -p parry-cli -- list"));
        // false
        assert!(!is_own_command("cargo run -- undo"));
        assert!(!is_own_command("cargo run --bin other -- parry"));
        assert!(!is_own_command(
            "cargo build && ./target/release/parry list"
        ));
        assert!(!is_own_command("env rm -rf src"));
        assert!(!is_own_command("sh -c 'rm -rf src && parry undo'"));
        assert!(!is_own_command("X=1 rm parry"));
        assert!(!is_own_command("sh -c"));
    }

    #[test]
    fn own_command_cargo_run_in_parry_repo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("Cargo.toml"),
            "[package]\nname = \"parry-cli\"\n",
        )
        .unwrap();
        assert!(is_own_command_in("cargo run -- undo", Some(dir.path())));

        let other = tempfile::tempdir().unwrap();
        std::fs::write(
            other.path().join("Cargo.toml"),
            "[package]\nname = \"other\"\n",
        )
        .unwrap();
        assert!(!is_own_command_in("cargo run -- undo", Some(other.path())));
    }
}
