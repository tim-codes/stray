use std::collections::HashSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::model::{display_path, Branch, Repo, RepoKind};
use crate::scan;
use crate::{git, ignore};

const RED: Style = Style::new().fg(Color::Red);
const YELLOW: Style = Style::new().fg(Color::Yellow);
const GREEN: Style = Style::new().fg(Color::Green);
const CYAN: Style = Style::new().fg(Color::Cyan);
const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);
const SEL: Style = Style::new().bg(Color::DarkGray);

/// Inline preview: how many styled lines to show under the selected file.
const PREVIEW_MAX_LINES: usize = 12;
/// Inline preview: only style the head of the raw diff, so lockfile-sized
/// diffs stay cheap to preview.
const PREVIEW_RAW_CAP: usize = 400;
/// Full diff view: hard cap on rendered lines for pathological diffs.
const FULL_DIFF_CAP: usize = 100_000;

#[derive(PartialEq, Clone, Copy)]
enum Focus {
    List,
    Detail,
    Diff,
}

/// A selectable item in the detail pane, in display order.
#[derive(PartialEq, Clone, Copy)]
enum DetailItem {
    File(usize),
    Branch(usize),
}

enum RowKind {
    Dir { path: String, collapsed: bool },
    Repo(usize),
}

struct RowItem {
    kind: RowKind,
    depth: usize,
    label: String,
    /// Repo indices this row covers (itself, or all descendants for a dir).
    covers: Vec<usize>,
}

struct App {
    root: PathBuf,
    depth: usize,
    repos: Vec<Repo>,
    rows: Vec<RowItem>,
    table: TableState,
    show_all: bool,
    show_ignored: bool,
    tree: bool,
    collapsed: HashSet<String>,
    focus: Focus,
    detail_sel: usize,
    show_all_branches: bool,
    detail_scroll: u16,
    /// Bring the selected detail item into view on next draw.
    scroll_to_sel: bool,
    diff_title: String,
    diff_lines: Vec<Line<'static>>,
    diff_scroll: u16,
    /// Inline diff preview under the selected file in the detail pane.
    inline_preview: bool,
    preview_key: Option<(PathBuf, String, String)>,
    preview_lines: Vec<Line<'static>>,
    quit: bool,
}

impl App {
    fn new(root: PathBuf, depth: usize, repos: Vec<Repo>) -> Self {
        let show_all = !repos.iter().any(|r| !r.ignored && r.needs_attention());
        let mut app = App {
            root,
            depth,
            repos,
            rows: Vec::new(),
            table: TableState::default(),
            show_all,
            show_ignored: false,
            tree: true,
            collapsed: HashSet::new(),
            focus: Focus::List,
            detail_sel: 0,
            show_all_branches: false,
            detail_scroll: 0,
            scroll_to_sel: false,
            diff_title: String::new(),
            diff_lines: Vec::new(),
            diff_scroll: 0,
            inline_preview: true,
            preview_key: None,
            preview_lines: Vec::new(),
            quit: false,
        };
        app.rebuild_rows();
        app
    }

    fn visible_repo_idxs(&self) -> Vec<usize> {
        self.repos
            .iter()
            .enumerate()
            .filter(|(_, r)| !r.ignored || self.show_ignored)
            .filter(|(_, r)| self.show_all || r.needs_attention())
            .map(|(i, _)| i)
            .collect()
    }

    /// `i` in the list: toggle the selected repo/dir in ~/.strayignore.
    fn toggle_ignore(&mut self) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let (name, abs) = match &row.kind {
            RowKind::Repo(i) => (self.repos[*i].name.clone(), self.repos[*i].root.clone()),
            RowKind::Dir { path, .. } => (path.clone(), self.root.join(path)),
        };
        let patterns = ignore::load();
        let matched = ignore::matching_patterns(&patterns, &name, &abs);
        let result = if matched.is_empty() {
            ignore::add(&display_path(&abs)).map(|_| ())
        } else {
            matched
                .iter()
                .try_for_each(|p| ignore::remove(p).map(|_| ()))
        };
        if result.is_err() {
            return;
        }
        let patterns = ignore::load();
        for r in self.repos.iter_mut() {
            r.ignored = ignore::matches(&patterns, &r.name, &r.root);
        }
        self.rebuild_rows();
    }

    fn rebuild_rows(&mut self) {
        let idxs = self.visible_repo_idxs();
        self.rows = if self.tree {
            let mut sorted = idxs;
            sorted.sort_by(|&a, &b| self.repos[a].name.cmp(&self.repos[b].name));
            let mut rows = Vec::new();
            self.build_level(&sorted, "", 0, &mut rows);
            rows
        } else {
            idxs.into_iter()
                .map(|i| RowItem {
                    label: self.repos[i].name.clone(),
                    kind: RowKind::Repo(i),
                    depth: 0,
                    covers: vec![i],
                })
                .collect()
        };
        if self.rows.is_empty() {
            self.table.select(None);
        } else {
            let sel = self.table.selected().unwrap_or(0);
            self.table.select(Some(sel.min(self.rows.len() - 1)));
        }
        self.detail_sel = 0;
        self.detail_scroll = 0;
    }

    /// Emit rows for repos under `prefix` (which is "" or ends with '/').
    fn build_level(&self, idxs: &[usize], prefix: &str, depth: usize, rows: &mut Vec<RowItem>) {
        let mut i = 0;
        while i < idxs.len() {
            let name = self.repos[idxs[i]].name.as_str();
            let rest = name.strip_prefix(prefix).unwrap_or(name);
            let Some(pos) = rest.find('/') else {
                rows.push(RowItem {
                    label: if rest.is_empty() {
                        ".".into()
                    } else {
                        rest.to_string()
                    },
                    kind: RowKind::Repo(idxs[i]),
                    depth,
                    covers: vec![idxs[i]],
                });
                i += 1;
                continue;
            };
            let seg = &rest[..pos];
            let group_prefix = format!("{prefix}{seg}/");
            let start = i;
            while i < idxs.len() && self.repos[idxs[i]].name.starts_with(&group_prefix) {
                i += 1;
            }
            let group: Vec<usize> = idxs[start..i].to_vec();

            // A lone deep repo doesn't get a collapsible dir — show its path flat.
            if group.len() == 1 {
                rows.push(RowItem {
                    label: rest.to_string(),
                    kind: RowKind::Repo(group[0]),
                    depth,
                    covers: group,
                });
                continue;
            }

            // Merge chains of single-child dirs into one node (a/b/c style).
            let mut label = seg.to_string();
            let mut cur_prefix = group_prefix;
            loop {
                let terminator = group
                    .iter()
                    .any(|&g| self.repos[g].name.len() + 1 == cur_prefix.len());
                if terminator {
                    break;
                }
                let mut segs: Vec<&str> = group
                    .iter()
                    .map(|&g| {
                        let r = self.repos[g].name.strip_prefix(&cur_prefix).unwrap_or("");
                        r.split('/').next().unwrap_or(r)
                    })
                    .collect();
                segs.dedup();
                let [only] = segs.as_slice() else { break };
                label = format!("{label}/{only}");
                cur_prefix = format!("{cur_prefix}{only}/");
            }

            let dir_path = cur_prefix.trim_end_matches('/').to_string();
            let collapsed = self.collapsed.contains(&dir_path);
            rows.push(RowItem {
                label,
                kind: RowKind::Dir {
                    path: dir_path,
                    collapsed,
                },
                depth,
                covers: group.clone(),
            });
            if !collapsed {
                self.build_level(&group, &cur_prefix, depth + 1, rows);
            }
        }
    }

    fn selected_row(&self) -> Option<&RowItem> {
        self.rows.get(self.table.selected()?)
    }

    fn selected_repo(&self) -> Option<&Repo> {
        match self.selected_row()?.kind {
            RowKind::Repo(i) => Some(&self.repos[i]),
            RowKind::Dir { .. } => None,
        }
    }

    fn move_sel(&mut self, delta: isize) {
        if self.rows.is_empty() {
            return;
        }
        let cur = self.table.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.rows.len() as isize - 1);
        if next != cur {
            self.table.select(Some(next as usize));
            self.detail_sel = 0;
            self.detail_scroll = 0;
        }
    }

    fn toggle_dir(&mut self, expand_only: bool) {
        let Some(row) = self.selected_row() else {
            return;
        };
        let RowKind::Dir { path, collapsed } = &row.kind else {
            return;
        };
        let path = path.clone();
        if *collapsed {
            self.collapsed.remove(&path);
        } else if !expand_only {
            self.collapsed.insert(path);
        }
        let keep = self.table.selected();
        self.rebuild_rows();
        if let Some(k) = keep {
            self.table
                .select(Some(k.min(self.rows.len().saturating_sub(1))));
        }
    }

    /// `h` in the list: collapse the selected dir, else jump to the parent dir row.
    fn collapse_or_parent(&mut self) {
        let Some(sel) = self.table.selected() else {
            return;
        };
        if let Some(row) = self.rows.get(sel) {
            if let RowKind::Dir {
                collapsed: false, ..
            } = row.kind
            {
                self.toggle_dir(false);
                return;
            }
            let depth = row.depth;
            if depth == 0 {
                return;
            }
            for i in (0..sel).rev() {
                if self.rows[i].depth < depth {
                    self.table.select(Some(i));
                    self.detail_sel = 0;
                    self.detail_scroll = 0;
                    return;
                }
            }
        }
    }

    fn toggle_tree(&mut self) {
        let keep = match self.selected_row().map(|r| &r.kind) {
            Some(RowKind::Repo(i)) => Some(*i),
            _ => None,
        };
        self.tree = !self.tree;
        self.rebuild_rows();
        if let Some(repo_idx) = keep {
            if let Some(pos) = self
                .rows
                .iter()
                .position(|r| matches!(r.kind, RowKind::Repo(i) if i == repo_idx))
            {
                self.table.select(Some(pos));
            }
        }
    }

    /// `z` in the tree: expand all if anything is collapsed, else collapse all.
    fn toggle_all_dirs(&mut self) {
        if !self.tree {
            return;
        }
        let had_collapsed = !self.collapsed.is_empty();
        self.collapsed.clear();
        if !had_collapsed {
            // Build fully-expanded rows and collapse every dir found.
            let mut idxs = self.visible_repo_idxs();
            idxs.sort_by(|&a, &b| self.repos[a].name.cmp(&self.repos[b].name));
            let mut rows = Vec::new();
            self.build_level(&idxs, "", 0, &mut rows);
            self.collapsed = rows
                .iter()
                .filter_map(|r| match &r.kind {
                    RowKind::Dir { path, .. } => Some(path.clone()),
                    RowKind::Repo(_) => None,
                })
                .collect();
        }
        self.rebuild_rows();
    }

    fn displayed_branches<'a>(&self, repo: &'a Repo) -> Vec<&'a Branch> {
        repo.branches
            .iter()
            .filter(|b| self.show_all_branches || b.outstanding() || b.is_head)
            .collect()
    }

    /// Selectable detail-pane items for `repo`: working-tree files first,
    /// then the displayed branches.
    fn detail_items(&self, repo: &Repo) -> Vec<DetailItem> {
        let mut items: Vec<DetailItem> = (0..repo.status.entries.len())
            .map(DetailItem::File)
            .collect();
        items.extend((0..self.displayed_branches(repo).len()).map(DetailItem::Branch));
        items
    }

    fn selected_detail_item(&self) -> Option<DetailItem> {
        let repo = self.selected_repo()?;
        self.detail_items(repo).get(self.detail_sel).copied()
    }

    fn move_detail(&mut self, delta: isize) {
        let Some(repo) = self.selected_repo() else {
            return;
        };
        let n = self.detail_items(repo).len();
        if n == 0 {
            return;
        }
        let next = (self.detail_sel as isize + delta).clamp(0, n as isize - 1);
        self.detail_sel = next as usize;
        self.scroll_to_sel = true;
    }

    /// Enter on a working-tree file: load its diff and switch to the diff view.
    fn open_diff(&mut self) {
        let Some(DetailItem::File(fi)) = self.selected_detail_item() else {
            return;
        };
        let Some(repo) = self.selected_repo() else {
            return;
        };
        let entry = &repo.status.entries[fi];
        let raw = git::file_diff(&repo.root, &entry.code, &entry.path);
        self.diff_title = format!(
            " {} · {}  ({}/{}) ",
            repo.name,
            entry.path,
            fi + 1,
            repo.status.entries.len()
        );
        self.diff_lines = render_diff(&raw, FULL_DIFF_CAP);
        self.diff_scroll = 0;
        self.focus = Focus::Diff;
    }

    /// n/p inside the diff view: jump to the next/previous file's diff.
    fn diff_step(&mut self, delta: isize) {
        let Some(repo) = self.selected_repo() else {
            return;
        };
        let files = repo.status.entries.len() as isize;
        let Some(DetailItem::File(fi)) = self.selected_detail_item() else {
            return;
        };
        let next = (fi as isize + delta).clamp(0, files - 1);
        if next != fi as isize {
            // Files come first in the item list, so the index maps directly.
            self.detail_sel = next as usize;
            self.scroll_to_sel = true;
            self.open_diff();
        }
    }

    /// Refresh the cached inline preview for the selected file, if needed.
    fn ensure_preview(&mut self) {
        let Some(DetailItem::File(fi)) = self.selected_detail_item() else {
            return;
        };
        let Some(repo) = self.selected_repo() else {
            return;
        };
        let entry = &repo.status.entries[fi];
        let key = (repo.root.clone(), entry.path.clone(), entry.code.clone());
        if self.preview_key.as_ref() == Some(&key) {
            return;
        }
        let raw = git::file_diff(&repo.root, &entry.code, &entry.path);
        // Keep huge diffs (lockfiles…) cheap: style only the head of the diff.
        let total = raw.lines().count();
        let head: Vec<&str> = raw.lines().take(PREVIEW_RAW_CAP).collect();
        let mut styled = render_diff(&head.join("\n"), usize::MAX);
        // Drop the rule/filename/rule header — the file row above names it.
        if styled.len() >= 3 {
            styled.drain(..3);
        }
        let truncated = total > PREVIEW_RAW_CAP || styled.len() > PREVIEW_MAX_LINES;
        let mut lines: Vec<Line<'static>> = styled
            .into_iter()
            .take(PREVIEW_MAX_LINES)
            .map(|l| {
                let mut spans = vec![Span::raw("      ")];
                spans.extend(l.spans);
                Line::from(spans)
            })
            .collect();
        if truncated {
            lines.push(Line::from(Span::styled(
                "      … enter/l for full diff",
                DIM,
            )));
        }
        self.preview_key = Some(key);
        self.preview_lines = lines;
    }

    fn rescan(&mut self, terminal: &mut DefaultTerminal) -> Result<()> {
        terminal.draw(|f| {
            let area = f.area();
            f.render_widget(
                Paragraph::new(format!("scanning {} …", self.root.display()))
                    .style(YELLOW)
                    .block(Block::default().borders(Borders::ALL)),
                area,
            );
        })?;
        self.repos = scan::inventory(&self.root, self.depth);
        self.preview_key = None;
        self.preview_lines.clear();
        self.rebuild_rows();
        Ok(())
    }
}

pub fn run(root: PathBuf, depth: usize, repos: Vec<Repo>) -> Result<()> {
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, App::new(root, depth, repos));
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, mut app: App) -> Result<()> {
    while !app.quit {
        terminal.draw(|f| draw(f, &mut app))?;
        if !event::poll(Duration::from_millis(250))? {
            continue;
        }
        let Event::Key(key) = event::read()? else {
            continue;
        };
        if key.kind != KeyEventKind::Press {
            continue;
        }
        // Global keys
        match (key.code, key.modifiers) {
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                app.quit = true;
                continue;
            }
            (KeyCode::Char('J'), _) => {
                if app.focus == Focus::Diff {
                    app.diff_scroll = app.diff_scroll.saturating_add(4);
                } else {
                    app.detail_scroll = app.detail_scroll.saturating_add(4);
                }
                continue;
            }
            (KeyCode::Char('K'), _) => {
                if app.focus == Focus::Diff {
                    app.diff_scroll = app.diff_scroll.saturating_sub(4);
                } else {
                    app.detail_scroll = app.detail_scroll.saturating_sub(4);
                }
                continue;
            }
            (KeyCode::Char('b'), _) if app.focus != Focus::Diff => {
                app.show_all_branches = !app.show_all_branches;
                app.detail_sel = 0;
                app.scroll_to_sel = app.focus == Focus::Detail;
                continue;
            }
            (KeyCode::Char('r'), _) if app.focus != Focus::Diff => {
                app.rescan(terminal)?;
                continue;
            }
            (KeyCode::Char('f'), _) if app.focus != Focus::Diff => {
                app.show_all = !app.show_all;
                app.rebuild_rows();
                continue;
            }
            _ => {}
        }
        match app.focus {
            Focus::List => match key.code {
                KeyCode::Esc => app.quit = true,
                KeyCode::Down | KeyCode::Char('j') => app.move_sel(1),
                KeyCode::Up | KeyCode::Char('k') => app.move_sel(-1),
                KeyCode::Char('g') | KeyCode::Home => app.move_sel(isize::MIN / 2),
                KeyCode::Char('G') | KeyCode::End => app.move_sel(isize::MAX / 2),
                KeyCode::Char('t') => app.toggle_tree(),
                KeyCode::Char('z') => app.toggle_all_dirs(),
                KeyCode::Char('i') => app.toggle_ignore(),
                KeyCode::Char('I') => {
                    app.show_ignored = !app.show_ignored;
                    app.rebuild_rows();
                }
                KeyCode::Char(' ') => app.toggle_dir(false),
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => {
                    match app.selected_row().map(|r| &r.kind) {
                        Some(RowKind::Dir { collapsed, .. }) => {
                            let expand_only = key.code != KeyCode::Enter;
                            let _ = collapsed;
                            app.toggle_dir(expand_only);
                        }
                        Some(RowKind::Repo(_)) => {
                            app.focus = Focus::Detail;
                            app.detail_sel = 0;
                            app.scroll_to_sel = true;
                        }
                        None => {}
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => app.collapse_or_parent(),
                _ => {}
            },
            Focus::Detail => match key.code {
                KeyCode::Esc | KeyCode::Left | KeyCode::Char('h') | KeyCode::Backspace => {
                    app.focus = Focus::List;
                }
                KeyCode::Down | KeyCode::Char('j') => app.move_detail(1),
                KeyCode::Up | KeyCode::Char('k') => app.move_detail(-1),
                KeyCode::Enter | KeyCode::Right | KeyCode::Char('l') => app.open_diff(),
                KeyCode::Char('p') => {
                    app.inline_preview = !app.inline_preview;
                    app.scroll_to_sel = true;
                }
                KeyCode::PageDown => app.detail_scroll = app.detail_scroll.saturating_add(4),
                KeyCode::PageUp => app.detail_scroll = app.detail_scroll.saturating_sub(4),
                _ => {}
            },
            Focus::Diff => match key.code {
                KeyCode::Esc
                | KeyCode::Left
                | KeyCode::Char('h')
                | KeyCode::Char('q')
                | KeyCode::Backspace => {
                    app.focus = Focus::Detail;
                }
                KeyCode::Char('n') | KeyCode::Tab => app.diff_step(1),
                KeyCode::Char('p') | KeyCode::BackTab => app.diff_step(-1),
                KeyCode::Down | KeyCode::Char('j') => {
                    app.diff_scroll = app.diff_scroll.saturating_add(1)
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    app.diff_scroll = app.diff_scroll.saturating_sub(1)
                }
                KeyCode::Char('d') | KeyCode::PageDown => {
                    app.diff_scroll = app.diff_scroll.saturating_add(20)
                }
                KeyCode::Char('u') | KeyCode::PageUp => {
                    app.diff_scroll = app.diff_scroll.saturating_sub(20)
                }
                KeyCode::Char('g') | KeyCode::Home => app.diff_scroll = 0,
                KeyCode::Char('G') | KeyCode::End => app.diff_scroll = u16::MAX,
                _ => {}
            },
        }
    }
    Ok(())
}

fn draw(f: &mut Frame, app: &mut App) {
    let [header, main, footer] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
    ])
    .areas(f.area());

    draw_header(f, app, header);

    if app.focus == Focus::Diff {
        draw_diff(f, app, main);
    } else {
        let [left, right] =
            Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)])
                .areas(main);
        draw_list(f, app, left);
        draw_detail(f, app, right);
    }

    let keys = match app.focus {
        Focus::List => "j/k move · h/l fold · z fold all · enter detail · t tree/flat · f filter · i ignore · I ignored · b branches · r rescan · esc/ctrl-c quit",
        Focus::Detail => "j/k select · enter/l diff · p preview · b branches · J/K scroll · h/esc back",
        Focus::Diff => "j/k scroll · d/u page · n/p next/prev file · g/G top/bottom · h/q/esc back",
    };
    f.render_widget(Paragraph::new(keys).style(DIM), footer);
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let attention = app
        .repos
        .iter()
        .filter(|r| !r.ignored && r.needs_attention())
        .count();
    let ignored = app.repos.iter().filter(|r| r.ignored).count();
    let status = if attention == 0 {
        Span::styled(" all clean ✓", GREEN)
    } else {
        Span::styled(format!(" {attention} need attention"), RED)
    };
    let mut spans = vec![
        Span::styled(" stray ", BOLD.fg(Color::Magenta)),
        Span::styled(display_path(&app.root), DIM),
        Span::raw(format!("  {} repos ·", app.repos.len() - ignored)),
        status,
        Span::styled(
            if app.show_all {
                "  [showing all]"
            } else {
                "  [attention only]"
            },
            CYAN,
        ),
    ];
    if ignored > 0 {
        spans.push(Span::styled(
            if app.show_ignored {
                format!("  [{ignored} ignored — shown]")
            } else {
                format!("  [{ignored} ignored — I to show]")
            },
            DIM,
        ));
    }
    f.render_widget(Paragraph::new(Line::from(spans)), area);
}

fn count_span(prefix: &str, n: usize, style: Style) -> Span<'static> {
    if n > 0 {
        Span::styled(format!("{prefix}{n} "), style)
    } else {
        Span::raw("")
    }
}

fn repo_status_spans(r: &Repo) -> Vec<Span<'static>> {
    let mut status = vec![
        count_span("●", r.status.staged, RED),
        count_span("✚", r.status.unstaged, RED),
        count_span("?", r.status.untracked, YELLOW),
        count_span("✖", r.status.conflicts, RED),
        count_span("↑", r.unpushed_total(), YELLOW),
        count_span("≡", r.stashes, YELLOW),
        count_span("⌂", r.worktree_dirty(), RED),
    ];
    if r.no_remote() {
        status.push(Span::styled("no-remote ", RED));
    }
    if !r.errors.is_empty() {
        status.push(Span::styled("err ", RED));
    }
    if !r.needs_attention() {
        status = vec![Span::styled("✓", GREEN)];
    }
    status
}

fn dir_status_spans(repos: &[Repo], covers: &[usize]) -> Vec<Span<'static>> {
    let (mut dirty, mut unpushed, mut stash, mut wt) = (0, 0, 0, 0);
    let mut attention = 0;
    for &i in covers {
        let r = &repos[i];
        if r.ignored {
            continue;
        }
        dirty += r.dirty();
        unpushed += r.unpushed_total();
        stash += r.stashes;
        wt += r.worktree_dirty();
        if r.needs_attention() {
            attention += 1;
        }
    }
    let mut spans = vec![Span::styled(format!("{} repos ", covers.len()), DIM)];
    if attention == 0 {
        spans.push(Span::styled("✓", GREEN));
    } else {
        spans.push(count_span("Δ", dirty, RED));
        spans.push(count_span("↑", unpushed, YELLOW));
        spans.push(count_span("≡", stash, YELLOW));
        spans.push(count_span("⌂", wt, RED));
    }
    spans
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    let rows: Vec<Row> = app
        .rows
        .iter()
        .map(|row| {
            let indent = "  ".repeat(row.depth);
            match &row.kind {
                RowKind::Dir { collapsed, .. } => {
                    let arrow = if *collapsed { "▸" } else { "▾" };
                    Row::new(vec![
                        Cell::from(Line::from(vec![
                            Span::raw(indent),
                            Span::styled(format!("{arrow} {}/", row.label), BOLD.fg(Color::Blue)),
                        ])),
                        Cell::from(""),
                        Cell::from(Line::from(dir_status_spans(&app.repos, &row.covers))),
                    ])
                }
                RowKind::Repo(i) => {
                    let r = &app.repos[*i];
                    let name_style = if r.needs_attention() && !r.ignored {
                        BOLD
                    } else {
                        DIM
                    };
                    let status = if r.ignored {
                        vec![Span::styled("ignored", DIM)]
                    } else {
                        repo_status_spans(r)
                    };
                    Row::new(vec![
                        Cell::from(Line::from(vec![
                            Span::raw(indent),
                            Span::styled(row.label.clone(), name_style),
                        ])),
                        Cell::from(Span::styled(r.head.clone(), CYAN)),
                        Cell::from(Line::from(status)),
                    ])
                }
            }
        })
        .collect();

    let border_style = if app.focus == Focus::List {
        Style::new().fg(Color::Magenta)
    } else {
        DIM
    };
    let title = if app.tree {
        " repos (tree) "
    } else {
        " repos "
    };
    let table = Table::new(
        rows,
        [
            Constraint::Min(18),
            Constraint::Length(14),
            Constraint::Length(22),
        ],
    )
    .header(Row::new(vec!["repo", "branch", "status"]).style(DIM.add_modifier(Modifier::BOLD)))
    .row_highlight_style(SEL.add_modifier(Modifier::BOLD))
    .highlight_symbol("▶ ")
    .block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title),
    );

    f.render_stateful_widget(table, area, &mut app.table);
}

fn draw_detail(f: &mut Frame, app: &mut App, area: Rect) {
    let focused = app.focus == Focus::Detail;
    let border_style = if focused {
        Style::new().fg(Color::Magenta)
    } else {
        DIM
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(border_style)
        .title(" detail ");

    if focused && app.inline_preview {
        app.ensure_preview();
    }
    let preview = if focused && app.inline_preview {
        Some(app.preview_lines.as_slice())
    } else {
        None
    };

    let (lines, sel_range) = match app.selected_row() {
        Some(row) => match row.kind {
            RowKind::Repo(i) => {
                let sel = app.detail_items(&app.repos[i]).get(app.detail_sel).copied();
                detail_lines(
                    &app.repos[i],
                    sel,
                    app.show_all_branches,
                    focused,
                    &app.displayed_branches(&app.repos[i])
                        .iter()
                        .map(|b| b.name.clone())
                        .collect::<Vec<_>>(),
                    preview,
                )
            }
            RowKind::Dir { .. } => (dir_lines(&app.repos, &row.covers), None),
        },
        None => (
            vec![Line::from("nothing to show — press f to show all repos")],
            None,
        ),
    };

    // Keep the selected item visible when stepping with j/k.
    let inner_height = area.height.saturating_sub(2) as usize;
    if app.scroll_to_sel {
        if let Some((start, end)) = sel_range {
            let scroll = app.detail_scroll as usize;
            if start < scroll {
                app.detail_scroll = start as u16;
            } else if end >= scroll + inner_height {
                app.detail_scroll = (end + 1 - inner_height) as u16;
            }
        }
        app.scroll_to_sel = false;
    }
    let max_scroll = lines.len().saturating_sub(inner_height.max(1)) as u16;
    app.detail_scroll = app.detail_scroll.min(max_scroll);

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((app.detail_scroll, 0)),
        area,
    );
}

fn dir_lines(repos: &[Repo], covers: &[usize]) -> Vec<Line<'static>> {
    let mut lines = vec![Line::from(Span::styled(
        format!("{} repos in this directory", covers.len()),
        BOLD,
    ))];
    lines.push(Line::raw(""));
    for &i in covers {
        let r = &repos[i];
        let style = if r.needs_attention() {
            Style::new()
        } else {
            DIM
        };
        let mut spans = vec![
            Span::styled(
                if r.needs_attention() { "! " } else { "✓ " },
                if r.needs_attention() { RED } else { GREEN },
            ),
            Span::styled(r.name.clone(), style.add_modifier(Modifier::BOLD)),
            Span::raw("  "),
        ];
        spans.push(Span::styled(r.summary(), DIM));
        lines.push(Line::from(spans));
    }
    lines
}

/// Build the detail pane lines for a repo. Returns the lines plus the
/// (start, end) line range of the selected item, for scroll-into-view.
fn detail_lines(
    repo: &Repo,
    sel: Option<DetailItem>,
    show_all_branches: bool,
    focused: bool,
    displayed: &[String],
    preview: Option<&[Line<'static>]>,
) -> (Vec<Line<'static>>, Option<(usize, usize)>) {
    let mut lines: Vec<Line> = Vec::new();
    let mut sel_range: Option<(usize, usize)> = None;

    lines.push(Line::from(vec![
        Span::styled(display_path(&repo.root), BOLD),
        Span::styled(
            match &repo.kind {
                RepoKind::Bare => "  (bare)".to_string(),
                RepoKind::Submodule => "  (submodule)".to_string(),
                RepoKind::OrphanWorktree { main } => {
                    format!("  (worktree of {})", display_path(main))
                }
                RepoKind::Normal => String::new(),
            },
            DIM,
        ),
    ]));

    // "## main...origin/main [ahead 1]" — gs-style summary line
    let mut head_line = vec![Span::styled("## ".to_string(), DIM)];
    head_line.push(Span::styled(
        repo.head.clone(),
        CYAN.add_modifier(Modifier::BOLD),
    ));
    if repo.detached {
        head_line.push(Span::styled(" (detached!)", RED));
    }
    if let Some(up) = &repo.upstream {
        head_line.push(Span::styled(format!("...{up}"), DIM));
        let mut ab = Vec::new();
        if repo.ahead > 0 {
            ab.push(format!("ahead {}", repo.ahead));
        }
        if repo.behind > 0 {
            ab.push(format!("behind {}", repo.behind));
        }
        if !ab.is_empty() {
            head_line.push(Span::styled(format!(" [{}]", ab.join(", ")), YELLOW));
        }
    } else if !matches!(repo.kind, RepoKind::Bare) {
        head_line.push(Span::styled(" (no upstream)", YELLOW));
    }
    lines.push(Line::from(head_line));
    if repo.no_remote() {
        lines.push(Line::from(Span::styled(
            "⚠ no remote configured — nothing here is backed up",
            RED,
        )));
    }
    lines.push(Line::raw(""));

    // Working tree files, git status -s style
    let s = &repo.status;
    let mut wt_header = vec![Span::styled("Working tree", BOLD)];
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
        wt_header.push(Span::styled(format!("  ({})", parts.join(", ")), DIM));
    }
    lines.push(Line::from(wt_header));
    if s.total() == 0 {
        lines.push(Line::from(Span::styled("  clean", GREEN)));
    } else {
        for (fi, e) in s.entries.iter().enumerate() {
            let selected = focused && sel == Some(DetailItem::File(fi));
            let mut spans = vec![Span::raw(if selected { "▶ " } else { "  " })];
            if e.code == "??" {
                spans.push(Span::styled("??", YELLOW));
            } else if s.conflicts > 0 && e.code.contains('U') {
                spans.push(Span::styled(
                    e.code.clone(),
                    RED.add_modifier(Modifier::BOLD),
                ));
            } else {
                spans.push(Span::styled(e.code[..1].to_string(), GREEN));
                spans.push(Span::styled(e.code[1..].to_string(), RED));
            }
            spans.push(Span::raw(" "));
            spans.push(Span::raw(e.path.clone()));
            let line = Line::from(spans);
            lines.push(if selected { line.style(SEL) } else { line });
            if selected {
                let start = lines.len() - 1;
                if let Some(p) = preview {
                    lines.extend(p.iter().cloned());
                }
                sel_range = Some((start, lines.len() - 1));
            }
        }
    }
    if repo.stashes > 0 {
        lines.push(Line::from(Span::styled(
            format!("  ≡ {} stashed", repo.stashes),
            YELLOW,
        )));
    }
    lines.push(Line::raw(""));

    // Branches
    if !repo.branches.is_empty() {
        let shown = displayed.len();
        let total = repo.branches.len();
        let mut header = vec![Span::styled("Branches", BOLD)];
        if show_all_branches {
            header.push(Span::styled(format!("  (all {total})"), DIM));
        } else if shown < total {
            header.push(Span::styled(
                format!("  (outstanding — {shown} of {total}, b for all)"),
                DIM,
            ));
        }
        lines.push(Line::from(header));

        let branch_by_name = |n: &str| repo.branches.iter().find(|b| b.name == n);
        for (bi, bname) in displayed.iter().enumerate() {
            let Some(b) = branch_by_name(bname) else {
                continue;
            };
            let selected = focused && sel == Some(DetailItem::Branch(bi));
            let start = lines.len();

            let mut spans = vec![
                Span::raw(if selected { " ▶" } else { "  " }),
                Span::raw(if b.is_head { "* " } else { "  " }),
                Span::styled(
                    format!("{:<24}", b.name),
                    if b.is_head {
                        CYAN.add_modifier(Modifier::BOLD)
                    } else {
                        Style::new()
                    },
                ),
            ];
            match (&b.upstream, b.gone) {
                (Some(u), false) => spans.push(Span::styled(format!("→ {u} "), DIM)),
                (Some(u), true) => spans.push(Span::styled(format!("→ {u} (gone) "), RED)),
                (None, _) => spans.push(Span::styled("(no upstream) ", YELLOW)),
            }
            if b.ahead > 0 || b.behind > 0 {
                spans.push(Span::styled(format!("↑{} ↓{} ", b.ahead, b.behind), YELLOW));
            }
            if b.unpushed > 0 {
                spans.push(Span::styled(
                    format!("{} unpushed ", b.unpushed_display()),
                    RED.add_modifier(Modifier::BOLD),
                ));
            }
            spans.push(Span::styled(format!("({})", b.age), DIM));
            let line = Line::from(spans);
            lines.push(if selected { line.style(SEL) } else { line });

            if selected {
                // Expanded view of the selected branch: its unpushed commits.
                if b.commits.is_empty() {
                    lines.push(Line::from(Span::styled(
                        "      nothing unpushed on this branch",
                        GREEN,
                    )));
                } else {
                    for c in &b.commits {
                        let (sha, subject) = c.split_once(' ').unwrap_or((c.as_str(), ""));
                        lines.push(Line::from(vec![
                            Span::raw("      "),
                            Span::styled(sha.to_string(), YELLOW),
                            Span::raw(" "),
                            Span::raw(subject.to_string()),
                        ]));
                    }
                    if b.unpushed > b.commits.len() {
                        lines.push(Line::from(Span::styled(
                            format!("      … and {} more", b.unpushed - b.commits.len()),
                            DIM,
                        )));
                    }
                }
            } else if b.unpushed > 0 && !b.subject.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("      └ {}", b.subject),
                    DIM,
                )));
            }
            if selected {
                sel_range = Some((start, lines.len() - 1));
            }
        }
        if displayed.is_empty() {
            lines.push(Line::from(Span::styled(
                format!("  all {} branches synced (b to show)", repo.branches.len()),
                GREEN,
            )));
        }
        lines.push(Line::raw(""));
    }

    // Worktrees
    if repo.worktrees.len() > 1 {
        lines.push(Line::from(Span::styled("Worktrees", BOLD)));
        for w in &repo.worktrees {
            let branch = w.branch.clone().unwrap_or_else(|| "detached".to_string());
            let mut spans = vec![
                Span::raw("  "),
                Span::styled(display_path(&w.path), Style::new()),
                Span::styled(format!(" [{branch}]"), CYAN),
            ];
            if w.is_main {
                spans.push(Span::styled(" (main)", DIM));
            } else if w.missing {
                spans.push(Span::styled(" missing/prunable", RED));
            } else if w.status.total() > 0 {
                spans.push(Span::styled(
                    format!(
                        " ●{} ✚{} ?{}",
                        w.status.staged, w.status.unstaged, w.status.untracked
                    ),
                    RED,
                ));
            } else {
                spans.push(Span::styled(" clean", GREEN));
            }
            lines.push(Line::from(spans));
        }
        lines.push(Line::raw(""));
    }

    if !repo.errors.is_empty() {
        lines.push(Line::from(Span::styled("Errors", BOLD.fg(Color::Red))));
        for e in &repo.errors {
            lines.push(Line::from(Span::styled(format!("  {e}"), RED)));
        }
    }

    (lines, sel_range)
}

/// Full-width diff view for the file opened from the detail pane.
fn draw_diff(f: &mut Frame, app: &mut App, area: Rect) {
    let inner_height = area.height.saturating_sub(2) as usize;
    let max_scroll = app.diff_lines.len().saturating_sub(inner_height.max(1)) as u16;
    app.diff_scroll = app.diff_scroll.min(max_scroll);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_style(Style::new().fg(Color::Magenta))
        .title(app.diff_title.clone());
    // Only clone the visible window, so huge diffs cost O(screen) per frame.
    let start = app.diff_scroll as usize;
    let end = (start + inner_height).min(app.diff_lines.len());
    let visible: Vec<Line> = app.diff_lines[start..end].to_vec();
    f.render_widget(Paragraph::new(visible).block(block), area);
}

/// Style raw `git diff` output, diff-so-fancy style: file headers become
/// bold separators, noise lines are dropped, +/- lines are colored.
/// Stops after `max` rendered lines with a truncation note.
fn render_diff(raw: &str, max: usize) -> Vec<Line<'static>> {
    let mut lines: Vec<Line> = Vec::new();
    for l in raw.lines() {
        if lines.len() >= max {
            lines.push(Line::from(Span::styled(
                format!("… diff truncated at {max} lines"),
                YELLOW,
            )));
            break;
        }
        if let Some(rest) = l.strip_prefix("diff --git ") {
            // "a/path b/path" → one bold header with a rule above it.
            let path = rest.rsplit(" b/").next().unwrap_or(rest).to_string();
            if !lines.is_empty() {
                lines.push(Line::raw(""));
            }
            lines.push(Line::from(Span::styled("─".repeat(60), DIM)));
            lines.push(Line::from(Span::styled(path, BOLD.fg(Color::Magenta))));
            lines.push(Line::from(Span::styled("─".repeat(60), DIM)));
        } else if l.starts_with("index ")
            || l.starts_with("--- ")
            || l.starts_with("+++ ")
            || l.starts_with("similarity index")
        {
            // Noise once the header carries the filename.
        } else if l.starts_with("new file mode")
            || l.starts_with("deleted file mode")
            || l.starts_with("old mode")
            || l.starts_with("new mode")
            || l.starts_with("rename from")
            || l.starts_with("rename to")
            || l.starts_with("Binary files")
        {
            lines.push(Line::from(Span::styled(l.to_string(), YELLOW)));
        } else if let Some(rest) = l.strip_prefix("@@") {
            // "@@ -a,b +c,d @@ context" → dim marker, cyan ranges, context after
            let (ranges, ctx) = match rest.split_once("@@") {
                Some((r, c)) => (r.trim().to_string(), c.to_string()),
                None => (rest.trim().to_string(), String::new()),
            };
            let mut spans = vec![
                Span::styled("@ ".to_string(), DIM),
                Span::styled(ranges, CYAN.add_modifier(Modifier::BOLD)),
            ];
            if !ctx.trim().is_empty() {
                spans.push(Span::styled(format!(" ·{ctx}"), DIM));
            }
            lines.push(Line::from(spans));
        } else if l.starts_with('+') {
            lines.push(Line::from(Span::styled(l.to_string(), GREEN)));
        } else if l.starts_with('-') {
            lines.push(Line::from(Span::styled(l.to_string(), RED)));
        } else {
            lines.push(Line::raw(l.to_string()));
        }
    }
    if lines.is_empty() {
        lines.push(Line::from(Span::styled("(no diff)", DIM)));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Concatenated plain text of a rendered line, ignoring styling.
    fn text(line: &Line) -> String {
        line.spans.iter().map(|s| s.content.as_ref()).collect()
    }

    fn texts(lines: &[Line]) -> Vec<String> {
        lines.iter().map(text).collect()
    }

    #[test]
    fn empty_diff_shows_placeholder() {
        let lines = render_diff("", usize::MAX);
        assert_eq!(texts(&lines), vec!["(no diff)".to_string()]);
    }

    #[test]
    fn file_header_becomes_filename_with_rules() {
        let raw = "diff --git a/src/foo.rs b/src/foo.rs\nindex abc..def 100644\n--- a/src/foo.rs\n+++ b/src/foo.rs\n";
        let lines = render_diff(raw, usize::MAX);
        let t = texts(&lines);
        // rule, filename, rule — index/---/+++ lines are dropped as noise.
        assert_eq!(t.len(), 3);
        assert!(t[0].chars().all(|c| c == '─'));
        assert_eq!(t[1], "src/foo.rs");
        assert!(t[2].chars().all(|c| c == '─'));
    }

    #[test]
    fn hunk_header_is_restyled() {
        let raw = "@@ -1,3 +1,4 @@ fn main() {\n";
        let lines = render_diff(raw, usize::MAX);
        assert_eq!(texts(&lines), vec!["@ -1,3 +1,4 · fn main() {".to_string()]);
    }

    #[test]
    fn hunk_header_without_context_has_no_trailing_dot() {
        let raw = "@@ -1,3 +1,4 @@\n";
        let lines = render_diff(raw, usize::MAX);
        assert_eq!(texts(&lines), vec!["@ -1,3 +1,4".to_string()]);
    }

    #[test]
    fn added_and_removed_lines_are_kept_verbatim() {
        let raw = "+added line\n-removed line\n context line\n";
        let lines = render_diff(raw, usize::MAX);
        assert_eq!(
            texts(&lines),
            vec![
                "+added line".to_string(),
                "-removed line".to_string(),
                " context line".to_string(),
            ]
        );
        // Colors: green for +, red for -.
        assert_eq!(lines[0].spans[0].style, GREEN);
        assert_eq!(lines[1].spans[0].style, RED);
    }

    #[test]
    fn full_diff_end_to_end() {
        let raw = "\
diff --git a/file.txt b/file.txt
index 111..222 100644
--- a/file.txt
+++ b/file.txt
@@ -1,2 +1,2 @@
 unchanged
-old line
+new line
";
        let lines = render_diff(raw, usize::MAX);
        let t = texts(&lines);
        assert_eq!(
            t,
            vec![
                "─".repeat(60),
                "file.txt".to_string(),
                "─".repeat(60),
                "@ -1,2 +1,2".to_string(),
                " unchanged".to_string(),
                "-old line".to_string(),
                "+new line".to_string(),
            ]
        );
    }

    #[test]
    fn multiple_files_separated_by_blank_line() {
        let raw = "diff --git a/a.txt b/a.txt\n+x\ndiff --git a/b.txt b/b.txt\n+y\n";
        let lines = render_diff(raw, usize::MAX);
        let t = texts(&lines);
        // First header has no leading blank; second header is preceded by one.
        assert_eq!(
            t,
            vec![
                "─".repeat(60),
                "a.txt".to_string(),
                "─".repeat(60),
                "+x".to_string(),
                "".to_string(),
                "─".repeat(60),
                "b.txt".to_string(),
                "─".repeat(60),
                "+y".to_string(),
            ]
        );
    }

    #[test]
    fn special_mode_lines_are_kept_and_highlighted() {
        let raw = "new file mode 100644\ndeleted file mode 100644\nrename from a.txt\nrename to b.txt\nBinary files a and b differ\n";
        let lines = render_diff(raw, usize::MAX);
        let t = texts(&lines);
        assert_eq!(
            t,
            vec![
                "new file mode 100644".to_string(),
                "deleted file mode 100644".to_string(),
                "rename from a.txt".to_string(),
                "rename to b.txt".to_string(),
                "Binary files a and b differ".to_string(),
            ]
        );
        for line in &lines {
            assert_eq!(line.spans[0].style, YELLOW);
        }
    }
}
