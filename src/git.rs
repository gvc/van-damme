use color_eyre::{Result, eyre::eyre};
use std::process::Command;

use crate::session_launcher::GitUndo;

/// Prepare a branch in the given directory: stash if dirty, create/checkout branch, sync with origin.
/// Returns a `GitUndo` describing how to reverse the checkout on failure.
pub fn prepare_branch(directory: &str, branch_name: &str) -> Result<GitUndo> {
    let original = current_branch(directory)?;
    stash_if_dirty(directory, &format!("switching to {branch_name}"))?;

    let local_exists = branch_exists_locally(directory, branch_name)?;

    if local_exists {
        run_git(directory, &["checkout", branch_name])?;
        Ok(GitUndo::CheckoutBranch(original))
    } else {
        run_git(directory, &["checkout", "-b", branch_name])?;
        sync_with_origin(directory, branch_name);
        Ok(GitUndo::CheckoutAndDeleteBranch {
            original,
            created: branch_name.to_string(),
        })
    }
}

/// Prepare the repo for worktree creation: stash if dirty, checkout main, and pull latest.
/// Calls `on_step` with a message for each step so the UI can show progress.
/// Returns a `GitUndo` describing how to reverse the checkout on failure.
pub fn prepare_worktree(directory: &str, on_step: &dyn Fn(&str)) -> Result<GitUndo> {
    let original = current_branch(directory)?;

    on_step("Detecting main branch...");
    let main_branch = detect_main_branch(directory)?;

    on_step("Stashing changes (if any)...");
    stash_if_dirty(
        directory,
        &format!("worktree creation (switching to {main_branch})"),
    )?;

    on_step(&format!("Checking out '{main_branch}'..."));
    run_git(directory, &["checkout", &main_branch])?;

    on_step(&format!("Pulling latest from origin/{main_branch}..."));
    // Best-effort: skip pull when there's no remote origin
    let _ = Command::new("git")
        .args(["pull", "origin", &main_branch])
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    Ok(GitUndo::CheckoutBranch(original))
}

/// Reverse the git state changes described by `undo`.
pub fn undo(directory: &str, undo: GitUndo) -> Result<()> {
    match undo {
        GitUndo::CheckoutBranch(branch) => {
            run_git(directory, &["checkout", &branch])?;
        }
        GitUndo::CheckoutAndDeleteBranch { original, created } => {
            run_git(directory, &["checkout", &original])?;
            run_git(directory, &["branch", "-D", &created])?;
        }
        GitUndo::Nothing => {}
    }
    Ok(())
}

/// Stash uncommitted changes if the working tree is dirty.
fn stash_if_dirty(directory: &str, context: &str) -> Result<()> {
    if has_uncommitted_changes(directory)? {
        let output = Command::new("git")
            .args([
                "stash",
                "push",
                "-m",
                &format!("van-damme: auto-stash before {context}"),
            ])
            .current_dir(directory)
            .output()?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(eyre!("Failed to stash changes: {stderr}"));
        }
    }
    Ok(())
}

/// Fetch from origin and fast-forward merge. Best-effort — won't fail if remote doesn't exist.
fn sync_with_origin(directory: &str, branch_name: &str) {
    let fetch_result = Command::new("git")
        .args(["fetch", "origin", branch_name])
        .current_dir(directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();

    if let Ok(status) = fetch_result
        && status.success()
    {
        let remote_ref = format!("origin/{branch_name}");
        let merge_output = Command::new("git")
            .args(["merge", "--ff-only", &remote_ref])
            .current_dir(directory)
            .output();
        if let Ok(output) = merge_output
            && !output.status.success()
        {
            // ff-only failed (diverged history) — try rebase instead
            let _ = Command::new("git")
                .args(["rebase", &remote_ref])
                .current_dir(directory)
                .output();
        }
    }
}

/// Detect the main branch name for a repository.
/// Tries: origin/HEAD symbolic ref → "main" exists → "master" exists.
fn detect_main_branch(directory: &str) -> Result<String> {
    // Try symbolic-ref of origin/HEAD
    let output = Command::new("git")
        .args(["symbolic-ref", "refs/remotes/origin/HEAD"])
        .current_dir(directory)
        .output();

    if let Ok(out) = output
        && out.status.success()
    {
        let refpath = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if let Some(branch) = refpath.rsplit('/').next()
            && !branch.is_empty()
        {
            return Ok(branch.to_string());
        }
    }

    // Fallback: check for "main" branch locally
    if branch_exists_locally(directory, "main")? {
        return Ok("main".to_string());
    }

    // Fallback: check for "master" branch locally
    if branch_exists_locally(directory, "master")? {
        return Ok("master".to_string());
    }

    Err(eyre!(
        "Could not detect main branch: no origin/HEAD, 'main', or 'master' branch found"
    ))
}

fn current_branch(directory: &str) -> Result<String> {
    let output = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(eyre!("Failed to get current branch"));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn has_uncommitted_changes(directory: &str) -> Result<bool> {
    let output = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(directory)
        .output()?;
    if !output.status.success() {
        return Err(eyre!("Failed to check git status"));
    }
    Ok(!output.stdout.is_empty())
}

/// Branch name and dirty flag for a directory, as shown in the workspaces list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirGitInfo {
    pub branch: String,
    pub dirty: bool,
}

/// Read branch and dirty state for `directory`. `None` when it isn't a git repo
/// or git fails, which the caller renders as a blank column.
///
/// `stdin` is nulled and `GIT_TERMINAL_PROMPT=0` set so git can never block on a
/// prompt — this runs off the UI thread while the TUI holds the terminal, so a
/// prompt would be invisible and would hang the worker forever.
pub fn dir_git_info(directory: &str) -> Option<DirGitInfo> {
    let branch_out = Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !branch_out.status.success() {
        return None;
    }
    let branch = String::from_utf8_lossy(&branch_out.stdout)
        .trim()
        .to_string();
    if branch.is_empty() {
        return None;
    }

    // A repo with no commits yet has no resolvable HEAD; treat it as clean
    // rather than dropping the row's branch entirely.
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success())
        .is_some_and(|o| !o.stdout.is_empty());

    Some(DirGitInfo { branch, dirty })
}

/// Run `git init` in an existing directory.
pub fn init_repo(directory: &str) -> Result<()> {
    run_git(directory, &["init"])
}

/// Clone `url` into `parent/name`. Returns the created directory on success.
///
/// Refuses to clone onto an existing path rather than letting git fail partway,
/// and nulls stdin plus disables terminal prompts so a private repo without
/// working credentials fails fast instead of hanging on a hidden auth prompt.
pub fn clone_repo(url: &str, parent: &str, name: &str) -> Result<String> {
    let dest = std::path::Path::new(parent).join(name);
    if dest.exists() {
        return Err(eyre!("{} already exists", dest.display()));
    }
    std::fs::create_dir_all(parent)?;

    let output = Command::new("git")
        .args(["clone", url, &dest.to_string_lossy()])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(eyre!("{}", stderr.trim()));
    }
    Ok(dest.to_string_lossy().to_string())
}

/// Return names of existing worktrees under `<directory>/.claude/worktrees/`.
/// Returns subdirectory names only (not full paths). Returns empty vec if none exist.
pub fn list_worktrees(directory: &str) -> Vec<String> {
    let worktrees_path = std::path::Path::new(directory)
        .join(".claude")
        .join("worktrees");
    match std::fs::read_dir(&worktrees_path) {
        Ok(entries) => entries
            .filter_map(|e| e.ok())
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Return all local branch names in `directory`. Returns empty vec on error.
pub fn get_local_branches(directory: &str) -> Vec<String> {
    let output = Command::new("git")
        .args(["branch", "--format=%(refname:short)"])
        .current_dir(directory)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output();
    match output {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(|l| l.trim().to_string())
            .filter(|l| !l.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

fn branch_exists_locally(directory: &str, branch_name: &str) -> Result<bool> {
    let output = Command::new("git")
        .args(["rev-parse", "--verify", branch_name])
        .current_dir(directory)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()?;
    Ok(output.success())
}

fn run_git(directory: &str, args: &[&str]) -> Result<()> {
    let output = Command::new("git")
        .args(args)
        .current_dir(directory)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stdout = String::from_utf8_lossy(&output.stdout);
        return Err(eyre!(
            "git {} failed (exit {}): stderr={} stdout={}",
            args.join(" "),
            output.status,
            stderr.trim(),
            stdout.trim()
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn init_test_repo(dir: &std::path::Path) {
        Command::new("git")
            .args(["init"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(dir)
            .output()
            .unwrap();
        // Create initial commit so we have a branch to work with
        std::fs::write(dir.join("README.md"), "init").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(dir)
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "initial"])
            .current_dir(dir)
            .output()
            .unwrap();
        // Ensure the default branch is called "main" regardless of git config
        Command::new("git")
            .args(["branch", "-M", "main"])
            .current_dir(dir)
            .output()
            .unwrap();
    }

    #[test]
    fn test_has_uncommitted_changes_clean() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let result = has_uncommitted_changes(tmp.path().to_str().unwrap()).unwrap();
        assert!(!result);
    }

    #[test]
    fn test_has_uncommitted_changes_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        std::fs::write(tmp.path().join("dirty.txt"), "dirty").unwrap();
        let result = has_uncommitted_changes(tmp.path().to_str().unwrap()).unwrap();
        assert!(result);
    }

    #[test]
    fn test_branch_exists_locally_false() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let result = branch_exists_locally(tmp.path().to_str().unwrap(), "nonexistent").unwrap();
        assert!(!result);
    }

    #[test]
    fn test_branch_exists_locally_true() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        Command::new("git")
            .args(["branch", "feature-x"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let result = branch_exists_locally(tmp.path().to_str().unwrap(), "feature-x").unwrap();
        assert!(result);
    }

    #[test]
    fn test_prepare_branch_creates_new_branch() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        prepare_branch(dir, "my-feature").unwrap();

        // Verify we're on the new branch
        let output = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert_eq!(branch, "my-feature");
    }

    #[test]
    fn test_prepare_branch_stashes_changes() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        // Modify an already-tracked file to create a dirty working tree
        std::fs::write(tmp.path().join("README.md"), "modified").unwrap();
        assert!(has_uncommitted_changes(dir).unwrap());

        prepare_branch(dir, "my-feature").unwrap();

        // Changes should be stashed (clean working tree)
        assert!(!has_uncommitted_changes(dir).unwrap());

        // Verify stash exists
        let output = Command::new("git")
            .args(["stash", "list"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stash_list = String::from_utf8_lossy(&output.stdout);
        assert!(stash_list.contains("van-damme: auto-stash"));
    }

    #[test]
    fn test_prepare_branch_checks_out_existing_branch() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        // Create the branch first
        Command::new("git")
            .args(["branch", "existing-branch"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        prepare_branch(dir, "existing-branch").unwrap();

        let output = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let branch = String::from_utf8_lossy(&output.stdout).trim().to_string();
        assert_eq!(branch, "existing-branch");
    }

    fn current_branch(dir: &std::path::Path) -> String {
        let output = Command::new("git")
            .args(["rev-parse", "--abbrev-ref", "HEAD"])
            .current_dir(dir)
            .output()
            .unwrap();
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    #[test]
    fn test_detect_main_branch_with_main() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        let result = detect_main_branch(dir).unwrap();
        assert_eq!(result, "main");
    }

    #[test]
    fn test_detect_main_branch_with_master() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        // Rename "main" to "master"
        Command::new("git")
            .args(["branch", "-M", "main", "master"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        let result = detect_main_branch(dir).unwrap();
        assert_eq!(result, "master");
    }

    #[test]
    fn test_detect_main_branch_no_main_or_master() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        // Rename to something that is neither main nor master
        Command::new("git")
            .args(["branch", "-M", "main", "develop"])
            .current_dir(tmp.path())
            .output()
            .unwrap();

        let result = detect_main_branch(dir);
        assert!(result.is_err());
    }

    /// Create a bare "origin" remote for a test repo so that pull works.
    fn add_origin(repo_dir: &std::path::Path, bare_dir: &std::path::Path) {
        // Clone --bare to create the origin
        Command::new("git")
            .args([
                "clone",
                "--bare",
                repo_dir.to_str().unwrap(),
                bare_dir.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        // Point the repo at the bare clone as origin
        Command::new("git")
            .args(["remote", "add", "origin", bare_dir.to_str().unwrap()])
            .current_dir(repo_dir)
            .output()
            .unwrap();
    }

    #[test]
    fn test_prepare_worktree_no_remote() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        let dir = tmp.path().to_str().unwrap();

        // No remote added — should succeed without failing on pull
        prepare_worktree(dir, &|_| {}).unwrap();

        assert_eq!(current_branch(tmp.path()), "main");
        assert!(!has_uncommitted_changes(dir).unwrap());
    }

    #[test]
    fn test_prepare_worktree_clean_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        add_origin(tmp.path(), bare.path());
        let dir = tmp.path().to_str().unwrap();

        prepare_worktree(dir, &|_| {}).unwrap();

        assert_eq!(current_branch(tmp.path()), "main");
        assert!(!has_uncommitted_changes(dir).unwrap());
    }

    #[test]
    fn test_prepare_worktree_checks_out_main() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        add_origin(tmp.path(), bare.path());
        let dir = tmp.path().to_str().unwrap();

        // Switch to a feature branch
        Command::new("git")
            .args(["checkout", "-b", "feature-x"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        assert_eq!(current_branch(tmp.path()), "feature-x");

        prepare_worktree(dir, &|_| {}).unwrap();

        assert_eq!(current_branch(tmp.path()), "main");
    }

    #[test]
    fn test_prepare_worktree_stashes_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        add_origin(tmp.path(), bare.path());
        let dir = tmp.path().to_str().unwrap();

        // Create dirty working tree
        std::fs::write(tmp.path().join("README.md"), "modified").unwrap();
        assert!(has_uncommitted_changes(dir).unwrap());

        prepare_worktree(dir, &|_| {}).unwrap();

        // Changes should be stashed
        assert!(!has_uncommitted_changes(dir).unwrap());

        let output = Command::new("git")
            .args(["stash", "list"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stash_list = String::from_utf8_lossy(&output.stdout);
        assert!(stash_list.contains("van-damme: auto-stash"));
    }

    #[test]
    fn test_prepare_worktree_feature_branch_dirty() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        add_origin(tmp.path(), bare.path());
        let dir = tmp.path().to_str().unwrap();

        // Switch to feature branch and make it dirty
        Command::new("git")
            .args(["checkout", "-b", "feature-y"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        std::fs::write(tmp.path().join("README.md"), "dirty on feature").unwrap();
        assert_eq!(current_branch(tmp.path()), "feature-y");
        assert!(has_uncommitted_changes(dir).unwrap());

        prepare_worktree(dir, &|_| {}).unwrap();

        // Should be on main with clean working tree
        assert_eq!(current_branch(tmp.path()), "main");
        assert!(!has_uncommitted_changes(dir).unwrap());

        // Stash should exist
        let output = Command::new("git")
            .args(["stash", "list"])
            .current_dir(tmp.path())
            .output()
            .unwrap();
        let stash_list = String::from_utf8_lossy(&output.stdout);
        assert!(stash_list.contains("van-damme: auto-stash"));
    }

    #[test]
    fn test_prepare_worktree_pulls_upstream_changes() {
        let tmp = tempfile::tempdir().unwrap();
        let bare = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        add_origin(tmp.path(), bare.path());
        let dir = tmp.path().to_str().unwrap();

        // Push a new commit directly to the bare origin to simulate upstream changes
        let pusher = tempfile::tempdir().unwrap();
        Command::new("git")
            .args([
                "clone",
                bare.path().to_str().unwrap(),
                pusher.path().to_str().unwrap(),
            ])
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.email", "test@test.com"])
            .current_dir(pusher.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["config", "user.name", "Test"])
            .current_dir(pusher.path())
            .output()
            .unwrap();
        std::fs::write(pusher.path().join("upstream.txt"), "from upstream").unwrap();
        Command::new("git")
            .args(["add", "."])
            .current_dir(pusher.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["commit", "-m", "upstream commit"])
            .current_dir(pusher.path())
            .output()
            .unwrap();
        Command::new("git")
            .args(["push", "origin", "main"])
            .current_dir(pusher.path())
            .output()
            .unwrap();

        // The local repo should NOT have upstream.txt yet
        assert!(!tmp.path().join("upstream.txt").exists());

        prepare_worktree(dir, &|_| {}).unwrap();

        // After prepare_worktree, the upstream commit should be pulled
        assert!(tmp.path().join("upstream.txt").exists());
    }

    #[test]
    fn test_list_worktrees_empty_when_dir_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let result = list_worktrees(tmp.path().to_str().unwrap());
        assert!(result.is_empty());
    }

    #[test]
    fn test_list_worktrees_returns_subdirectory_names() {
        let tmp = tempfile::tempdir().unwrap();
        let worktrees_dir = tmp.path().join(".claude").join("worktrees");
        std::fs::create_dir_all(worktrees_dir.join("feat+my-feature")).unwrap();
        std::fs::create_dir_all(worktrees_dir.join("fix-the-bug")).unwrap();

        let mut result = list_worktrees(tmp.path().to_str().unwrap());
        result.sort();
        assert_eq!(result, vec!["feat+my-feature", "fix-the-bug"]);
    }

    #[test]
    fn test_list_worktrees_ignores_files() {
        let tmp = tempfile::tempdir().unwrap();
        let worktrees_dir = tmp.path().join(".claude").join("worktrees");
        std::fs::create_dir_all(&worktrees_dir).unwrap();
        std::fs::write(worktrees_dir.join("not-a-dir.txt"), "content").unwrap();
        std::fs::create_dir_all(worktrees_dir.join("real-worktree")).unwrap();

        let result = list_worktrees(tmp.path().to_str().unwrap());
        assert_eq!(result, vec!["real-worktree"]);
    }

    #[test]
    fn test_dir_git_info_reports_branch_and_clean_state() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());

        let info = dir_git_info(tmp.path().to_str().unwrap()).expect("repo should report info");
        assert!(!info.branch.is_empty());
        assert!(!info.dirty, "freshly committed repo is clean");
    }

    #[test]
    fn test_dir_git_info_detects_dirty_worktree() {
        let tmp = tempfile::tempdir().unwrap();
        init_test_repo(tmp.path());
        std::fs::write(tmp.path().join("scratch.txt"), "uncommitted").unwrap();

        let info = dir_git_info(tmp.path().to_str().unwrap()).unwrap();
        assert!(info.dirty);
    }

    #[test]
    fn test_dir_git_info_none_for_non_repo() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(dir_git_info(tmp.path().to_str().unwrap()), None);
    }

    #[test]
    fn test_init_repo_creates_git_dir() {
        let tmp = tempfile::tempdir().unwrap();
        init_repo(tmp.path().to_str().unwrap()).unwrap();
        assert!(tmp.path().join(".git").exists());
    }

    #[test]
    fn test_clone_repo_refuses_existing_destination() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::create_dir(tmp.path().join("taken")).unwrap();

        let err = clone_repo(
            "https://github.com/example/taken.git",
            tmp.path().to_str().unwrap(),
            "taken",
        )
        .unwrap_err();
        assert!(err.to_string().contains("already exists"));
    }

    #[test]
    fn test_clone_repo_from_local_source() {
        // Clone a local repo so the test needs no network.
        let src = tempfile::tempdir().unwrap();
        init_test_repo(src.path());
        let dest_parent = tempfile::tempdir().unwrap();

        let out = clone_repo(
            src.path().to_str().unwrap(),
            dest_parent.path().to_str().unwrap(),
            "cloned",
        )
        .unwrap();

        assert!(dest_parent.path().join("cloned").join(".git").exists());
        assert!(out.ends_with("cloned"));
    }
}
