//! Where everything goes on screen. `view` draws from a `Screen` and the mouse is tested
//! against the same `Screen`, so a click always lands on what the user sees.

use crossterm::event::{KeyCode, KeyEvent};
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use super::app::{App, Dialog, PANES, Pane};
use super::log::Log;
use super::sizes::Split;

/// The smallest terminal that shows the four panes at once.
pub const PANES_MIN: (u16, u16) = (100, 28);
const CARD_MIN_WIDTH: u16 = 72;
const CARD_HEIGHT: u16 = 10;
/// The smallest sizes on each side of a split.
const MIN_COLUMNS: (u16, u16) = (30, 30);
const MIN_LEFT: (u16, u16) = (5, 5);
const MIN_RIGHT: (u16, u16) = (9, 5);
/// The second side holds the title of the log.
const MIN_PRUNE_LOG: (u16, u16) = (3, 4);
const MIN_DETAILS: (u16, u16) = (20, 30);

/// A piece of text that stands for a key: a click presses it.
#[derive(Debug, Clone)]
pub struct Chip {
    pub line: Line<'static>,
    pub key: Option<KeyEvent>,
}

impl Chip {
    pub fn text(line: impl Into<Line<'static>>) -> Self {
        Self {
            line: line.into(),
            key: None,
        }
    }
    pub fn key(line: impl Into<Line<'static>>, code: KeyCode) -> Self {
        Self {
            line: line.into(),
            key: Some(code.into()),
        }
    }
    fn hint(key: &'static str, what: &'static str, code: KeyCode) -> Self {
        Self::key(
            Line::from(vec![
                Span::raw(key).bold(),
                Span::raw(format!(" {what}")).dim(),
            ]),
            code,
        )
    }
}

#[derive(Debug, Clone)]
pub struct Placed {
    pub rect: Rect,
    pub chip: Chip,
}

/// Places the chips left to right, then on the next row. A chip that has no room left
/// becomes an ellipsis.
pub fn flow(chips: Vec<Chip>, area: Rect) -> Vec<Placed> {
    let mut out = Vec::new();
    let (mut x, mut y) = (area.x, area.y);
    let last = chips.len().saturating_sub(1);
    if area.is_empty() {
        return out;
    }
    for (i, chip) in chips.into_iter().enumerate() {
        let w = u16::try_from(chip.line.width()).unwrap_or(u16::MAX);
        if x > area.x && w > area.right().saturating_sub(x) && y + 1 < area.bottom() {
            (x, y) = (area.x, y + 1);
        }
        // The ellipsis needs a gap and a column of its own.
        let reserve = if y + 1 == area.bottom() && i < last {
            3
        } else {
            0
        };
        let room = area.right().saturating_sub(x);
        if w.saturating_add(reserve) > room {
            if x == area.x && room > 0 {
                let line = clip_line(chip.line, usize::from(room));
                out.push(Placed {
                    rect: Rect::new(x, y, room, 1),
                    chip: Chip { line, ..chip },
                });
            } else if room > 0 {
                out.push(Placed {
                    rect: Rect::new(x, y, 1, 1),
                    chip: Chip::text("…"),
                });
            }
            break;
        }
        out.push(Placed {
            rect: Rect::new(x, y, w, 1),
            chip,
        });
        x = x.saturating_add(w + 2);
        if x >= area.right() {
            if y + 1 >= area.bottom() {
                break;
            }
            (x, y) = (area.x, y + 1);
        }
    }
    out
}

/// How many rows `flow` needs, up to `max`.
fn flow_rows(chips: &[Chip], width: u16, max: u16) -> u16 {
    let placed = flow(chips.to_vec(), Rect::new(0, 0, width, max));
    placed.last().map_or(1, |p| p.rect.y + 1)
}

/// `s` cut to `width` columns, with an ellipsis when something is missing.
pub fn clip(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let mut out = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        out.push(c);
    }
    if width > 0 {
        out.push('…');
    }
    out
}

/// `clip`, then spaces up to `width` columns.
pub fn cell(s: &str, width: usize) -> String {
    let s = clip(s, width);
    let pad = width.saturating_sub(s.width());
    s + &" ".repeat(pad)
}

pub fn clip_line(line: Line<'static>, width: usize) -> Line<'static> {
    if line.width() <= width {
        return line;
    }
    let mut left = width;
    let mut spans = Vec::new();
    for s in line.spans {
        let w = s.content.width();
        // Exactly full still needs the ellipsis: more spans follow.
        if w < left {
            left -= w;
            spans.push(s);
            continue;
        }
        let mut cut = clip(&s.content, left);
        if !cut.ends_with('…') {
            cut = clip(&format!("{cut} "), left);
        }
        spans.push(Span::styled(cut, s.style));
        break;
    }
    Line {
        spans,
        style: line.style,
        alignment: line.alignment,
    }
}

/// Breaks at spaces, and inside a word that is wider than the row.
pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut rows = Vec::new();
    let mut row = String::new();
    let mut used = 0;
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w > width && !row.is_empty() {
            let rest = match row.rfind(' ').filter(|_| c != ' ') {
                Some(i) if !row[..i].trim().is_empty() => row.split_off(i + 1),
                _ => String::new(),
            };
            rows.push(std::mem::replace(&mut row, rest).trim_end().to_string());
            used = row.width();
            if c == ' ' {
                continue;
            }
        }
        row.push(c);
        used += w;
    }
    rows.push(row);
    rows
}

#[derive(Debug, Clone)]
pub struct PaneBox {
    pub pane: Pane,
    pub outer: Rect,
    /// Its own border and title: the panes mode.
    pub framed: bool,
    pub list: Rect,
    pub card: Option<Rect>,
    pub log_title: Option<Rect>,
    pub log: Option<Rect>,
}

#[derive(Debug, Clone)]
pub struct DialogBox {
    pub outer: Rect,
    pub title: String,
    /// The scrollable part, already cut to its visible rows.
    pub details: Vec<String>,
    pub details_at: Rect,
    /// First visible row, and how far it can go.
    pub scroll: usize,
    pub max_scroll: usize,
    pub page: usize,
    pub scroll_note: Option<Rect>,
    pub question: Vec<String>,
    pub question_at: Rect,
    /// A select's options: where, and the first visible one.
    pub options: Option<(Rect, usize)>,
    pub buttons: Vec<Placed>,
}

/// A border the user can move now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Border {
    pub split: Split,
    /// The border is a vertical line, so it moves left and right.
    pub vertical: bool,
    /// The cells that show it, and that the mouse can take.
    pub rect: Rect,
    /// Where the first side starts, and its size.
    pub start: u16,
    pub at: u16,
    /// The smallest and the largest size of the first side.
    pub range: (u16, u16),
    /// Both sides.
    pub total: u16,
}

#[derive(Debug, Clone)]
pub struct Screen {
    pub header: Vec<Placed>,
    pub tabs: Vec<Placed>,
    pub panes: Vec<PaneBox>,
    pub borders: Vec<Border>,
    /// The border that a drag or the resize keys move.
    pub active: Option<Border>,
    pub status: Rect,
    pub keys: Vec<Placed>,
    pub dialog: Option<DialogBox>,
}

impl Screen {
    pub fn pane(&self, p: Pane) -> Option<&PaneBox> {
        self.panes.iter().find(|b| b.pane == p)
    }
    pub fn log_area(&self, p: Pane) -> Rect {
        self.pane(p).and_then(|b| b.log).unwrap_or_default()
    }
}

pub fn fits_panes(area: Rect) -> bool {
    area.width >= PANES_MIN.0 && area.height >= PANES_MIN.1
}

/// Cuts `area` in two: the size the user chose, else `default`, within the limits. An area
/// too small for the limits takes the default, and its border does not move.
fn cut(
    app: &App,
    split: Split,
    area: Rect,
    default: u16,
    min: (u16, u16),
    borders: &mut Vec<Border>,
) -> [Rect; 2] {
    let vertical = matches!(split, Split::Columns | Split::Details);
    let (start, total) = if vertical {
        (area.x, area.width)
    } else {
        (area.y, area.height)
    };
    let fits = total >= min.0 + min.1;
    let at = if fits {
        let want = app.sizes.cells(split, total).unwrap_or(default);
        want.clamp(min.0, total - min.1)
    } else {
        default.min(total)
    };
    let sides = [Constraint::Length(at), Constraint::Fill(1)];
    let [a, b] = if vertical {
        Layout::horizontal(sides).areas(area)
    } else {
        Layout::vertical(sides).areas(area)
    };
    if fits {
        let rect = match split {
            // Two framed panes: the frame of each one is the border.
            Split::Columns => Rect::new(b.x - 1, b.y, 2, b.height),
            Split::Left | Split::Right => Rect::new(b.x, b.y - 1, b.width, 2),
            Split::PruneLog => Rect { height: 1, ..b },
            Split::Details => Rect { width: 1, ..b },
        };
        borders.push(Border {
            split,
            vertical,
            rect,
            start,
            at,
            range: (min.0, total - min.1),
            total,
        });
    }
    [a, b]
}

/// The border that a drag or the resize keys move. When the chosen one is not on screen, the
/// keys take the first one.
fn active(app: &App, borders: &[Border]) -> Option<Border> {
    let find = |s: Split| borders.iter().find(|b| b.split == s).copied();
    match (&app.drag, app.resizing) {
        (Some(d), _) => find(d.split),
        (None, Some(s)) => find(s).or_else(|| borders.first().copied()),
        (None, None) => None,
    }
}

pub fn screen(app: &App, area: Rect) -> Screen {
    let mut hints = hints(app, area);
    // The resize keys take the same rows, or the panes would move when they show.
    let key_rows = flow_rows(&hints, area.width, 2);
    let [head, tabs, body, status, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(key_rows),
    ])
    .areas(area);
    let mut borders = Vec::new();
    let bs = &mut borders;
    let panes = if app.panes && fits_panes(area) {
        let half = |n: u16| n.div_ceil(2);
        let [left, right] = cut(app, Split::Columns, body, half(body.width), MIN_COLUMNS, bs);
        let [a, b] = cut(app, Split::Left, left, half(left.height), MIN_LEFT, bs);
        let most = percent(right.height, 65);
        let [c, d] = cut(app, Split::Right, right, most, MIN_RIGHT, bs);
        vec![
            pane_box(app, Pane::Worktrees, a, true, bs),
            pane_box(app, Pane::Queue, b, true, bs),
            pane_box(app, Pane::Prune, c, true, bs),
            pane_box(app, Pane::Log, d, true, bs),
        ]
    } else {
        vec![pane_box(app, app.pane, body, false, bs)]
    };
    let active = active(app, &borders);
    if let Some(b) = active.filter(|_| app.resizing.is_some()) {
        hints = resize_hints(b.split);
    }
    Screen {
        header: flow(header(app), head),
        tabs: flow(tab_chips(app, area), tabs),
        panes,
        active,
        borders,
        status,
        keys: flow(hints, keys),
        dialog: app.dialog().map(|d| dialog(app, d, area)),
    }
}

fn percent(n: u16, p: u16) -> u16 {
    n / 100 * p + (n % 100 * p + 50) / 100
}

fn pane_box(
    app: &App,
    pane: Pane,
    outer: Rect,
    framed: bool,
    borders: &mut Vec<Border>,
) -> PaneBox {
    let inner = if framed {
        outer.inner(ratatui::layout::Margin::new(1, 1))
    } else {
        outer
    };
    let mut b = PaneBox {
        pane,
        outer,
        framed,
        list: inner,
        card: None,
        log_title: None,
        log: None,
    };
    match pane {
        Pane::Worktrees | Pane::Queue => {}
        Pane::Log => {
            b.list = Rect::default();
            b.log = Some(inner);
        }
        Pane::Prune => {
            let wide = inner.width >= CARD_MIN_WIDTH;
            let part = (inner.height * 2 / 5).max(1);
            let top = if wide && inner.height >= CARD_HEIGHT + 4 {
                CARD_HEIGHT.max(part)
            } else {
                part
            };
            let [list, rest] = cut(app, Split::PruneLog, inner, top, MIN_PRUNE_LOG, borders);
            let [title, log] =
                Layout::vertical([Constraint::Length(1), Constraint::Fill(1)]).areas(rest);
            b.list = list;
            if wide && list.height >= CARD_HEIGHT {
                let width = percent(list.width, 40);
                let [l, card] = cut(app, Split::Details, list, width, MIN_DETAILS, borders);
                // Without a candidate there are no details, so no line to take.
                if app.candidates.is_empty() {
                    borders.retain(|b| b.split != Split::Details);
                }
                b.list = l;
                b.card = Some(card);
            }
            b.log_title = Some(title);
            b.log = Some(log);
        }
    }
    b
}

fn timer(on: bool, next: Option<&jiff::ZonedDateTime>) -> Span<'static> {
    match (on, next) {
        (false, _) => Span::raw("○ off").dim(),
        (true, Some(n)) => Span::raw(format!("● next {}", n.strftime("%H:%M"))).green(),
        (true, None) => Span::raw("● on").green(),
    }
}

fn header(app: &App) -> Vec<Chip> {
    let mut chips = vec![Chip::text(Line::from(" wt ".bold().reversed()))];
    // What runs now comes first: the end of the line is what a narrow terminal loses.
    if app.quitting {
        chips.push(Chip::text(
            Line::from(format!("Quitting after {} · Esc stays", app.work())).yellow(),
        ));
    }
    if !app.jobs.is_empty() {
        chips.push(Chip::key(
            Line::from(format!("⟳ pruning {}", app.jobs.len())).cyan(),
            KeyCode::Char('3'),
        ));
    }
    if let Some(b) = &app.busy {
        chips.push(Chip::text(Line::from(format!("⟳ {}", clip(b, 40))).cyan()));
    }
    let waiting = app.dialogs.len();
    if app.filtering && waiting > 0 {
        chips.push(Chip::text(
            Line::from(format!("{waiting} question(s) wait")).yellow(),
        ));
    }
    let queue = if app.todoist {
        timer(app.dispatch_on, app.next_poll.as_ref())
    } else {
        Span::raw("not configured").dim()
    };
    chips.push(Chip::key(
        Line::from(vec![Span::raw("queue "), queue]),
        KeyCode::Char('t'),
    ));
    chips.push(Chip::key(
        Line::from(vec![
            Span::raw("prune "),
            timer(app.prune_on, app.next_prune.as_ref()),
        ]),
        KeyCode::Char('T'),
    ));
    if app.is_loading() {
        chips.push(Chip::text(Line::from("⟳ loading").dim()));
    }
    if app.prune_in_flight || app.poll_in_flight {
        chips.push(Chip::text(Line::from("⟳ checking").dim()));
    }
    if let Some(u) = &app.usage {
        chips.push(Chip::text(format!(
            "usage {:.0}% wk / {:.0}% 5h",
            u.weekly_percent, u.session_percent
        )));
    }
    if let Some(n) = &app.update_notice {
        chips.push(Chip::text(Line::from(n.clone()).magenta()));
    }
    chips
}

/// `Worktrees (3)`, `(2/9)` while a filter hides some.
pub fn title(app: &App, p: Pane) -> String {
    let n = app.rows(p);
    let all = match p {
        Pane::Worktrees => app.unfiltered_count(),
        _ => n,
    };
    match (p, n) {
        (Pane::Log, _) => p.title().into(),
        _ if n != all => format!("{} ({n}/{all})", p.title()),
        (_, 0) => p.title().into(),
        _ => format!("{} ({n})", p.title()),
    }
}

fn tab_chips(app: &App, area: Rect) -> Vec<Chip> {
    let mut chips: Vec<Chip> = PANES
        .iter()
        .zip('1'..)
        .map(|(p, n)| {
            let style = if *p == app.pane {
                Style::new().bold().reversed()
            } else {
                Style::new()
            };
            Chip::key(
                Line::styled(format!(" {n} {} ", title(app, *p)), style),
                KeyCode::Char(n),
            )
        })
        .collect();
    if app.panes && !fits_panes(area) {
        let (w, h) = PANES_MIN;
        chips.push(Chip::text(
            Line::from(format!("panes need {w}x{h}")).yellow(),
        ));
    }
    chips
}

fn resize_hints(split: Split) -> Vec<Chip> {
    use KeyCode::{Char, Down, Enter, Left, Right, Tab, Up};
    let (what, less, more) = match split {
        Split::Columns => ("left | right", ("←", Left), ("→", Right)),
        Split::Left => ("Worktrees | Queue", ("↑", Up), ("↓", Down)),
        Split::Right => ("Prune | Log", ("↑", Up), ("↓", Down)),
        Split::PruneLog => ("prune list | prune log", ("↑", Up), ("↓", Down)),
        Split::Details => ("prune list | details", ("←", Left), ("→", Right)),
    };
    vec![
        Chip::text(Line::from(format!("Resize {what}")).yellow()),
        Chip::hint(less.0, "move", less.1),
        Chip::hint(more.0, "move", more.1),
        Chip::hint("Tab", "next border", Tab),
        Chip::hint("=", "default sizes", Char('=')),
        Chip::hint("Enter", "done", Enter),
    ]
}

fn hints(app: &App, area: Rect) -> Vec<Chip> {
    use KeyCode::{Char, Enter, Esc};
    if app.filtering {
        return vec![
            Chip::text(Line::from(format!("/{}█", app.filter)).yellow()),
            Chip::hint("Enter", "keep", Enter),
            Chip::hint("Esc", "clear", Esc),
        ];
    }
    let mut c = Vec::new();
    if !app.filter.is_empty() {
        c.push(Chip::key(
            Line::from(format!("/{} (Esc clears)", app.filter)).yellow(),
            Esc,
        ));
    }
    c.push(Chip::hint("?", "help", Char('?')));
    c.push(Chip::hint("q", "quit", Char('q')));
    match app.pane {
        Pane::Worktrees => c.extend([
            Chip::hint("Enter", "open", Enter),
            Chip::hint("d", "delete", Char('d')),
            Chip::hint("c", "create", Char('c')),
            Chip::hint("a", "agent", Char('a')),
            Chip::hint("/", "filter", Char('/')),
            Chip::hint(
                "h",
                if app.hide_default {
                    "show default"
                } else {
                    "hide default"
                },
                Char('h'),
            ),
        ]),
        Pane::Queue => c.extend([
            Chip::hint("s", "start selected", Char('s')),
            Chip::hint("S", "start next", Char('S')),
            Chip::hint("c", "chain", Char('c')),
        ]),
        Pane::Prune => c.extend([
            Chip::hint("p", "prune", Char('p')),
            Chip::hint("P", "prune all", Char('P')),
            Chip::hint("x", "dismiss", Char('x')),
            Chip::hint("b", "prune a branch", Char('b')),
            Chip::hint("K", "log up", Char('K')),
            Chip::hint("J", "log down", Char('J')),
        ]),
        Pane::Log => c.extend([
            Chip::hint("k", "up", Char('k')),
            Chip::hint("j", "down", Char('j')),
            Chip::hint("G", "follow", Char('G')),
        ]),
    }
    if app.pane != Pane::Log {
        c.push(Chip::hint("r", "refresh", Char('r')));
    }
    c.push(Chip::hint(
        "v",
        if app.panes { "tabs" } else { "panes" },
        Char('v'),
    ));
    if (app.panes && fits_panes(area)) || app.pane == Pane::Prune {
        c.push(Chip::hint("w", "resize", Char('w')));
    }
    c.push(Chip::hint("t", "queue timer", Char('t')));
    c.push(Chip::hint("T", "prune timer", Char('T')));
    c
}

fn button(key: &str, what: &str, code: KeyCode, focused: bool) -> Chip {
    let line = if focused {
        Line::from(format!("▶ {key} {what} ◀")).bold().reversed()
    } else {
        Line::from(format!("  {key} {what}  "))
    };
    Chip::key(line, code)
}

/// The choices of a dialog, in Tab order.
fn buttons(app: &App, d: &Dialog) -> Vec<Chip> {
    match d {
        Dialog::Help { .. } => vec![button("Esc", "close", KeyCode::Esc, true)],
        Dialog::Confirm { focus, batch, .. } => {
            let rest =
                batch.is_some_and(|b| app.jobs.iter().filter(|j| j.job.batch == b).count() > 1);
            let cancel = if rest { "cancel the rest" } else { "cancel" };
            vec![
                button("y", "yes", KeyCode::Char('y'), *focus == 0),
                button("n", "no", KeyCode::Char('n'), *focus == 1),
                button("Esc", cancel, KeyCode::Esc, *focus == 2),
            ]
        }
        Dialog::Select { .. } => vec![
            button("Enter", "choose", KeyCode::Enter, false),
            button("Esc", "cancel", KeyCode::Esc, false),
        ],
        Dialog::Input { focus, .. } => vec![
            button("Enter", "ok", KeyCode::Enter, *focus == 0),
            button("Esc", "cancel", KeyCode::Esc, *focus == 1),
        ],
    }
}

/// The question and the buttons are pinned to the bottom. The details get what is left,
/// and scroll.
fn dialog(app: &App, d: &Dialog, area: Rect) -> DialogBox {
    let width = 80.min(area.width);
    let inner_w = usize::from(width.saturating_sub(2)).max(1);
    let rows_of = |s: &str| -> Vec<String> { s.lines().flat_map(|l| wrap(l, inner_w)).collect() };
    let (title, details, mut question, scroll) = match d {
        Dialog::Help { scroll } => (
            "Help".into(),
            rows_of(super::view::HELP),
            Vec::new(),
            *scroll,
        ),
        Dialog::Confirm {
            question,
            note,
            scroll,
            ..
        } => (
            note.as_ref().map_or("Confirm".into(), |n| n.0.clone()),
            note.as_ref().map(|n| rows_of(&n.1)).unwrap_or_default(),
            rows_of(question),
            *scroll,
        ),
        Dialog::Select { title, .. } => (title.clone(), Vec::new(), Vec::new(), 0),
        Dialog::Input { title, value, .. } => {
            // The end of a long value is where the user types.
            let mut tail = value.clone();
            while tail.width() + 1 > inner_w && !tail.is_empty() {
                tail.remove(0);
            }
            (title.clone(), Vec::new(), vec![format!("{tail}█")], 0)
        }
    };
    let n_options = match d {
        Dialog::Select { options, .. } => options.len(),
        _ => 0,
    };
    let chips = buttons(app, d);
    let len = |n: usize| u16::try_from(n).unwrap_or(u16::MAX);
    let room = area.height.saturating_sub(2);
    let button_rows = flow_rows(&chips, len(inner_w), 3).min(room);
    let mut room = room - button_rows;
    let keep = u16::from(!details.is_empty());
    let q_rows = len(question.len()).min(room.saturating_sub(keep));
    if usize::from(q_rows) < question.len() {
        question.truncate(usize::from(q_rows));
        if let Some(l) = question.last_mut() {
            *l = clip(&format!("{l} …"), inner_w);
        }
    }
    room -= q_rows;
    let list_rows = len(n_options).min(room);
    room -= list_rows;
    // One row between the details and the question: blank, or the scroll position.
    let all = len(details.len());
    let gap = u16::from(all > 0 && room > 1);
    let shown = all.min(room.saturating_sub(gap));
    let h = 2 + shown + gap + q_rows + list_rows + button_rows;
    let outer = Rect::new(
        area.x + (area.width - width) / 2,
        area.y + area.height.saturating_sub(h) / 2,
        width,
        h.min(area.height),
    );
    let inner = outer.inner(ratatui::layout::Margin::new(1, 1));
    let [details_at, note_at, question_at, options_at, buttons_at] = Layout::vertical([
        Constraint::Length(shown),
        Constraint::Length(gap),
        Constraint::Length(q_rows),
        Constraint::Length(list_rows),
        Constraint::Length(button_rows),
    ])
    .areas(inner);
    let page = usize::from(shown);
    let max_scroll = details.len() - page;
    let scroll = scroll.min(max_scroll);
    let options = match d {
        Dialog::Select { selected, .. } => {
            let first = (selected + 1).saturating_sub(usize::from(list_rows));
            Some((options_at, first))
        }
        _ => None,
    };
    DialogBox {
        outer,
        title,
        details: details.into_iter().skip(scroll).take(page).collect(),
        details_at,
        scroll,
        max_scroll,
        page,
        scroll_note: (gap == 1 && max_scroll > 0).then_some(note_at),
        question,
        question_at,
        options,
        buttons: flow(chips, buttons_at),
    }
}

/// The rows a log line takes: its time, then its tag and text, wrapped under each other.
pub fn log_rows(log: &Log, i: usize, width: u16) -> Vec<String> {
    log.lines.get(i).map_or_else(Vec::new, |l| {
        let tag = l.tag.as_ref().map(|t| format!("{} ", t.label()));
        wrap(
            &format!("{}{}", tag.unwrap_or_default(), l.text),
            usize::from(width).saturating_sub(super::log::TIME_WIDTH),
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cut_text_always_carries_a_sign() {
        assert_eq!(clip("abcdef", 6), "abcdef");
        assert_eq!(clip("abcdef", 4), "abc…");
        assert_eq!(clip("日本語", 4), "日…");
        assert_eq!(cell("ab", 4), "ab  ");
        let line = Line::from(vec![Span::raw("abc"), Span::raw("def")]);
        assert_eq!(clip_line(line.clone(), 3).to_string(), "ab…");
        assert_eq!(clip_line(line, 5).to_string(), "abcd…");
    }

    #[test]
    fn wrap_breaks_at_spaces_and_inside_long_words() {
        assert_eq!(wrap("one two three", 7), vec!["one two", "three"]);
        assert_eq!(wrap("abcdefgh", 3), vec!["abc", "def", "gh"]);
        assert_eq!(wrap("", 5), vec![""]);
        for w in 1..20 {
            assert!(
                wrap("a bb ccc dddd eeeee 日本", w.max(2))
                    .iter()
                    .all(|r| r.width() <= w.max(2))
            );
        }
    }

    #[test]
    fn chips_wrap_and_the_missing_ones_leave_an_ellipsis() {
        let chips = || ["aaaa", "bbbb", "cccc"].map(Chip::text).to_vec();
        let text = |w, h| -> Vec<(u16, u16, String)> {
            flow(chips(), Rect::new(0, 0, w, h))
                .into_iter()
                .map(|p| (p.rect.x, p.rect.y, p.chip.line.to_string()))
                .collect()
        };
        assert_eq!(text(16, 1).len(), 3);
        assert_eq!(
            text(13, 1),
            vec![
                (0, 0, "aaaa".into()),
                (6, 0, "bbbb".into()),
                (12, 0, "…".into())
            ]
        );
        assert_eq!(text(10, 2)[2], (0, 1, "cccc".into()));
        assert_eq!(text(3, 1)[0].2, "aa…");
    }
}
