# Feature Ideas

## 1. Session Output Preview

Show the last N lines of Claude's output in a side pane without attaching to the tmux session. Users can triage which session needs attention at a glance. Could use a horizontal or vertical split in the TUI, toggled with a keybinding (e.g., `p` for preview). Implementation would read from tmux's capture-pane or a log file that each session writes to. The preview should auto-refresh on tick and scroll independently from the session list.

## 2. Session Grouping and Tagging

Allow users to assign tags or group labels to sessions (e.g., by project name, priority, or custom labels). The session list view can then be filtered or sorted by group. Tags could be set at launch time via the new-task form or added/edited later with a keybinding. Stored as an additional field in `sessions.json`. Visual indicators like colored badges or prefix labels in the list would make groups scannable.

## 3. Notifications

Send a desktop notification when a session's state changes to "waiting for user" or when a session completes. On macOS, use `osascript` to post to Notification Center, or trigger an iTerm badge/bell. Could also support a configurable webhook for integration with Slack or other tools. A user preference in a config file would control which state transitions trigger notifications and which delivery method to use.

## 4. Session Templates

Save frequently-used task configurations (directory, prompt, CLI args, title pattern) as named templates. Users can select a template when creating a new task instead of filling out the form manually. Templates stored in `~/.van-damme/templates.json` or a `templates/` directory with one file per template. The new-task screen would offer a template picker (e.g., `Ctrl-T`) that populates the form fields. Useful for repetitive workflows like "review PR in repo X" or "run tests then fix failures."

## 5. Cost and Token Tracking

Aggregate token usage and estimated cost per session by parsing Claude Code's output or reading its metadata files. Display running totals in the session list as an additional column (e.g., `12.3k tokens / $0.04`). A summary view (`g` for global stats) could show total spend across all sessions, broken down by time period. Helps users stay aware of consumption when running many concurrent agents.

## 6. Session Log Search

Full-text search across all session transcripts without attaching to any session. Triggered by a keybinding (e.g., `/` or `Ctrl-F`) that opens a search bar. Results show matching lines with session name and timestamp context. Could index tmux scrollback buffers or dedicated log files. Useful for finding which session produced a specific error or made a specific change.

## 7. Auto-Resume and Restart

Detect sessions that have crashed, disconnected, or exited unexpectedly. Show a distinct state icon in the session list (e.g., `✗` or `💀`). Offer one-key restart (`R`) that re-launches with the same configuration (directory, prompt, args). Could also support an auto-restart policy per session or globally, with a configurable retry limit. The original session's tmux window would be reused or replaced.

## 8. Session Dependency Chains

Define pipelines where session B launches automatically when session A finishes successfully. Configured at task creation time ("after session X completes, run Y"). Could support simple linear chains or fan-out patterns. State tracked in `sessions.json` with a `depends_on` field. The session list would show chain relationships visually (indentation or connector lines). Useful for multi-step workflows like "refactor module → run tests → fix failures."

## 9. Diff Preview

Show a git diff summary for each session's working directory directly in the TUI. A keybinding (e.g., `d`) opens a diff pane showing changed files and a stat summary (insertions/deletions). Could also show the full diff in a scrollable view. Helps users understand what each agent has changed before switching to review. Reads from `git diff --stat` in the session's configured directory.

## 10. Multi-Select Batch Operations

Select multiple sessions at once (e.g., `Space` to toggle, `Ctrl-A` to select all) and perform batch operations: kill, restart, tag, or export logs. A visual indicator (checkbox or highlight) shows which sessions are selected. Confirmation prompt before destructive operations. Reduces friction when managing many concurrent sessions — e.g., killing all idle sessions or restarting all failed ones at once.
