use crate::git::graph::{DiffStat, GraphRow};
use crate::git::status::RepoStatus;
use crate::repo_id::RepoId;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RevertItem {
    pub path: std::path::PathBuf,
    pub old_path: Option<std::path::PathBuf>,
    pub is_untracked_or_added: bool,
}

#[derive(Clone, Debug)]
pub(crate) enum Action {
    Tick,
    Quit,
    Resize(u16, u16),
    SelectRepo(RepoId),
    SelectWorktree {
        repo_id: RepoId,
        worktree_path: std::path::PathBuf,
        worktree_branch: String,
    },
    /// Carries the result of a worktree status query back to the UI.
    WorktreeFilesLoaded {
        repo_id: RepoId,
        worktree_path: std::path::PathBuf,
        name: String,
        files: Vec<crate::git::status::FileEntry>,
        graph_key: String,
    },
    RepoStatusUpdated {
        id: RepoId,
        status: RepoStatus,
    },
    RefreshAll,
    RefreshRepo(RepoId),
    ToggleFastMode,
    /// Fast local status poll (no spinner, no fetch)
    PollLocal,
    /// Remote fetch poll (no spinner)
    PollFetch,
    ShowGitGraph,
    ShowRepoGitGraph(RepoId),
    GraphLoaded {
        generation: u64,
        rows: Vec<GraphRow>,
    },
    PushedStatusLoaded {
        generation: u64,
        oids: Vec<git2::Oid>,
    },
    DiffStatsLoaded {
        generation: u64,
        stats: Vec<(git2::Oid, DiffStat)>,
    },
    ShowContextMenu {
        id: RepoId,
        row: u16,
        col: u16,
    },
    ShowFileContextMenu {
        id: RepoId,
        item: RevertItem,
        row: u16,
        col: u16,
    },
    HideContextMenu,
    CopyPath(RepoId),
    CopyFilePath(std::path::PathBuf),
    RevertFiles {
        id: RepoId,
        files: Vec<RevertItem>,
    },
    RunRevertFiles {
        id: RepoId,
        files: Vec<RevertItem>,
    },
    OpenGitHub(RepoId),
    StartCommit(RepoId),
    ConfirmCommit,
    CancelCommit,
    GitPush(RepoId),
    GitPublish(RepoId),
    StartCreateGitHubRepo {
        id: RepoId,
        private: bool,
    },
    ConfirmCreateGitHubRepo,
    CancelCreateGitHubRepo,
    CreateGitHubRepo {
        id: RepoId,
        private: bool,
        name: String,
    },
    GitPull(RepoId),
    GitPullRebase(RepoId),
    RunGitPullRebase(RepoId),
    GitPullSubmodules(RepoId),
    RunGitPullSubmodules(RepoId),
    RemoveOriginRemote(RepoId),
    RunRemoveOriginRemote(RepoId),
    GitSubmoduleUpdate(RepoId),
    GitSubmoduleSync(RepoId),
    GitSubmoduleUpdateLatest(RepoId),
    RunGitSubmoduleUpdateLatest(RepoId),
    ToggleOperationLog,
    GitOpComplete {
        id: RepoId,
        message: String,
    },
    ShowDiff(RepoId, std::path::PathBuf),
    DiffLoaded {
        generation: u64,
        content: String,
    },
    GraphError(String),
    ShowCommitFiles {
        repo_path: std::path::PathBuf,
        oid: String,
    },
    CommitFilesLoaded {
        generation: u64,
        oid: String,
        message: String,
        files: Vec<(String, String)>,
    },
    ShowCommitDiff {
        repo_path: std::path::PathBuf,
        oid: String,
        file_path: String,
    },
    CommitDiffLoaded {
        generation: u64,
        content: String,
    },
    OpenAddRepo,
    AddRepo(std::path::PathBuf),
    RemoveRepo(RepoId),
    CycleSortOrder,
    RescanRepos,
    Error(String),
    Notice(String),
    UpdateAvailable(String),
    /// Clears the pending_status flag for a repo (sent on error paths)
    StatusQueryDone(RepoId),
}
