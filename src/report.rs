use std::io::IsTerminal;
use std::path::Path;

use crate::model::{Repo, RepoKind};

struct Paint {
    on: bool,
}

impl Paint {
    fn wrap(&self, code: &str, s: &str) -> String {
        if self.on {
            format!("\x1b[{code}m{s}\x1b[0m")
        } else {
            s.to_string()
        }
    }
    fn red(&self, s: &str) -> String {
        self.wrap("31", s)
    }
    fn yellow(&self, s: &str) -> String {
        self.wrap("33", s)
    }
    fn green(&self, s: &str) -> String {
        self.wrap("32", s)
    }
    fn dim(&self, s: &str) -> String {
        self.wrap("2", s)
    }
    fn bold(&self, s: &str) -> String {
        self.wrap("1", s)
    }
}

/// Print a plain (non-TUI) report. Returns true if any repo needs attention.
pub fn print(root: &Path, repos: &[Repo], show_all: bool) -> bool {
    let p = Paint {
        on: std::io::stdout().is_terminal(),
    };
    let repos: Vec<&Repo> = repos.iter().filter(|r| !r.ignored).collect();
    let attention: Vec<&&Repo> = repos.iter().filter(|r| r.needs_attention()).collect();
    let clean = repos.len() - attention.len();

    println!(
        "{} — {} repos, {}",
        p.bold(&root.display().to_string()),
        repos.len(),
        if attention.is_empty() {
            p.green("all clean")
        } else {
            p.red(&format!("{} need attention", attention.len()))
        }
    );
    println!();

    let has_attention = !attention.is_empty();
    for repo in &repos {
        if !repo.needs_attention() && !show_all {
            continue;
        }
        print_repo(&p, repo);
    }

    if !show_all && clean > 0 {
        println!(
            "{}",
            p.dim(&format!("… and {clean} clean repos (--all to list)"))
        );
    }
    has_attention
}

fn print_repo(p: &Paint, repo: &Repo) {
    let marker = if repo.needs_attention() {
        p.red("!")
    } else {
        p.green("✓")
    };
    let kind = match &repo.kind {
        RepoKind::Bare => p.dim(" (bare)"),
        RepoKind::Submodule => p.dim(" (submodule)"),
        RepoKind::OrphanWorktree { main } => p.dim(&format!(
            " (worktree of {})",
            crate::model::display_path(main)
        )),
        RepoKind::Normal => String::new(),
    };
    let head = if repo.detached {
        p.yellow(&format!("{} (detached)", repo.head))
    } else {
        repo.head.clone()
    };
    println!(
        "{marker} {}{kind}  {head}  {}",
        p.bold(&repo.name),
        p.dim(&repo.summary())
    );

    let s = &repo.status;
    if s.total() > 0 {
        let mut parts = Vec::new();
        if s.staged > 0 {
            parts.push(format!("{} staged", s.staged));
        }
        if s.unstaged > 0 {
            parts.push(format!("{} modified", s.unstaged));
        }
        if s.untracked > 0 {
            parts.push(format!("{} untracked", s.untracked));
        }
        if s.conflicts > 0 {
            parts.push(format!("{} conflicts", s.conflicts));
        }
        println!("    {} {}", p.red("changes:"), parts.join(", "));
        for e in s.entries.iter().take(15) {
            let (x, y) = (&e.code[..1], &e.code[1..]);
            let code = if e.code == "??" {
                p.yellow("??")
            } else {
                format!("{}{}", p.green(x), p.red(y))
            };
            println!("      {code} {}", e.path);
        }
        if s.entries.len() > 15 {
            println!(
                "{}",
                p.dim(&format!("      … and {} more", s.entries.len() - 15))
            );
        }
    }

    for b in &repo.branches {
        let interesting = b.unpushed > 0 || b.upstream.is_none() || b.gone || b.ahead > 0;
        if !interesting {
            continue;
        }
        let mut line = format!("    {} {}", if b.is_head { "*" } else { " " }, b.name);
        match (&b.upstream, b.gone) {
            (Some(u), false) => line.push_str(&format!(" → {u}")),
            (Some(u), true) => line.push_str(&p.red(&format!(" → {u} (gone)"))),
            (None, _) => line.push_str(&p.yellow(" (no upstream)")),
        }
        if b.ahead > 0 || b.behind > 0 {
            line.push_str(&p.yellow(&format!(" ↑{} ↓{}", b.ahead, b.behind)));
        }
        if b.unpushed > 0 {
            line.push_str(&p.red(&format!("  {} unpushed", b.unpushed_display())));
        }
        line.push_str(&p.dim(&format!("  ({})", b.age)));
        println!("{line}");
    }

    if repo.stashes > 0 {
        println!("    {} {}", p.yellow("stashes:"), repo.stashes);
    }

    for w in repo.worktrees.iter().filter(|w| !w.is_main) {
        let branch = w.branch.as_deref().unwrap_or("detached");
        let state = if w.missing {
            p.red("missing")
        } else if w.status.total() > 0 {
            p.red(&format!("{} dirty", w.status.total()))
        } else {
            p.green("clean")
        };
        println!(
            "    worktree {} [{}] {}",
            crate::model::display_path(&w.path),
            branch,
            state
        );
    }

    for e in &repo.errors {
        println!("    {} {}", p.red("error:"), e);
    }
    println!();
}
