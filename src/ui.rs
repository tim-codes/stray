use std::path::PathBuf;
use std::time::Duration;

use anyhow::Result;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Cell, Paragraph, Row, Table, TableState, Wrap};
use ratatui::{DefaultTerminal, Frame};

use crate::model::{Repo, RepoKind};
use crate::scan;

const RED: Style = Style::new().fg(Color::Red);
const YELLOW: Style = Style::new().fg(Color::Yellow);
const GREEN: Style = Style::new().fg(Color::Green);
const CYAN: Style = Style::new().fg(Color::Cyan);
const DIM: Style = Style::new().fg(Color::DarkGray);
const BOLD: Style = Style::new().add_modifier(Modifier::BOLD);

struct App {
    root: PathBuf,
    depth: usize,
    repos: Vec<Repo>,
    /// Indices into `repos` currently visible.
    visible: Vec<usize>,
    table: TableState,
    show_all: bool,
    detail_scroll: u16,
    quit: bool,
}

impl App {
    fn new(root: PathBuf, depth: usize, repos: Vec<Repo>) -> Self {
        let show_all = !repos.iter().any(|r| r.needs_attention());
        let mut app = App {
            root,
            depth,
            repos,
            visible: Vec::new(),
            table: TableState::default(),
            show_all,
            detail_scroll: 0,
            quit: false,
        };
        app.refilter();
        app
    }

    fn refilter(&mut self) {
        self.visible = self
            .repos
            .iter()
            .enumerate()
            .filter(|(_, r)| self.show_all || r.needs_attention())
            .map(|(i, _)| i)
            .collect();
        if self.visible.is_empty() {
            self.table.select(None);
        } else {
            let sel = self.table.selected().unwrap_or(0);
            self.table.select(Some(sel.min(self.visible.len() - 1)));
        }
        self.detail_scroll = 0;
    }

    fn selected_repo(&self) -> Option<&Repo> {
        self.table
            .selected()
            .and_then(|i| self.visible.get(i))
            .map(|&i| &self.repos[i])
    }

    fn move_sel(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let cur = self.table.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, self.visible.len() as isize - 1);
        if next != cur {
            self.table.select(Some(next as usize));
            self.detail_scroll = 0;
        }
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
        self.refilter();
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
        match (key.code, key.modifiers) {
            (KeyCode::Char('q') | KeyCode::Esc, _) => app.quit = true,
            (KeyCode::Char('c'), KeyModifiers::CONTROL) => app.quit = true,
            (KeyCode::Down | KeyCode::Char('j'), _) => app.move_sel(1),
            (KeyCode::Up | KeyCode::Char('k'), _) => app.move_sel(-1),
            (KeyCode::Char('g') | KeyCode::Home, _) => app.move_sel(isize::MIN / 2),
            (KeyCode::Char('G') | KeyCode::End, _) => app.move_sel(isize::MAX / 2),
            (KeyCode::Char('f') | KeyCode::Tab, _) => {
                app.show_all = !app.show_all;
                app.refilter();
            }
            (KeyCode::Char('J') | KeyCode::PageDown, _) => {
                app.detail_scroll = app.detail_scroll.saturating_add(4)
            }
            (KeyCode::Char('K') | KeyCode::PageUp, _) => {
                app.detail_scroll = app.detail_scroll.saturating_sub(4)
            }
            (KeyCode::Char('r'), _) => app.rescan(terminal)?,
            _ => {}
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

    let [left, right] =
        Layout::horizontal([Constraint::Percentage(45), Constraint::Percentage(55)]).areas(main);
    draw_list(f, app, left);
    draw_detail(f, app, right);

    let keys = "j/k select · f all/attention · J/K scroll · r rescan · q quit";
    f.render_widget(Paragraph::new(keys).style(DIM), footer);
}

fn draw_header(f: &mut Frame, app: &App, area: Rect) {
    let attention = app.repos.iter().filter(|r| r.needs_attention()).count();
    let status = if attention == 0 {
        Span::styled(" all clean ✓", GREEN)
    } else {
        Span::styled(format!(" {attention} need attention"), RED)
    };
    let line = Line::from(vec![
        Span::styled(" stray ", BOLD.fg(Color::Magenta)),
        Span::styled(app.root.display().to_string(), DIM),
        Span::raw(format!("  {} repos ·", app.repos.len())),
        status,
        Span::styled(
            if app.show_all {
                "  [showing all]"
            } else {
                "  [attention only]"
            },
            CYAN,
        ),
    ]);
    f.render_widget(Paragraph::new(line), area);
}

fn count_span(prefix: &str, n: usize, style: Style) -> Span<'static> {
    if n > 0 {
        Span::styled(format!("{prefix}{n} "), style)
    } else {
        Span::raw("")
    }
}

fn draw_list(f: &mut Frame, app: &mut App, area: Rect) {
    let rows: Vec<Row> = app
        .visible
        .iter()
        .map(|&i| {
            let r = &app.repos[i];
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
            let name_style = if r.needs_attention() { BOLD } else { DIM };
            Row::new(vec![
                Cell::from(Span::styled(r.name.clone(), name_style)),
                Cell::from(Span::styled(r.head.clone(), CYAN)),
                Cell::from(Line::from(status)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Min(18),
            Constraint::Length(14),
            Constraint::Length(22),
        ],
    )
    .header(Row::new(vec!["repo", "branch", "status"]).style(DIM.add_modifier(Modifier::BOLD)))
    .row_highlight_style(Style::new().bg(Color::DarkGray).add_modifier(Modifier::BOLD))
    .highlight_symbol("▶ ")
    .block(Block::default().borders(Borders::ALL).title(" repos "));

    f.render_stateful_widget(table, area, &mut app.table);
}

fn draw_detail(f: &mut Frame, app: &App, area: Rect) {
    let block = Block::default().borders(Borders::ALL).title(" detail ");
    let Some(repo) = app.selected_repo() else {
        f.render_widget(
            Paragraph::new("nothing to show — press f to show all repos").block(block),
            area,
        );
        return;
    };

    let mut lines: Vec<Line> = Vec::new();
    lines.push(Line::from(vec![
        Span::styled(crate::model::display_path(&repo.root), BOLD),
        Span::styled(
            match &repo.kind {
                RepoKind::Bare => "  (bare)".to_string(),
                RepoKind::Submodule => "  (submodule)".to_string(),
                RepoKind::OrphanWorktree { main } => {
                    format!("  (worktree of {})", crate::model::display_path(main))
                }
                RepoKind::Normal => String::new(),
            },
            DIM,
        ),
    ]));

    let mut head_line = vec![
        Span::raw("HEAD: "),
        Span::styled(repo.head.clone(), CYAN.add_modifier(Modifier::BOLD)),
    ];
    if repo.detached {
        head_line.push(Span::styled(" (detached!)", RED));
    }
    if let Some(up) = &repo.upstream {
        head_line.push(Span::styled(format!(" → {up}"), DIM));
        if repo.ahead > 0 || repo.behind > 0 {
            head_line.push(Span::styled(
                format!(" ↑{} ↓{}", repo.ahead, repo.behind),
                YELLOW,
            ));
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

    // Working tree
    let s = &repo.status;
    lines.push(Line::from(Span::styled("Working tree", BOLD)));
    if s.total() == 0 {
        lines.push(Line::from(Span::styled("  clean", GREEN)));
    } else {
        if s.staged > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ● {} staged", s.staged),
                RED,
            )));
        }
        if s.unstaged > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ✚ {} modified (unstaged)", s.unstaged),
                RED,
            )));
        }
        if s.untracked > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ? {} untracked", s.untracked),
                YELLOW,
            )));
        }
        if s.conflicts > 0 {
            lines.push(Line::from(Span::styled(
                format!("  ✖ {} conflicts", s.conflicts),
                RED,
            )));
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
        lines.push(Line::from(Span::styled("Branches", BOLD)));
        for b in &repo.branches {
            let mut spans = vec![
                Span::raw(if b.is_head { "  * " } else { "    " }),
                Span::styled(
                    format!("{:<24}", b.name),
                    if b.is_head { CYAN.add_modifier(Modifier::BOLD) } else { Style::new() },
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
            lines.push(Line::from(spans));
            if b.unpushed > 0 && !b.subject.is_empty() {
                lines.push(Line::from(Span::styled(
                    format!("      └ {}", b.subject),
                    DIM,
                )));
            }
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
                Span::styled(crate::model::display_path(&w.path), Style::new()),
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

    f.render_widget(
        Paragraph::new(lines)
            .block(block)
            .wrap(Wrap { trim: false })
            .scroll((app.detail_scroll, 0)),
        area,
    );
}
