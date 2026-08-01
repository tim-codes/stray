use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{Branch, Repo, RepoKind, StatusCounts, Worktree};
use crate::scan::Found;

const UNPUSHED_CAP: usize = 1000;

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .output()
        .map_err(|e| format!("failed to run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

struct HeadInfo {
    head: String,
    detached: bool,
    upstream: Option<String>,
    ahead: usize,
    behind: usize,
}

fn parse_status(text: &str) -> (StatusCounts, HeadInfo) {
    let mut counts = StatusCounts::default();
    let mut info = HeadInfo {
        head: "?".to_string(),
        detached: false,
        upstream: None,
        ahead: 0,
        behind: 0,
    };
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            if rest == "(detached)" {
                info.detached = true;
                info.head = "detached".to_string();
            } else {
                info.head = rest.to_string();
            }
        } else if let Some(rest) = line.strip_prefix("# branch.upstream ") {
            info.upstream = Some(rest.to_string());
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            for part in rest.split_whitespace() {
                if let Some(n) = part.strip_prefix('+') {
                    info.ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = part.strip_prefix('-') {
                    info.behind = n.parse().unwrap_or(0);
                }
            }
        } else if line.starts_with("1 ") || line.starts_with("2 ") {
            let xy: Vec<char> = line.chars().skip(2).take(2).collect();
            if xy.first().is_some_and(|c| *c != '.') {
                counts.staged += 1;
            }
            if xy.get(1).is_some_and(|c| *c != '.') {
                counts.unstaged += 1;
            }
        } else if line.starts_with("u ") {
            counts.conflicts += 1;
        } else if line.starts_with("? ") {
            counts.untracked += 1;
        }
    }
    (counts, info)
}

fn status_counts(dir: &Path) -> Result<(StatusCounts, HeadInfo), String> {
    let out = git(dir, &["status", "--porcelain=v2", "--branch"])?;
    Ok(parse_status(&out))
}

fn parse_track(track: &str) -> (usize, usize, bool) {
    // e.g. "[ahead 2, behind 1]" or "[gone]" or ""
    let t = track.trim_start_matches('[').trim_end_matches(']');
    if t == "gone" {
        return (0, 0, true);
    }
    let (mut ahead, mut behind) = (0, 0);
    for part in t.split(", ") {
        if let Some(n) = part.strip_prefix("ahead ") {
            ahead = n.parse().unwrap_or(0);
        } else if let Some(n) = part.strip_prefix("behind ") {
            behind = n.parse().unwrap_or(0);
        }
    }
    (ahead, behind, false)
}

fn branches(dir: &Path, head: &str, has_remote: bool, errors: &mut Vec<String>) -> Vec<Branch> {
    let out = match git(
        dir,
        &[
            "for-each-ref",
            "refs/heads",
            "--format=%(refname:short)\t%(upstream:short)\t%(upstream:track)\t%(committerdate:relative)\t%(contents:subject)",
        ],
    ) {
        Ok(o) => o,
        Err(e) => {
            errors.push(format!("for-each-ref: {e}"));
            return Vec::new();
        }
    };
    let mut result = Vec::new();
    for line in out.lines() {
        let mut parts = line.splitn(5, '\t');
        let name = parts.next().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let upstream = parts.next().unwrap_or("").to_string();
        let track = parts.next().unwrap_or("");
        let age = parts.next().unwrap_or("").to_string();
        let subject = parts.next().unwrap_or("").to_string();
        let (ahead, behind, gone) = parse_track(track);

        // Commits on this branch that no remote ref can reach. If the repo has
        // no remotes at all, every commit counts as unpushed.
        let refname = format!("refs/heads/{name}");
        let max = format!("--max-count={}", UNPUSHED_CAP + 1);
        let mut args = vec!["rev-list", "--count", max.as_str(), refname.as_str()];
        if has_remote {
            args.push("--not");
            args.push("--remotes");
        }
        let (unpushed, capped) = match git(dir, &args) {
            Ok(o) => {
                let n: usize = o.trim().parse().unwrap_or(0);
                if n > UNPUSHED_CAP {
                    (UNPUSHED_CAP, true)
                } else {
                    (n, false)
                }
            }
            Err(e) => {
                errors.push(format!("rev-list {name}: {e}"));
                (0, false)
            }
        };

        result.push(Branch {
            is_head: name == head,
            name,
            upstream: if upstream.is_empty() { None } else { Some(upstream) },
            gone,
            ahead,
            behind,
            unpushed,
            unpushed_capped: capped,
            age,
            subject,
        });
    }
    result
}

fn worktrees(dir: &Path, errors: &mut Vec<String>) -> Vec<Worktree> {
    let out = match git(dir, &["worktree", "list", "--porcelain"]) {
        Ok(o) => o,
        Err(e) => {
            errors.push(format!("worktree list: {e}"));
            return Vec::new();
        }
    };
    let mut result: Vec<Worktree> = Vec::new();
    let mut current: Option<Worktree> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some(w) = current.take() {
                result.push(w);
            }
            current = Some(Worktree {
                path: PathBuf::from(p),
                branch: None,
                is_main: result.is_empty(),
                missing: false,
                status: StatusCounts::default(),
            });
        } else if let Some(b) = line.strip_prefix("branch ") {
            if let Some(w) = current.as_mut() {
                w.branch = Some(b.strip_prefix("refs/heads/").unwrap_or(b).to_string());
            }
        } else if line.starts_with("prunable") {
            if let Some(w) = current.as_mut() {
                w.missing = true;
            }
        }
    }
    if let Some(w) = current.take() {
        result.push(w);
    }
    for w in result.iter_mut() {
        if w.is_main {
            continue;
        }
        if !w.path.exists() {
            w.missing = true;
            continue;
        }
        match status_counts(&w.path) {
            Ok((counts, _)) => w.status = counts,
            Err(e) => errors.push(format!("worktree {}: {e}", w.path.display())),
        }
    }
    result
}

pub fn collect(found: &Found, scan_root: &Path) -> Repo {
    let (root, kind) = match found {
        Found::Repo(p) => (p.clone(), RepoKind::Normal),
        Found::Bare(p) => (p.clone(), RepoKind::Bare),
        Found::Submodule(p) => (p.clone(), RepoKind::Submodule),
        Found::Worktree { path, main } => (
            path.clone(),
            RepoKind::OrphanWorktree { main: main.clone() },
        ),
    };
    let name = root
        .strip_prefix(scan_root)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| root.to_string_lossy().into_owned());
    let name = if name.is_empty() { ".".to_string() } else { name };

    let mut repo = Repo {
        root: root.clone(),
        name,
        kind: kind.clone(),
        head: "?".to_string(),
        detached: false,
        upstream: None,
        ahead: 0,
        behind: 0,
        has_remote: true,
        status: StatusCounts::default(),
        stashes: 0,
        branches: Vec::new(),
        worktrees: Vec::new(),
        errors: Vec::new(),
    };

    let bare = kind == RepoKind::Bare;

    if !bare {
        match status_counts(&root) {
            Ok((counts, info)) => {
                repo.status = counts;
                repo.head = info.head;
                repo.detached = info.detached;
                repo.upstream = info.upstream;
                repo.ahead = info.ahead;
                repo.behind = info.behind;
            }
            Err(e) => repo.errors.push(format!("status: {e}")),
        }
    } else {
        repo.head = git(&root, &["symbolic-ref", "--short", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| "bare".to_string());
    }

    // Orphan worktrees share refs/stashes with their main repo (which is
    // outside the scan root), so only working-tree state is relevant here.
    if matches!(kind, RepoKind::OrphanWorktree { .. }) {
        return repo;
    }

    repo.has_remote = git(&root, &["remote"])
        .map(|o| !o.trim().is_empty())
        .unwrap_or(false);

    let mut errors = std::mem::take(&mut repo.errors);
    repo.branches = branches(&root, &repo.head, repo.has_remote, &mut errors);
    repo.worktrees = worktrees(&root, &mut errors);
    repo.errors = errors;

    if !bare {
        match git(&root, &["stash", "list", "--format=%gd"]) {
            Ok(o) => repo.stashes = o.lines().count(),
            Err(e) => repo.errors.push(format!("stash: {e}")),
        }
    }

    repo
}
