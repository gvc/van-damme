use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::mpsc;
use std::thread;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::{
    Frame,
    layout::{Alignment, Constraint, Layout, Rect},
    style::{Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Borders, Clear, Paragraph},
};

use crate::git::DirGitInfo;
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

/// How a newly created workspace directory is initialized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InitMode {
    /// Plain directory, no repo.
    Plain,
    /// Run `git init` after creating it.
    GitInit,
}

impl InitMode {
    fn label(self) -> &'static str {
        match self {
            InitMode::Plain => "plain dir",
            InitMode::GitInit => "git init",
        }
    }

    fn toggled(self) -> Self {
        match self {
            InitMode::Plain => InitMode::GitInit,
            InitMode::GitInit => InitMode::Plain,
        }
    }
}

/// Which field a modal has focused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ModalField {
    First,
    Second,
}

/// The create-workspace and clone-repo forms, overlaid on the list.
#[derive(Debug)]
enum Modal {
    Create {
        parent: String,
        name: String,
        init: InitMode,
        field: ModalField,
        error: Option<String>,
    },
    Clone {
        repo: String,
        parent: String,
        field: ModalField,
        error: Option<String>,
    },
}

/// A clone running on a worker thread.
#[derive(Debug)]
struct PendingClone {
    rx: mpsc::Receiver<Result<String, String>>,
    tick: usize,
}

const CLONE_SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

/// Default parent directory for new and cloned workspaces.
fn default_parent() -> String {
    dirs::home_dir()
        .map(|h| h.join("code").to_string_lossy().to_string())
        .unwrap_or_else(|| "~/code".to_string())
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
    modal: Option<Modal>,
    /// Git branch/dirty per path, filled in off-thread as results arrive.
    git_info: HashMap<String, Option<DirGitInfo>>,
    /// Paths already handed to a worker, so each is fetched once.
    git_requested: HashSet<String>,
    git_tx: mpsc::Sender<(String, Option<DirGitInfo>)>,
    git_rx: mpsc::Receiver<(String, Option<DirGitInfo>)>,
    pending_clone: Option<PendingClone>,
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

/// Expand a leading `~` to the home directory. Only a leading `~/` or a bare
/// `~` is expanded; `~user` is left alone since we cannot resolve it.
pub fn expand_tilde(path: &str) -> String {
    let Some(home) = dirs::home_dir() else {
        return path.to_string();
    };
    let home = home.to_string_lossy();
    if path == "~" {
        return home.to_string();
    }
    match path.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None => path.to_string(),
    }
}

/// Split an `org/repo` reference. Returns `None` if it isn't exactly two
/// non-empty segments of characters valid in a GitHub path.
pub fn parse_org_repo(input: &str) -> Option<(String, String)> {
    let input = input.trim().trim_end_matches('/');
    // Tolerate a trailing .git so pasting a repo name either way works.
    let input = input.strip_suffix(".git").unwrap_or(input);

    let mut parts = input.split('/');
    let org = parts.next()?;
    let repo = parts.next()?;
    if parts.next().is_some() {
        return None;
    }
    if org.is_empty() || repo.is_empty() {
        return None;
    }

    let valid = |s: &str| {
        s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
            // A segment of only dots would escape the parent directory.
            && s.chars().any(|c| c != '.')
    };
    if !valid(org) || !valid(repo) {
        return None;
    }
    Some((org.to_string(), repo.to_string()))
}

/// HTTPS clone URL for an `org/repo` reference.
pub fn github_url(org_repo: &str) -> String {
    let trimmed = org_repo.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    format!("https://github.com/{trimmed}.git")
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl WorkspacesScreen {
    pub fn new(workspaces: Vec<Workspace>) -> Self {
        let (git_tx, git_rx) = mpsc::channel();
        Self {
            filtered: workspaces.clone(),
            all: workspaces,
            selected: 0,
            search_active: false,
            search_query: String::new(),
            status_message: None,
            confirm_remove: None,
            modal: None,
            git_info: HashMap::new(),
            git_requested: HashSet::new(),
            git_tx,
            git_rx,
            pending_clone: None,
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

    /// Collect git results that workers have finished. Called once per tick.
    pub fn poll_git_info(&mut self) {
        while let Ok((path, info)) = self.git_rx.try_recv() {
            self.git_info.insert(path, info);
        }
    }

    /// Spawn lookups for any of `paths` not already fetched or in flight.
    /// Only visible rows are passed in, so a long list costs nothing until
    /// scrolled to. Each path is requested at most once per screen instance.
    fn request_git_info(&mut self, paths: Vec<String>) {
        for path in paths {
            if self.git_info.contains_key(&path) || !self.git_requested.insert(path.clone()) {
                continue;
            }
            let tx = self.git_tx.clone();
            thread::spawn(move || {
                let info = crate::git::dir_git_info(&path);
                // Receiver is gone when the screen closed first; drop the result.
                let _ = tx.send((path, info));
            });
        }
    }

    fn open_create_modal(&mut self) {
        self.status_message = None;
        self.modal = Some(Modal::Create {
            parent: default_parent(),
            name: String::new(),
            init: InitMode::GitInit,
            field: ModalField::Second,
            error: None,
        });
    }

    fn open_clone_modal(&mut self) {
        self.status_message = None;
        self.modal = Some(Modal::Clone {
            repo: String::new(),
            parent: default_parent(),
            field: ModalField::First,
            error: None,
        });
    }

    /// Create `parent/name`, optionally `git init` it, and add it to the list.
    fn submit_create(&mut self, parent: &str, name: &str, init: InitMode) -> Option<String> {
        let name = name.trim();
        if name.is_empty() {
            return Some("Name is required.".to_string());
        }
        if name.contains('/') {
            return Some("Name cannot contain '/'.".to_string());
        }
        let parent = expand_tilde(parent.trim());
        if parent.is_empty() {
            return Some("Parent directory is required.".to_string());
        }

        let dest = Path::new(&parent).join(name);
        if dest.exists() {
            return Some(format!("{} already exists.", dest.display()));
        }
        if let Err(e) = std::fs::create_dir_all(&dest) {
            return Some(format!("Could not create directory: {e}"));
        }

        let dest = dest.to_string_lossy().to_string();
        if init == InitMode::GitInit
            && let Err(e) = crate::git::init_repo(&dest)
        {
            // The directory exists at this point, so keep it and report the
            // partial failure rather than silently leaving a non-repo.
            self.add_workspace(&dest);
            return Some(format!("Created, but git init failed: {e}"));
        }

        self.add_workspace(&dest);
        self.status_message = Some(format!("Created {}.", shorten_path(&dest, usize::MAX)));
        None
    }

    /// Validate the clone inputs and start the clone on a worker thread.
    ///
    /// Cloning can take a long time, so it must not run on the event-loop
    /// thread — a large repo would freeze the whole TUI with no feedback.
    /// Returns a validation error, or `None` once the worker is running.
    fn submit_clone(&mut self, repo: &str, parent: &str) -> Option<String> {
        let repo = repo.trim();
        let Some((_, name)) = parse_org_repo(repo) else {
            return Some("Expected org/repo.".to_string());
        };
        let parent = expand_tilde(parent.trim());
        if parent.is_empty() {
            return Some("Parent directory is required.".to_string());
        }

        let url = github_url(repo);
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let _ =
                tx.send(crate::git::clone_repo(&url, &parent, &name).map_err(|e| e.to_string()));
        });
        self.pending_clone = Some(PendingClone { rx, tick: 0 });
        self.status_message = Some(format!("Cloning {repo}..."));
        None
    }

    /// Advance the clone spinner and apply the result once it lands.
    pub fn poll_clone(&mut self) {
        let Some(pending) = self.pending_clone.as_mut() else {
            return;
        };
        pending.tick += 1;
        match pending.rx.try_recv() {
            Ok(Ok(dest)) => {
                self.pending_clone = None;
                self.add_workspace(&dest);
                self.status_message =
                    Some(format!("Cloned into {}.", shorten_path(&dest, usize::MAX)));
            }
            Ok(Err(e)) => {
                self.pending_clone = None;
                self.status_message = Some(format!("Clone failed: {e}"));
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.pending_clone = None;
                self.status_message = Some("Clone failed unexpectedly.".to_string());
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }

    /// True while a clone is running; the screen blocks input until it lands.
    #[cfg(test)]
    fn is_cloning(&self) -> bool {
        self.pending_clone.is_some()
    }

    /// Record a new directory and put it at the top of the list, selected.
    fn add_workspace(&mut self, path: &str) {
        let _ = crate::recent_dirs::record_directory(path);
        self.all.retain(|w| w.path != path);
        self.all.insert(
            0,
            Workspace {
                path: path.to_string(),
                last_used: now_secs(),
                exists: Path::new(path).is_dir(),
                session_count: 0,
            },
        );
        self.search_query.clear();
        self.search_active = false;
        self.apply_filter();
        self.selected = 0;
        // A path may be reused after being forgotten; drop any stale git entry.
        self.git_info.remove(path);
        self.git_requested.remove(path);
    }

    pub fn handle_key(&mut self, key: KeyEvent) -> WorkspacesAction {
        // A clone is mutating the filesystem; swallow input until it finishes
        // rather than letting the user navigate or start a second one.
        if self.pending_clone.is_some() {
            return WorkspacesAction::None;
        }

        if self.modal.is_some() {
            return self.handle_modal_key(key);
        }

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
            KeyCode::Char('c') => {
                self.open_create_modal();
                WorkspacesAction::None
            }
            KeyCode::Char('g') => {
                self.open_clone_modal();
                WorkspacesAction::None
            }
            _ => WorkspacesAction::None,
        }
    }

    /// Modal keys: Tab/arrows switch field, Ctrl+T toggles init mode on the
    /// create form, Enter submits, Esc cancels.
    fn handle_modal_key(&mut self, key: KeyEvent) -> WorkspacesAction {
        if key.code == KeyCode::Esc {
            self.modal = None;
            return WorkspacesAction::None;
        }

        let Some(modal) = self.modal.take() else {
            return WorkspacesAction::None;
        };

        match modal {
            Modal::Create {
                mut parent,
                mut name,
                mut init,
                mut field,
                error,
            } => {
                match key.code {
                    KeyCode::Tab | KeyCode::Down | KeyCode::Up => {
                        field = match field {
                            ModalField::First => ModalField::Second,
                            ModalField::Second => ModalField::First,
                        };
                    }
                    KeyCode::Char('t') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                        init = init.toggled();
                    }
                    KeyCode::Enter => {
                        let err = self.submit_create(&parent, &name, init);
                        if err.is_none() {
                            return WorkspacesAction::None;
                        }
                        self.modal = Some(Modal::Create {
                            parent,
                            name,
                            init,
                            field,
                            error: err,
                        });
                        return WorkspacesAction::None;
                    }
                    KeyCode::Backspace => {
                        match field {
                            ModalField::First => parent.pop(),
                            ModalField::Second => name.pop(),
                        };
                    }
                    KeyCode::Char(c)
                        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                    {
                        match field {
                            ModalField::First => parent.push(c),
                            ModalField::Second => name.push(c),
                        }
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Create {
                    parent,
                    name,
                    init,
                    field,
                    error,
                });
            }
            Modal::Clone {
                mut repo,
                mut parent,
                mut field,
                error,
            } => {
                match key.code {
                    KeyCode::Tab | KeyCode::Down | KeyCode::Up => {
                        field = match field {
                            ModalField::First => ModalField::Second,
                            ModalField::Second => ModalField::First,
                        };
                    }
                    KeyCode::Enter => {
                        let err = self.submit_clone(&repo, &parent);
                        if err.is_none() {
                            return WorkspacesAction::None;
                        }
                        self.modal = Some(Modal::Clone {
                            repo,
                            parent,
                            field,
                            error: err,
                        });
                        return WorkspacesAction::None;
                    }
                    KeyCode::Backspace => {
                        match field {
                            ModalField::First => repo.pop(),
                            ModalField::Second => parent.pop(),
                        };
                    }
                    KeyCode::Char(c)
                        if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT =>
                    {
                        match field {
                            ModalField::First => repo.push(c),
                            ModalField::Second => parent.push(c),
                        }
                    }
                    _ => {}
                }
                self.modal = Some(Modal::Clone {
                    repo,
                    parent,
                    field,
                    error,
                });
            }
        }
        WorkspacesAction::None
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

    pub fn draw(&mut self, frame: &mut Frame, t: &Theme) {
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

        let status = if let Some(ref pending) = self.pending_clone {
            let frame_char = CLONE_SPINNER[pending.tick % CLONE_SPINNER.len()];
            Line::from(vec![
                Span::styled(format!("{frame_char} "), Style::default().fg(t.accent)),
                Span::styled(
                    self.status_message.clone().unwrap_or_default(),
                    Style::default().fg(t.accent),
                ),
            ])
        } else if self.search_active {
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
            "j/k move · enter new task · c create · g clone · x forget · / filter · q back",
            Style::default().fg(t.gray_dim),
        ))
        .alignment(Alignment::Center);
        frame.render_widget(Paragraph::new(footer), footer_area);

        if let Some(ref modal) = self.modal {
            draw_modal(frame, modal, t);
        }
    }

    fn draw_rows(&mut self, frame: &mut Frame, area: Rect, t: &Theme) {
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
        const BRANCH_W: usize = 18;
        const AGE_W: usize = 10;
        const SESS_W: usize = 8;
        let path_w = (area.width as usize).saturating_sub(BRANCH_W + AGE_W + SESS_W + 2);

        let now = now_secs();
        let visible = area.height as usize;
        // Keep the cursor on screen by scrolling the window, not the selection.
        let offset = self.selected.saturating_sub(visible.saturating_sub(1));

        // Only fetch git state for rows actually on screen.
        let onscreen: Vec<String> = self
            .filtered
            .iter()
            .skip(offset)
            .take(visible)
            .filter(|ws| ws.exists)
            .map(|ws| ws.path.clone())
            .collect();
        self.request_git_info(onscreen);

        let selected_idx = self.selected;
        let rows: Vec<(usize, Workspace)> = self
            .filtered
            .iter()
            .cloned()
            .enumerate()
            .skip(offset)
            .take(visible)
            .collect();

        let lines: Vec<Line> = rows
            .into_iter()
            .map(|(i, ws)| {
                let ws = &ws;
                let selected = i == selected_idx;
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
                // Absent from the map = still loading; present-but-None = not a
                // git repo. Both render blank rather than claiming a branch.
                let (branch, branch_style) = match self.git_info.get(&ws.path) {
                    Some(Some(info)) => {
                        let mark = if info.dirty { "✱ " } else { "" };
                        let style = if info.dirty {
                            Style::default().fg(t.accent)
                        } else {
                            Style::default().fg(t.gray)
                        };
                        (
                            truncate_str(&format!("{mark}{}", info.branch), BRANCH_W),
                            style,
                        )
                    }
                    Some(None) => (String::new(), Style::default().fg(t.gray_dim)),
                    // Missing dirs are never fetched, so they'd spin forever.
                    None if !ws.exists => (String::new(), Style::default().fg(t.gray_dim)),
                    None => ("…".to_string(), Style::default().fg(t.gray_dim)),
                };
                Line::from(vec![
                    Span::styled(
                        if selected { "▸ " } else { "  " },
                        Style::default().fg(t.accent),
                    ),
                    Span::styled(format!("{label:<path_w$}"), path_style),
                    Span::styled(format!("{branch:<BRANCH_W$}"), branch_style),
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

/// Render the create/clone form centered over the list.
fn draw_modal(frame: &mut Frame, modal: &Modal, t: &Theme) {
    let (title, fields, hint, error) = match modal {
        Modal::Create {
            parent,
            name,
            init,
            field,
            error,
        } => (
            " New workspace ",
            vec![
                ("Parent", parent.clone(), *field == ModalField::First),
                ("Name", name.clone(), *field == ModalField::Second),
                ("Init", init.label().to_string(), false),
            ],
            "tab switch · ctrl+t toggle init · enter create · esc cancel",
            error.clone(),
        ),
        Modal::Clone {
            repo,
            parent,
            field,
            error,
        } => (
            " Clone repository ",
            vec![
                ("Repo", repo.clone(), *field == ModalField::First),
                ("Parent", parent.clone(), *field == ModalField::Second),
            ],
            "org/repo · tab switch · enter clone · esc cancel",
            error.clone(),
        ),
    };

    let height = fields.len() as u16 + 5;
    let area = centered_modal(frame.area(), 60, height);
    frame.render_widget(Clear, area);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.accent))
        .title(Span::styled(
            title,
            Style::default()
                .fg(t.accent_bright)
                .add_modifier(Modifier::BOLD),
        ))
        .style(Style::default().bg(t.bg));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = fields
        .into_iter()
        .map(|(label, value, focused)| {
            let value_style = if focused {
                Style::default()
                    .fg(t.accent_bright)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(t.text)
            };
            Line::from(vec![
                Span::styled(
                    format!("{:>7} ", format!("{label}:")),
                    Style::default().fg(t.gray),
                ),
                Span::styled(value, value_style),
                // A block cursor marks the focused field.
                Span::styled(
                    if focused { "▏" } else { "" },
                    Style::default().fg(t.accent),
                ),
            ])
        })
        .collect();

    lines.push(Line::from(""));
    if let Some(err) = error {
        lines.push(Line::from(Span::styled(err, Style::default().fg(t.error))));
    }
    lines.push(Line::from(Span::styled(
        hint,
        Style::default().fg(t.gray_dim),
    )));

    frame.render_widget(Paragraph::new(lines), inner);
}

/// A horizontally-percentage, fixed-height box centered in `area`.
fn centered_modal(area: Rect, pct_x: u16, height: u16) -> Rect {
    let height = height.min(area.height);
    let y = area.y + (area.height.saturating_sub(height)) / 2;
    let width = area.width * pct_x / 100;
    let x = area.x + (area.width.saturating_sub(width)) / 2;
    Rect {
        x,
        y,
        width,
        height,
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
    fn test_parse_org_repo_accepts_valid() {
        assert_eq!(
            parse_org_repo("vtex/faststore"),
            Some(("vtex".into(), "faststore".into()))
        );
        assert_eq!(
            parse_org_repo("  my-org/my_repo.js  "),
            Some(("my-org".into(), "my_repo.js".into()))
        );
        // Trailing .git and slash are tolerated.
        assert_eq!(
            parse_org_repo("vtex/faststore.git"),
            Some(("vtex".into(), "faststore".into()))
        );
        assert_eq!(
            parse_org_repo("vtex/faststore/"),
            Some(("vtex".into(), "faststore".into()))
        );
    }

    #[test]
    fn test_parse_org_repo_rejects_invalid() {
        assert_eq!(parse_org_repo(""), None);
        assert_eq!(parse_org_repo("faststore"), None, "missing org");
        assert_eq!(parse_org_repo("a/b/c"), None, "too many segments");
        assert_eq!(parse_org_repo("/repo"), None);
        assert_eq!(parse_org_repo("org/"), None);
        assert_eq!(parse_org_repo("org name/repo"), None, "space");
        assert_eq!(
            parse_org_repo("https://github.com/org/repo"),
            None,
            "full URL is not org/repo"
        );
    }

    #[test]
    fn test_parse_org_repo_rejects_path_traversal() {
        // A dot-only segment would escape the parent directory.
        assert_eq!(parse_org_repo("../etc"), None);
        assert_eq!(parse_org_repo("org/.."), None);
        assert_eq!(parse_org_repo("org/."), None);
    }

    #[test]
    fn test_github_url() {
        assert_eq!(
            github_url("vtex/faststore"),
            "https://github.com/vtex/faststore.git"
        );
        // Already-suffixed input must not double up.
        assert_eq!(
            github_url("vtex/faststore.git"),
            "https://github.com/vtex/faststore.git"
        );
    }

    #[test]
    fn test_expand_tilde() {
        let home = dirs::home_dir().unwrap().to_string_lossy().to_string();
        assert_eq!(expand_tilde("~"), home);
        assert_eq!(expand_tilde("~/code"), format!("{home}/code"));
        assert_eq!(expand_tilde("/abs/path"), "/abs/path");
        // ~user is not resolvable, so it is left untouched.
        assert_eq!(expand_tilde("~bob/code"), "~bob/code");
    }

    #[test]
    fn test_create_makes_directory_and_adds_workspace() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().to_string();

        let mut s = screen(&[]);
        let err = s.submit_create(&parent, "newproj", InitMode::Plain);

        assert_eq!(err, None);
        assert!(tmp.path().join("newproj").is_dir());
        assert_eq!(s.all.len(), 1);
        assert_eq!(s.selected, 0);
        assert!(!tmp.path().join("newproj").join(".git").exists());
    }

    #[test]
    fn test_create_with_git_init_makes_repo() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().to_string();

        let mut s = screen(&[]);
        let err = s.submit_create(&parent, "repo", InitMode::GitInit);

        assert_eq!(err, None);
        assert!(tmp.path().join("repo").join(".git").exists());
    }

    #[test]
    fn test_create_rejects_bad_input() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().to_string();
        let mut s = screen(&[]);

        assert!(
            s.submit_create(&parent, "  ", InitMode::Plain)
                .unwrap()
                .contains("required")
        );
        assert!(
            s.submit_create(&parent, "a/b", InitMode::Plain)
                .unwrap()
                .contains("cannot contain")
        );
        assert!(
            s.submit_create("", "name", InitMode::Plain)
                .unwrap()
                .contains("required")
        );
        assert!(s.all.is_empty(), "nothing added on validation failure");
    }

    #[test]
    fn test_create_rejects_existing_directory() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let tmp = tempfile::tempdir().unwrap();
        let parent = tmp.path().to_string_lossy().to_string();
        std::fs::create_dir(tmp.path().join("taken")).unwrap();

        let mut s = screen(&[]);
        let err = s.submit_create(&parent, "taken", InitMode::Plain);
        assert!(err.unwrap().contains("already exists"));
        assert!(s.all.is_empty());
    }

    #[test]
    fn test_clone_rejects_malformed_repo() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let mut s = screen(&[]);
        let err = s.submit_clone("not-a-repo", "/tmp");
        assert!(err.unwrap().contains("org/repo"));
        assert!(s.all.is_empty());
        assert!(!s.is_cloning(), "validation failure starts no worker");
    }

    #[test]
    fn test_keys_are_swallowed_while_cloning() {
        let (_tx, rx) = mpsc::channel::<Result<String, String>>();
        let mut s = screen(&["/a", "/b"]);
        s.pending_clone = Some(PendingClone { rx, tick: 0 });

        // No navigation, no quitting, no second clone while one is in flight.
        assert_eq!(
            s.handle_key(key(KeyCode::Char('q'))),
            WorkspacesAction::None
        );
        assert_eq!(
            s.handle_key(key(KeyCode::Char('j'))),
            WorkspacesAction::None
        );
        assert_eq!(s.selected, 0);
        s.handle_key(key(KeyCode::Char('g')));
        assert!(s.modal.is_none());
    }

    #[test]
    fn test_poll_clone_applies_success() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let (tx, rx) = mpsc::channel();
        let mut s = screen(&[]);
        s.pending_clone = Some(PendingClone { rx, tick: 0 });
        tx.send(Ok("/cloned/repo".to_string())).unwrap();

        s.poll_clone();

        assert!(!s.is_cloning());
        assert_eq!(s.all.len(), 1);
        assert_eq!(s.all[0].path, "/cloned/repo");
        assert!(s.status_message.as_ref().unwrap().contains("Cloned into"));
    }

    #[test]
    fn test_poll_clone_reports_failure() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let (tx, rx) = mpsc::channel();
        let mut s = screen(&[]);
        s.pending_clone = Some(PendingClone { rx, tick: 0 });
        tx.send(Err("auth failed".to_string())).unwrap();

        s.poll_clone();

        assert!(!s.is_cloning());
        assert!(s.all.is_empty(), "nothing added on a failed clone");
        assert!(s.status_message.as_ref().unwrap().contains("auth failed"));
    }

    #[test]
    fn test_poll_clone_handles_dead_worker() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let (tx, rx) = mpsc::channel::<Result<String, String>>();
        let mut s = screen(&[]);
        s.pending_clone = Some(PendingClone { rx, tick: 0 });
        // Worker panicked without sending: must not hang the screen forever.
        drop(tx);

        s.poll_clone();

        assert!(!s.is_cloning());
        assert!(s.status_message.as_ref().unwrap().contains("failed"));
    }

    #[test]
    fn test_add_workspace_moves_existing_to_top() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let mut s = screen(&["/a", "/b"]);
        s.add_workspace("/b");

        assert_eq!(s.all.len(), 2, "no duplicate row");
        assert_eq!(s.all[0].path, "/b");
        assert_eq!(s.selected, 0);
    }

    #[test]
    fn test_add_workspace_clears_active_filter() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let mut s = screen(&["/home/alpha", "/home/beta"]);
        s.handle_key(key(KeyCode::Char('/')));
        s.handle_key(key(KeyCode::Char('z')));
        assert!(s.filtered.is_empty(), "filter matches nothing");

        s.add_workspace("/home/gamma");
        // The new row must be visible, not hidden behind a stale filter.
        assert!(!s.search_active);
        assert_eq!(s.filtered.len(), 3);
        assert_eq!(s.filtered[0].path, "/home/gamma");
    }

    #[test]
    fn test_c_and_g_open_modals() {
        let mut s = screen(&["/a"]);
        s.handle_key(key(KeyCode::Char('c')));
        assert!(matches!(s.modal, Some(Modal::Create { .. })));

        s.handle_key(key(KeyCode::Esc));
        assert!(s.modal.is_none(), "esc closes the modal");

        s.handle_key(key(KeyCode::Char('g')));
        assert!(matches!(s.modal, Some(Modal::Clone { .. })));
    }

    #[test]
    fn test_modal_swallows_list_keys() {
        let mut s = screen(&["/a", "/b"]);
        s.handle_key(key(KeyCode::Char('c')));
        // 'j' types into the field rather than moving the list selection.
        s.handle_key(key(KeyCode::Char('j')));
        assert_eq!(s.selected, 0);
        match &s.modal {
            Some(Modal::Create { name, .. }) => assert_eq!(name, "j"),
            other => panic!("expected create modal, got {other:?}"),
        }
    }

    #[test]
    fn test_modal_q_does_not_quit_screen() {
        let mut s = screen(&["/a"]);
        s.handle_key(key(KeyCode::Char('c')));
        let action = s.handle_key(key(KeyCode::Char('q')));
        assert_eq!(action, WorkspacesAction::None, "q is typed, not a back key");
    }

    #[test]
    fn test_create_modal_tab_switches_field_and_types() {
        let mut s = screen(&[]);
        s.handle_key(key(KeyCode::Char('c')));
        // Starts on Name.
        s.handle_key(key(KeyCode::Char('x')));
        s.handle_key(key(KeyCode::Tab));
        s.handle_key(key(KeyCode::Char('y')));

        match &s.modal {
            Some(Modal::Create { parent, name, .. }) => {
                assert_eq!(name, "x");
                assert!(parent.ends_with('y'), "tab moved focus to parent");
            }
            other => panic!("expected create modal, got {other:?}"),
        }
    }

    #[test]
    fn test_create_modal_backspace_edits_focused_field() {
        let mut s = screen(&[]);
        s.handle_key(key(KeyCode::Char('c')));
        s.handle_key(key(KeyCode::Char('a')));
        s.handle_key(key(KeyCode::Char('b')));
        s.handle_key(key(KeyCode::Backspace));

        match &s.modal {
            Some(Modal::Create { name, .. }) => assert_eq!(name, "a"),
            other => panic!("expected create modal, got {other:?}"),
        }
    }

    #[test]
    fn test_ctrl_t_toggles_init_mode() {
        let mut s = screen(&[]);
        s.handle_key(key(KeyCode::Char('c')));
        match &s.modal {
            Some(Modal::Create { init, .. }) => assert_eq!(*init, InitMode::GitInit),
            other => panic!("expected create modal, got {other:?}"),
        }

        s.handle_key(KeyEvent::new(KeyCode::Char('t'), KeyModifiers::CONTROL));
        match &s.modal {
            Some(Modal::Create { init, .. }) => assert_eq!(*init, InitMode::Plain),
            other => panic!("expected create modal, got {other:?}"),
        }
    }

    #[test]
    fn test_modal_keeps_input_and_shows_error_on_failed_submit() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let mut s = screen(&[]);
        s.handle_key(key(KeyCode::Char('g')));
        for c in "bogus".chars() {
            s.handle_key(key(KeyCode::Char(c)));
        }
        s.handle_key(key(KeyCode::Enter));

        match &s.modal {
            Some(Modal::Clone { repo, error, .. }) => {
                assert_eq!(repo, "bogus", "typed text survives a failed submit");
                assert!(error.as_ref().unwrap().contains("org/repo"));
            }
            other => panic!("modal should stay open on error, got {other:?}"),
        }
    }

    #[test]
    fn test_successful_create_closes_modal() {
        unsafe { std::env::set_var("VAN_DAMME_TEST", "1") };
        let tmp = tempfile::tempdir().unwrap();
        let mut s = screen(&[]);
        s.modal = Some(Modal::Create {
            parent: tmp.path().to_string_lossy().to_string(),
            name: "proj".to_string(),
            init: InitMode::Plain,
            field: ModalField::Second,
            error: None,
        });
        s.handle_key(key(KeyCode::Enter));

        assert!(s.modal.is_none());
        assert_eq!(s.all.len(), 1);
    }

    #[test]
    fn test_poll_git_info_stores_results() {
        let mut s = screen(&["/a"]);
        s.git_tx
            .send((
                "/a".to_string(),
                Some(DirGitInfo {
                    branch: "main".to_string(),
                    dirty: true,
                }),
            ))
            .unwrap();
        s.poll_git_info();

        assert_eq!(
            s.git_info.get("/a").unwrap().as_ref().unwrap().branch,
            "main"
        );
    }

    #[test]
    fn test_git_info_requested_once_per_path() {
        let mut s = screen(&["/a"]);
        s.request_git_info(vec!["/a".to_string()]);
        s.request_git_info(vec!["/a".to_string()]);
        assert_eq!(s.git_requested.len(), 1);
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
