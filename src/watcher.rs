use notify_debouncer_full::{
    DebounceEventResult, Debouncer, NoCache, new_debouncer_opt,
    notify::{Config, RecommendedWatcher, RecursiveMode},
};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc::UnboundedSender;
use walkdir::WalkDir;

use crate::event::Event;

pub(crate) struct RepoWatcher {
    _debouncer: Arc<Mutex<Debouncer<RecommendedWatcher, NoCache>>>,
    router_task: tokio::task::JoinHandle<()>,
}

impl Drop for RepoWatcher {
    fn drop(&mut self) {
        self.router_task.abort();
    }
}

impl RepoWatcher {
    pub fn new(
        repo_paths: &[PathBuf],
        debounce_ms: u64,
        event_tx: UnboundedSender<Event>,
        watch_exclude_dirs: &[String],
    ) -> color_eyre::Result<Self> {
        let mut owned_paths: Vec<PathBuf> = repo_paths.to_vec();
        // Match nested repos by longest prefix first.
        owned_paths.sort_by_key(|p| std::cmp::Reverse(p.as_os_str().len()));

        // Bridge channel: notify callback (OS thread) -> tokio task
        let (bridge_tx, mut bridge_rx) = tokio::sync::mpsc::unbounded_channel::<Vec<PathBuf>>();

        let config = Config::default().with_poll_interval(Duration::from_secs(2));

        let debouncer = new_debouncer_opt::<_, RecommendedWatcher, NoCache>(
            Duration::from_millis(debounce_ms),
            None,
            move |result: DebounceEventResult| {
                if let Ok(events) = result {
                    // Drop Access events (open/close/read): our own git2 status scans
                    // open the watched dirs, which would re-trigger a refresh forever.
                    let paths: Vec<PathBuf> = events
                        .into_iter()
                        .filter(|e| is_content_event(&e.event.kind))
                        .flat_map(|e| e.event.paths)
                        .collect();
                    if !paths.is_empty() {
                        let _ = bridge_tx.send(paths);
                    }
                }
            },
            NoCache,
            config,
        )?;

        let debouncer = Arc::new(Mutex::new(debouncer));
        let watched_dirs = Arc::new(Mutex::new(HashSet::<PathBuf>::new()));

        // Spawn tokio task to route changed paths to repo paths and register
        // watches for newly created subdirectories at runtime.
        let paths_for_routing = owned_paths.clone();
        let excludes: Vec<String> = watch_exclude_dirs.to_vec();
        let dynamic_debouncer = Arc::clone(&debouncer);
        let dynamic_watched = Arc::clone(&watched_dirs);
        let router_task = tokio::spawn(async move {
            while let Some(changed_paths) = bridge_rx.recv().await {
                let mut affected_repos: HashSet<PathBuf> = HashSet::new();

                for changed_path in &changed_paths {
                    if contains_excluded_component(changed_path, &excludes) {
                        continue;
                    }

                    // Dynamically watch newly created subdirectories inside watched repos
                    // so NonRecursive watches don't miss changes inside new folders.
                    if changed_path.is_dir() && should_watch_dir(changed_path, &excludes) {
                        register_dir_tree(
                            changed_path,
                            &excludes,
                            &dynamic_debouncer,
                            &dynamic_watched,
                        );
                    }

                    // Allow key .git/ files that change on commit/pull/checkout,
                    // but skip noisy internals that cause feedback loops with git2.
                    if is_git_path(changed_path) && !is_meaningful_git_event(changed_path) {
                        continue;
                    }

                    for repo_path in &paths_for_routing {
                        if changed_path.starts_with(repo_path) {
                            affected_repos.insert(repo_path.clone());
                            break;
                        }
                    }
                }

                for path in affected_repos {
                    let _ = event_tx.send(Event::RepoChanged(path));
                }
            }
        });

        // Watch each repo subtree, pruning excluded dirs at the OS-watch level.
        let watch_excludes: Vec<String> = watch_exclude_dirs.to_vec();
        let walker = Arc::clone(&debouncer);
        let initial_watched = Arc::clone(&watched_dirs);
        std::thread::spawn(move || {
            let mut watched = 0usize;
            for root in &owned_paths {
                if !root.exists() {
                    continue;
                }
                watched += register_dir_tree(root, &watch_excludes, &walker, &initial_watched);
            }
            tracing::info!(
                "Watching {} dirs across {} repos",
                watched,
                owned_paths.len()
            );
        });

        Ok(Self {
            _debouncer: debouncer,
            router_task,
        })
    }
}

fn register_dir_tree(
    root: &Path,
    watch_excludes: &[String],
    debouncer: &Arc<Mutex<Debouncer<RecommendedWatcher, NoCache>>>,
    watched_dirs: &Arc<Mutex<HashSet<PathBuf>>>,
) -> usize {
    let mut watched = 0usize;
    for entry in WalkDir::new(root)
        .into_iter()
        .filter_entry(|e| keep_dir(e, watch_excludes))
        .flatten()
    {
        if !entry.file_type().is_dir() {
            continue;
        }
        let dir_path = entry.path().to_path_buf();
        let already_watched = watched_dirs
            .lock()
            .map(|set| set.contains(&dir_path))
            .unwrap_or(false);
        if already_watched {
            continue;
        }
        let Ok(mut guard) = debouncer.lock() else {
            break;
        };
        let result = guard.watch(&dir_path, RecursiveMode::NonRecursive);
        drop(guard);
        if let Err(e) = result {
            tracing::warn!("Failed to watch {}: {}", dir_path.display(), e);
        } else {
            if let Ok(mut set) = watched_dirs.lock() {
                set.insert(dir_path);
            }
            watched += 1;
        }
    }
    watched
}

/// Only real mutations count; Access (open/close-nowrite/read) events are
/// generated by reading the tree and must never trigger a refresh.
fn is_content_event(kind: &notify_debouncer_full::notify::EventKind) -> bool {
    !kind.is_access()
}

fn should_watch_dir(path: &Path, exclude_patterns: &[String]) -> bool {
    if contains_excluded_component(path, exclude_patterns) {
        return false;
    }
    if is_git_path(path) {
        return path.file_name().is_some_and(|name| name == ".git") || is_git_refs_path(path);
    }
    true
}

/// Matches a glob pattern against a target string.
/// Supports `*` (zero or more chars) and `?` (single char).
/// Ignores leading/trailing slashes and compares case-insensitively.
pub(crate) fn is_pattern_match(pattern: &str, target: &str) -> bool {
    let p = pattern.trim().trim_matches(['/', '\\']);
    if p.is_empty() {
        return false;
    }
    let t = target.trim().trim_matches(['/', '\\']);
    if !p.contains('*') && !p.contains('?') {
        return p.eq_ignore_ascii_case(t);
    }
    wildcard_match(p.as_bytes(), t.as_bytes())
}

fn wildcard_match(pattern: &[u8], text: &[u8]) -> bool {
    let mut p_idx = 0;
    let mut t_idx = 0;
    let mut star_p_idx = None;
    let mut star_t_idx = None;

    while t_idx < text.len() {
        if p_idx < pattern.len()
            && (pattern[p_idx] == b'?' || pattern[p_idx].eq_ignore_ascii_case(&text[t_idx]))
        {
            p_idx += 1;
            t_idx += 1;
        } else if p_idx < pattern.len() && pattern[p_idx] == b'*' {
            star_p_idx = Some(p_idx);
            p_idx += 1;
            star_t_idx = Some(t_idx);
        } else if let Some(sp) = star_p_idx {
            p_idx = sp + 1;
            star_t_idx = Some(star_t_idx.unwrap() + 1);
            t_idx = star_t_idx.unwrap();
        } else {
            return false;
        }
    }

    while p_idx < pattern.len() && pattern[p_idx] == b'*' {
        p_idx += 1;
    }

    p_idx == pattern.len()
}

/// Checks if a file is a noisy temporary file or transient lock file that should never trigger rescans.
fn is_noisy_temp_file(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    name.ends_with(".tmp")
        || name.ends_with(".temp")
        || name.ends_with(".swp")
        || name.ends_with(".swo")
        || name.ends_with('~')
        || name.ends_with(".lck")
        || (name.starts_with('.') && name.ends_with(".lock"))
        || name.starts_with(".#")
        || name.ends_with(".bak")
        || name == "4913"
        || name == ".DS_Store"
        || name == "Thumbs.db"
}

pub(crate) fn contains_excluded_component(
    path: &std::path::Path,
    exclude_patterns: &[String],
) -> bool {
    if is_noisy_temp_file(path) {
        return true;
    }

    let file_name = path
        .file_name()
        .map(|f| f.to_string_lossy())
        .unwrap_or_default();

    for component in path.components() {
        let comp_str = component.as_os_str().to_string_lossy();
        for pattern in exclude_patterns {
            if is_pattern_match(pattern, &comp_str) {
                return true;
            }
        }
    }

    if !file_name.is_empty() {
        for pattern in exclude_patterns {
            if is_pattern_match(pattern, &file_name) {
                return true;
            }
        }
    }

    false
}

/// Whether to descend into / watch a directory entry. Prunes the excluded
/// build & dependency dirs and the noisy .git internals at the watch-setup
/// level, so they never consume an inotify watch in the first place.
fn keep_dir(entry: &walkdir::DirEntry, exclude_patterns: &[String]) -> bool {
    if entry.depth() == 0 || !entry.file_type().is_dir() {
        return true;
    }
    let name = entry.file_name().to_string_lossy();
    for pattern in exclude_patterns {
        if is_pattern_match(pattern, &name) {
            return false;
        }
    }

    // Inside .git, only refs produces meaningful branch/tag update events;
    // objects, hooks, logs, lfs, modules etc. are noisy and large.
    // The .git top level itself is kept (HEAD, MERGE_HEAD, packed-refs live there).
    if entry.path().components().any(|c| c.as_os_str() == ".git") {
        return name == ".git" || is_git_refs_path(entry.path());
    }
    true
}

fn is_git_path(path: &std::path::Path) -> bool {
    path.components()
        .any(|component| component.as_os_str() == ".git")
}

/// Cross-platform check for paths at or under `<repo>/.git/refs`.
fn is_git_refs_path(path: &std::path::Path) -> bool {
    let mut saw_git = false;
    for component in path.components() {
        let s = component.as_os_str();
        if saw_git {
            return s == "refs";
        }
        if s == ".git" {
            saw_git = true;
        }
    }
    false
}

/// Meaningful git metadata changes that should trigger a repo status refresh.
/// NOTE: `.git/index` is explicitly excluded because git status queries (including git2)
/// refresh index stat entries and touch `.git/index`, which would cause an infinite feedback loop.
fn is_meaningful_git_event(path: &std::path::Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy())
        .unwrap_or_default();
    if name.ends_with(".lock") {
        return false;
    }
    matches!(
        name.as_ref(),
        "HEAD" | "MERGE_HEAD" | "REBASE_HEAD" | "COMMIT_EDITMSG" | "packed-refs"
    ) || is_git_refs_path(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_is_pattern_match() {
        assert!(is_pattern_match("node_modules", "node_modules"));
        assert!(is_pattern_match("node_modules/", "node_modules"));
        assert!(is_pattern_match("node_modules", "NODE_MODULES"));
        assert!(is_pattern_match("*.tmp", "foo.tmp"));
        assert!(is_pattern_match("*.tmp", "bar.TMP"));
        assert!(is_pattern_match("build-*", "build-debug"));
        assert!(is_pattern_match("venv*", "venv311"));
        assert!(!is_pattern_match("node_modules", "src"));
        assert!(!is_pattern_match("*.log", "foo.rs"));
    }

    #[test]
    fn test_contains_excluded_component() {
        let excludes = vec![
            "node_modules".to_string(),
            "target".to_string(),
            "*.log".to_string(),
        ];
        assert!(contains_excluded_component(
            std::path::Path::new("my-project/node_modules/package.json"),
            &excludes
        ));
        assert!(contains_excluded_component(
            std::path::Path::new("my-project/target/debug/app"),
            &excludes
        ));
        assert!(contains_excluded_component(
            std::path::Path::new("my-project/app.log"),
            &excludes
        ));
        assert!(contains_excluded_component(
            std::path::Path::new("my-project/src/file.swp"),
            &excludes
        ));
        assert!(!contains_excluded_component(
            std::path::Path::new("my-project/src/main.rs"),
            &excludes
        ));
        assert!(!contains_excluded_component(
            std::path::Path::new("my-project/Cargo.lock"),
            &excludes
        ));
        assert!(contains_excluded_component(
            std::path::Path::new("my-project/.editor.lock"),
            &excludes
        ));
    }

    #[test]
    fn access_events_are_ignored() {
        use notify_debouncer_full::notify::{
            EventKind,
            event::{AccessKind, AccessMode, CreateKind, ModifyKind},
        };
        assert!(!is_content_event(&EventKind::Access(AccessKind::Open(
            AccessMode::Any
        ))));
        assert!(!is_content_event(&EventKind::Access(AccessKind::Close(
            AccessMode::Read
        ))));
        assert!(is_content_event(&EventKind::Create(CreateKind::File)));
        assert!(is_content_event(&EventKind::Modify(ModifyKind::Any)));
    }

    #[test]
    fn test_git_index_does_not_trigger_event() {
        // Essential to prevent feedback loops with git status
        assert!(!is_meaningful_git_event(std::path::Path::new(
            "/repo/.git/index"
        )));
        assert!(!is_meaningful_git_event(std::path::Path::new(
            "/repo/.git/index.lock"
        )));
        assert!(is_meaningful_git_event(std::path::Path::new(
            "/repo/.git/HEAD"
        )));
        assert!(is_meaningful_git_event(std::path::Path::new(
            "/repo/.git/refs/heads/main"
        )));
        assert!(is_meaningful_git_event(std::path::Path::new(
            "/repo/.git/refs/heads/feature/one"
        )));
    }

    #[test]
    fn keep_dir_prunes_excluded_and_git_internals() {
        let tmp = std::env::temp_dir().join("gitoto_watch_keep_dir_test");
        let _ = std::fs::remove_dir_all(&tmp);
        for sub in [
            "node_modules/deep/nested",
            "src/app",
            ".git/objects/ab",
            ".git/hooks",
            ".git/refs/heads/feature",
        ] {
            std::fs::create_dir_all(tmp.join(sub)).unwrap();
        }
        let excludes = vec!["node_modules".to_string()];

        let watched: Vec<String> = WalkDir::new(&tmp)
            .into_iter()
            .filter_entry(|e| keep_dir(e, &excludes))
            .flatten()
            .filter(|e| e.file_type().is_dir())
            .map(|e| {
                e.path()
                    .strip_prefix(&tmp)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();

        // Excluded dep dir and its subtree are never watched.
        assert!(!watched.iter().any(|p| p.contains("node_modules")));
        // .git noise is pruned, but refs/heads and subdirectories are kept.
        assert!(!watched.iter().any(|p| p.contains("objects")));
        assert!(!watched.iter().any(|p| p.ends_with("hooks")));
        assert!(watched.iter().any(|p| p.contains("refs")));
        assert!(watched.iter().any(|p| p.contains("feature")));
        // Real working-tree dirs are still watched.
        assert!(watched.iter().any(|p| p == "src/app"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
