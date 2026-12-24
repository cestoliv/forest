//! Draws the model. Pure: the same `App` and `now` give the same frame.

use jiff::ZonedDateTime as Zoned;
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Color, Modifier, Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph, Wrap};
use unicode_width::UnicodeWidthStr;

use super::app::{App, Dialog, PANES, Pane};
use super::layout::{DialogBox, PaneBox, Placed, cell, clip, clip_line, log_rows, screen, title};
use super::log::{Log, TIME_WIDTH};
use crate::config::tildify;
use crate::git::Worktree;
use crate::prune::format_card;
use crate::ui::Level;

const TAG_COLORS: [Color; 6] = [
    Color::Cyan,
    Color::Magenta,
    Color::Blue,
    Color::Yellow,
    Color::Green,
    Color::LightRed,
];

fn level_style(l: Level) -> Style {
    match l {
        Level::Info => Style::new(),
        Level::Dim => Style::new().dim(),
        Level::Ok => Style::new().green(),
        Level::Warn => Style::new().yellow(),
        Level::Error => Style::new().red(),
    }
}

fn chips(placed: &[Placed], f: &mut Frame) {
    for p in placed {
        f.render_widget(&p.chip.line, p.rect);
    }
}

pub fn view(app: &App, f: &mut Frame, now: &Zoned) {
    let s = screen(app, f.area());
    chips(&s.header, f);
    chips(&s.tabs, f);
    for b in &s.panes {
        pane(app, b, f, now);
    }
    if let Some(b) = &s.active {
        highlight(b.rect, f);
    }
    if let Some(l) = app.log.lines.last() {
        let line = Line::from(vec![
            Span::raw(format!("{} ", l.at)).dim(),
            Span::styled(l.text.clone(), level_style(l.level)),
        ]);
        f.render_widget(clip_line(line, usize::from(s.status.width)), s.status);
    }
    chips(&s.keys, f);
    if let (Some(d), Some(b)) = (app.dialog(), &s.dialog) {
        dialog(d, b, f);
    }
}

/// Shows the border that moves, with thick lines for a terminal without colors.
fn highlight(area: Rect, f: &mut Frame) {
    let area = area.intersection(f.area());
    let buf = f.buffer_mut();
    for at in area.positions() {
        let cell = &mut buf[at];
        match cell.symbol() {
            "─" => cell.set_symbol("━"),
            "│" => cell.set_symbol("┃"),
            _ => cell,
        };
    }
    let style = Style::new().yellow().bold().remove_modifier(Modifier::DIM);
    buf.set_style(area, style);
}

fn pane(app: &App, b: &PaneBox, f: &mut Frame, now: &Zoned) {
    let focused = app.pane == b.pane;
    if b.framed {
        let n = PANES.iter().position(|p| *p == b.pane).unwrap_or(0) + 1;
        let name = title(app, b.pane);
        let block = if focused {
            Block::bordered()
                .border_type(BorderType::Thick)
                .border_style(Style::new().cyan())
                .title(Line::from(format!(" ▶ {n} {name} ")).bold().reversed())
        } else {
            Block::bordered()
                .border_type(BorderType::Rounded)
                .border_style(Style::new().dim())
                .title(format!(" {n} {name} "))
        };
        f.render_widget(block, b.outer);
    }
    match b.pane {
        Pane::Worktrees => worktrees(app, b.list, focused, f),
        Pane::Queue => queue(app, b.list, focused, f),
        Pane::Prune => prune(app, b, focused, f, now),
        Pane::Log => log(
            &app.log,
            b.log.unwrap_or_default(),
            "Nothing logged yet.",
            f,
        ),
    }
}

fn message(text: &str, style: Style, area: Rect, f: &mut Frame) {
    f.render_widget(
        Paragraph::new(text.to_string())
            .style(style)
            .wrap(Wrap { trim: false }),
        area,
    );
}

/// Draws the visible rows of a list. `row` builds one row for the width it gets.
fn list(
    app: &App,
    p: Pane,
    area: Rect,
    focused: bool,
    f: &mut Frame,
    row: impl Fn(usize, usize) -> Line<'static>,
) {
    let first = app.offset(p, area.height);
    let selected = app.selected(p);
    for (i, y) in (first..app.rows(p)).zip(area.y..area.bottom()) {
        let mark = if i == selected { "▶ " } else { "  " };
        let mut line = row(i, usize::from(area.width.saturating_sub(2)));
        line.spans.insert(0, Span::raw(mark));
        let mut line = clip_line(line, usize::from(area.width));
        if i == selected && focused {
            line = line.reversed();
        }
        f.render_widget(line, Rect::new(area.x, y, area.width, 1));
    }
}

fn worktree_tags(app: &App, w: &Worktree) -> Vec<Span<'static>> {
    let mut tags = Vec::new();
    if let Some(j) = app.job_of(&w.path) {
        tags.push(Span::raw(format!("⟳ {}", clip(&j.step, 24))).cyan());
    } else if app.candidates.iter().any(|c| c.wt.path == w.path) {
        tags.push(Span::raw("prunable").yellow());
    }
    if w.contains(&app.cwd) {
        tags.push(Span::raw("(current)").cyan());
    }
    if app.is_default(w) {
        tags.push(Span::raw("default").blue());
    } else if w.is_main {
        tags.push(Span::raw("main").blue());
    }
    tags
}

fn worktrees(app: &App, area: Rect, focused: bool, f: &mut Frame) {
    let rows = app.visible_worktrees();
    if rows.is_empty() {
        let text = if !app.worktrees_ready {
            "Loading the worktrees..."
        } else if !app.filter.is_empty() {
            "No worktree matches the filter."
        } else if app.hide_default {
            "No worktree besides the default branches. Press h to show those."
        } else {
            "No worktrees. Add a repo with `wt repo add <path>`."
        };
        return message(text, Style::new().dim(), area, f);
    }
    let widest = rows.iter().map(|w| w.display_name().width()).max();
    list(app, Pane::Worktrees, area, focused, f, |i, width| {
        let w = rows[i];
        // The tags matter more than the path: they come first and shorten the name.
        let tags = worktree_tags(app, w);
        let tags_width: usize = tags.iter().map(|t| t.width() + 2).sum();
        let name = widest
            .unwrap_or(0)
            .min(width.saturating_sub(tags_width).max(8));
        let mut spans = vec![Span::raw(cell(&w.display_name(), name))];
        for t in tags {
            spans.extend([Span::raw("  "), t]);
        }
        spans.push(Span::raw(format!("  {}", tildify(&w.path))).dim());
        Line::from(spans)
    });
}

fn queue(app: &App, area: Rect, focused: bool, f: &mut Frame) {
    if !app.todoist {
        let text = "Todoist is not configured. Add a [todoist] table with `wt config`.";
        return message(text, Style::new().dim(), area, f);
    }
    if let Some(e) = &app.queue_error {
        let text = format!("Could not read the queue: {e}");
        return message(&text, Style::new().red(), area, f);
    }
    if app.queue.is_empty() {
        let text = if app.queue_ready {
            "The queue is empty."
        } else {
            "Reading the queue..."
        };
        return message(text, Style::new().dim(), area, f);
    }
    let rows: Vec<(String, String, Style)> = app
        .queue
        .iter()
        .map(|q| {
            let (state, style) = match (&q.repo, &q.hold, q.due) {
                (None, _, _) => ("unrouted".to_string(), Style::new().dim()),
                (_, _, false) => {
                    let date = q.task.due.as_ref().map(|d| d.date.as_str());
                    (
                        format!("later: {}", date.unwrap_or_default()),
                        Style::new().dim(),
                    )
                }
                (_, Some(h), true) => (format!("held: {h}"), Style::new().yellow()),
                _ => ("ready".to_string(), Style::new().green()),
            };
            let repo = q
                .repo
                .as_deref()
                .map(|r| crate::git::basename(std::path::Path::new(r)))
                .unwrap_or_default();
            (repo, state, style)
        })
        .collect();
    let widest = |max: usize, w: fn(&(String, String, Style)) -> usize| {
        rows.iter().map(w).max().unwrap_or(0).min(max)
    };
    let titles = app.queue.iter().map(|q| q.task.content.width()).max();
    let (repo_w, state_w) = (widest(20, |r| r.0.width()), widest(40, |r| r.1.width()));
    list(app, Pane::Queue, area, focused, f, |i, width| {
        let (repo, state, style) = &rows[i];
        let state_w = state_w.min(width / 2).max(10);
        let repo_w = repo_w.min(width / 4);
        let title_w = titles
            .unwrap_or(0)
            .min(width.saturating_sub(state_w + repo_w + 4));
        Line::from(vec![
            Span::raw(cell(&app.queue[i].task.content, title_w)),
            Span::raw(format!("  {}  ", cell(repo, repo_w))).dim(),
            Span::styled(clip(state, state_w), *style),
        ])
    });
}

fn prune(app: &App, b: &PaneBox, focused: bool, f: &mut Frame, now: &Zoned) {
    if app.candidates.is_empty() {
        let text = if app.prune_in_flight {
            "Checking worktrees..."
        } else {
            "Nothing to prune. Press r to check now."
        };
        message(text, Style::new().dim(), b.list, f);
    }
    list(app, Pane::Prune, b.list, focused, f, |i, width| {
        let w = &app.candidates[i].wt;
        let step = app.job_of(&w.path).map(|j| format!("⟳ {}", j.step));
        let step_w = step.as_ref().map_or(0, |s| s.width().min(width / 2) + 2);
        let name = w.display_name();
        let mut spans = vec![Span::raw(clip(&name, width.saturating_sub(step_w)))];
        if let Some(s) = step {
            spans.push(Span::raw(format!("  {}", clip(&s, step_w - 2))).cyan());
        }
        Line::from(spans)
    });
    if let (Some(area), Some(c)) = (b.card, app.selected_candidate()) {
        let width = usize::from(area.width.saturating_sub(2));
        let card: Vec<Line> = format_card(&c.wt, &c.m, now.timestamp())
            .lines()
            .map(|l| Line::from(clip(l, width)))
            .collect();
        f.render_widget(
            Paragraph::new(card).block(
                Block::bordered()
                    .border_type(BorderType::Rounded)
                    .border_style(Style::new().dim())
                    .title(format!(
                        " {} ",
                        clip(&c.wt.display_name(), width.saturating_sub(2))
                    )),
            ),
            area,
        );
    }
    if let (Some(at), Some(area)) = (b.log_title, b.log) {
        let state = if app.prune_log.top.is_none() {
            "following"
        } else {
            "scrolled, J and PgDn go down"
        };
        let text = format!("── Prune log · {state} ");
        let fill = usize::from(at.width).saturating_sub(text.width());
        f.render_widget(
            clip_line(
                Line::from(text + &"─".repeat(fill)).dim(),
                usize::from(at.width),
            ),
            at,
        );
        log(&app.prune_log, area, "No prune yet.", f);
    }
}

fn log(log: &Log, area: Rect, empty: &str, f: &mut Frame) {
    if log.lines.is_empty() {
        return message(empty, Style::new().dim(), area, f);
    }
    let (first, mut skip) = log.first(area);
    let mut y = area.y;
    for (i, l) in log.lines.iter().enumerate().skip(first) {
        for (n, row) in log_rows(log, i, area.width).into_iter().enumerate() {
            if y >= area.bottom() {
                return;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let at = if n == 0 { l.at.as_str() } else { "" };
            let mut spans = vec![Span::raw(format!("{at:<TIME_WIDTH$}")).dim()];
            let label = l.tag.as_ref().map(|t| (t.id, t.label()));
            match label.and_then(|(id, s)| row.strip_prefix(&s).map(|rest| (id, s, rest))) {
                Some((id, s, rest)) if n == 0 => {
                    let color = TAG_COLORS[usize::try_from(id).unwrap_or(0) % TAG_COLORS.len()];
                    spans.push(Span::raw(s).fg(color));
                    spans.push(Span::styled(rest.to_string(), level_style(l.level)));
                }
                _ => spans.push(Span::styled(row.clone(), level_style(l.level))),
            }
            f.render_widget(
                clip_line(Line::from(spans), usize::from(area.width)),
                Rect::new(area.x, y, area.width, 1),
            );
            y += 1;
        }
    }
}

pub const HELP: &str = "Every view
  1-4, Tab, Shift+Tab   move to another pane
  ↑ ↓ or j k            move in the list, or scroll the log
  PgUp PgDn, g G        one page, first or last
  v                     tabs, or every pane at once (needs 100x28)
  w                     resize: arrows move a border, Tab takes the next one,
                        = resets every size, Enter ends
  h                     hide or show the default branch worktrees
  r                     refresh, or check for prunes now
  t / T                 queue timer / prune timer on or off
  q or Esc              quit, after the running work ends
  Ctrl-C twice          quit now. Git still ends a removal it started.
wt remembers v and h, in the [tui] table of the config, and the sizes, in
panes.toml next to its log file.

Worktrees
  Enter open   d delete   c create   a agent   / filter
Queue
  s start selected   S start next (both skip the usage gate and the caps)
  c show the chain of the selected task in the log
  unrouted: no rule on this computer matches. wt never changes that task.
Prune
  p prune   P prune all   x dismiss   b prune a branch by name
  Up to 4 prunes run at once. Each one asks first.
  J K, PgUp PgDn        scroll the prune log. Back at the end, it follows.

Dialogs
  ← → or Tab            move between the choices, Enter takes the marked one
  y / n, Esc            yes, no, cancel (for prune all: cancel the rest)
  ↑ ↓, PgUp PgDn        scroll the details

Mouse
  Click a tab, a pane, a row, a key at the bottom, a timer or a choice.
  The wheel scrolls what is under the pointer.
  Drag a border to resize the panes, the prune log or the prune details.
  The details need 72 columns in the Prune pane and 10 rows in its list.
  To select text, hold Shift while you drag. On macOS, some terminals use
  Option (iTerm2) or Fn (Terminal) instead.";

fn dialog(d: &Dialog, b: &DialogBox, f: &mut Frame) {
    f.render_widget(Clear, b.outer);
    f.render_widget(
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().cyan())
            .title(format!(
                " {} ",
                clip(&b.title, usize::from(b.outer.width.saturating_sub(4)))
            )),
        b.outer,
    );
    let text = |rows: &[String]| {
        Paragraph::new(
            rows.iter()
                .map(|r| Line::from(r.clone()))
                .collect::<Vec<_>>(),
        )
    };
    f.render_widget(text(&b.details), b.details_at);
    if let Some(at) = b.scroll_note {
        let note = format!(
            "── {}-{} of {} · ↑↓ scroll ",
            b.scroll + 1,
            b.scroll + b.page,
            b.max_scroll + b.page
        );
        let fill = usize::from(at.width).saturating_sub(note.width());
        f.render_widget(
            clip_line(
                Line::from(note + &"─".repeat(fill)).yellow(),
                usize::from(at.width),
            ),
            at,
        );
    }
    f.render_widget(text(&b.question).bold(), b.question_at);
    if let (
        Dialog::Select {
            options, selected, ..
        },
        Some((area, first)),
    ) = (d, b.options)
    {
        for ((i, o), y) in options
            .iter()
            .enumerate()
            .skip(first)
            .zip(area.y..area.bottom())
        {
            let mark = if i == *selected { "▶ " } else { "  " };
            let mut line = Line::from(cell(&format!("{mark}{o}"), usize::from(area.width)));
            if i == *selected {
                line = line.reversed();
            }
            f.render_widget(line, Rect::new(area.x, y, area.width, 1));
        }
    }
    chips(&b.buttons, f);
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::mpsc;
    use std::time::Duration;

    use crossterm::event::{KeyCode, KeyEvent};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::super::app::testing::{candidate, load, wt};
    use super::super::app::{Action, QueueRow, update};
    use super::super::log::{LogLine, Tag};
    use super::super::sizes::Split;
    use super::*;
    use crate::todoist::{Due, Task};

    fn now() -> Zoned {
        "2026-12-15T14:00[Europe/Paris]".parse().unwrap()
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
        let app = vec![wt("app", "main", true), wt("app", "login", false)];
        load(&mut a, 0, "app", "main", app);
        load(&mut a, 1, "api", "main", vec![wt("api", "export", false)]);
        let row = |id: &str, title: &str, repo: Option<&str>| QueueRow {
            task: Task {
                id: id.into(),
                content: title.into(),
                project_id: "P".into(),
                ..Task::default()
            },
            due: true,
            repo: repo.map(String::from),
            hold: None,
        };
        let mut held = row("2", "Add CSV export", Some("/d/api"));
        held.hold = Some("repo at cap (2/2)".into());
        let mut nightly = row("3", "Nightly report", Some("/d/app"));
        nightly.due = false;
        nightly.task.due = Some(Due {
            date: "2026-12-16".into(),
        });
        a.queue = vec![
            row("1", "Fix login redirect", Some("/d/app")),
            held,
            nightly,
            row("4", "Belongs to another computer", None),
        ];
        a.queue_ready = true;
        a.candidates = vec![candidate("api", "export"), candidate("app", "login")];
        a.log.push(LogLine {
            at: "13:59:00".into(),
            level: Level::Ok,
            text: "✓ Removed app/old".into(),
            tag: None,
        });
        let line = |id: u64, name: &str, level, text: &str| LogLine {
            at: "13:58:30".into(),
            level,
            text: text.into(),
            tag: Some(Tag {
                id,
                name: name.into(),
            }),
        };
        for l in [
            line(1, "app/old", Level::Info, "Prune started"),
            line(
                2,
                "api/feature/a-very-long-branch-name-that-is-cut",
                Level::Dim,
                "$ make clean",
            ),
            line(1, "app/old", Level::Ok, "✓ Pruned in 3 s"),
            line(
                2,
                "api/feature/a-very-long-branch-name-that-is-cut",
                Level::Error,
                "✗ Failed to remove it: fatal: validation failed, cannot remove working tree: a long error that wraps",
            ),
        ] {
            a.prune_log.push(l);
        }
        a
    }

    fn render_at(app: &mut App, w: u16, h: u16) -> String {
        update(app, Action::Resize(w, h), &now());
        let mut t = Terminal::new(TestBackend::new(w, h)).unwrap();
        t.draw(|f| view(app, f, &now())).unwrap();
        format!("{}", t.backend())
    }

    fn render(app: &mut App) -> String {
        render_at(app, 100, 16)
    }

    #[test]
    fn tabs() {
        let mut a = sample();
        insta::assert_snapshot!("worktrees", render(&mut a));
        a.pane = Pane::Queue;
        insta::assert_snapshot!("queue", render(&mut a));
        a.pane = Pane::Prune;
        insta::assert_snapshot!("prune", render(&mut a));
        a.pane = Pane::Log;
        insta::assert_snapshot!("log", render(&mut a));
    }

    #[test]
    fn sizes() {
        let mut a = sample();
        insta::assert_snapshot!("worktrees_80x24", render_at(&mut a, 80, 24));
        a.panes = true;
        insta::assert_snapshot!("panes_too_small_80x24", render_at(&mut a, 80, 24));
        a.pane = Pane::Prune;
        insta::assert_snapshot!("panes_100x28", render_at(&mut a, 100, 28));
        insta::assert_snapshot!("panes_200x50", render_at(&mut a, 200, 50));
        a.panes = false;
        insta::assert_snapshot!("prune_80x24", render_at(&mut a, 80, 24));
        insta::assert_snapshot!("prune_50x16", render_at(&mut a, 50, 16));
    }

    #[test]
    fn resized_panes() {
        let mut a = sample();
        a.panes = true;
        a.pane = Pane::Prune;
        a.sizes.set(Split::Columns, 45, 140);
        a.sizes.set(Split::Left, 25, 36);
        a.sizes.set(Split::Details, 30, 90);
        a.resizing = Some(Split::Columns);
        insta::assert_snapshot!("panes_resized_140x40", render_at(&mut a, 140, 40));
        a.resizing = Some(Split::PruneLog);
        insta::assert_snapshot!("panes_resized_100x28", render_at(&mut a, 100, 28));
        a.resizing = None;
        a.panes = false;
        a.sizes.set(Split::PruneLog, 12, 20);
        insta::assert_snapshot!("prune_resized_80x24", render_at(&mut a, 80, 24));
    }

    #[test]
    fn no_size_panics() {
        let mut a = sample();
        let (reply, _rx) = mpsc::channel();
        for dialog in [None, Some(confirm(40, reply))] {
            a.dialogs.extend(dialog);
            for panes in [false, true] {
                a.panes = panes;
                for (p, split) in PANES.into_iter().zip([
                    Split::Columns,
                    Split::Left,
                    Split::PruneLog,
                    Split::Right,
                ]) {
                    a.pane = p;
                    a.resizing = Some(split);
                    a.sizes.set(split, 90, 100);
                    for (w, h) in [
                        (1, 1),
                        (2, 40),
                        (3, 3),
                        (12, 5),
                        (30, 8),
                        (300, 6),
                        (400, 90),
                    ] {
                        render_at(&mut a, w, h);
                    }
                }
            }
        }
    }

    #[test]
    fn empty_panes_say_whether_they_still_load() {
        let mut a = App::new(
            PathBuf::from("/"),
            false,
            true,
            Duration::ZERO,
            Duration::ZERO,
        );
        a.start_effects();
        assert!(render(&mut a).contains("Loading the worktrees..."));
        update(&mut a, Action::WorktreesDone(Some(Vec::new())), &now());
        assert!(render(&mut a).contains("No worktrees. Add a repo"));
        a.pane = Pane::Queue;
        assert!(render(&mut a).contains("Reading the queue..."));
    }

    fn confirm(lines: usize, reply: mpsc::Sender<crate::ui::Answer>) -> Dialog {
        let body: Vec<String> = (1..=lines)
            .map(|i| format!("  detail {i} with several words that wrap in a narrow terminal"))
            .collect();
        Dialog::Confirm {
            question: "Force delete app/login? All changes will be lost.".into(),
            note: Some(("app/login".into(), body.join("\n"))),
            focus: 1,
            scroll: 0,
            batch: None,
            reply,
        }
    }

    #[test]
    fn a_confirm_with_the_prune_card() {
        let mut a = sample();
        a.pane = Pane::Prune;
        let (reply, _rx) = mpsc::channel();
        let c = &a.candidates[0];
        let note = (
            c.wt.display_name(),
            format_card(&c.wt, &c.m, now().timestamp()),
        );
        a.dialogs.push_back(Dialog::Confirm {
            question: "Remove this worktree?".into(),
            note: Some(note),
            focus: 1,
            scroll: 0,
            batch: None,
            reply,
        });
        insta::assert_snapshot!("confirm", render(&mut a));
    }

    #[test]
    fn the_choices_stay_visible_under_long_details_at_any_size() {
        let mut a = sample();
        let (reply, _rx) = mpsc::channel();
        a.dialogs.push_back(confirm(40, reply));
        let shows = |s: &str| {
            for part in ["y yes", "▶ n no ◀", "Esc cancel"] {
                assert!(s.contains(part), "{part} missing in\n{s}");
            }
        };
        // Each resize happens with the dialog open and scrolled.
        for (w, h) in [(80, 24), (40, 10), (30, 8), (200, 60), (80, 12), (80, 24)] {
            let s = render_at(&mut a, w, h);
            shows(&s);
            assert!(s.contains("Force delete"), "{s}");
            update(
                &mut a,
                Action::Key(KeyEvent::from(KeyCode::PageDown)),
                &now(),
            );
            shows(&render_at(&mut a, w, h));
        }
        for _ in 0..30 {
            update(
                &mut a,
                Action::Key(KeyEvent::from(KeyCode::PageDown)),
                &now(),
            );
        }
        let s = render_at(&mut a, 80, 24);
        assert!(s.contains("detail 40"), "{s}");
        shows(&s);
        insta::assert_snapshot!("confirm_long_80x24", s);
        insta::assert_snapshot!("confirm_long_40x10", render_at(&mut a, 40, 10));
    }

    #[test]
    fn help_scrolls_when_it_does_not_fit() {
        let mut a = sample();
        update(
            &mut a,
            Action::Key(KeyEvent::from(KeyCode::Char('?'))),
            &now(),
        );
        let s = render_at(&mut a, 80, 24);
        assert!(s.contains("Every view") && s.contains("Esc close"), "{s}");
        for _ in 0..40 {
            update(&mut a, Action::Key(KeyEvent::from(KeyCode::Down)), &now());
        }
        assert!(render_at(&mut a, 80, 24).contains("Fn (Terminal)"));
    }

    #[test]
    fn select_and_input_dialogs() {
        let mut a = sample();
        let (reply, _rx) = mpsc::channel();
        a.dialogs.push_back(Dialog::Select {
            title: "Repo".into(),
            options: vec!["~/dev/app".into(), "~/dev/api".into()],
            selected: 1,
            reply,
        });
        insta::assert_snapshot!("select", render(&mut a));
        let (reply, _rx) = mpsc::channel();
        a.dialogs.clear();
        a.dialogs.push_back(Dialog::Input {
            title: "Branch name".into(),
            value: "feat/x".into(),
            focus: 0,
            reply,
        });
        insta::assert_snapshot!("input", render(&mut a));
    }
}
