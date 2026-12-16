//! `wt config`: a form over every scalar and list key. Each edit is validated and
//! saved at once, comments kept. Tables of tables (per-repo overrides, routing rules,
//! per-repo caps) stay in `$EDITOR`.

use std::path::Path;

use anyhow::Result;
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout};
use ratatui::style::Style;
use ratatui::text::{Line, Span};
use ratatui::widgets::{List, ListItem, ListState, Paragraph};
use toml_edit::{DocumentMut, Item, Value};

use crate::config::{Config, ConfigDoc, TodoistConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Field {
    pub path: Vec<String>,
    /// The default as a TOML literal.
    pub default: String,
    pub is_str: bool,
}

impl Field {
    pub fn key(&self) -> String {
        self.path.join(".")
    }
}

/// Every leaf key of the defaults, in file order, with the optional tables filled in.
pub fn fields() -> Vec<Field> {
    let defaults = Config {
        todoist: Some(TodoistConfig::default()),
        ..Config::default()
    };
    let doc: DocumentMut = toml::to_string(&defaults)
        .unwrap_or_default()
        .parse()
        .unwrap_or_default();
    let mut out = Vec::new();
    walk(doc.as_table(), &mut Vec::new(), &mut out);
    out
}

fn walk(table: &toml_edit::Table, prefix: &mut Vec<String>, out: &mut Vec<Field>) {
    for (k, item) in table {
        prefix.push(k.to_string());
        match item {
            Item::Table(t) if !matches!(k, "repo" | "max_worktrees_per_repo") => {
                walk(t, prefix, out);
            }
            Item::Value(v) if !matches!(k, "rules") => out.push(Field {
                path: prefix.clone(),
                default: v.to_string().trim().to_string(),
                is_str: v.is_str(),
            }),
            _ => {}
        }
        prefix.pop();
    }
}

fn lookup<'a>(doc: &'a DocumentMut, path: &[String]) -> Option<&'a Item> {
    let mut item = doc.as_item();
    for k in path {
        item = item.get(k)?;
    }
    (!item.is_none()).then_some(item)
}

/// The value set in the file as a TOML literal, or `None` when the default applies.
pub fn current(doc: &DocumentMut, f: &Field) -> Option<String> {
    lookup(doc, &f.path)
        .and_then(Item::as_value)
        .map(|v| v.to_string().trim().to_string())
}

/// What the input box starts with: a bare string for a text key, else the literal.
pub fn edit_text(doc: &DocumentMut, f: &Field) -> String {
    let lit = current(doc, f).unwrap_or_else(|| f.default.clone());
    if f.is_str {
        lit.parse::<Value>()
            .ok()
            .and_then(|v| v.as_str().map(String::from))
            .unwrap_or(lit)
    } else {
        lit
    }
}

/// A text key takes the input as is. Any other key takes a TOML literal.
pub fn set(doc: &mut DocumentMut, f: &Field, input: &str) -> Result<()> {
    let value: Value = if f.is_str {
        input.into()
    } else {
        input
            .trim()
            .parse()
            .map_err(|e| anyhow::anyhow!("not a TOML value: {e}"))?
    };
    let (last, parents) = f
        .path
        .split_last()
        .ok_or_else(|| anyhow::anyhow!("empty key"))?;
    let mut item = doc.as_item_mut();
    for k in parents {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        item = item
            .as_table_like_mut()
            .ok_or_else(|| anyhow::anyhow!("{k} is not a table"))?
            .entry(k)
            .or_insert(Item::Table(table));
    }
    let slot = &mut item[last.as_str()];
    // Keeps the spacing and a trailing comment of the value it replaces.
    let decor = slot.as_value().map(|v| v.decor().clone());
    let mut value = value;
    match decor {
        Some(d) => *value.decor_mut() = d,
        None => value = value.decorated(" ", ""),
    }
    *slot = Item::Value(value);
    Ok(())
}

pub fn unset(doc: &mut DocumentMut, f: &Field) {
    let Some((last, parents)) = f.path.split_last() else {
        return;
    };
    let mut item = doc.as_item_mut();
    for k in parents {
        match item.get_mut(k) {
            Some(i) => item = i,
            None => return,
        }
    }
    if let Some(t) = item.as_table_like_mut() {
        t.remove(last);
    }
}

struct Form {
    doc: ConfigDoc,
    fields: Vec<Field>,
    selected: usize,
    editing: Option<String>,
    message: Option<(bool, String)>,
}

impl Form {
    fn apply(&mut self, change: impl FnOnce(&mut DocumentMut, &Field) -> Result<()>) {
        let before = self.doc.text();
        let f = self.fields[self.selected].clone();
        let result = change(self.doc.doc_mut(), &f).and_then(|()| self.doc.save());
        self.message = Some(match result {
            Ok(()) => (true, format!("✓ Saved {}", f.key())),
            Err(e) => {
                if let Ok(d) = before.parse() {
                    *self.doc.doc_mut() = d;
                }
                (false, format!("✗ {e:#}"))
            }
        });
    }
}

/// Returns true when the user asked for `$EDITOR`.
pub fn run(path: &Path) -> Result<bool> {
    let mut form = Form {
        doc: ConfigDoc::open(path)?,
        fields: fields(),
        selected: 0,
        editing: None,
        message: None,
    };
    let mut terminal = ratatui::init();
    let result = loop {
        if let Err(e) = terminal.draw(|f| view(&form, f, path)) {
            break Err(e.into());
        }
        let k = match event::read() {
            Ok(Event::Key(k)) if k.kind == KeyEventKind::Press => k,
            Ok(_) => continue,
            Err(e) => break Err(e.into()),
        };
        if let Some(done) = on_key(&mut form, k) {
            break Ok(done);
        }
    };
    ratatui::restore();
    result
}

/// `Some(open_editor)` ends the form.
fn on_key(form: &mut Form, k: KeyEvent) -> Option<bool> {
    if let Some(text) = form.editing.as_mut() {
        match k.code {
            KeyCode::Enter => {
                let input = std::mem::take(text);
                form.editing = None;
                form.apply(|d, f| set(d, f, &input));
            }
            KeyCode::Esc => form.editing = None,
            KeyCode::Char('u')
                if k.modifiers
                    .contains(crossterm::event::KeyModifiers::CONTROL) =>
            {
                text.clear();
            }
            KeyCode::Backspace => {
                text.pop();
            }
            KeyCode::Char(c) => text.push(c),
            _ => {}
        }
        return None;
    }
    let last = form.fields.len().saturating_sub(1);
    match k.code {
        KeyCode::Char('q') | KeyCode::Esc => return Some(false),
        KeyCode::Char('e') => return Some(true),
        KeyCode::Down | KeyCode::Char('j') => form.selected = (form.selected + 1).min(last),
        KeyCode::Up | KeyCode::Char('k') => form.selected = form.selected.saturating_sub(1),
        KeyCode::Enter => {
            let f = &form.fields[form.selected];
            if f.default == "true" || f.default == "false" {
                let on = edit_text(form.doc.doc(), f) == "true";
                form.apply(|d, f| set(d, f, if on { "false" } else { "true" }));
            } else {
                form.editing = Some(edit_text(form.doc.doc(), f));
            }
        }
        KeyCode::Char('x') | KeyCode::Delete => form.apply(|d, f| {
            unset(d, f);
            Ok(())
        }),
        _ => {}
    }
    None
}

fn view(form: &Form, f: &mut Frame, path: &Path) {
    let [head, body, edit, msg, keys] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(3),
        Constraint::Length(1),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(f.area());
    f.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled(" wt config ", Style::new().bold().reversed()),
            Span::styled(
                format!("  {}", crate::config::tildify(path)),
                Style::new().dim(),
            ),
        ])),
        head,
    );
    let width = form.fields.iter().map(|x| x.key().len()).max().unwrap_or(0);
    let items: Vec<ListItem> = form
        .fields
        .iter()
        .map(|x| {
            let value = match current(form.doc.doc(), x) {
                Some(v) => Span::raw(v),
                None => Span::styled(format!("{}  (default)", x.default), Style::new().dim()),
            };
            ListItem::new(Line::from(vec![
                Span::raw(format!("{:<width$}  ", x.key())),
                value,
            ]))
        })
        .collect();
    let mut state = ListState::default().with_selected(Some(form.selected));
    f.render_stateful_widget(
        List::new(items)
            .highlight_style(Style::new().reversed())
            .highlight_symbol("▶ "),
        body,
        &mut state,
    );
    if let Some(text) = &form.editing {
        let key = form.fields[form.selected].key();
        f.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(format!("{key} = "), Style::new().cyan()),
                Span::raw(text.clone()),
                Span::styled("█", Style::new().cyan()),
            ])),
            edit,
        );
    }
    if let Some((ok, m)) = &form.message {
        let style = if *ok {
            Style::new().green()
        } else {
            Style::new().red()
        };
        f.render_widget(Paragraph::new(Line::styled(m.clone(), style)), msg);
    }
    let hint = if form.editing.is_some() {
        "Enter save · Esc cancel · lists and numbers are TOML, like [\"a\", \"b\"] or 5"
    } else {
        "Enter edit (toggles a bool) · x reset to default · e open in $EDITOR (repo overrides, rules, caps) · q quit"
    };
    f.render_widget(Paragraph::new(Line::styled(hint, Style::new().dim())), keys);
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;

    fn field(key: &str) -> Field {
        fields().into_iter().find(|f| f.key() == key).unwrap()
    }

    #[test]
    fn fields_cover_the_scalars_and_skip_tables_of_tables() {
        let keys: Vec<String> = fields().iter().map(Field::key).collect();
        for k in [
            "repos",
            "defaults.ide",
            "watch.prune_every",
            "todoist.labels.ready",
            "usage.night.hours",
        ] {
            assert!(keys.contains(&k.to_string()), "{k} missing");
        }
        assert!(!keys.iter().any(|k| k.starts_with("repo.")
            || k.contains("rules")
            || k.contains("max_worktrees_per_repo")));
        assert_eq!(field("watch.prune_every").default, "\"5m\"");
    }

    #[test]
    fn set_keeps_comments_and_unset_restores_the_default() {
        let mut doc: DocumentMut = "# mine\n[defaults]\nide = \"zed\" # editor\n"
            .parse()
            .unwrap();
        set(&mut doc, &field("defaults.ide"), "orca").unwrap();
        set(&mut doc, &field("todoist.labels.ready"), "Go").unwrap();
        set(&mut doc, &field("todoist.max_worktrees"), "3").unwrap();
        assert!(set(&mut doc, &field("todoist.max_worktrees"), "three").is_err());
        let text = doc.to_string();
        assert!(text.starts_with("# mine\n"), "{text}");
        assert!(text.contains("ide = \"orca\" # editor"));
        let c = Config::parse(&text).unwrap();
        assert_eq!(c.todoist.as_ref().unwrap().labels.ready, "Go");
        assert_eq!(c.todoist.unwrap().max_worktrees, 3);
        unset(&mut doc, &field("defaults.ide"));
        assert_eq!(current(&doc, &field("defaults.ide")), None);
        assert_eq!(edit_text(&doc, &field("defaults.ide")), "zed");
    }

    #[test]
    fn an_invalid_value_is_not_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "[usage]\nsession_max_percent = 50.0\n").unwrap();
        let mut form = Form {
            doc: ConfigDoc::open(&path).unwrap(),
            fields: fields(),
            selected: fields()
                .iter()
                .position(|f| f.key() == "usage.session_max_percent")
                .unwrap(),
            editing: None,
            message: None,
        };
        form.apply(|d, f| set(d, f, "500.0"));
        assert!(!form.message.as_ref().unwrap().0);
        assert!(std::fs::read_to_string(&path).unwrap().contains("= 50.0"));
        form.apply(|d, f| set(d, f, "60.0"));
        assert!(std::fs::read_to_string(&path).unwrap().contains("= 60.0"));
        let mut t = Terminal::new(TestBackend::new(100, 12)).unwrap();
        t.draw(|f| view(&form, f, Path::new("/c/wt/config.toml")))
            .unwrap();
        insta::assert_snapshot!(format!("{}", t.backend()));
    }
}
