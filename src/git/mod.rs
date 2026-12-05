pub(crate) mod commit_files;
pub(crate) mod graph;
pub(crate) mod graph_render;
pub(crate) mod remote;
pub(crate) mod scanner;
pub(crate) mod status;
#[cfg(test)]
pub(crate) mod test_support;

use color_eyre::eyre::{Context, Result, eyre};
use git2::Repository;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::Duration;
use wait_timeout::ChildExt;

const LOCAL_CMD_TIMEOUT: Duration = Duration::from_secs(30);
const NETWORK_CMD_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn current_branch_name(repo: &Repository, fallback: &str) -> String {
    repo.head()
        .ok()
        .and_then(|reference| reference.shorthand().map(str::to_string))
        .unwrap_or_else(|| fallback.to_string())
}

pub(crate) fn reference_oid(reference: &git2::Reference<'_>) -> Option<git2::Oid> {
    reference
        .peel_to_commit()
        .ok()
        .map(|commit| commit.id())
        .or_else(|| reference.target())
}

pub(crate) fn linked_worktrees(repo: &Repository) -> Vec<(String, PathBuf)> {
    let Ok(names) = repo.worktrees() else {
        return Vec::new();
    };

    names
        .iter()
        .flatten()
        .filter_map(|name| {
            let path = repo.find_worktree(name).ok()?.path().to_path_buf();
            Some((name.to_string(), path))
        })
        .collect()
}

pub(crate) fn commit_all(repo_path: &Path, message: &str, no_verify: bool) -> Result<String> {
    if message.trim().is_empty() {
        return Err(eyre!("commit message is empty"));
    }

    run_git(repo_path, &["add", "."])?;
    let mut args = vec!["commit"];
    if no_verify {
        args.push("--no-verify");
    }
    args.extend(["-m", message]);
    run_git(repo_path, &args)
}

/// Commit only the given paths: stages them, then commits with a pathspec so
/// other staged or dirty files stay untouched.
pub(crate) fn commit_paths(
    repo_path: &Path,
    message: &str,
    no_verify: bool,
    paths: &[std::path::PathBuf],
) -> Result<String> {
    if message.trim().is_empty() {
        return Err(eyre!("commit message is empty"));
    }
    if paths.is_empty() {
        return Err(eyre!("no files marked"));
    }

    let path_args: Vec<String> = paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect();

    let mut add_args: Vec<String> = vec!["add".into(), "--".into()];
    add_args.extend(path_args.iter().cloned());
    run_git_literal_args(repo_path, &add_args)?;

    let mut args: Vec<String> = vec!["commit".into()];
    if no_verify {
        args.push("--no-verify".into());
    }
    args.extend(["-m".into(), message.to_string()]);
    args.push("--".into());
    args.extend(path_args);
    run_git_literal_args(repo_path, &args)
}

pub(crate) fn push(repo_path: &Path) -> Result<String> {
    run_git(repo_path, &["push"])
}

pub(crate) fn publish(repo_path: &Path, branch: &str) -> Result<String> {
    if branch.trim().is_empty() || branch == "(no branch)" || branch == "HEAD" {
        return Err(eyre!("cannot publish detached HEAD"));
    }

    let remote = preferred_remote_name(repo_path)?;
    run_git_args(
        repo_path,
        &["push".into(), "-u".into(), remote, branch.into()],
    )
}

pub(crate) fn pull(repo_path: &Path, extra_args: &[&str]) -> Result<String> {
    let repo = Repository::open(repo_path)?;
    let mut args: Vec<String> = vec!["pull".into()];
    args.extend(extra_args.iter().map(|s| (*s).to_string()));

    let has_upstream = repo
        .head()
        .ok()
        .and_then(|head| head.shorthand().map(str::to_string))
        .and_then(|branch| repo.find_branch(&branch, git2::BranchType::Local).ok())
        .and_then(|branch| branch.upstream().ok())
        .is_some();

    if !has_upstream {
        let branch = current_branch_name(&repo, "");
        if branch.is_empty() || branch == "(no branch)" || branch == "HEAD" {
            return Err(eyre!("cannot pull detached HEAD without an upstream"));
        }
        let remote = preferred_remote_name(repo_path)?;
        args.push(remote);
        args.push(branch);
    }

    run_git_args(repo_path, &args)
}

fn preferred_remote_name(repo_path: &Path) -> Result<String> {
    let repo = Repository::open(repo_path)?;
    if repo.find_remote("origin").is_ok() {
        return Ok("origin".to_string());
    }
    let remotes = repo.remotes()?;
    let names: Vec<String> = remotes.iter().flatten().map(str::to_string).collect();
    if names.len() == 1 {
        return Ok(names[0].clone());
    }
    if names.is_empty() {
        return Err(eyre!("no git remote configured"));
    }
    Err(eyre!(
        "no 'origin' remote found (available: {}); set an upstream branch first",
        names.join(", ")
    ))
}

pub(crate) fn create_github_repo(repo_path: &Path, name: &str, private: bool) -> Result<String> {
    let name = name.trim();
    if name.is_empty() {
        return Err(eyre!("repository name is empty"));
    }
    ensure_github_auth()?;
    let remote = github_remote_name(repo_path)?;
    let visibility = if private { "--private" } else { "--public" };

    let mut command = Command::new("gh");
    command
        .args(["repo", "create", name, visibility])
        .arg("--source")
        .arg(repo_path)
        .args(["--remote", &remote, "--push"]);
    configure_noninteractive(&mut command);
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1");
    let output = run_command_with_timeout(command, NETWORK_CMD_TIMEOUT)
        .context("failed to run gh; install GitHub CLI and run `gh auth login`")?;

    command_output_to_result("gh repo create", output)
}

fn ensure_github_auth() -> Result<()> {
    let mut command = Command::new("gh");
    command.args(["auth", "status"]);
    configure_noninteractive(&mut command);
    command
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1");
    let output = run_command_with_timeout(command, LOCAL_CMD_TIMEOUT)
        .context("failed to run gh; install GitHub CLI and run `gh auth login`")?;
    if output.status.success() {
        return Ok(());
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let detail = stderr
        .lines()
        .chain(stdout.lines())
        .find(|line| !line.trim().is_empty())
        .unwrap_or("not logged in to GitHub")
        .trim();
    Err(eyre!(
        "GitHub authentication required: {detail}. Run `gh auth login` and `gh auth setup-git`."
    ))
}

fn run_git(repo_path: &Path, args: &[&str]) -> Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo_path).args(args);
    configure_noninteractive(&mut command);
    let output = run_command_with_timeout(command, NETWORK_CMD_TIMEOUT)?;

    command_output_to_result(&format!("git {}", args.join(" ")), output)
}

pub(crate) fn git_stdout(repo_path: &Path, args: &[&str]) -> std::io::Result<String> {
    let mut command = Command::new("git");
    command.arg("-C").arg(repo_path).args(args);
    configure_noninteractive(&mut command);
    command_stdout(command)
}

pub(crate) fn git_stdout_with_path(
    repo_path: &Path,
    args: &[&str],
    path: &Path,
) -> std::io::Result<String> {
    let mut command = Command::new("git");
    command
        .arg("-C")
        .arg(repo_path)
        .arg("--literal-pathspecs")
        .args(args)
        .arg(path);
    configure_noninteractive(&mut command);
    command_stdout(command)
}

pub(crate) fn run_git_args(repo_path: &Path, args: &[String]) -> Result<String> {
    run_git_args_inner(repo_path, args, false, NETWORK_CMD_TIMEOUT)
}

fn run_git_literal_args(repo_path: &Path, args: &[String]) -> Result<String> {
    run_git_args_inner(repo_path, args, true, LOCAL_CMD_TIMEOUT)
}

fn run_git_args_inner(
    repo_path: &Path,
    args: &[String],
    literal_pathspecs: bool,
    timeout: Duration,
) -> Result<String> {
    let command = format!("git {}", args.join(" "));
    let mut child = Command::new("git");
    child.arg("-C").arg(repo_path);
    if literal_pathspecs {
        child.arg("--literal-pathspecs");
    }
    child.args(args);
    configure_noninteractive(&mut child);
    let output =
        run_command_with_timeout(child, timeout).map_err(|e| eyre!("{command} failed: {e}"))?;

    command_output_to_result(&command, output)
}

fn run_command_with_timeout(mut command: Command, timeout: Duration) -> std::io::Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn()?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut out) = stdout_pipe {
            let _ = out.read_to_end(&mut buf);
        }
        buf
    });
    let stderr_handle = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(ref mut err) = stderr_pipe {
            let _ = err.read_to_end(&mut buf);
        }
        buf
    });

    let status = match child.wait_timeout(timeout)? {
        Some(status) => status,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            let _ = stdout_handle.join();
            let _ = stderr_handle.join();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("command timed out after {}s", timeout.as_secs()),
            ));
        }
    };

    let stdout = stdout_handle.join().unwrap_or_default();
    let stderr = stderr_handle.join().unwrap_or_default();

    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

pub(crate) fn configure_noninteractive(command: &mut Command) {
    command
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "true")
        .env("GCM_INTERACTIVE", "never")
        .stdin(Stdio::null());
}

fn command_output_to_result(command: &str, output: std::process::Output) -> Result<String> {
    if output.status.success() {
        let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let text = if stdout.is_empty() { stderr } else { stdout };
        return Ok(text);
    }

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let message = stderr
        .lines()
        .chain(stdout.lines())
        .find(|line| !line.trim().is_empty())
        .unwrap_or("unknown git error")
        .trim()
        .to_string();

    Err(eyre!(
        "{} failed: {}",
        command,
        explain_git_failure(&message)
    ))
}

fn command_stdout(command: Command) -> std::io::Result<String> {
    run_command_with_timeout(command, LOCAL_CMD_TIMEOUT)
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
}

fn explain_git_failure(message: &str) -> String {
    let lower = message.to_lowercase();
    if lower.contains("authentication failed")
        || lower.contains("could not read username")
        || lower.contains("could not read password")
        || lower.contains("terminal prompts disabled")
        || lower.contains("no anonymous write access")
        || lower.contains("write access to repository not granted")
        || lower.contains("repository not found")
        || lower.contains("permission denied")
        || lower.contains("authentication required")
        || lower.contains("403")
    {
        return format!(
            "{message}. Authentication or repository write permission is required. Run `gh auth login` and `gh auth setup-git`, switch the remote to SSH, or ask for write access to this repository."
        );
    }

    if lower.contains("could not resolve host") || lower.contains("failed to connect") {
        return format!("{message}. Network access failed; check your connection or remote URL.");
    }

    message.to_string()
}

fn github_remote_name(repo_path: &Path) -> Result<String> {
    let repo = Repository::open(repo_path)?;

    if repo.find_remote("origin").is_err() {
        return Ok("origin".to_string());
    }
    if repo.find_remote("github").is_err() {
        return Ok("github".to_string());
    }

    Err(eyre!(
        "cannot add GitHub remote: both 'origin' and 'github' already exist"
    ))
}

pub(crate) fn revert_files(
    repo_path: &Path,
    targets: &[(PathBuf, Option<PathBuf>)],
) -> Result<String> {
    if targets.is_empty() {
        return Err(eyre!("no files selected to revert"));
    }
    if targets.len() == 1 {
        let (path, old_path) = &targets[0];
        return revert_file(repo_path, path, old_path.as_deref());
    }
    for (path, old_path) in targets {
        revert_file(repo_path, path, old_path.as_deref())?;
    }
    Ok(format!("Reverted {} file(s)", targets.len()))
}

pub(crate) fn revert_file(
    repo_path: &Path,
    file_path: &Path,
    old_path: Option<&Path>,
) -> Result<String> {
    validate_relative_repo_path(file_path)?;
    if let Some(old) = old_path {
        validate_relative_repo_path(old)?;
    }

    let repo = Repository::open(repo_path)?;
    let head_tree = repo.head().ok().and_then(|h| h.peel_to_tree().ok());
    let normalized_path = strip_trailing_slash(file_path);
    let full_path = repo_path.join(&normalized_path);

    // Handle submodules explicitly so dirty submodules are actually reverted
    // and untracked submodules are never nuked via remove_dir_all.
    if is_submodule_path(&repo, &normalized_path) {
        let in_head = head_tree
            .as_ref()
            .is_some_and(|tree| tree.get_path(&normalized_path).is_ok());
        if !in_head {
            return Err(eyre!(
                "cannot automatically revert untracked submodule {}",
                normalized_path.display()
            ));
        }
        let sub_str = normalized_path.to_string_lossy().into_owned();
        if full_path.join(".git").exists() {
            run_git_args_inner(
                &full_path,
                &["reset".into(), "--hard".into(), "HEAD".into()],
                false,
                LOCAL_CMD_TIMEOUT,
            )?;
            run_git_args_inner(
                &full_path,
                &["clean".into(), "-fd".into()],
                false,
                LOCAL_CMD_TIMEOUT,
            )?;
        }
        run_git_literal_args(
            repo_path,
            &[
                "checkout".into(),
                "HEAD".into(),
                "--".into(),
                sub_str.clone(),
            ],
        )?;
        run_git_literal_args(
            repo_path,
            &[
                "submodule".into(),
                "update".into(),
                "--force".into(),
                "--".into(),
                sub_str,
            ],
        )?;
        return Ok(format!("Reverted submodule {}", normalized_path.display()));
    }

    let in_head = head_tree
        .as_ref()
        .is_some_and(|tree| tree.get_path(&normalized_path).is_ok());
    let file_str = normalized_path.to_string_lossy().into_owned();

    // Handle renamed entries by reverting both the destination and the original path.
    if let Some(old) = old_path
        .map(strip_trailing_slash)
        .filter(|p| *p != normalized_path)
    {
        let old_in_head = head_tree
            .as_ref()
            .is_some_and(|tree| tree.get_path(&old).is_ok());

        if in_head {
            run_git_literal_args(
                repo_path,
                &["checkout".into(), "HEAD".into(), "--".into(), file_str],
            )?;
        } else {
            unstage_new_path(&repo, repo_path, &normalized_path, head_tree.is_some())?;
            remove_untracked_path(&full_path, &normalized_path)?;
        }

        if old_in_head {
            let old_str = old.to_string_lossy().into_owned();
            run_git_literal_args(
                repo_path,
                &["checkout".into(), "HEAD".into(), "--".into(), old_str],
            )?;
        }

        return Ok(format!(
            "Reverted {} -> {}",
            old.display(),
            normalized_path.display()
        ));
    }

    // Tracked in HEAD: restore from HEAD and propagate errors (never fall back to deleting).
    if in_head {
        run_git_literal_args(
            repo_path,
            &["checkout".into(), "HEAD".into(), "--".into(), file_str],
        )?;
        return Ok(format!("Reverted {}", normalized_path.display()));
    }

    // Not in HEAD (untracked file/dir/symlink, newly staged file, or unborn HEAD).
    unstage_new_path(&repo, repo_path, &normalized_path, head_tree.is_some())?;
    remove_untracked_path(&full_path, &normalized_path)?;

    Ok(format!("Reverted {}", normalized_path.display()))
}

fn validate_relative_repo_path(path: &Path) -> Result<()> {
    if path.as_os_str().is_empty() || path.is_absolute() {
        return Err(eyre!("invalid file path: {}", path.display()));
    }
    if path.components().any(|c| {
        matches!(
            c,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        )
    }) {
        return Err(eyre!(
            "file path escapes repository root: {}",
            path.display()
        ));
    }
    Ok(())
}

fn strip_trailing_slash(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    let trimmed = s.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() {
        path.to_path_buf()
    } else {
        PathBuf::from(trimmed)
    }
}

fn is_submodule_path(repo: &Repository, path: &Path) -> bool {
    repo.submodules()
        .map(|subs| subs.iter().any(|sub| sub.path() == path))
        .unwrap_or(false)
}

fn index_has_path(repo: &Repository, path: &Path) -> bool {
    let Ok(index) = repo.index() else {
        return false;
    };
    (0..=3).any(|stage| index.get_path(path, stage).is_some())
}

fn unstage_new_path(
    repo: &Repository,
    repo_path: &Path,
    file_path: &Path,
    has_head: bool,
) -> Result<()> {
    if !index_has_path(repo, file_path) {
        return Ok(());
    }
    let file_str = file_path.to_string_lossy().into_owned();
    if has_head {
        run_git_literal_args(
            repo_path,
            &["reset".into(), "HEAD".into(), "--".into(), file_str],
        )?;
    } else {
        run_git_literal_args(
            repo_path,
            &[
                "rm".into(),
                "--cached".into(),
                "--force".into(),
                "-r".into(),
                "--".into(),
                file_str,
            ],
        )?;
    }
    Ok(())
}

fn remove_untracked_path(full_path: &Path, display_path: &Path) -> Result<()> {
    let meta = match std::fs::symlink_metadata(full_path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => {
            return Err(eyre!(
                "Failed to inspect untracked path {}: {}",
                display_path.display(),
                e
            ));
        }
    };

    if meta.file_type().is_symlink() || !meta.is_dir() {
        std::fs::remove_file(full_path).map_err(|e| {
            eyre!(
                "Failed to remove untracked file {}: {}",
                display_path.display(),
                e
            )
        })?;
    } else {
        std::fs::remove_dir_all(full_path).map_err(|e| {
            eyre!(
                "Failed to remove untracked directory {}: {}",
                display_path.display(),
                e
            )
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_support::init_repo_with_commit;
    use std::path::PathBuf;

    #[test]
    fn test_commit_paths_commits_only_marked_files() {
        let (tmp, repo) = init_repo_with_commit();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test").unwrap();
        config.set_str("user.email", "test@test.com").unwrap();

        std::fs::write(tmp.path().join("keep.txt"), "keep").unwrap();
        std::fs::write(tmp.path().join("skip.txt"), "skip").unwrap();

        commit_paths(tmp.path(), "partial", false, &[PathBuf::from("keep.txt")]).unwrap();

        let statuses = repo.statuses(None).unwrap();
        let dirty: Vec<String> = statuses
            .iter()
            .filter_map(|s| s.path().map(str::to_string))
            .collect();
        assert_eq!(dirty, vec!["skip.txt".to_string()]);
    }

    #[test]
    fn test_commit_paths_rejects_empty_selection() {
        let (tmp, _repo) = init_repo_with_commit();
        assert!(commit_paths(tmp.path(), "msg", false, &[]).is_err());
    }

    #[test]
    fn test_revert_file_modified() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        crate::git::test_support::write_commit(
            &repo,
            tmp.path(),
            "test.txt",
            "hello",
            "initial",
            &[],
        );
        let test_file = tmp.path().join("test.txt");
        std::fs::write(&test_file, "modified content").unwrap();

        revert_file(tmp.path(), &PathBuf::from("test.txt"), None).unwrap();

        let content = std::fs::read_to_string(&test_file).unwrap();
        assert_eq!(content, "hello");

        let statuses = repo.statuses(None).unwrap();
        assert!(statuses.is_empty());
    }

    #[test]
    fn test_revert_file_untracked() {
        let (tmp, repo) = init_repo_with_commit();
        let new_file = tmp.path().join("new_file.txt");
        std::fs::write(&new_file, "new content").unwrap();

        revert_file(tmp.path(), &PathBuf::from("new_file.txt"), None).unwrap();

        assert!(!new_file.exists());
        let statuses = repo.statuses(None).unwrap();
        assert!(statuses.is_empty());
    }

    #[test]
    fn test_revert_file_with_glob_brackets() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        let rel = PathBuf::from("app/[id]/page.tsx");
        std::fs::create_dir_all(tmp.path().join("app/[id]")).unwrap();
        crate::git::test_support::write_commit(
            &repo,
            tmp.path(),
            "app/[id]/page.tsx",
            "export default function Page() {}",
            "initial",
            &[],
        );
        let abs = tmp.path().join(&rel);
        std::fs::write(&abs, "dirty change").unwrap();

        revert_file(tmp.path(), &rel, None).unwrap();

        assert!(abs.exists(), "tracked bracket path must not be deleted");
        assert_eq!(
            std::fs::read_to_string(&abs).unwrap(),
            "export default function Page() {}"
        );
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn test_revert_file_staged_on_unborn_head() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        let new_file = tmp.path().join("staged.txt");
        std::fs::write(&new_file, "draft").unwrap();
        run_git(tmp.path(), &["add", "staged.txt"]).unwrap();

        revert_file(tmp.path(), &PathBuf::from("staged.txt"), None).unwrap();

        assert!(!new_file.exists());
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn test_revert_file_renamed() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        crate::git::test_support::write_commit(&repo, tmp.path(), "old.txt", "hello", "init", &[]);
        run_git(tmp.path(), &["mv", "old.txt", "new.txt"]).unwrap();

        revert_file(
            tmp.path(),
            &PathBuf::from("new.txt"),
            Some(&PathBuf::from("old.txt")),
        )
        .unwrap();

        assert!(tmp.path().join("old.txt").exists());
        assert!(!tmp.path().join("new.txt").exists());
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("old.txt")).unwrap(),
            "hello"
        );
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn test_revert_file_does_not_delete_tracked_file_when_index_locked() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        crate::git::test_support::write_commit(&repo, tmp.path(), "keep.txt", "orig", "init", &[]);
        let keep = tmp.path().join("keep.txt");
        std::fs::write(&keep, "edited").unwrap();
        // Simulate another concurrent git process holding .git/index.lock.
        let lock = tmp.path().join(".git/index.lock");
        std::fs::write(&lock, "").unwrap();

        let res = revert_file(tmp.path(), &PathBuf::from("keep.txt"), None);
        let _ = std::fs::remove_file(&lock);

        assert!(res.is_err(), "checkout failure must return Err");
        assert!(keep.exists(), "tracked file must NEVER be deleted on error");
        assert_eq!(std::fs::read_to_string(&keep).unwrap(), "edited");
    }

    #[cfg(unix)]
    #[test]
    fn test_revert_file_broken_symlink() {
        let (tmp, repo) = init_repo_with_commit();
        let link = tmp.path().join("broken_link");
        std::os::unix::fs::symlink("/nonexistent/target/path", &link).unwrap();

        revert_file(tmp.path(), &PathBuf::from("broken_link"), None).unwrap();

        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn test_revert_file_rejects_parent_dir_escape() {
        let (tmp, _repo) = init_repo_with_commit();
        assert!(revert_file(tmp.path(), &PathBuf::from("../outside.txt"), None).is_err());
    }

    #[test]
    fn test_revert_files_multiple() {
        let (tmp, repo) = crate::git::test_support::init_repo();
        crate::git::test_support::write_commit(&repo, tmp.path(), "a.txt", "v1", "init", &[]);
        std::fs::write(tmp.path().join("a.txt"), "v2").unwrap();
        std::fs::write(tmp.path().join("b.txt"), "untracked").unwrap();

        let msg = revert_files(
            tmp.path(),
            &[
                (PathBuf::from("a.txt"), None),
                (PathBuf::from("b.txt"), None),
            ],
        )
        .unwrap();

        assert_eq!(msg, "Reverted 2 file(s)");
        assert_eq!(
            std::fs::read_to_string(tmp.path().join("a.txt")).unwrap(),
            "v1"
        );
        assert!(!tmp.path().join("b.txt").exists());
        assert!(repo.statuses(None).unwrap().is_empty());
    }

    #[test]
    fn test_commit_paths_with_glob_brackets() {
        let (tmp, repo) = init_repo_with_commit();
        let mut config = repo.config().unwrap();
        config.set_str("user.name", "Test").unwrap();
        config.set_str("user.email", "test@test.com").unwrap();

        let rel = PathBuf::from("routes/[slug].tsx");
        std::fs::create_dir_all(tmp.path().join("routes")).unwrap();
        std::fs::write(tmp.path().join(&rel), "route").unwrap();

        commit_paths(tmp.path(), "add dynamic route", false, &[rel]).unwrap();

        assert!(repo.statuses(None).unwrap().is_empty());
    }
}
