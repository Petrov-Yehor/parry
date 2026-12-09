//! State and key handling of `parry ui`, independent of the terminal.
//!
//! This module contains no ratatui/crossterm imports: keys are represented by
//! our own [`Key`] enum and the runtime translates terminal events into it.
//! All logic here is pure and covered by unit tests without a terminal.

use similar::{ChangeTag, TextDiff};

use crate::core::diff::{Change, ChangeKind};
use crate::core::model::SnapshotMeta;

/// A key press, already translated from the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Enter,
    Esc,
    Backspace,
    Char(char),
}

/// The current interaction mode of the UI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Moving through snapshots.
    List,
    /// Moving through the selected snapshot's changed files.
    Files,
    /// Waiting for a y/n confirmation.
    Confirm(Pending),
    /// Typing a checkpoint name.
    NameInput(String),
}

/// A destructive action awaiting confirmation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
    Undo { id: String },
    RestoreFile { id: String, path: String },
}

/// What the runtime must do after a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    None,
    Quit,
    Undo { id: String },
    RestoreFile { id: String, path: String },
    Checkpoint { name: String },
    LoadChanges { id: String },
}

/// Maximum size of a file for which a line diff is produced.
pub const MAX_DIFF_BYTES: u64 = 1_048_576;

/// Maximum number of diff lines returned by [`line_diff`].
const MAX_DIFF_LINES: usize = 2000;

/// Maximum length of a checkpoint name typed in the UI.
const MAX_NAME_LEN: usize = 40;

/// Maximum number of command characters shown in a snapshot row.
const MAX_ROW_COMMAND: usize = 60;

/// The whole UI state.
pub struct App {
    /// Snapshots, newest first.
    pub snapshots: Vec<SnapshotMeta>,
    /// Index into `snapshots`.
    pub selected: usize,
    /// Current interaction mode.
    pub mode: Mode,
    /// Changes of a snapshot id vs disk, loaded on demand.
    pub changes: Option<(String, Vec<Change>)>,
    /// Index into the current changes list (Files mode).
    pub file_selected: usize,
    /// One-line message shown at the bottom.
    pub status: String,
}

impl App {
    /// Create a new app with the given snapshots (newest first).
    pub fn new(snapshots: Vec<SnapshotMeta>) -> App {
        App {
            snapshots,
            selected: 0,
            mode: Mode::List,
            changes: None,
            file_selected: 0,
            status: String::new(),
        }
    }

    /// Id of the currently selected snapshot, if any.
    pub fn selected_id(&self) -> Option<&str> {
        self.snapshots.get(self.selected).map(|m| m.id.as_str())
    }

    /// Replace the snapshot list, clamping the selection and resetting state.
    pub fn set_snapshots(&mut self, s: Vec<SnapshotMeta>) {
        self.snapshots = s;
        if self.snapshots.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.snapshots.len() {
            self.selected = self.snapshots.len() - 1;
        }
        self.changes = None;
        self.mode = Mode::List;
        self.file_selected = 0;
    }

    /// Store the loaded changes for snapshot `id`.
    pub fn set_changes(&mut self, id: String, changes: Vec<Change>) {
        self.changes = Some((id, changes));
    }

    /// Changes of the currently selected snapshot (empty if not loaded for it).
    pub fn current_changes(&self) -> &[Change] {
        match (&self.changes, self.selected_id()) {
            (Some((id, changes)), Some(sel)) if id == sel => changes,
            _ => &[],
        }
    }

    /// Handle a key press and return the effect the runtime must perform.
    pub fn handle_key(&mut self, key: Key) -> Effect {
        match self.mode.clone() {
            Mode::List => self.handle_list(key),
            Mode::Files => self.handle_files(key),
            Mode::Confirm(pending) => self.handle_confirm(key, pending),
            Mode::NameInput(s) => self.handle_name_input(key, s),
        }
    }

    fn handle_list(&mut self, key: Key) -> Effect {
        match key {
            Key::Char('q') | Key::Esc => Effect::Quit,
            Key::Up => {
                if self.selected > 0 {
                    self.selected -= 1;
                    self.file_selected = 0;
                    self.load_selected()
                } else {
                    Effect::None
                }
            }
            Key::Down => {
                if self.selected + 1 < self.snapshots.len() {
                    self.selected += 1;
                    self.file_selected = 0;
                    self.load_selected()
                } else {
                    Effect::None
                }
            }
            Key::Enter => {
                if self.current_changes().is_empty() {
                    self.status = "No changed files".to_string();
                    Effect::None
                } else {
                    self.mode = Mode::Files;
                    self.file_selected = 0;
                    Effect::None
                }
            }
            Key::Char('u') => match self.selected_id() {
                Some(id) => {
                    let id = id.to_string();
                    self.status = format!("Undo to {id}? (y/n)");
                    self.mode = Mode::Confirm(Pending::Undo { id });
                    Effect::None
                }
                None => Effect::None,
            },
            Key::Char('c') => {
                self.mode = Mode::NameInput(String::new());
                self.status =
                    "Checkpoint name (a-z 0-9 . _ -), Enter to save, Esc to cancel".to_string();
                Effect::None
            }
            _ => Effect::None,
        }
    }

    fn handle_files(&mut self, key: Key) -> Effect {
        match key {
            Key::Esc => {
                self.mode = Mode::List;
                Effect::None
            }
            Key::Char('q') => Effect::Quit,
            Key::Up => {
                if self.file_selected > 0 {
                    self.file_selected -= 1;
                }
                Effect::None
            }
            Key::Down => {
                let len = self.current_changes().len();
                if self.file_selected + 1 < len {
                    self.file_selected += 1;
                }
                Effect::None
            }
            Key::Char('r') => {
                let id = match self.selected_id() {
                    Some(id) => id.to_string(),
                    None => return Effect::None,
                };
                let path = match self.current_changes().get(self.file_selected) {
                    Some(c) => c.path.clone(),
                    None => return Effect::None,
                };
                self.status = format!("Restore {path} from {id}? (y/n)");
                self.mode = Mode::Confirm(Pending::RestoreFile {
                    id,
                    path: path.clone(),
                });
                Effect::None
            }
            Key::Char('u') => match self.selected_id() {
                Some(id) => {
                    let id = id.to_string();
                    self.status = format!("Undo to {id}? (y/n)");
                    self.mode = Mode::Confirm(Pending::Undo { id });
                    Effect::None
                }
                None => Effect::None,
            },
            _ => Effect::None,
        }
    }

    fn handle_confirm(&mut self, key: Key, pending: Pending) -> Effect {
        match key {
            Key::Char('y') | Key::Char('Y') => {
                self.mode = Mode::List;
                match pending {
                    Pending::Undo { id } => Effect::Undo { id },
                    Pending::RestoreFile { id, path } => Effect::RestoreFile { id, path },
                }
            }
            _ => {
                self.mode = Mode::List;
                self.status = "Cancelled".to_string();
                Effect::None
            }
        }
    }

    fn handle_name_input(&mut self, key: Key, mut s: String) -> Effect {
        match key {
            Key::Char(c) => {
                if s.chars().count() < MAX_NAME_LEN {
                    s.push(c);
                }
                self.mode = Mode::NameInput(s);
                Effect::None
            }
            Key::Backspace => {
                s.pop();
                self.mode = Mode::NameInput(s);
                Effect::None
            }
            Key::Esc => {
                self.mode = Mode::List;
                self.status = "Cancelled".to_string();
                Effect::None
            }
            Key::Enter => {
                if s.is_empty() {
                    self.status = "Name is empty".to_string();
                    self.mode = Mode::NameInput(s);
                    Effect::None
                } else {
                    self.mode = Mode::List;
                    Effect::Checkpoint { name: s }
                }
            }
            _ => {
                self.mode = Mode::NameInput(s);
                Effect::None
            }
        }
    }

    /// Return `LoadChanges` for the current selection (used after moving).
    fn load_selected(&self) -> Effect {
        match self.selected_id() {
            Some(id) => Effect::LoadChanges { id: id.to_string() },
            None => Effect::None,
        }
    }

    /// Render a single snapshot as a row: `{time} {badge}{agent}  {command}`.
    pub fn row_text(m: &SnapshotMeta) -> String {
        let time = if m.created_at.chars().count() >= 19 {
            m.created_at.chars().skip(11).take(8).collect::<String>()
        } else {
            m.created_at.clone()
        };

        let badge = if let Some(name) = &m.name {
            format!("[cp:{name}] ")
        } else if m.action == "pre-restore" {
            "[pre-restore] ".to_string()
        } else {
            String::new()
        };

        let command = match &m.command {
            Some(cmd) => {
                let cleaned: String = cmd
                    .chars()
                    .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
                    .take(MAX_ROW_COMMAND)
                    .collect();
                cleaned
            }
            None => String::new(),
        };

        format!("{time} {badge}{agent}  {command}", agent = m.agent)
    }

    /// Count (added, modified, deleted) changes.
    pub fn change_counts(changes: &[Change]) -> (usize, usize, usize) {
        let mut added = 0;
        let mut modified = 0;
        let mut deleted = 0;
        for c in changes {
            match c.kind {
                ChangeKind::Added => added += 1,
                ChangeKind::Modified => modified += 1,
                ChangeKind::Deleted => deleted += 1,
            }
        }
        (added, modified, deleted)
    }

    /// Render a single change as a line: `"A path"` / `"M path"` / `"D path"`.
    pub fn change_line(c: &Change) -> String {
        let tag = match c.kind {
            ChangeKind::Added => 'A',
            ChangeKind::Modified => 'M',
            ChangeKind::Deleted => 'D',
        };
        format!("{tag} {}", c.path)
    }
}

/// Produce a line diff between `old` and `new`.
///
/// A missing side counts as empty text. Returns a human-readable list of lines
/// prefixed with `-`, `+` or ` ` (space). Large or binary files yield a single
/// explanatory line instead of a diff.
pub fn line_diff(old: Option<&[u8]>, new: Option<&[u8]>) -> Vec<String> {
    let old_bytes = old.unwrap_or(&[]);
    let new_bytes = new.unwrap_or(&[]);

    if old_bytes.len() as u64 > MAX_DIFF_BYTES || new_bytes.len() as u64 > MAX_DIFF_BYTES {
        return vec!["(file larger than 1 MB: no line diff)".to_string()];
    }

    if is_binary(old_bytes) || is_binary(new_bytes) {
        return vec!["(binary file: no line diff)".to_string()];
    }

    let old_text = match std::str::from_utf8(old_bytes) {
        Ok(s) => s,
        Err(_) => return vec!["(binary file: no line diff)".to_string()],
    };
    let new_text = match std::str::from_utf8(new_bytes) {
        Ok(s) => s,
        Err(_) => return vec!["(binary file: no line diff)".to_string()],
    };

    let diff = TextDiff::from_lines(old_text, new_text);
    let mut out: Vec<String> = Vec::new();
    for change in diff.iter_all_changes() {
        let prefix = match change.tag() {
            ChangeTag::Delete => '-',
            ChangeTag::Insert => '+',
            ChangeTag::Equal => ' ',
        };
        let line = change.value().trim_end_matches(['\n', '\r']);
        out.push(format!("{prefix}{line}"));
        if out.len() >= MAX_DIFF_LINES {
            out.push("(…diff truncated)".to_string());
            break;
        }
    }
    out
}

/// True if `bytes` contains a NUL byte (a cheap binary heuristic).
fn is_binary(bytes: &[u8]) -> bool {
    bytes.contains(&0u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(id: &str, action: &str, command: Option<&str>, name: Option<&str>) -> SnapshotMeta {
        SnapshotMeta {
            format_version: 1,
            id: id.to_string(),
            project_id: "p".to_string(),
            created_at: "2026-12-09T12:34:56.000Z".to_string(),
            agent: "claude-code".to_string(),
            session_id: None,
            action: action.to_string(),
            command: command.map(|s| s.to_string()),
            backend: "reflink".to_string(),
            external_tree_dir: None,
            entries: vec![],
            skipped: vec![],
            duration_ms: 1,
            name: name.map(|s| s.to_string()),
        }
    }

    fn change(kind: ChangeKind, path: &str) -> Change {
        Change {
            kind,
            path: path.to_string(),
        }
    }

    fn three_snaps() -> Vec<SnapshotMeta> {
        vec![
            meta("s3", "bash", Some("rm -rf x"), None),
            meta("s2", "checkpoint", None, Some("a")),
            meta("s1", "pre-restore", None, None),
        ]
    }

    #[test]
    fn navigation_clamps_and_loads() {
        let mut app = App::new(three_snaps());
        // Up at top: no move, no effect.
        assert_eq!(app.handle_key(Key::Up), Effect::None);
        assert_eq!(app.selected, 0);
        // Down moves and requests load of the next id.
        assert_eq!(
            app.handle_key(Key::Down),
            Effect::LoadChanges {
                id: "s2".to_string()
            }
        );
        assert_eq!(app.selected, 1);
        assert_eq!(
            app.handle_key(Key::Down),
            Effect::LoadChanges {
                id: "s1".to_string()
            }
        );
        assert_eq!(app.selected, 2);
        // Down at bottom: no move, no effect.
        assert_eq!(app.handle_key(Key::Down), Effect::None);
        assert_eq!(app.selected, 2);
    }

    #[test]
    fn enter_without_changes_keeps_list() {
        let mut app = App::new(three_snaps());
        assert_eq!(app.handle_key(Key::Enter), Effect::None);
        assert_eq!(app.mode, Mode::List);
        assert_eq!(app.status, "No changed files");
    }

    #[test]
    fn undo_confirm_yes() {
        let mut app = App::new(three_snaps());
        assert_eq!(app.handle_key(Key::Char('u')), Effect::None);
        assert!(matches!(app.mode, Mode::Confirm(Pending::Undo { .. })));
        assert_eq!(
            app.handle_key(Key::Char('y')),
            Effect::Undo {
                id: "s3".to_string()
            }
        );
        assert_eq!(app.mode, Mode::List);
    }

    #[test]
    fn undo_confirm_no() {
        let mut app = App::new(three_snaps());
        app.handle_key(Key::Char('u'));
        assert_eq!(app.handle_key(Key::Char('n')), Effect::None);
        assert_eq!(app.mode, Mode::List);
        assert_eq!(app.status, "Cancelled");
    }

    #[test]
    fn files_mode_restore_file() {
        let mut app = App::new(three_snaps());
        app.set_changes(
            "s3".to_string(),
            vec![
                change(ChangeKind::Modified, "a.txt"),
                change(ChangeKind::Deleted, "b.txt"),
            ],
        );
        // Enter switches to Files.
        assert_eq!(app.handle_key(Key::Enter), Effect::None);
        assert_eq!(app.mode, Mode::Files);
        // Down selects the second file.
        assert_eq!(app.handle_key(Key::Down), Effect::None);
        assert_eq!(app.file_selected, 1);
        // r asks for confirmation.
        assert_eq!(app.handle_key(Key::Char('r')), Effect::None);
        assert!(matches!(
            app.mode,
            Mode::Confirm(Pending::RestoreFile { .. })
        ));
        // y confirms with the right path.
        assert_eq!(
            app.handle_key(Key::Char('y')),
            Effect::RestoreFile {
                id: "s3".to_string(),
                path: "b.txt".to_string(),
            }
        );
        assert_eq!(app.mode, Mode::List);
    }

    #[test]
    fn name_input_flow() {
        let mut app = App::new(three_snaps());
        assert_eq!(app.handle_key(Key::Char('c')), Effect::None);
        assert!(matches!(app.mode, Mode::NameInput(_)));
        app.handle_key(Key::Char('v'));
        app.handle_key(Key::Char('1'));
        app.handle_key(Key::Backspace);
        app.handle_key(Key::Char('2'));
        assert_eq!(
            app.handle_key(Key::Enter),
            Effect::Checkpoint {
                name: "v2".to_string()
            }
        );
        assert_eq!(app.mode, Mode::List);
    }

    #[test]
    fn name_input_esc_cancels() {
        let mut app = App::new(three_snaps());
        app.handle_key(Key::Char('c'));
        app.handle_key(Key::Char('x'));
        assert_eq!(app.handle_key(Key::Esc), Effect::None);
        assert_eq!(app.mode, Mode::List);
        assert_eq!(app.status, "Cancelled");
    }

    #[test]
    fn row_text_badges_and_time() {
        let cp = meta("s2", "checkpoint", None, Some("a"));
        let row = App::row_text(&cp);
        assert!(row.contains("[cp:a]"), "row: {row}");
        assert!(row.contains("12:34:56"), "row: {row}");

        let pre = meta("s1", "pre-restore", None, None);
        let row = App::row_text(&pre);
        assert!(row.contains("[pre-restore]"), "row: {row}");
        assert!(row.contains("12:34:56"), "row: {row}");
    }

    #[test]
    fn line_diff_basic() {
        let out = line_diff(Some(b"a\nb\n"), Some(b"a\nc\n"));
        assert_eq!(out, vec![" a", "-b", "+c"]);
    }

    #[test]
    fn line_diff_binary() {
        let out = line_diff(Some(b"a\x00b"), Some(b"a\x00c"));
        assert_eq!(out, vec!["(binary file: no line diff)"]);
    }

    #[test]
    fn line_diff_missing_side() {
        let out = line_diff(None, Some(b"x\n"));
        assert_eq!(out, vec!["+x"]);
    }

    #[test]
    fn set_snapshots_clamps_selected() {
        let mut app = App::new(three_snaps());
        app.selected = 2;
        app.set_snapshots(vec![meta("only", "bash", None, None)]);
        assert_eq!(app.selected, 0);
        assert_eq!(app.mode, Mode::List);
        assert!(app.changes.is_none());
        app.set_snapshots(vec![]);
        assert_eq!(app.selected, 0);
    }
}
