//! Drawing and the event loop of `parry ui`. All decisions are made in `app`.

use std::io::IsTerminal;

use anyhow::{bail, Result};
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind};
use ratatui::layout::{Constraint, Layout};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::{DefaultTerminal, Frame};

use crate::core::store::Project;
use crate::tui::app::{self, App, Effect, Key, Mode};

/// Cached line diff for the currently shown file.
#[derive(Default)]
struct DiffCache {
    key: Option<(String, String)>,
    lines: Vec<String>,
}

/// Run the interactive UI until the user quits.
pub fn run(project: &Project) -> Result<()> {
    if !std::io::stdout().is_terminal() {
        bail!("parry ui needs an interactive terminal (use parry list / diff / undo in scripts)");
    }
    let mut app = App::new(crate::core::gc::list_existing(project));
    let mut cache = DiffCache::default();
    if let Some(id) = app.selected_id().map(str::to_string) {
        load_changes(project, &mut app, &id);
    }
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, project, &mut app, &mut cache);
    ratatui::restore();
    result
}

/// Translate a crossterm key code into our own [`Key`].
fn map_key(code: KeyCode) -> Option<Key> {
    match code {
        KeyCode::Up => Some(Key::Up),
        KeyCode::Down => Some(Key::Down),
        KeyCode::Enter => Some(Key::Enter),
        KeyCode::Esc => Some(Key::Esc),
        KeyCode::Backspace => Some(Key::Backspace),
        KeyCode::Char(c) => Some(Key::Char(c)),
        _ => None,
    }
}

fn event_loop(
    terminal: &mut DefaultTerminal,
    project: &Project,
    app: &mut App,
    cache: &mut DiffCache,
) -> Result<()> {
    loop {
        terminal.draw(|f| draw(f, project, app, cache))?;
        if let Event::Key(k) = event::read()? {
            if k.kind != KeyEventKind::Press {
                continue;
            }
            if let Some(key) = map_key(k.code) {
                match app.handle_key(key) {
                    Effect::Quit => return Ok(()),
                    e => apply(project, app, e),
                }
            }
        }
    }
}

fn load_changes(project: &Project, app: &mut App, id: &str) {
    match crate::core::snapshot::read_meta(project, id) {
        Ok(meta) => match crate::core::diff::diff(project, &meta) {
            Ok(changes) => app.set_changes(id.to_string(), changes),
            Err(e) => app.status = format!("diff failed: {e:#}"),
        },
        Err(e) => app.status = format!("diff failed: {e:#}"),
    }
}

fn reload(project: &Project, app: &mut App) {
    app.set_snapshots(crate::core::gc::list_existing(project));
    if let Some(id) = app.selected_id().map(str::to_string) {
        load_changes(project, app, &id);
    }
}

fn apply(project: &Project, app: &mut App, effect: Effect) {
    match effect {
        Effect::None | Effect::Quit => {}
        Effect::LoadChanges { id } => load_changes(project, app, &id),
        Effect::Undo { id } => match crate::cli::restore_and_remember(project, &id, &[], None) {
            Ok(r) => {
                reload(project, app);
                app.status = format!("Undone to {id}; safety snapshot {}", r.pre_restore_id);
            }
            Err(e) => app.status = format!("undo failed: {e:#}"),
        },
        Effect::RestoreFile { id, path } => {
            match crate::cli::restore_and_remember(project, &id, std::slice::from_ref(&path), None)
            {
                Ok(_) => {
                    reload(project, app);
                    app.status = format!("Restored {path} from {id}");
                }
                Err(e) => app.status = format!("restore failed: {e:#}"),
            }
        }
        Effect::Checkpoint { name } => {
            match crate::core::checkpoint::create(project, &name, None, false) {
                Ok(m) => {
                    reload(project, app);
                    app.status = format!("Checkpoint {name} saved ({})", m.id);
                }
                Err(e) => app.status = format!("checkpoint failed: {e:#}"),
            }
        }
    }
}

/// Compute (and cache) the line diff of the selected file in Files mode.
fn file_diff(project: &Project, app: &App, cache: &mut DiffCache) -> Vec<String> {
    if app.mode != Mode::Files {
        return Vec::new();
    }
    let id = match app.selected_id() {
        Some(id) => id.to_string(),
        None => return Vec::new(),
    };
    let path = match app.current_changes().get(app.file_selected) {
        Some(c) => c.path.clone(),
        None => return Vec::new(),
    };
    let key = (id.clone(), path.clone());
    if cache.key.as_ref() == Some(&key) {
        return cache.lines.clone();
    }

    let meta = match app.snapshots.get(app.selected) {
        Some(m) => m,
        None => return Vec::new(),
    };
    let old_path = crate::core::snapshot::tree_dir(project, meta).join(&path);
    let new_path = project.root.join(&path);

    let old = read_side(&old_path);
    let new = read_side(&new_path);
    let lines = app::line_diff(old.as_deref(), new.as_deref());

    cache.key = Some(key);
    cache.lines = lines.clone();
    lines
}

/// Read a file for diffing. Returns `None` if missing/unreadable, or a
/// sentinel marker if it is too large.
fn read_side(path: &std::path::Path) -> Option<Vec<u8>> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    if meta.len() > app::MAX_DIFF_BYTES {
        // Signal "too large" via a NUL byte so `line_diff` reports it.
        return Some(vec![0u8]);
    }
    std::fs::read(path).ok()
}

fn draw(f: &mut Frame, project: &Project, app: &App, cache: &mut DiffCache) {
    let area = f.area();
    let chunks = Layout::vertical([Constraint::Min(1), Constraint::Length(1)]).split(area);
    let main = chunks[0];
    let status_area = chunks[1];

    let cols =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).split(main);
    let left = cols[0];
    let right = cols[1];

    // Left: snapshot list.
    let items: Vec<ListItem> = app
        .snapshots
        .iter()
        .map(|m| ListItem::new(Line::from(App::row_text(m))))
        .collect();
    let title = format!(" Snapshots ({}) ", app.snapshots.len());
    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
        .highlight_symbol("> ");
    let mut state = ListState::default();
    if !app.snapshots.is_empty() {
        state.select(Some(app.selected));
    }
    f.render_stateful_widget(list, left, &mut state);

    // Right: changes / files / diff.
    if app.mode == Mode::Files {
        let rows =
            Layout::vertical([Constraint::Percentage(40), Constraint::Percentage(60)]).split(right);
        let files_area = rows[0];
        let diff_area = rows[1];

        let changes = app.current_changes();
        let file_items: Vec<ListItem> = changes
            .iter()
            .map(|c| ListItem::new(Line::from(App::change_line(c))))
            .collect();
        let files_list = List::new(file_items)
            .block(Block::default().borders(Borders::ALL).title(" Files "))
            .highlight_style(Style::default().add_modifier(Modifier::REVERSED))
            .highlight_symbol("> ");
        let mut files_state = ListState::default();
        if !changes.is_empty() {
            files_state.select(Some(app.file_selected));
        }
        f.render_stateful_widget(files_list, files_area, &mut files_state);

        let diff_lines = file_diff(project, app, cache);
        let diff_text: Vec<Line> = diff_lines.iter().map(|l| Line::from(l.clone())).collect();
        let diff_para =
            Paragraph::new(diff_text).block(Block::default().borders(Borders::ALL).title(" Diff "));
        f.render_widget(diff_para, diff_area);
    } else {
        let changes = app.current_changes();
        if changes.is_empty() {
            let para = Paragraph::new("No changes")
                .block(Block::default().borders(Borders::ALL).title(" Changes "));
            f.render_widget(para, right);
        } else {
            let (added, modified, deleted) = App::change_counts(changes);
            let title = format!(" Changes since snapshot: +{added} ~{modified} -{deleted} ");
            let items: Vec<ListItem> = changes
                .iter()
                .map(|c| ListItem::new(Line::from(App::change_line(c))))
                .collect();
            let list = List::new(items).block(Block::default().borders(Borders::ALL).title(title));
            f.render_widget(list, right);
        }
    }

    // Status / help bar.
    let status_text = match &app.mode {
        Mode::NameInput(s) => format!("Checkpoint name: {s}_"),
        _ if !app.status.is_empty() => app.status.clone(),
        _ => "↑/↓ select  Enter files  u undo  r restore file  c checkpoint  q quit".to_string(),
    };
    let status = Paragraph::new(Line::from(status_text));
    f.render_widget(status, status_area);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_key_translates_known_codes() {
        assert_eq!(map_key(KeyCode::Up), Some(Key::Up));
        assert_eq!(map_key(KeyCode::Down), Some(Key::Down));
        assert_eq!(map_key(KeyCode::Enter), Some(Key::Enter));
        assert_eq!(map_key(KeyCode::Esc), Some(Key::Esc));
        assert_eq!(map_key(KeyCode::Backspace), Some(Key::Backspace));
        assert_eq!(map_key(KeyCode::Char('q')), Some(Key::Char('q')));
        assert_eq!(map_key(KeyCode::Tab), None);
        assert_eq!(map_key(KeyCode::F(1)), None);
    }
}
