mod app;
mod autocomplete;
mod event;
mod git;
mod grouped_list;
mod install;
mod preferences;
mod process_hook;
mod recent_dirs;
mod session;
mod session_launcher;
mod session_list;
mod splash;
pub mod theme;
mod tmux;
mod tui;
mod workspaces;

use std::sync::mpsc;
use std::thread;

use color_eyre::Result;
use ratatui::layout::{Constraint, Flex, Layout};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};

use app::{Action, App};
use event::{Event, EventHandler};
use session_list::{SessionList, SessionListAction};
use workspaces::{WorkspacesAction, WorkspacesScreen};

#[derive(Debug)]
enum Screen {
    SessionList,
    NewTask,
    Launching,
    Workspaces,
}

struct LaunchState {
    session_name: String,
    progress_rx: mpsc::Receiver<String>,
    result_rx: mpsc::Receiver<Result<(), String>>,
    messages: Vec<String>,
    tick: usize,
    /// If true, this is a plain tmux session (no Claude) — switch to it on success.
    plain_tmux: bool,
}

const SPINNER: &[char] = &['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    if args.get(1).is_some_and(|a| a == "process-hook") {
        return process_hook::run();
    }
    if args.get(1).is_some_and(|a| a == "install") {
        return install::run_install();
    }
    if args.get(1).is_some_and(|a| a == "uninstall") {
        return install::run_uninstall();
    }
    if args.get(1).is_some_and(|a| a == "add-dir") {
        let dir = args.get(2).cloned().unwrap_or_else(|| {
            std::env::current_dir()
                .expect("could not determine current directory")
                .to_string_lossy()
                .to_string()
        });
        let abs = std::path::Path::new(&dir)
            .canonicalize()
            .unwrap_or_else(|_| std::path::PathBuf::from(&dir));
        recent_dirs::record_directory(&abs.to_string_lossy())?;
        println!("Added {} to recent directories", abs.display());
        return Ok(());
    }

    color_eyre::install()?;

    let mut terminal = tui::init()?;
    let events = EventHandler::new(80);

    let sessions = session::default_db_path()
        .and_then(|p| session::SessionDb::open(&p))
        .map(|db| db.sessions.clone())
        .unwrap_or_default();
    // Filter to only sessions still alive in tmux
    let alive: Vec<_> = sessions
        .into_iter()
        .filter(|s| tmux::session_exists(&s.tmux_session_name).unwrap_or(false))
        .collect();

    let mut session_list = SessionList::new(alive);
    let recent_dirs = recent_dirs::recent_directories(usize::MAX).unwrap_or_default();
    let last_model = preferences::load_last_model();
    let mut app = App::with_recent_dirs_mode_and_model(
        recent_dirs.clone(),
        app::FormMode::NewTask,
        last_model.as_deref(),
    );
    let mut screen = Screen::SessionList;
    let mut launch_state: Option<LaunchState> = None;
    let mut workspaces_screen: Option<WorkspacesScreen> = None;
    let mut running = true;
    let mut current_theme = preferences::load_theme();
    let mut prefs_mtime: Option<std::time::SystemTime> = preferences::prefs_mtime();

    while running {
        terminal.draw(|frame| {
            let t = &current_theme;
            // Fill entire screen with theme background
            frame.render_widget(
                Block::default().style(Style::default().bg(t.bg)),
                frame.area(),
            );
            // Always draw session list as the base layer
            session_list.draw(frame, t);
            // Overlay new task form or launching spinner on top
            match screen {
                Screen::SessionList => {}
                Screen::NewTask => app.draw(frame, t),
                Screen::Launching => {
                    if let Some(ref state) = launch_state {
                        draw_launching(frame, state, t);
                    }
                }
                Screen::Workspaces => {
                    if let Some(ref mut ws) = workspaces_screen {
                        ws.draw(frame, t);
                    }
                }
            }
        })?;

        match events.next()? {
            Event::Key(key) => {
                if key.kind == crossterm::event::KeyEventKind::Press {
                    match screen {
                        Screen::SessionList => {
                            let action = session_list.handle_key(key);
                            match action {
                                SessionListAction::Quit => {
                                    running = false;
                                }
                                SessionListAction::NewTask => {
                                    let recent = recent_dirs::recent_directories(usize::MAX)
                                        .unwrap_or_default();
                                    let last_model = preferences::load_last_model();
                                    app = App::with_recent_dirs_mode_and_model(
                                        recent,
                                        app::FormMode::NewTask,
                                        last_model.as_deref(),
                                    );
                                    screen = Screen::NewTask;
                                }
                                SessionListAction::NewTmuxSession => {
                                    let recent = recent_dirs::recent_directories(usize::MAX)
                                        .unwrap_or_default();
                                    app = App::with_recent_dirs_and_mode(
                                        recent,
                                        app::FormMode::NewTmuxSession,
                                    );
                                    screen = Screen::NewTask;
                                }
                                SessionListAction::Workspaces => {
                                    workspaces_screen =
                                        Some(WorkspacesScreen::load(session_list.all_sessions()));
                                    screen = Screen::Workspaces;
                                }
                                SessionListAction::Attach { session_name } => {
                                    tui::restore()?;
                                    let _ = tmux::switch_to_session(&session_name);
                                    terminal = tui::init()?;
                                    session_list.refresh();
                                }
                                SessionListAction::None => {}
                            }
                        }
                        Screen::NewTask => {
                            let action = app.handle_key(key);
                            match action {
                                Action::Submit {
                                    title,
                                    directory,
                                    git_mode,
                                    branch_name,
                                    prompt,
                                    claude_command,
                                    model_selection,
                                } => {
                                    let session_name = tmux::sanitize_session_name(&title);
                                    let _ =
                                        preferences::save_last_model(model_selection.model_id());
                                    let state = spawn_launch(
                                        session_name,
                                        title,
                                        directory,
                                        git_mode,
                                        branch_name,
                                        prompt,
                                        claude_command,
                                        model_selection,
                                    );
                                    launch_state = Some(state);
                                    screen = Screen::Launching;
                                }
                                Action::SubmitTmuxSession { title, directory } => {
                                    let session_name = tmux::sanitize_session_name(&title);
                                    let state = spawn_tmux_launch(session_name, directory);
                                    launch_state = Some(state);
                                    screen = Screen::Launching;
                                }
                                Action::Quit => {
                                    // Go back to session list instead of quitting
                                    session_list.refresh();
                                    screen = Screen::SessionList;
                                }
                                Action::None => {}
                            }
                        }
                        Screen::Workspaces => {
                            let action = workspaces_screen
                                .as_mut()
                                .map(|ws| ws.handle_key(key))
                                .unwrap_or(WorkspacesAction::None);
                            match action {
                                WorkspacesAction::Back => {
                                    workspaces_screen = None;
                                    screen = Screen::SessionList;
                                }
                                WorkspacesAction::NewTaskIn(directory) => {
                                    let recent = recent_dirs::recent_directories(usize::MAX)
                                        .unwrap_or_default();
                                    let last_model = preferences::load_last_model();
                                    app = App::with_recent_dirs_mode_and_model(
                                        recent,
                                        app::FormMode::NewTask,
                                        last_model.as_deref(),
                                    );
                                    app.set_directory(&directory);
                                    workspaces_screen = None;
                                    screen = Screen::NewTask;
                                }
                                WorkspacesAction::None => {}
                            }
                        }
                        Screen::Launching => {
                            // Ignore keys while launching
                        }
                    }
                }
            }
            Event::Tick => match screen {
                Screen::SessionList => {
                    // Hot-reload preferences (including theme) when file changes.
                    let new_mtime = preferences::prefs_mtime();
                    if new_mtime != prefs_mtime {
                        prefs_mtime = new_mtime;
                        current_theme = preferences::load_theme();
                    }
                    session_list.refresh_states();
                    session_list.refresh_preview();
                    session_list.tick_splash();
                    session_list.poll_worktree_deletes();
                    session_list.expire_status();
                }
                Screen::Launching => {
                    if let Some(ref mut state) = launch_state {
                        state.tick += 1;

                        // Drain progress messages
                        while let Ok(msg) = state.progress_rx.try_recv() {
                            state.messages.push(msg);
                        }

                        // Check if the launch finished
                        match state.result_rx.try_recv() {
                            Ok(result) => {
                                let session_name = state.session_name.clone();
                                let is_plain_tmux = state.plain_tmux;
                                launch_state = None;
                                match result {
                                    Ok(()) => {
                                        if is_plain_tmux {
                                            // Switch directly to the plain tmux session
                                            tui::restore()?;
                                            let _ = tmux::switch_to_session(&session_name);
                                            terminal = tui::init()?;
                                        }
                                        session_list.refresh();
                                        session_list.select_by_name(&session_name);
                                        screen = Screen::SessionList;
                                    }
                                    Err(e) => {
                                        app.error_message = Some(e);
                                        screen = Screen::NewTask;
                                    }
                                }
                            }
                            Err(mpsc::TryRecvError::Disconnected) => {
                                // Thread panicked or exited without sending
                                launch_state = None;
                                app.error_message =
                                    Some("Session launch failed unexpectedly".into());
                                screen = Screen::NewTask;
                            }
                            Err(mpsc::TryRecvError::Empty) => {
                                // Still running, keep waiting
                            }
                        }
                    }
                }
                Screen::Workspaces => {
                    if let Some(ref mut ws) = workspaces_screen {
                        ws.poll_git_info();
                        ws.poll_clone();
                    }
                }
                _ => {}
            },
        }
    }

    if crossterm::terminal::is_raw_mode_enabled()? {
        tui::restore()?;
    }

    // Restore the terminal *before* waiting on background worktree deletions so
    // a slow delete prints a plain-text notice instead of freezing on the
    // alternate screen. Anything still running past the timeout is abandoned.
    if session_list.has_pending_worktree_deletes() {
        println!("Finishing worktree cleanup...");
        for msg in session_list.drain_worktree_deletes(std::time::Duration::from_secs(5)) {
            println!("{msg}");
        }
    }

    Ok(())
}

fn draw_launching(frame: &mut ratatui::Frame, state: &LaunchState, t: &theme::Theme) {
    let area = frame.area();

    let box_width = 60u16.min(area.width.saturating_sub(4));
    let content_lines = state.messages.len() as u16 + 1; // +1 for spinner line
    let box_height = (content_lines + 2)
        .min(area.height.saturating_sub(4))
        .max(5); // +2 for borders

    let [vert_area] = Layout::vertical([Constraint::Length(box_height)])
        .flex(Flex::Center)
        .areas(area);
    let [centered] = Layout::horizontal([Constraint::Length(box_width)])
        .flex(Flex::Center)
        .areas(vert_area);

    frame.render_widget(Clear, centered);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::default().fg(t.accent))
        .title(" Launching Session ")
        .title_style(Style::default().fg(t.accent_bright))
        .style(Style::default().bg(t.bg));

    let spinner_char = SPINNER[state.tick % SPINNER.len()];

    let mut lines: Vec<Line> = state
        .messages
        .iter()
        .map(|msg| {
            Line::from(vec![
                Span::styled("  ✓ ", Style::default().fg(t.green)),
                Span::styled(msg.clone(), Style::default().fg(t.text)),
            ])
        })
        .collect();

    // Add the current spinner line
    let spinner_text = if state.messages.is_empty() {
        "Starting...".to_string()
    } else {
        "Working...".to_string()
    };
    lines.push(Line::from(vec![
        Span::styled(
            format!("  {spinner_char} "),
            Style::default().fg(t.accent_bright),
        ),
        Span::styled(spinner_text, Style::default().fg(t.gray_dim)),
    ]));

    let paragraph = Paragraph::new(lines)
        .block(block)
        .style(Style::default().bg(t.bg));
    frame.render_widget(paragraph, centered);
}

#[allow(clippy::too_many_arguments)]
fn spawn_launch(
    session_name: String,
    title: String,
    directory: String,
    git_mode: app::GitMode,
    branch_name: Option<String>,
    prompt: Option<String>,
    claude_command: String,
    model_selection: app::ModelSelection,
) -> LaunchState {
    let (progress_tx, progress_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    thread::spawn(move || {
        let result = run_launch_session(
            &title,
            &directory,
            git_mode,
            branch_name.as_deref(),
            prompt.as_deref(),
            &claude_command,
            model_selection,
            &progress_tx,
        );
        let _ = result_tx.send(result.map_err(|e| format!("{e}")));
    });

    LaunchState {
        session_name,
        progress_rx,
        result_rx,
        messages: Vec::new(),
        tick: 0,
        plain_tmux: false,
    }
}

#[allow(clippy::too_many_arguments)]
fn run_launch_session(
    title: &str,
    directory: &str,
    git_mode: app::GitMode,
    branch_name: Option<&str>,
    prompt: Option<&str>,
    claude_command: &str,
    model_selection: app::ModelSelection,
    progress: &mpsc::Sender<String>,
) -> Result<()> {
    if std::process::Command::new("tmux")
        .arg("-V")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_err()
    {
        return Err(color_eyre::eyre::eyre!(
            "tmux is not installed or not in PATH"
        ));
    }

    let claude_session_id = uuid::Uuid::new_v4().to_string();
    let db_path = session::default_db_path()?;
    let mut db = session_launcher::RealSessionDb::open(&db_path)?;

    let result = session_launcher::SessionLauncher::new(
        &session_launcher::RealGitAdapter,
        &session_launcher::RealTmuxAdapter,
        &mut db,
    )
    .launch(
        title,
        directory,
        git_mode,
        branch_name,
        prompt,
        claude_command,
        model_selection,
        &claude_session_id,
        &|msg: &str| {
            let _ = progress.send(msg.to_string());
        },
    );

    if result.is_ok() {
        recent_dirs::record_directory(directory)?;
    }

    result
}

fn spawn_tmux_launch(session_name: String, directory: String) -> LaunchState {
    let (progress_tx, progress_rx) = mpsc::channel();
    let (result_tx, result_rx) = mpsc::channel();
    let name = session_name.clone();
    thread::spawn(move || {
        let result = launch_tmux_session(&name, &directory, &progress_tx);
        let _ = result_tx.send(result.map_err(|e| format!("{e}")));
    });

    LaunchState {
        session_name,
        progress_rx,
        result_rx,
        messages: Vec::new(),
        tick: 0,
        plain_tmux: true,
    }
}

fn launch_tmux_session(
    session_name: &str,
    directory: &str,
    progress: &mpsc::Sender<String>,
) -> Result<()> {
    if session_name.is_empty() {
        return Err(color_eyre::eyre::eyre!(
            "Title produces an empty session name"
        ));
    }

    if tmux::session_exists(session_name)? {
        return Err(color_eyre::eyre::eyre!(
            "tmux session '{session_name}' already exists"
        ));
    }

    let _ = progress.send("Creating tmux session...".into());

    let tmux_session = tmux::create_plain_session(session_name, directory)?;

    {
        let db_path = session::default_db_path()?;
        let mut db = session::SessionDb::open(&db_path)?;
        let created_at = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let dir = {
            let t = directory.trim_end_matches('/');
            if t.is_empty() {
                "/".to_string()
            } else {
                t.to_string()
            }
        };
        db.sessions.push(session::SessionRecord {
            tmux_session_id: tmux_session.session_id,
            tmux_session_name: session_name.to_string(),
            claude_session_id: None,
            directory: dir,
            created_at,
            state: session::SessionState::Idle,
            claude_command: "claude".to_string(),
            model_id: None,
            branch_name: None,
        });
        db.save()?;
    }

    recent_dirs::record_directory(directory)?;

    let _ = progress.send("Session launched".into());

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use app::InputField;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};
    use tui_input::Input;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent {
            code,
            modifiers: KeyModifiers::NONE,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn test_esc_quits() {
        let mut app = App::new();
        let action = app.handle_key(press(KeyCode::Esc));
        assert_eq!(action, Action::Quit);
        assert!(!app.running);
    }

    #[test]
    fn test_submit_returns_action() {
        let mut app = App::new();
        app.dir_input = Input::new("/tmp".to_string());
        app.title_input = Input::new("test task".to_string());
        app.focused_field = InputField::Title;
        let action = app.handle_key(press(KeyCode::Enter));
        assert!(matches!(action, Action::Submit { .. }));
    }

    #[test]
    fn test_sanitize_produces_valid_name() {
        let name = tmux::sanitize_session_name("My Cool Task!");
        assert_eq!(name, "my-cool-task");
    }

    #[test]
    fn test_launch_state_spinner_cycles() {
        let (_ptx, prx) = mpsc::channel();
        let (_rtx, rrx) = mpsc::channel();
        let state = LaunchState {
            session_name: "test".into(),
            progress_rx: prx,
            result_rx: rrx,
            messages: vec!["Step 1 done".into()],
            tick: 0,
            plain_tmux: false,
        };
        assert_eq!(SPINNER[state.tick % SPINNER.len()], '⠋');
    }

    #[test]
    fn test_launch_state_receives_progress() {
        let (ptx, prx) = mpsc::channel();
        let (_rtx, rrx) = mpsc::channel();
        let mut state = LaunchState {
            session_name: "test".into(),
            progress_rx: prx,
            result_rx: rrx,
            messages: Vec::new(),
            tick: 0,
            plain_tmux: false,
        };

        ptx.send("Step 1".into()).unwrap();
        ptx.send("Step 2".into()).unwrap();

        while let Ok(msg) = state.progress_rx.try_recv() {
            state.messages.push(msg);
        }

        assert_eq!(state.messages, vec!["Step 1", "Step 2"]);
    }
}
