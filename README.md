# stray

A terminal UI that inventories every git repo under a directory and shows you
anything that isn't safely committed **and** pushed — so you can check a machine
has no stray work on it before you walk away.

```
 stray ~/dev  5 repos · 3 need attention  [attention only]
┌ repos ──────────────────────────────────┐┌ detail ─────────────────────────────────┐
│  repo        branch   status            ││~/dev/alpha                              │
│▶ alpha       main     ●1 ✚1 ?1 ↑5 ≡1 ⌂1 ││HEAD: main → origin/main ↑1 ↓0           │
│  beta        main     ↑2 no-remote      ││                                         │
│  homelab     main     ✚1                ││Working tree                             │
│                                         ││  ● 1 staged                             │
│                                         ││  ✚ 1 modified (unstaged)                │
│                                         ││  ? 1 untracked                          │
│                                         ││  ≡ 1 stashed                            │
│                                         ││                                         │
│                                         ││Branches                                 │
│                                         ││    feature/wip  (no upstream) 2 unpushed│
│                                         ││  * main  → origin/main ↑1  1 unpushed   │
│                                         ││                                         │
│                                         ││Worktrees                                │
│                                         ││  ~/dev/alpha-wt [feature/wip] ●0 ✚1 ?1  │
└─────────────────────────────────────────┘└─────────────────────────────────────────┘
 j/k select · f all/attention · J/K scroll · r rescan · q quit
```

## What it flags

- **Dirty working trees** — staged, unstaged, untracked and conflicted files
- **Unpushed commits** — for *every* local branch, commits that exist on no
  remote ref at all (`git rev-list <branch> --not --remotes`), so a branch with
  no upstream still counts
- **Stray branches** — branches with no upstream, or whose upstream is gone
- **Stashes** — stashed changes are unsaved work too
- **Worktrees** — linked worktrees are listed per repo and checked for dirty
  files; worktrees whose main repo lives elsewhere are shown standalone
- **No remote** — a repo with commits but no remote isn't backed up anywhere
- **Bare repos** — branches in bare repos (e.g. worktree bases) are checked too

## Install

```sh
cargo install --git https://github.com/tim-codes/stray
```

## Usage

```sh
stray            # scan $STRAY_ROOT, or the current directory
stray ~/dev      # scan a specific directory
stray --plain    # non-interactive report (also used when stdout isn't a TTY)
stray --plain --all   # include clean repos in the report
stray --depth 4  # limit how deep to look for repos (default 8)
```

Set `STRAY_ROOT` so plain `stray` always checks your code directory:

```sh
# fish
set -Ux STRAY_ROOT ~/dev
# bash/zsh
export STRAY_ROOT=~/dev
```

In `--plain` mode the exit code is `1` when anything needs attention, so it
works in scripts and shell prompts.

### Keys

| Key | Action |
| --- | --- |
| `j`/`k`, arrows | select repo |
| `f` / `Tab` | toggle all repos ↔ attention only |
| `J`/`K`, PgUp/PgDn | scroll detail pane |
| `g`/`G` | jump to first/last repo |
| `r` | rescan |
| `q` / `Esc` | quit |

## Notes

- Scanning is read-only and offline: stray never touches the network, so
  ahead/behind counts are relative to your last `git fetch`. "Unpushed" counts
  don't depend on freshness — they compare against every local remote-tracking
  ref.
- `node_modules`, `target`, `vendor`, hidden directories and friends are
  skipped; nested repos and submodules are picked up.

## License

MIT
