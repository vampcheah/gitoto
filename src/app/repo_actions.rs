use color_eyre::Result;

use crate::action::Action;
use crate::app::{App, FocusPanel};
use crate::components::Component;
use crate::components::repo_list::{RepoEntry, RepoList};
use crate::git::scanner;
use crate::repo_id::RepoId;

impl App {
    pub(super) fn handle_repo_action(&mut self, action: &Action) -> Result<bool> {
        match action {
            Action::OpenAddRepo => {
                self.path_input.show();
                Ok(true)
            }
            Action::AddRepo(path) => {
                self.path_input.hide();
                let path = path.canonicalize().unwrap_or_else(|_| path.clone());
                if !path.join(".git").exists() {
                    let input = path.to_string_lossy();
                    let message = if input.starts_with("http://")
                        || input.starts_with("https://")
                        || input.starts_with("git@")
                    {
                        format!(
                            "Remote repository URLs are not added directly yet: {input}. Clone the repo locally first, then add the local path."
                        )
                    } else if path.join("HEAD").exists() {
                        format!(
                            "Bare git repositories are not supported: {}",
                            path.display()
                        )
                    } else {
                        format!("Not a git repository: {}", path.display())
                    };
                    self.action_tx.send(Action::Notice(message))?;
                } else {
                    let repo_id = RepoId(path.clone());
                    if self.repo_list.resolve_index(&repo_id).is_some() {
                        self.set_success_message("Repository already in list");
                        self.action_tx.send(Action::RefreshRepo(repo_id.clone()))?;
                        self.action_tx.send(Action::SelectRepo(repo_id))?;
                        return Ok(true);
                    }
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().to_string())
                        .unwrap_or_else(|| path.to_string_lossy().to_string());
                    self.config.add_pinned_repo(path.clone());
                    if let Err(e) = self.config.save() {
                        self.set_error_message(format!("Failed to save config: {e}"));
                    }
                    self.repo_list.push_repo(RepoEntry {
                        path,
                        name,
                        status: None,
                        git_op: false,
                    });
                    self.rebuild_watcher();
                    self.action_tx.send(Action::RefreshRepo(repo_id.clone()))?;
                    self.action_tx.send(Action::SelectRepo(repo_id))?;
                }
                Ok(true)
            }
            Action::RemoveRepo(id) => {
                if let Some(idx) = self.repo_list.resolve_index(id) {
                    self.pending_status.remove(id);
                    self.dirty_repos.remove(id);
                    self.graph_keys.remove(&id.0);
                    self.remote_keys.remove(&id.0);

                    if self.focused_repo.as_ref() == Some(id) {
                        self.focused_repo = None;
                        self.focus = FocusPanel::Repos;
                    }
                    if self
                        .active_worktree
                        .as_ref()
                        .is_some_and(|aw| aw.repo_id == *id)
                    {
                        self.active_worktree = None;
                    }

                    let entry = &self.repo_list.repos[idx];
                    self.config.pinned_repos.retain(|p| *p != entry.path);
                    let exclusion_path = entry.path.to_string_lossy().to_string();
                    if !self.config.excluded_repos.contains(&exclusion_path) {
                        self.config.excluded_repos.push(exclusion_path);
                    }
                    if let Err(e) = self.config.save() {
                        self.set_error_message(format!("Failed to save config: {e}"));
                    }

                    self.repo_list.remove_repo(idx);
                    self.rebuild_watcher();
                    if self.repo_list.repos.is_empty() {
                        self.repo_list.state.select(None);
                        self.sync_selection();
                    } else {
                        let new_idx = idx.min(self.repo_list.repos.len() - 1);
                        self.repo_list.select_repo_row(new_idx);
                        let new_id = self.repo_list.repos[new_idx].id();
                        self.action_tx.send(Action::SelectRepo(new_id))?;
                    }
                }
                Ok(true)
            }
            Action::CycleSortOrder => {
                self.sort_order = self.sort_order.next();
                self.sort_repos();
                self.sync_selection();
                Ok(true)
            }
            Action::RescanRepos => {
                self.pending_status.clear();
                self.dirty_repos.clear();
                self.graph_keys.clear();
                self.remote_keys.clear();
                self.local_poll_tick = 0;
                self.focused_repo = None;
                self.active_worktree = None;
                self.focus = FocusPanel::Repos;

                self.config.excluded_repos.clear();
                if let Err(e) = self.config.save() {
                    self.set_error_message(format!("Failed to save config: {e}"));
                }
                let repo_paths = scanner::discover_repos(&self.config);
                self.repo_list = RepoList::new(repo_paths, self.config.ui.repo_name_format);
                self.repo_list
                    .register_action_handler(self.action_tx.clone())?;
                self.repo_list.init()?;
                self.rebuild_watcher();
                self.action_tx.send(Action::PollLocal)?;
                self.sort_repos();
                self.sync_selection();
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
