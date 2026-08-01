use std::path::{Path, PathBuf};

/// Path for display: abbreviates $HOME to ~.
pub fn display_path(p: &Path) -> String {
    let s = p.display().to_string();
    if let Some(home) = std::env::var_os("HOME") {
        let home = home.to_string_lossy();
        if let Some(rest) = s.strip_prefix(home.as_ref()) {
            return format!("~{rest}");
        }
    }
    s
}

#[derive(Debug, Clone, PartialEq)]
pub enum RepoKind {
    Normal,
    Bare,
    Submodule,
    /// A worktree checkout whose main repo lives outside the scanned root.
    OrphanWorktree { main: PathBuf },
}

/// One changed path, `git status -s` style: a 2-char XY code plus path
/// (renames render as "old -> new").
#[derive(Debug, Clone)]
pub struct FileEntry {
    pub code: String,
    pub path: String,
}

#[derive(Debug, Clone, Default)]
pub struct StatusCounts {
    pub staged: usize,
    pub unstaged: usize,
    pub untracked: usize,
    pub conflicts: usize,
    pub entries: Vec<FileEntry>,
}

impl StatusCounts {
    pub fn total(&self) -> usize {
        self.staged + self.unstaged + self.untracked + self.conflicts
    }
}

#[derive(Debug, Clone)]
pub struct Branch {
    pub name: String,
    pub is_head: bool,
    pub upstream: Option<String>,
    /// Upstream is configured but the remote branch no longer exists.
    pub gone: bool,
    pub ahead: usize,
    pub behind: usize,
    /// Commits on this branch that exist on no remote ref at all.
    pub unpushed: usize,
    pub unpushed_capped: bool,
    /// The unpushed commits themselves ("abc1234 subject"), newest first, capped.
    pub commits: Vec<String>,
    pub committer_unix: i64,
    pub age: String,
    pub subject: String,
}

impl Branch {
    /// Branch has work not safely on a remote, or is out of sync with it.
    pub fn outstanding(&self) -> bool {
        self.unpushed > 0
            || self.upstream.is_none()
            || self.gone
            || self.ahead > 0
            || self.behind > 0
    }

    pub fn unpushed_display(&self) -> String {
        if self.unpushed_capped {
            format!("{}+", self.unpushed)
        } else {
            self.unpushed.to_string()
        }
    }
}

#[derive(Debug, Clone)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
    pub is_main: bool,
    pub missing: bool,
    pub status: StatusCounts,
}

#[derive(Debug, Clone)]
pub struct Repo {
    pub root: PathBuf,
    pub name: String,
    pub kind: RepoKind,
    pub head: String,
    pub detached: bool,
    pub upstream: Option<String>,
    pub ahead: usize,
    pub behind: usize,
    pub has_remote: bool,
    pub status: StatusCounts,
    pub stashes: usize,
    pub branches: Vec<Branch>,
    pub worktrees: Vec<Worktree>,
    pub errors: Vec<String>,
}

impl Repo {
    pub fn dirty(&self) -> usize {
        self.status.total()
    }

    pub fn unpushed_total(&self) -> usize {
        self.branches.iter().map(|b| b.unpushed).sum()
    }

    /// Dirty file count across linked (non-main) worktrees.
    pub fn worktree_dirty(&self) -> usize {
        self.worktrees
            .iter()
            .filter(|w| !w.is_main)
            .map(|w| w.status.total())
            .sum()
    }

    pub fn no_remote(&self) -> bool {
        !self.has_remote
            && !self.branches.is_empty()
            && !matches!(self.kind, RepoKind::OrphanWorktree { .. })
    }

    pub fn needs_attention(&self) -> bool {
        self.dirty() > 0
            || self.unpushed_total() > 0
            || self.stashes > 0
            || self.worktree_dirty() > 0
            || self.branches.iter().any(|b| b.gone)
            || self.no_remote()
            || !self.errors.is_empty()
    }

    /// One-word-ish summary of why this repo needs attention (or "clean").
    pub fn summary(&self) -> String {
        if !self.needs_attention() {
            return "clean".to_string();
        }
        let mut parts = Vec::new();
        if self.dirty() > 0 {
            parts.push(format!("{} dirty", self.dirty()));
        }
        if self.unpushed_total() > 0 {
            parts.push(format!("{} unpushed", self.unpushed_total()));
        }
        if self.stashes > 0 {
            parts.push(format!("{} stashed", self.stashes));
        }
        if self.worktree_dirty() > 0 {
            parts.push(format!("{} dirty in worktrees", self.worktree_dirty()));
        }
        if self.no_remote() {
            parts.push("no remote".to_string());
        }
        if !self.errors.is_empty() {
            parts.push("errors".to_string());
        }
        parts.join(", ")
    }
}
