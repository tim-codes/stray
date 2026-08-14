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

## Exploring

- The repo list is a **tree** by default — parent directories (e.g. a `work/`
  folder of repos) group their repos, collapse/expand with `h`/`l`, and show
  aggregate counts when collapsed. `t` switches to a flat, attention-first list.
- The detail pane shows the working tree as a `git status -sb` style file list
  (`## main...origin/main [ahead 1]` plus ` M path` lines).
- Press `Enter` (or `l`) on a repo to **step into the detail pane**: `j`/`k`
  then moves between working-tree files and branches. A selected branch
  expands to list its actual unpushed commits; `Enter` (or `l`) on a file
  opens a **full-width diff preview** (staged + unstaged vs `HEAD`;
  untracked files show as all-new), scrollable with `j`/`k`, `d`/`u`,
  `g`/`G` — `h`/`Esc` goes back.
- Branches shown default to **outstanding only** (unpushed, no/gone upstream,
  ahead/behind — the current branch is always shown); press `b` to toggle
  listing all branches. The header shows which mode you're in ("3 of 4").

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
stray --ignore exxo/picnic-bkp    # add a path to ~/.strayignore
stray --unignore exxo/picnic-bkp  # remove it again
```

## Ignoring repos

`~/.strayignore` holds one path per line (`#` for comments). An entry hides a
repo when it equals — or is a parent directory of — the repo's absolute path
(entries starting with `/` or `~`) or its path relative to the scan root.
Manage it with `--ignore`/`--unignore`, by pressing `i` on a repo or
directory in the TUI, or by editing the file. Ignored repos are excluded
from counts and the plain report; press `I` in the TUI to reveal them.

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
| `j`/`k`, arrows | select repo (or file/branch, when the detail pane is focused) |
| `Enter` / `l` | focus the detail pane; on a directory: expand/toggle; on a file: diff preview |
| `h` / `Esc` | back out (diff → detail → repo list); on an expanded directory: collapse |
| `t` | tree view ↔ flat attention-first list |
| `z` | collapse/expand all directories |
| `f` | toggle all repos ↔ attention only |
| `p` | toggle the inline diff preview (detail pane) / prev file (diff view) |
| `n` | next file's diff (diff view) |
| `i` | ignore/un-ignore the selected repo or directory (writes `~/.strayignore`) |
| `I` | show/hide ignored repos |
| `b` | toggle all branches ↔ outstanding branches in the detail pane |
| `Space` | collapse/expand directory |
| `J`/`K` | scroll detail pane |
| `g`/`G` | jump to first/last repo |
| `r` | rescan |
| `Ctrl-C` | quit (`Esc` also quits from the repo list) |

## Notes

- Scanning is read-only and offline: stray never touches the network, so
  ahead/behind counts are relative to your last `git fetch`. "Unpushed" counts
  don't depend on freshness — they compare against every local remote-tracking
  ref.
- `node_modules`, `target`, `vendor`, hidden directories and friends are
  skipped; nested repos and submodules are picked up.

## License

MIT
