//! Draws the model. Pure: the same `App` and `now` give the same frame.

use jiff::ZonedDateTime as Zoned;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap,
};

use super::app::{App, Dialog, PANES, Pane};
use crate::config::tildify;
use crate::prune::format_card;
use crate::ui::Level;

fn level_style(l: Level) -> Style {
    match l {
        Level::Info => Style::new(),
        Level::Dim => Style::new().dim(),
        Level::Ok => Style::new().green(),
        Level::Warn => Style::new().yellow(),
        Level::Error => Style::new().red(),
    }
}

fn timer(on: bool, next: Option<&Zoned>) -> Span<'static> {
    match (on, next) {
        (false, _) => Span::styled("○ off", Style::new().dim()),
        (true, Some(n)) => Span::styled(
            format!("● next {}", n.strftime("%H:%M")),
            Style::new().green(),
        ),
        (true, None) => Span::styled("● on", Style::new().green()),
    }
}

fn header(app: &App) -> Line<'static> {
    let mut spans = vec![
        Span::styled(" wt ", Style::new().bold().reversed()),
        Span::raw("  queue "),
    ];
    if app.todoist {
        spans.push(timer(app.dispatch_on, app.next_poll.as_ref()));
    } else {
        spans.push(Span::styled("not configured", Style::new().dim()));
    }
    spans.push(Span::raw("  prune "));
    spans.push(timer(app.prune_on, app.next_prune.as_ref()));
    if let Some(u) = &app.usage {
        spans.push(Span::raw(format!(
            "  usage {:.0}% wk / {:.0}% 5h",
            u.weekly_percent, u.session_percent
        )));
    }
    if let Some(n) = &app.update_notice {
        spans.push(Span::styled(format!("  {n}"), Style::new().magenta()));
    }
    if let Some(b) = &app.busy {
        spans.push(Span::styled(format!("  ⟳ {b}"), Style::new().cyan()));
    }
    if app.prune_in_flight || app.poll_in_flight {
        spans.push(Span::styled("  ⟳ checking", Style::new().dim()));
    }
    Line::from(spans)
}

fn hints(app: &App) -> &'static str {
    if app.filtering {
        return "type to filter · Enter keep · Esc clear";
    }
    match app.pane {
        Pane::Worktrees => {
            "Enter open · d delete · c create · a agent · / filter · r refresh · t/T timers · ? help · q quit"
        }
        Pane::Queue => {
            "s start selected · S start next · c chain · r refresh · t/T timers · ? help · q quit"
        }
        Pane::Prune => {
            "p prune · P prune all · x dismiss · b prune a branch · r check now · ? help · q quit"
        }
        Pane::Log => "↑↓ scroll · ? help · q quit",
    }
}

pub fn view(app: &App, f: &mut Frame, now: &Zoned) {
    let [head, tabs, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());

    f.render_widget(Paragraph::new(header(app)), head);
    let titles: Vec<String> = PANES
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let n = match p {
                Pane::Worktrees => app.worktrees.len(),
                Pane::Queue => app.queue.len(),
                Pane::Prune => app.candidates.len(),
                Pane::Log => 0,
            };
            if n > 0 {
                format!("[{}] {} ({n})", i + 1, p.title())
            } else {
                format!("[{}] {}", i + 1, p.title())
            }
        })
        .collect();
    let current = PANES.iter().position(|p| *p == app.pane).unwrap_or(0);
    f.render_widget(
        Tabs::new(titles)
            .select(current)
            .highlight_style(Style::new().bold().underlined()),
        tabs,
    );

    match app.pane {
        Pane::Worktrees => worktrees(app, f, body),
        Pane::Queue => queue(app, f, body),
        Pane::Prune => prune(app, f, body, now),
        Pane::Log => log(app, f, body),
    }

    let last = app.log.last().map_or_else(Line::default, |l| {
        Line::from(vec![
            Span::styled(format!("{} ", l.at), Style::new().dim()),
            Span::styled(l.text.clone(), level_style(l.level)),
        ])
    });
    f.render_widget(Paragraph::new(last), status);
    let key_line = if app.filtering || !app.filter.is_empty() {
        Line::from(vec![
            Span::styled(format!("/{}", app.filter), Style::new().yellow()),
            Span::raw("  "),
            Span::styled(hints(app), Style::new().dim()),
        ])
    } else {
        Line::styled(hints(app), Style::new().dim())
    };
    f.render_widget(Paragraph::new(key_line), keys);

    if let Some(d) = app.dialogs.front() {
        dialog(d, f, now);
    }
}

fn list(f: &mut Frame, area: Rect, items: Vec<ListItem<'static>>, selected: usize, empty: &str) {
    if items.is_empty() {
        f.render_widget(
            Paragraph::new(Line::styled(empty.to_string(), Style::new().dim())),
            area,
        );
        return;
    }
    let mut state = ListState::default().with_selected(Some(selected));
    f.render_stateful_widget(
        List::new(items)
            .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
            .highlight_symbol("▶ "),
        area,
        &mut state,
    );
}

fn worktrees(app: &App, f: &mut Frame, area: Rect) {
    let rows = app.visible_worktrees();
    let width = rows
        .iter()
        .map(|w| w.display_name().chars().count())
        .max()
        .unwrap_or(0);
    let items = rows
        .iter()
        .map(|w| {
            let mut spans = vec![
                Span::raw(format!("{:<width$}  ", w.display_name())),
                Span::styled(tildify(&w.path), Style::new().dim()),
            ];
            if w.is_main {
                spans.push(Span::styled("  main", Style::new().blue()));
            }
            if w.contains(&app.cwd) {
                spans.push(Span::styled("  (current)", Style::new().cyan()));
            }
            if app.candidates.iter().any(|c| c.wt.path == w.path) {
                spans.push(Span::styled("  prunable", Style::new().yellow()));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let empty = if app.filter.is_empty() {
        "No worktrees. Add a repo with `wt repo add <path>`."
    } else {
        "No worktree matches the filter."
    };
    list(f, area, items, app.selected(), empty);
}

fn queue(app: &App, f: &mut Frame, area: Rect) {
    if !app.todoist {
        f.render_widget(
            Paragraph::new("Todoist is not configured. Add a [todoist] table with `wt config`.")
                .dim(),
            area,
        );
        return;
    }
    if let Some(e) = &app.queue_error {
        f.render_widget(
            Paragraph::new(format!("Could not read the queue: {e}"))
                .red()
                .wrap(Wrap { trim: false }),
            area,
        );
        return;
    }
    let items = app
        .queue
        .iter()
        .map(|q| {
            let (state, style) = match (&q.repo, &q.hold, q.due) {
                (None, _, _) => ("no rule".to_string(), Style::new().red()),
                (_, _, false) => (
                    format!(
                        "later: {}",
                        q.task
                            .due
                            .as_ref()
                            .map(|d| d.date.as_str())
                            .unwrap_or_default()
                    ),
                    Style::new().dim(),
                ),
                (_, Some(h), true) => (format!("held: {h}"), Style::new().yellow()),
                _ => ("ready".to_string(), Style::new().green()),
            };
            let repo = q
                .repo
                .as_deref()
                .map(|r| crate::git::basename(std::path::Path::new(r)))
                .unwrap_or_default();
            ListItem::new(Line::from(vec![
                Span::raw(format!("{:<40} ", truncate(&q.task.content, 40))),
                Span::styled(format!("{repo:<16} "), Style::new().dim()),
                Span::styled(state, style),
            ]))
        })
        .collect();
    list(f, area, items, app.selected(), "The queue is empty.");
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(n - 1).collect::<String>())
    }
}

fn prune(app: &App, f: &mut Frame, area: Rect, now: &Zoned) {
    let [left, right] =
        Layout::horizontal([Constraint::Percentage(40), Constraint::Percentage(60)]).areas(area);
    let items = app
        .candidates
        .iter()
        .map(|c| ListItem::new(c.wt.display_name()))
        .collect();
    let empty = if app.prune_in_flight {
        "Checking worktrees..."
    } else {
        "Nothing to prune. Press r to check now."
    };
    list(f, left, items, app.selected(), empty);
    if let Some(c) = app.selected_candidate() {
        let card = format_card(&c.wt, &c.m, now.timestamp());
        f.render_widget(
            Paragraph::new(card).wrap(Wrap { trim: false }).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .title(format!(" {} ", c.wt.display_name())),
            ),
            right,
        );
    }
}

fn log(app: &App, f: &mut Frame, area: Rect) {
    let items = app
        .log
        .iter()
        .map(|l| {
            ListItem::new(Line::from(vec![
                Span::styled(format!("{} ", l.at), Style::new().dim()),
                Span::styled(l.text.clone(), level_style(l.level)),
            ]))
        })
        .collect();
    list(f, area, items, app.selected(), "Nothing logged yet.");
}

fn centered(area: Rect, width: u16, height: u16) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    Rect::new(
        area.x + (area.width - w) / 2,
        area.y + (area.height - h) / 2,
        w,
        h,
    )
}

const HELP: &str = "1-4 / Tab   switch pane
↑↓ j k      move
r           refresh, or check prune now
t           queue timer on/off
T           prune timer on/off

Worktrees   Enter open · d delete · c create · a agent · / filter
Queue       s start selected · S start next (skips the usage gate and caps)
            c show the chain of the selected task in the log
Prune       p prune · P prune all · x dismiss · b prune a branch by name

Dialogs     y / n · Enter default · Esc cancel
q / Esc     quit";

fn dialog(d: &Dialog, f: &mut Frame, _now: &Zoned) {
    let area = f.area();
    let block = |t: &str| {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .title(t.to_string())
            .border_style(Style::new().cyan())
    };
    match d {
        Dialog::Help => {
            let r = centered(area, 78, 16);
            f.render_widget(Clear, r);
            f.render_widget(Paragraph::new(HELP).block(block(" Keys ")), r);
        }
        Dialog::Confirm {
            question,
            note,
            default,
            ..
        } => {
            let mut lines: Vec<Line> = Vec::new();
            if let Some((_, body)) = note {
                lines.extend(body.lines().map(|l| Line::raw(l.to_string())));
                lines.push(Line::default());
            }
            lines.push(Line::styled(question.clone(), Style::new().bold()));
            lines.push(Line::styled(
                if *default {
                    "[Y/n]  Esc cancels"
                } else {
                    "[y/N]  Esc cancels"
                },
                Style::new().dim(),
            ));
            let title = note
                .as_ref()
                .map_or(" Confirm ".to_string(), |(t, _)| format!(" {t} "));
            let width = 80.min(area.width);
            let inner = usize::from(width.saturating_sub(2)).max(1);
            let rows: usize = lines.iter().map(|l| l.width().div_ceil(inner).max(1)).sum();
            let r = centered(
                area,
                width,
                u16::try_from(rows).unwrap_or(u16::MAX).saturating_add(2),
            );
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(lines)
                    .wrap(Wrap { trim: false })
                    .block(block(&title)),
                r,
            );
        }
        Dialog::Select {
            title,
            options,
            selected,
            ..
        } => {
            let h = u16::try_from(options.len()).unwrap_or(20).min(20) + 2;
            let r = centered(area, 70, h);
            f.render_widget(Clear, r);
            let items: Vec<ListItem> = options.iter().map(|o| ListItem::new(o.clone())).collect();
            let mut state = ListState::default().with_selected(Some(*selected));
            f.render_stateful_widget(
                List::new(items)
                    .highlight_style(Style::new().add_modifier(Modifier::REVERSED))
                    .highlight_symbol("▶ ")
                    .block(block(&format!(" {title} "))),
                r,
                &mut state,
            );
        }
        Dialog::Input { title, value, .. } => {
            let r = centered(area, 70, 3);
            f.render_widget(Clear, r);
            f.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::raw(value.clone()),
                    Span::styled("█", Style::new().fg(Color::Cyan)),
                ]))
                .block(block(&format!(" {title} "))),
                r,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::super::app::{Candidate, LogLine, QueueRow};
    use super::*;
    use crate::git::Worktree;
    use crate::prune::{Match, Reason};
    use crate::todoist::{Due, Task};

    fn now() -> Zoned {
        "2026-12-15T14:00[Europe/Paris]".parse().unwrap()
    }

    fn wt(repo: &str, branch: &str, main: bool) -> Worktree {
        Worktree {
            path: PathBuf::from(format!("/d/{repo}-{branch}")),
            branch: Some(branch.into()),
            is_main: main,
            prunable: false,
            repo_root: PathBuf::from(format!("/d/{repo}")),
        }
    }

    fn sample() -> App {
        let mut a = App::new(
            PathBuf::from("/d/app-login"),
            true,
            true,
            Duration::from_secs(600),
            Duration::from_secs(300),
        );
        a.next_poll = "2026-12-15T14:10[Europe/Paris]".parse().ok();
        a.next_prune = "2026-12-15T14:05[Europe/Paris]".parse().ok();
        a.worktrees = vec![
            wt("app", "main", true),
            wt("app", "login", false),
            wt("api", "export", false),
        ];
        let task = |id: &str, title: &str| Task {
            id: id.into(),
            content: title.into(),
            project_id: "P".into(),
            ..Task::default()
        };
        let mut later = task("3", "Nightly report");
        later.due = Some(Due {
            date: "2026-12-16".into(),
        });
        a.queue = vec![
            QueueRow {
                task: task("1", "Fix login redirect"),
                due: true,
                repo: Some("/d/app".into()),
                hold: None,
            },
            QueueRow {
                task: task("2", "Add CSV export"),
                due: true,
                repo: Some("/d/api".into()),
                hold: Some("repo at cap (2/2)".into()),
            },
            QueueRow {
                task: later,
                due: false,
                repo: Some("/d/app".into()),
                hold: None,
            },
        ];
        a.candidates = vec![Candidate {
            wt: wt("api", "export", false),
            m: Match {
                reason: Reason::Patch,
                base: "origin/main".into(),
                ahead: Some(0),
                last_commit: Some("2 days ago".into()),
                dirty: Some(0),
                prs: None,
            },
        }];
        a.log = vec![LogLine {
            at: "13:59:00".into(),
            level: Level::Ok,
            text: "✓ Removed app/old".into(),
        }];
        a
    }

    fn render(app: &App) -> String {
        let mut t = Terminal::new(TestBackend::new(100, 16)).unwrap();
        t.draw(|f| view(app, f, &now())).unwrap();
        format!("{}", t.backend())
    }

    #[test]
    fn panes() {
        let mut a = sample();
        insta::assert_snapshot!("worktrees", render(&a));
        a.pane = Pane::Queue;
        insta::assert_snapshot!("queue", render(&a));
        a.pane = Pane::Prune;
        insta::assert_snapshot!("prune", render(&a));
        a.pane = Pane::Log;
        insta::assert_snapshot!("log", render(&a));
    }

    #[test]
    fn a_confirm_with_the_prune_card() {
        let mut a = sample();
        a.pane = Pane::Prune;
        let (tx, _rx) = mpsc::channel();
        let c = &a.candidates[0];
        let note = (
            c.wt.display_name(),
            format_card(&c.wt, &c.m, now().timestamp()),
        );
        a.dialogs.push_back(Dialog::Confirm {
            question: "Remove this worktree?".into(),
            note: Some(note),
            default: true,
            reply: tx,
        });
        insta::assert_snapshot!("confirm", render(&a));
    }

    #[test]
    fn select_and_input_dialogs() {
        let mut a = sample();
        let (tx, _rx) = mpsc::channel();
        a.dialogs.push_back(Dialog::Select {
            title: "Repo".into(),
            options: vec!["~/dev/app".into(), "~/dev/api".into()],
            selected: 1,
            reply: tx,
        });
        insta::assert_snapshot!("select", render(&a));
        let (tx, _rx) = mpsc::channel();
        a.dialogs.clear();
        a.dialogs.push_back(Dialog::Input {
            title: "Branch name".into(),
            value: "feat/x".into(),
            reply: tx,
        });
        insta::assert_snapshot!("input", render(&a));
    }
}
