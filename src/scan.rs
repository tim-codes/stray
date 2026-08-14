use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use rayon::prelude::*;

use crate::git;
use crate::model::Repo;

const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "vendor",
    "venv",
    ".venv",
    "__pycache__",
    "dist",
    "build",
    "Pods",
    "DerivedData",
];

#[derive(Debug, Clone)]
pub enum Found {
    Repo(PathBuf),
    Bare(PathBuf),
    Submodule(PathBuf),
    /// A worktree checkout; `main` is the repo it belongs to.
    Worktree {
        path: PathBuf,
        main: PathBuf,
    },
}

impl Found {
    fn path(&self) -> &Path {
        match self {
            Found::Repo(p) | Found::Bare(p) | Found::Submodule(p) => p,
            Found::Worktree { path, .. } => path,
        }
    }
}

pub fn find_repos(root: &Path, max_depth: usize) -> Vec<Found> {
    let mut out = Vec::new();
    walk(root, 0, max_depth, &mut out);
    out
}

fn walk(dir: &Path, depth: usize, max_depth: usize, out: &mut Vec<Found>) {
    let git_path = dir.join(".git");
    if git_path.is_dir() {
        out.push(Found::Repo(dir.to_path_buf()));
        // keep descending: nested repos are rare but real
    } else if git_path.is_file() {
        if let Some(found) = classify_git_file(dir, &git_path) {
            out.push(found);
        }
        return; // a worktree/submodule checkout mirrors its main repo
    } else if looks_bare(dir) {
        out.push(Found::Bare(dir.to_path_buf()));
        return;
    }

    if depth >= max_depth {
        return;
    }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if !ft.is_dir() {
            continue; // read_dir doesn't follow symlinks, so this also skips them
        }
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
            continue;
        }
        walk(&entry.path(), depth + 1, max_depth, out);
    }
}

fn classify_git_file(dir: &Path, git_file: &Path) -> Option<Found> {
    let content = fs::read_to_string(git_file).ok()?;
    let gitdir = content.lines().next()?.strip_prefix("gitdir: ")?.trim();
    let gitdir = if Path::new(gitdir).is_absolute() {
        PathBuf::from(gitdir)
    } else {
        dir.join(gitdir)
    };
    let gitdir = gitdir.canonicalize().unwrap_or(gitdir);
    let s = gitdir.to_string_lossy();
    if let Some(idx) = s.find("/worktrees/") {
        let mut main = s[..idx].to_string();
        // main is ".../repo/.git" for normal repos, ".../repo.git" for bare
        if main.ends_with("/.git") {
            main.truncate(main.len() - 5);
        }
        return Some(Found::Worktree {
            path: dir.to_path_buf(),
            main: PathBuf::from(main),
        });
    }
    if s.contains("/modules/") {
        return Some(Found::Submodule(dir.to_path_buf()));
    }
    Some(Found::Repo(dir.to_path_buf()))
}

fn looks_bare(dir: &Path) -> bool {
    if !(dir.join("HEAD").is_file() && dir.join("objects").is_dir() && dir.join("refs").is_dir()) {
        return false;
    }
    fs::read_to_string(dir.join("config"))
        .map(|c| c.lines().any(|l| l.trim().replace(' ', "") == "bare=true"))
        .unwrap_or(false)
}

/// Scan for repos and collect full status for each, in parallel.
pub fn inventory(root: &Path, max_depth: usize) -> Vec<Repo> {
    let found = find_repos(root, max_depth);

    // Worktrees whose main repo is also in the scan are listed under it
    // (via `git worktree list`), so drop the standalone entry.
    let repo_roots: HashSet<PathBuf> = found
        .iter()
        .filter(|f| !matches!(f, Found::Worktree { .. }))
        .map(|f| {
            f.path()
                .canonicalize()
                .unwrap_or_else(|_| f.path().to_path_buf())
        })
        .collect();
    let found: Vec<Found> = found
        .into_iter()
        .filter(|f| match f {
            Found::Worktree { main, .. } => {
                let main = main.canonicalize().unwrap_or_else(|_| main.clone());
                !repo_roots.contains(&main)
            }
            _ => true,
        })
        .collect();

    let mut repos: Vec<Repo> = found.par_iter().map(|f| git::collect(f, root)).collect();
    let patterns = crate::ignore::load();
    for r in repos.iter_mut() {
        r.ignored = crate::ignore::matches(&patterns, &r.name, &r.root);
    }
    repos.sort_by(|a, b| {
        b.needs_attention()
            .cmp(&a.needs_attention())
            .then_with(|| a.name.cmp(&b.name))
    });
    repos
}
