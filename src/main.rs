mod git;
mod ignore;
mod model;
mod report;
mod scan;
mod ui;

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::Parser;

/// Inventory of git repos with unsaved or unpushed work: dirty files,
/// unpushed commits, stray branches, worktrees and stashes.
#[derive(Parser)]
#[command(name = "stray", version, about)]
struct Args {
    /// Directory to scan (default: $STRAY_ROOT, else current directory)
    path: Option<PathBuf>,

    /// Max directory depth to search for repos
    #[arg(long, default_value_t = 8)]
    depth: usize,

    /// Print a plain report instead of launching the TUI
    #[arg(long)]
    plain: bool,

    /// Include clean repos in the plain report
    #[arg(long)]
    all: bool,

    /// Add a path to ~/.strayignore and exit
    #[arg(long, value_name = "PATH")]
    ignore: Option<String>,

    /// Remove a path from ~/.strayignore and exit
    #[arg(long, value_name = "PATH")]
    unignore: Option<String>,
}

fn main() -> Result<()> {
    let args = Args::parse();

    if let Some(path) = &args.ignore {
        let entry = ignore::entry_for(path);
        if ignore::add(&entry)? {
            println!("added {entry} to {}", ignore::ignore_file().display());
        } else {
            println!("{entry} is already in {}", ignore::ignore_file().display());
        }
        return Ok(());
    }
    if let Some(path) = &args.unignore {
        let entry = ignore::entry_for(path);
        if ignore::remove(&entry)? {
            println!("removed {entry} from {}", ignore::ignore_file().display());
        } else {
            println!("{entry} not found in {}", ignore::ignore_file().display());
        }
        return Ok(());
    }

    let root = args
        .path
        .or_else(|| std::env::var_os("STRAY_ROOT").map(PathBuf::from))
        .map_or_else(std::env::current_dir, Ok)?;
    let root = root
        .canonicalize()
        .with_context(|| format!("cannot access {}", root.display()))?;

    let tui = !args.plain && std::io::stdout().is_terminal();
    if tui {
        eprint!("scanning {} …", root.display());
    }
    let repos = scan::inventory(&root, args.depth);
    if tui {
        eprint!("\r\x1b[2K");
        ui::run(root, args.depth, repos)
    } else {
        let attention = report::print(&root, &repos, args.all);
        if attention {
            std::process::exit(1);
        }
        Ok(())
    }
}
