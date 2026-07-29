use std::path::Path;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::recent_dirs::DirEntry;
use crate::session::SessionRecord;
use crate::session_list::{shorten_path, truncate_str};
use crate::theme::Theme;

/// A directory in the recent list, decorated with everything the screen renders.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    pub path: String,
    pub last_used: u64,
    /// False when the directory no longer exists on disk — rendered greyed out.
    pub exists: bool,
    /// How many live sessions are rooted at this directory.
    pub session_count: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkspacesAction {
    None,
    /// Leave the screen, back to the session list.
    Back,
    /// Start a new task in this directory.
    NewTaskIn(String),
}

#[derive(Debug)]
pub struct WorkspacesScreen {
    all: Vec<Workspace>,
    filtered: Vec<Workspace>,
    selected: usize,
    search_active: bool,
    search_query: String,
    status_message: Option<String>,
    /// Path awaiting delete confirmation.
    confirm_remove: Option<String>,
}

/// Build the workspace rows from a recent-dirs listing and the live sessions.
///
/// Session counts match on the repo root, so a session running in a worktree
/// under `<dir>/.claude/worktrees/<name>` counts toward `<dir>`.
pub fn build_workspaces(entries: Vec<DirEntry>, sessions: &[SessionRecord]) -> Vec<Workspace> {
    entries
        .into_iter()
        .map(|e| {
            let session_count = sessions
                .iter()
                .filter(|s| session_belongs_to(&s.directory, &e.path))
                .count();
            Workspace {
                exists: Path::new(&e.path).is_dir(),
                session_count,
                path: e.path,
                last_used: e.last_used,
            }
        })
        .collect()
}

/// True when a session's directory is the workspace itself or a worktree inside it.
fn session_belongs_to(session_dir: &str, workspace: &str) -> bool {
    if session_dir == workspace {
        return true;
    }
    session_dir
        .strip_prefix(workspace)
        .is_some_and(|rest| rest.starts_with("/.claude/worktrees/"))
}

/// Render a unix timestamp as a coarse age like "3d ago". `now` is passed in so
/// the formatting is testable without freezing the clock.
pub fn relative_time(last_used: u64, now: u64) -> String {
    if last_used == 0 {
        return "never".to_string();
    }
    // A timestamp in the future (clock skew, hand-edited DB) reads as "just now".
    let secs = now.saturating_sub(last_used);
    match secs {
        0..=59 => "just now".to_string(),
        60..=3599 => format!("{}m ago", secs / 60),
        3600..=86_399 => format!("{}h ago", secs / 3600),
        86_400..=2_591_999 => format!("{}d ago", secs / 86_400),
        _ => format!("{}mo ago", secs / 2_592_000),
    }
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl WorkspacesScreen {
    pub fn new(workspaces: Vec<Workspace>) -> Self {
        Self {
            filtered: workspaces.clone(),
            all: workspaces,
            selected: 0,
            search_active: false,
            search_query: String::new(),
            status_message: None,
            confirm_remove: None,
        }
    }

    /// Load from the recent-dirs DB and the live session list.
    pub fn load(sessions: &[SessionRecord]) -> Self {
        let entries = crate::recent_dirs::recent_entries(usize::MAX).unwrap_or_default();
        Self::new(build_workspaces(entries, sessions))
    }

    pub fn selected_workspace(&self) -> Option<&Workspace> {
        self.filtered.get(self.selected)
    }

    fn apply_filter(&mut self) {
        self.filtered = if self.search_query.is_empty() {
            self.all.clone()
        } else {
            let q = self.search_query.to_lowercase();
            self.all
                .iter()
                .filter(|w| {
                    shorten_path(&w.path, usize::MAX)
                        .to_lowercase()
                        .contains(&q)
                })
                .cloned()
                .collect()
        };
        self.clamp_selection();
    }

    fn clamp_selection(&mut self) {
        if self.filtered.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len() - 1;
        }
    }

    fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    fn move_down(&mut self) {
        if !self.filtered.is_empty() && self.selected + 1 < self.filtered.len() {
            self.selected += 1;
        }
    }

    fn enter_search(&mut self) {
        self.search_active = true;
        self.search_query.clear();
        self.status_message = None;
    }

    fn exit_search(&mut self) {
        self.search_active = false;
        self.search_query.clear();
        self.apply_filter();
    }

    fn request_remove_selected(&mut self) {
        if let Some(ws) = self.selected_workspace() {
            let path = ws.path.clone();
            let display = shorten_path(&path, usize::MAX);
            self.status_message = Some(format!(
                "Forget '{display}'? Press x/y to confirm, any other key to cancel."
            ));
            self.confirm_remove = Some(path);
        }
    }

    /// Drop the directory from the recent list. It is not touched on disk, and
    /// using it again re-adds it.
    fn remove_workspace(&mut self, path: &str) {
        if let Err(e) = crate::recent_dirs::remove_directory(path) {
            self.status_message = Some(format!("Could not forget directory: {e}"));
            return;
        }
        self.all.retain(|w| w.path != path);
        self.apply_filter();
        let display = shorten_path(path, usize::MAX);
        self.status_message = Some(format!("Forgot '{display}'."));
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> WorkspacesAction {
        if let Some(path) = self.confirm_remove.take() {
            match key.code {
                KeyCode::Char('x') | KeyCode::Char('y') => self.remove_workspace(&path),
                _ => self.status_message = Some("Cancelled.".to_string()),
            }
            return WorkspacesAction::None;
        }

        if self.search_active {
            return self.handle_search_key(key);
        }

        match key.code {
            KeyCode::Esc | KeyCode::Char('q') => WorkspacesAction::Back,
            KeyCode::Char('/') => {
                self.enter_search();
                WorkspacesAction::None
            }
            KeyCode::Up | KeyCode::Char('k') => {
                self.move_up();
                WorkspacesAction::None
            }
            KeyCode::Down | KeyCode::Char('j') => {
                self.move_down();
                WorkspacesAction::None
            }
            KeyCode::Enter => self.new_task_in_selected(),
            KeyCode::Char('x') => {
                self.request_remove_selected();
                WorkspacesAction::None
            }
            _ => WorkspacesAction::None,
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent) -> WorkspacesAction {
        match key.code {
            KeyCode::Esc => {
                self.exit_search();
                WorkspacesAction::None
            }
            KeyCode::Enter => {
                let action = self.new_task_in_selected();
                self.exit_search();
                action
            }
            KeyCode::Backspace => {
                if self.search_query.is_empty() {
                    self.exit_search();
                } else {
                    self.search_query.pop();
                    self.apply_filter();
                }
                WorkspacesAction::None
            }
            KeyCode::Up => {
                self.move_up();
                WorkspacesAction::None
            }
            KeyCode::Down => {
                self.move_down();
                WorkspacesAction::None
            }
            KeyCode::Char(c)
                if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
            {
                self.search_query.push(c);
                self.apply_filter();
                WorkspacesAction::None
            }
            _ => WorkspacesAction::None,
        }
    }

    /// Starting a task needs a directory that still exists, so a missing one is
    /// refused here rather than failing later in the launcher.
    fn new_task_in_selected(&mut self) -> WorkspacesAction {
        match self.selected_workspace() {
            Some(ws) if ws.exists => WorkspacesAction::NewTaskIn(ws.path.clone()),
            Some(_) => {
                self.status_message =
                    Some("Directory no longer exists — press x to forget it.".to_string());
                WorkspacesAction::None
            }
            None => WorkspacesAction::None,
        }
    }

    pub fn draw(&self, frame: &mut Frame, t: &Theme) {
        let area = centered_rect(frame.area(), 84, 80);
        frame.render_widget(Clear, area);

        let block = Block::default()
            .borders(Borders::ALL)
            .border_style(Style::default().fg(t.border_bright))
            .title(Span::styled(
                " Workspaces ",
                Style::default()
                    .fg(t.accent_bright)
                    .add_modifier(Modifier::BOLD),
            ))
            .style(Style::default().bg(t.bg));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let [list_area, status_area, footer_area] = Layout::vertical([
            Constraint::Min(1),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);

        self.draw_rows(frame, list_area, t);

        let status = if self.search_active {
            Line::from(vec![
                Span::styled("/", Style::default().fg(t.accent)),
                Span::styled(self.search_query.clone(), Style::default().fg(t.text)),
            ])
        } else {
            Line::from(Span::styled(
                self.status_message.clone().unwrap_or_default(),
                Style::default().fg(t.accent),
            ))
        };
        frame.render_widget(Paragraph::new(status), status_area);

        let footer = Line::from(Span::styled(
            "j/k move · enter new task here · x forget · / filter · q back",
            Style::default().fg(t.gray_dim),
        ))
        .alignment(Alignment::Center);
        frame.render_widget(Paragraph::new(footer), footer_area);
    }

    fn draw_rows(&self, frame: &mut Frame, area: Rect, t: &Theme) {
        if self.filtered.is_empty() {
            let msg = if self.all.is_empty() {
                "No workspaces yet."
            } else {
                "No workspaces match the filter."
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(
                    msg,
                    Style::default().fg(t.gray_dim),
                )))
                .alignment(Alignment::Center),
                area,
            );
            return;
        }

        // Fixed-width tail columns; the path takes whatever is left.
        const AGE_W: usize = 10;
        const SESS_W: usize = 8;
        let path_w = (area.width as usize).saturating_sub(AGE_W + SESS_W + 2);

        let now = now_secs();
        let visible = area.height as usize;
        // Keep the cursor on screen by scrolling the window, not the selection.
        let offset = self.selected.saturating_sub(visible.saturating_sub(1));

        let lines: Vec<Line> = self
            .filtered
            .iter()
            .enumerate()
            .skip(offset)
            .take(visible)
            .map(|(i, ws)| {
                let selected = i == self.selected;
                let label = if ws.exists {
                    shorten_path(&ws.path, path_w)
                } else {
                    truncate_str(
                        &format!("{} (missing)", shorten_path(&ws.path, usize::MAX)),
                        path_w,
                    )
                };
                let path_style = if !ws.exists {
                    Style::default().fg(t.gray_dim)
                } else if selected {
                    Style::default()
                        .fg(t.accent_bright)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(t.text)
                };
                let sessions = if ws.session_count == 0 {
                    String::new()
                } else {
                    format!("{} live", ws.session_count)
                };
                Line::from(vec![
                    Span::styled(
                        if selected { "▸ " } else { "  " },
                        Style::default().fg(t.accent),
                    ),
                    Span::styled(format!("{label:<path_w$}"), path_style),
                    Span::styled(
                        format!("{:>AGE_W$}", relative_time(ws.last_used, now)),
                        Style::default().fg(t.gray),
                    ),
                    Span::styled(format!("{sessions:>SESS_W$}"), Style::default().fg(t.green)),
                ])
            })
            .collect();

        frame.render_widget(Paragraph::new(lines), area);
    }
}

fn centered_rect(area: Rect, pct_x: u16, pct_y: u16) -> Rect {
    let [_, mid, _] = Layout::vertical([
        Constraint::Percentage((100 - pct_y) / 2),
        Constraint::Percentage(pct_y),
        Constraint::Percentage((100 - pct_y) / 2),
    ])
    .areas(area);
    let [_, center, _] = Layout::horizontal([
        Constraint::Percentage((100 - pct_x) / 2),
        Constraint::Percentage(pct_x),
        Constraint::Percentage((100 - pct_x) / 2),
    ])
    .areas(mid);
    center
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionRecord, SessionState};

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::empty())
    }

    fn ws(path: &str, last_used: u64) -> Workspace {
        Workspace {
            path: path.to_string(),
            last_used,
            exists: true,
            session_count: 0,
        }
    }

    fn screen(paths: &[&str]) -> WorkspacesScreen {
        WorkspacesScreen::new(paths.iter().map(|p| ws(p, 100)).collect())
    }

    fn session(directory: &str) -> SessionRecord {
        SessionRecord {
            tmux_session_id: format!("$-{directory}"),
            tmux_session_name: format!("s-{directory}"),
            claude_session_id: None,
            directory: directory.to_string(),
            created_at: 0,
            state: SessionState::Idle,
            claude_command: "claude".to_string(),
            model_id: None,
            branch_name: None,
        }
    }

    #[test]
    fn test_relative_time_buckets() {
        let now = 1_700_000_000;
        assert_eq!(relative_time(now, now), "just now");
        assert_eq!(relative_time(now - 30, now), "just now");
        assert_eq!(relative_time(now - 60, now), "1m ago");
        assert_eq!(relative_time(now - 3600, now), "1h ago");
        assert_eq!(relative_time(now - 86_400, now), "1d ago");
        assert_eq!(relative_time(now - 5 * 86_400, now), "5d ago");
        assert_eq!(relative_time(now - 60 * 86_400, now), "2mo ago");
    }

    #[test]
    fn test_relative_time_never_and_future() {
        assert_eq!(relative_time(0, 1_000_000), "never");
        // Clock skew must not underflow.
        assert_eq!(relative_time(2_000_000, 1_000_000), "just now");
    }

    #[test]
    fn test_build_workspaces_counts_sessions() {
        let entries = vec![
            DirEntry {
                path: "/home/user/a".to_string(),
                last_used: 200,
            },
            DirEntry {
                path: "/home/user/b".to_string(),
                last_used: 100,
            },
        ];
        let sessions = vec![
            session("/home/user/a"),
            session("/home/user/a/.claude/worktrees/feat"),
            session("/home/user/b"),
        ];

        let out = build_workspaces(entries, &sessions);
        assert_eq!(out[0].path, "/home/user/a");
        // Worktree session counts toward its repo root.
        assert_eq!(out[0].session_count, 2);
        assert_eq!(out[1].session_count, 1);
    }

    #[test]
    fn test_build_workspaces_does_not_count_sibling_prefix() {
        // "/home/user/app2" must not count toward "/home/user/app".
        let entries = vec![DirEntry {
            path: "/home/user/app".to_string(),
            last_used: 100,
        }];
        let sessions = vec![session("/home/user/app2")];

        let out = build_workspaces(entries, &sessions);
        assert_eq!(out[0].session_count, 0);
    }

    #[test]
    fn test_build_workspaces_flags_missing_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let real = tmp.path().to_string_lossy().to_string();
        let entries = vec![
            DirEntry {
                path: real.clone(),
                last_used: 200,
            },
            DirEntry {
                path: "/definitely/not/a/real/path".to_string(),
                last_used: 100,
            },
        ];

        let out = build_workspaces(entries, &[]);
        assert!(out[0].exists);
        assert!(!out[1].exists);
    }

    #[test]
    fn test_navigation_clamps_at_both_ends() {
        let mut s = screen(&["/a", "/b", "/c"]);
        assert_eq!(s.selected, 0);
        s.handle_key(key(KeyCode::Char('k')));
        assert_eq!(s.selected, 0, "up at top stays");

        s.handle_key(key(KeyCode::Char('j')));
        s.handle_key(key(KeyCode::Char('j')));
        s.handle_key(key(KeyCode::Char('j')));
        assert_eq!(s.selected, 2, "down at bottom stays");
    }

    #[test]
    fn test_enter_returns_new_task_in_selected() {
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('j')));
        let action = s.handle_key(key(KeyCode::Enter));
        assert_eq!(action, WorkspacesAction::NewTaskIn("/b".to_string()));
    }

    #[test]
    fn test_enter_on_missing_dir_is_refused() {
        let mut s = WorkspacesScreen::new(vec![Workspace {
            path: "/gone".to_string(),
            last_used: 100,
            exists: false,
            session_count: 0,
        }]);
        let action = s.handle_key(key(KeyCode::Enter));
        assert_eq!(action, WorkspacesAction::None);
        assert!(s.status_message.unwrap().contains("no longer exists"));
    }

    #[test]
    fn test_enter_on_empty_list_is_noop() {
        let mut s = screen(&[]);
        assert_eq!(s.handle_key(key(KeyCode::Enter)), WorkspacesAction::None);
    }

    #[test]
    fn test_q_and_esc_go_back() {
        let mut s = screen(&["/a"]);
        assert_eq!(
            s.handle_key(key(KeyCode::Char('q'))),
            WorkspacesAction::Back
        );
        assert_eq!(s.handle_key(key(KeyCode::Esc)), WorkspacesAction::Back);
    }

    #[test]
    fn test_x_prompts_before_removing() {
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('x')));
        assert_eq!(s.confirm_remove, Some("/a".to_string()));
        // Nothing removed until confirmed.
        assert_eq!(s.all.len(), 2);
        assert!(s.status_message.as_ref().unwrap().contains("Forget"));
    }

    #[test]
    fn test_confirming_removes_from_the_list() {
        // VAN_DAMME_TEST makes remove_directory a no-op against the real DB;
        // only the in-memory list should change here.
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('x')));
        s.handle_key(key(KeyCode::Char('x')));

        assert_eq!(s.confirm_remove, None);
        assert_eq!(s.all.len(), 1);
        assert_eq!(s.all[0].path, "/b");
        assert_eq!(s.filtered.len(), 1);
        assert_eq!(
            s.selected, 0,
            "selection clamped after removing the last row"
        );
        assert!(s.status_message.as_ref().unwrap().contains("Forgot"));
    }

    #[test]
    fn test_non_confirm_key_cancels_removal() {
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('x')));
        s.handle_key(key(KeyCode::Char('j')));
        assert_eq!(s.confirm_remove, None);
        assert_eq!(s.all.len(), 2, "cancel leaves the list untouched");
        assert_eq!(s.status_message, Some("Cancelled.".to_string()));
    }

    #[test]
    fn test_filter_narrows_list_and_clamps_selection() {
        let mut s = screen(&["/home/alpha", "/home/beta", "/home/gamma"]);
        s.handle_key(key(KeyCode::Char('j')));
        s.handle_key(key(KeyCode::Char('j')));
        assert_eq!(s.selected, 2);

        s.handle_key(key(KeyCode::Char('/')));
        for c in "beta".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        assert_eq!(s.filtered.len(), 1);
        assert_eq!(s.filtered[0].path, "/home/beta");
        assert_eq!(s.selected, 0, "selection clamped into the shorter list");
    }

    #[test]
    fn test_filter_enter_starts_task_in_match() {
        let mut s = screen(&["/home/alpha", "/home/beta"]);
        s.handle_key(key(KeyCode::Char('/')));
        for c in "beta".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        let action = s.handle_key(key(KeyCode::Enter));
        assert_eq!(
            action,
            WorkspacesAction::NewTaskIn("/home/beta".to_string())
        );
        assert!(!s.search_active, "enter leaves search mode");
    }

    #[test]
    fn test_backspace_on_empty_query_exits_search() {
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('/')));
        s.handle_key(key(KeyCode::Backspace));
        assert!(!s.search_active);
        assert_eq!(s.filtered.len(), 2);
    }

    #[test]
    fn test_esc_in_search_restores_full_list() {
        let mut s = screen(&["/home/alpha", "/home/beta"]);
        s.handle_key(key(KeyCode::Char('/')));
        s.handle_key(key(KeyCode::Char('a')));
        s.handle_key(key(KeyCode::Esc));
        assert!(!s.search_active);
        assert_eq!(s.filtered.len(), 2);
    }

    #[test]
    fn test_q_in_search_is_typed_not_quit() {
        let mut s = screen(&["/home/qq", "/home/beta"]);
        s.handle_key(key(KeyCode::Char('/')));
        let action = s.handle_key(key(KeyCode::Char('q')));
        assert_eq!(action, WorkspacesAction::None);
        assert_eq!(s.search_query, "q");
    }
}
