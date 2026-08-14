use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{Branch, FileEntry, Repo, RepoKind, StatusCounts, Worktree};
use crate::scan::Found;

const UNPUSHED_CAP: usize = 1000;
const ENTRY_CAP: usize = 1000;
const COMMIT_LIST_CAP: usize = 20;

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

/// Diff for one working-tree file, for the preview pane. `code` is the
/// two-char status code, `path` the status entry path ("old -> new" for
/// renames).
pub fn file_diff(root: &Path, code: &str, path: &str) -> String {
    // Renames render as "orig -> new"; diff wants the new path.
    let path = path.split(" -> ").last().unwrap_or(path);

    if code == "??" {
        // Untracked: diff against /dev/null so the whole file shows as added.
        // --no-index exits 1 when the files differ, so read stdout directly.
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["diff", "--no-index", "--", "/dev/null", path])
            .env("GIT_OPTIONAL_LOCKS", "0")
            .output();
        return match out {
            Ok(o) => String::from_utf8_lossy(&o.stdout).into_owned(),
            Err(e) => format!("failed to run git: {e}"),
        };
    }

    // HEAD..worktree covers staged and unstaged changes in one view; fall back
    // for repos with no commits yet.
    match git(root, &["diff", "HEAD", "--", path]) {
        Ok(o) if !o.is_empty() => o,
        Ok(_) => git(root, &["diff", "--", path]).unwrap_or_default(),
        Err(_) => git(root, &["diff", "--cached", "--", path])
            .or_else(|_| git(root, &["diff", "--", path]))
            .unwrap_or_else(|e| e),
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
            let code: String = xy
                .iter()
                .map(|c| if *c == '.' { ' ' } else { *c })
                .collect();
            let path = if line.starts_with("1 ") {
                line.splitn(9, ' ').nth(8).unwrap_or("").to_string()
            } else {
                // "2" (rename): "<path>\t<origPath>" — show old -> new
                let p = line.splitn(10, ' ').nth(9).unwrap_or("");
                match p.split_once('\t') {
                    Some((new, orig)) => format!("{orig} -> {new}"),
                    None => p.to_string(),
                }
            };
            push_entry(&mut counts, code, path);
        } else if line.starts_with("u ") {
            counts.conflicts += 1;
            let code: String = line.chars().skip(2).take(2).collect();
            let path = line.splitn(11, ' ').nth(10).unwrap_or("").to_string();
            push_entry(&mut counts, code, path);
        } else if let Some(path) = line.strip_prefix("? ") {
            counts.untracked += 1;
            push_entry(&mut counts, "??".to_string(), path.to_string());
        }
    }
    (counts, info)
}

fn push_entry(counts: &mut StatusCounts, code: String, path: String) {
    if counts.entries.len() < ENTRY_CAP {
        counts.entries.push(FileEntry { code, path });
    }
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
            "--format=%(refname:short)\t%(upstream:short)\t%(upstream:track)\t%(committerdate:unix)\t%(committerdate:relative)\t%(contents:subject)",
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
        let mut parts = line.splitn(6, '\t');
        let name = parts.next().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let upstream = parts.next().unwrap_or("").to_string();
        let track = parts.next().unwrap_or("");
        let committer_unix: i64 = parts.next().unwrap_or("0").parse().unwrap_or(0);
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

        // The unpushed commits themselves, for the branch detail view.
        let mut commits = Vec::new();
        if unpushed > 0 {
            let n = format!("-n{COMMIT_LIST_CAP}");
            let mut args = vec!["log", "--format=%h %s", n.as_str(), refname.as_str()];
            if has_remote {
                args.push("--not");
                args.push("--remotes");
            }
            if let Ok(o) = git(dir, &args) {
                commits = o.lines().map(str::to_string).collect();
            }
        }

        result.push(Branch {
            is_head: name == head,
            name,
            upstream: if upstream.is_empty() {
                None
            } else {
                Some(upstream)
            },
            gone,
            ahead,
            behind,
            unpushed,
            unpushed_capped: capped,
            commits,
            committer_unix,
            age,
            subject,
        });
    }
    // HEAD first, then branches with outstanding work, newest activity first.
    result.sort_by_key(|b| {
        (
            std::cmp::Reverse(b.is_head),
            std::cmp::Reverse(b.outstanding()),
            std::cmp::Reverse(b.committer_unix),
        )
    });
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
    let name = if name.is_empty() {
        ".".to_string()
    } else {
        name
    };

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
        ignored: false,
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    // ---- parse_status --------------------------------------------------

    #[test]
    fn parse_status_branch_header() {
        let text = "\
# branch.oid abc123
# branch.head main
# branch.upstream origin/main
# branch.ab +2 -1
";
        let (counts, info) = parse_status(text);
        assert_eq!(info.head, "main");
        assert!(!info.detached);
        assert_eq!(info.upstream.as_deref(), Some("origin/main"));
        assert_eq!(info.ahead, 2);
        assert_eq!(info.behind, 1);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn parse_status_detached_head() {
        let text = "# branch.head (detached)\n";
        let (_, info) = parse_status(text);
        assert!(info.detached);
        assert_eq!(info.head, "detached");
    }

    #[test]
    fn parse_status_changed_entries_staged_and_unstaged() {
        // "1 " ordinary changed entries: XY sub mH mI mW hH hW path
        let text = "\
1 M. N... 100644 100644 100644 aaa bbb staged.txt
1 .M N... 100644 100644 100644 aaa bbb unstaged.txt
1 MM N... 100644 100644 100644 aaa bbb both.txt
";
        let (counts, _) = parse_status(text);
        assert_eq!(counts.staged, 2); // staged.txt, both.txt
        assert_eq!(counts.unstaged, 2); // unstaged.txt, both.txt
        assert_eq!(counts.entries.len(), 3);
        assert_eq!(counts.entries[0].code, "M ");
        assert_eq!(counts.entries[0].path, "staged.txt");
        assert_eq!(counts.entries[1].code, " M");
        assert_eq!(counts.entries[1].path, "unstaged.txt");
        assert_eq!(counts.entries[2].code, "MM");
        assert_eq!(counts.entries[2].path, "both.txt");
    }

    #[test]
    fn parse_status_rename_entry_formats_old_arrow_new() {
        // "2 " rename/copy entries: XY sub mH mI mW hH hW X<score> path\torigPath
        let text = "2 R. N... 100644 100644 100644 aaa bbb R100 new.txt\told.txt\n";
        let (counts, _) = parse_status(text);
        assert_eq!(counts.staged, 1);
        assert_eq!(counts.entries.len(), 1);
        assert_eq!(counts.entries[0].path, "old.txt -> new.txt");
    }

    #[test]
    fn parse_status_conflict_entry() {
        // "u " unmerged entries: XY sub m1 m2 m3 mW h1 h2 h3 path
        let text = "u UU N... 100644 100644 100644 100644 aaa bbb ccc conflict.txt\n";
        let (counts, _) = parse_status(text);
        assert_eq!(counts.conflicts, 1);
        assert_eq!(counts.entries.len(), 1);
        assert_eq!(counts.entries[0].code, "UU");
        assert_eq!(counts.entries[0].path, "conflict.txt");
    }

    #[test]
    fn parse_status_untracked_entry() {
        let text = "? new_file.txt\n";
        let (counts, _) = parse_status(text);
        assert_eq!(counts.untracked, 1);
        assert_eq!(counts.entries.len(), 1);
        assert_eq!(counts.entries[0].code, "??");
        assert_eq!(counts.entries[0].path, "new_file.txt");
    }

    #[test]
    fn parse_status_entry_cap_limits_stored_entries_not_counts() {
        let mut text = String::new();
        for i in 0..(ENTRY_CAP + 5) {
            text.push_str(&format!("? file{i}.txt\n"));
        }
        let (counts, _) = parse_status(&text);
        // The count reflects every entry seen...
        assert_eq!(counts.untracked, ENTRY_CAP + 5);
        // ...but stored entries are capped.
        assert_eq!(counts.entries.len(), ENTRY_CAP);
    }

    // ---- parse_track ----------------------------------------------------

    #[test]
    fn parse_track_ahead_and_behind() {
        assert_eq!(parse_track("[ahead 2, behind 1]"), (2, 1, false));
    }

    #[test]
    fn parse_track_ahead_only() {
        assert_eq!(parse_track("[ahead 3]"), (3, 0, false));
    }

    #[test]
    fn parse_track_behind_only() {
        assert_eq!(parse_track("[behind 5]"), (0, 5, false));
    }

    #[test]
    fn parse_track_gone() {
        assert_eq!(parse_track("[gone]"), (0, 0, true));
    }

    #[test]
    fn parse_track_empty_is_up_to_date() {
        assert_eq!(parse_track(""), (0, 0, false));
    }

    // ---- file_diff (integration, real temp git repos) -------------------

    /// Creates a unique temp dir and initializes a git repo with a local
    /// user identity so commits work without touching global config.
    fn temp_repo(tag: &str) -> PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("stray-test-{tag}-{pid}-{n}-{nanos}"));
        std::fs::create_dir_all(&dir).expect("create temp repo dir");
        git(&dir, &["init", "-q"]).expect("git init");
        git(&dir, &["config", "user.email", "test@example.com"]).expect("config email");
        git(&dir, &["config", "user.name", "Test"]).expect("config name");
        dir
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn file_diff_modified_tracked_file_combines_staged_and_unstaged() {
        let root = temp_repo("modified");

        std::fs::write(root.join("file.txt"), "a\n").unwrap();
        git(&root, &["add", "file.txt"]).unwrap();
        git(&root, &["commit", "-q", "-m", "init"]).unwrap();

        // Stage one change...
        std::fs::write(root.join("file.txt"), "a\nb\n").unwrap();
        git(&root, &["add", "file.txt"]).unwrap();
        // ...then leave a further change unstaged.
        std::fs::write(root.join("file.txt"), "a\nb\nc\n").unwrap();

        let diff = file_diff(&root, "MM", "file.txt");
        assert!(
            diff.contains("+b"),
            "diff should include staged change:\n{diff}"
        );
        assert!(
            diff.contains("+c"),
            "diff should include unstaged change:\n{diff}"
        );

        cleanup(&root);
    }

    #[test]
    fn file_diff_untracked_file_shows_all_added_against_dev_null() {
        let root = temp_repo("untracked");

        // Repo needs at least one commit so HEAD exists, though file_diff's
        // "??" path never touches HEAD.
        std::fs::write(root.join("committed.txt"), "x\n").unwrap();
        git(&root, &["add", "committed.txt"]).unwrap();
        git(&root, &["commit", "-q", "-m", "init"]).unwrap();

        std::fs::write(root.join("new.txt"), "hello\nworld\n").unwrap();

        let diff = file_diff(&root, "??", "new.txt");
        assert!(diff.contains("/dev/null"), "diff:\n{diff}");
        assert!(diff.contains("+hello"), "diff:\n{diff}");
        assert!(diff.contains("+world"), "diff:\n{diff}");

        cleanup(&root);
    }

    #[test]
    fn file_diff_rename_uses_new_path_from_arrow_notation() {
        let root = temp_repo("rename");

        std::fs::write(root.join("old.txt"), "hello\n").unwrap();
        git(&root, &["add", "old.txt"]).unwrap();
        git(&root, &["commit", "-q", "-m", "init"]).unwrap();
        git(&root, &["mv", "old.txt", "new.txt"]).unwrap();

        // Status entry path is formatted "old -> new"; file_diff should
        // extract "new.txt" and diff against it.
        let diff = file_diff(&root, "R.", "old.txt -> new.txt");
        assert!(diff.contains("new.txt"), "diff:\n{diff}");
        assert!(diff.contains("+hello"), "diff:\n{diff}");

        cleanup(&root);
    }
}
