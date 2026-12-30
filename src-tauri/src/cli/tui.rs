//! tl tui —— 终端交互界面。
//!
//! 单屏布局：顶部搜索框 + 结果列表 + 底部按键提示。直接复用与 GUI/快速窗同源的
//! `SearchIndex`（`ArenaAccel` 内存加速索引：支持子串、拼音全拼/首字母、缩写与同义词，50,000 对象按键亚毫秒响应），
//! ↑/↓ 选择，Enter 启动，Ctrl+D 收藏切换，Esc/Ctrl+C 退出。

use crate::db::Database;
use crate::models::ItemWithTags;
use crate::services::search_index::{SearchIndex, SearchParams};
use crate::services::{launch_service, synonym_service};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use crossterm::execute;
use crossterm::terminal::{
    disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen,
};
use ratatui::backend::CrosstermBackend;
use ratatui::layout::{Constraint, Direction, Layout};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, List, ListItem, ListState, Paragraph};
use ratatui::Terminal;
use std::io::Stdout;
use std::time::Duration;

const TUI_LIMIT: usize = 200;

struct TuiApp {
    db: Database,
    index: SearchIndex,
    query: String,
    items: Vec<ItemWithTags>,
    total: usize,
    selected: usize,
    /// 底部状态行消息（启动结果 / 错误）
    status: String,
}

impl TuiApp {
    fn new(db: Database) -> Self {
        let mut app = Self {
            db,
            index: SearchIndex::default(),
            query: String::new(),
            items: Vec::new(),
            total: 0,
            selected: 0,
            status: String::new(),
        };
        app.refresh();
        if app.status.is_empty() {
            app.status = "输入以搜索（支持拼音/首字母/同义词）；Enter 启动，Ctrl+D 收藏，Esc 退出".to_string();
        }
        app
    }

    fn refresh(&mut self) {
        let ro = match self.db.read_conn() {
            Ok(ro) => ro,
            Err(e) => {
                self.total = 0;
                self.items.clear();
                self.status = format!("读取数据库失败: {e}");
                return;
            }
        };
        let params = SearchParams {
            query: self.query.clone(),
            mode: "all".to_string(),
            scope: None,
            type_filter: String::new(),
            hide_missing: false,
        };
        match self.index.search_page(
            ro.conn(),
            &params,
            TUI_LIMIT,
            &synonym_service::read_synonyms_standalone,
        ) {
            Ok(page) => {
                self.total = page.total;
                self.items = page.items;
                self.status.clear();
            }
            Err(e) => {
                self.total = 0;
                self.items.clear();
                self.status = format!("搜索失败: {e}");
            }
        }
        if self.selected >= self.items.len() {
            self.selected = self.items.len().saturating_sub(1);
        }
    }

    fn launch_selected(&mut self) {
        let Some(item) = self.items.get(self.selected) else { return };
        let id = item.item.id;
        let fallback_name = item
            .item
            .alias
            .as_deref()
            .filter(|a| !a.trim().is_empty())
            .unwrap_or(&item.item.name)
            .to_string();
        let res = {
            let conn = self.db.get_conn();
            launch_service::launch_item(&conn, id)
        };
        // 启动可能触发重定位改名、更新 last_used_at 或标 is_missing=1：无论成败都刷新列表
        self.refresh();
        let display_name = self
            .items
            .iter()
            .find(|it| it.item.id == id)
            .map(|it| {
                it.item
                    .alias
                    .as_deref()
                    .filter(|a| !a.trim().is_empty())
                    .unwrap_or(&it.item.name)
                    .to_string()
            })
            .unwrap_or(fallback_name);
        self.status = match res {
            Ok(()) => format!("已启动 #{id} {display_name}"),
            Err(e) => format!("启动失败: {e}"),
        };
    }

    fn toggle_favorite(&mut self) {
        let Some(item) = self.items.get(self.selected) else { return };
        let id = item.item.id;
        let display_name = item
            .item
            .alias
            .as_deref()
            .filter(|a| !a.trim().is_empty())
            .unwrap_or(&item.item.name)
            .to_string();
        let res = {
            let conn = self.db.get_conn();
            crate::services::item_service::toggle_favorite(&conn, id)
        };
        match res {
            Ok(fav) => {
                self.refresh();
                self.status = format!(
                    "#{} {} {}",
                    id,
                    display_name,
                    if fav { "已收藏" } else { "已取消收藏" }
                );
            }
            Err(e) => self.status = format!("收藏操作失败: {e}"),
        }
    }
}

struct TerminalRestoreGuard {
    entered_alt_screen: bool,
}

impl Drop for TerminalRestoreGuard {
    fn drop(&mut self) {
        let _ = disable_raw_mode();
        if self.entered_alt_screen {
            let _ = execute!(std::io::stdout(), LeaveAlternateScreen);
        }
    }
}

pub fn run() -> Result<(), String> {
    let db = super::open_db()?;

    enable_raw_mode().map_err(|e| format!("进入 raw mode 失败: {e}"))?;
    let mut guard = TerminalRestoreGuard {
        entered_alt_screen: false,
    };
    let mut stdout = std::io::stdout();
    execute!(stdout, EnterAlternateScreen).map_err(|e| format!("切换备用屏幕失败: {e}"))?;
    guard.entered_alt_screen = true;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend).map_err(|e| format!("初始化终端失败: {e}"))?;

    let result = event_loop(&mut terminal, TuiApp::new(db));
    drop(terminal);
    drop(guard);
    result
}

enum KeyAction {
    Exit,
    Continue { changed: bool, query_dirty: bool },
}

fn handle_key(app: &mut TuiApp, key: KeyEvent) -> KeyAction {
    match key.code {
        KeyCode::Esc => KeyAction::Exit,
        KeyCode::Char('c') if key.modifiers.contains(KeyModifiers::CONTROL) => KeyAction::Exit,
        KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
            app.toggle_favorite();
            KeyAction::Continue { changed: true, query_dirty: false }
        }
        KeyCode::Enter => {
            app.launch_selected();
            KeyAction::Continue { changed: true, query_dirty: false }
        }
        KeyCode::Up => {
            let prev = app.selected;
            app.selected = app.selected.saturating_sub(1);
            KeyAction::Continue { changed: app.selected != prev, query_dirty: false }
        }
        KeyCode::Down => {
            let prev = app.selected;
            if app.selected + 1 < app.items.len() {
                app.selected += 1;
            }
            KeyAction::Continue { changed: app.selected != prev, query_dirty: false }
        }
        KeyCode::PageUp => {
            let prev = app.selected;
            app.selected = app.selected.saturating_sub(10);
            KeyAction::Continue { changed: app.selected != prev, query_dirty: false }
        }
        KeyCode::PageDown => {
            let prev = app.selected;
            app.selected = (app.selected + 10).min(app.items.len().saturating_sub(1));
            KeyAction::Continue { changed: app.selected != prev, query_dirty: false }
        }
        KeyCode::Backspace => {
            if app.query.pop().is_some() {
                app.selected = 0;
                KeyAction::Continue { changed: true, query_dirty: true }
            } else {
                KeyAction::Continue { changed: false, query_dirty: false }
            }
        }
        KeyCode::Char(c) if key.modifiers.is_empty() || key.modifiers == KeyModifiers::SHIFT => {
            app.query.push(c);
            app.selected = 0;
            KeyAction::Continue { changed: true, query_dirty: true }
        }
        _ => KeyAction::Continue { changed: false, query_dirty: false },
    }
}

fn event_loop(terminal: &mut Terminal<CrosstermBackend<Stdout>>, mut app: TuiApp) -> Result<(), String> {
    let mut dirty = true;
    loop {
        if dirty {
            terminal.draw(|frame| draw(frame, &app)).map_err(|e| format!("绘制失败: {e}"))?;
            dirty = false;
        }

        if !event::poll(Duration::from_millis(250)).map_err(|e| e.to_string())? {
            continue;
        }

        let mut query_dirty = false;
        loop {
            match event::read().map_err(|e| e.to_string())? {
                Event::Resize(_, _) => {
                    dirty = true;
                }
                Event::Key(key) if key.kind == KeyEventKind::Press => {
                    match handle_key(&mut app, key) {
                        KeyAction::Exit => return Ok(()),
                        KeyAction::Continue { changed, query_dirty: qd } => {
                            dirty |= changed;
                            query_dirty |= qd;
                        }
                    }
                }
                _ => {}
            }
            if !event::poll(Duration::ZERO).map_err(|e| e.to_string())? {
                break;
            }
        }

        if query_dirty {
            app.refresh();
            dirty = true;
        }
    }
}

fn draw(frame: &mut ratatui::Frame, app: &TuiApp) {
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Min(3),
            Constraint::Length(1),
        ])
        .split(frame.area());

    let input = Paragraph::new(app.query.as_str())
        .block(Block::default().title("搜索（输入即过滤）").borders(Borders::ALL));
    frame.render_widget(input, chunks[0]);
    let cursor_x = chunks[0].x.saturating_add(display_cols(&app.query)).saturating_add(1);
    frame.set_cursor_position((cursor_x.min(chunks[0].right().saturating_sub(1)), chunks[0].y + 1));

    let items: Vec<ListItem> = app
        .items
        .iter()
        .map(|it| {
            let fav = if it.item.is_favorite { "★" } else { " " };
            let mut tags = String::new();
            for (i, t) in it.tags.iter().enumerate() {
                if i > 0 {
                    tags.push(',');
                }
                tags.push_str(&t.name);
            }
            let display = it
                .item
                .alias
                .as_deref()
                .filter(|a| !a.trim().is_empty())
                .unwrap_or(&it.item.name);
            let mut spans = vec![
                Span::raw(format!("{} #{:<5} {:<7} ", fav, it.item.id, it.item.item_type)),
                Span::styled(
                    display,
                    if it.item.is_missing {
                        Style::default().fg(Color::Yellow)
                    } else {
                        Style::default().add_modifier(Modifier::BOLD)
                    },
                ),
            ];
            if it.item.is_missing {
                spans.push(Span::styled(" [失效]", Style::default().fg(Color::Yellow)));
            }
            if !tags.is_empty() {
                spans.push(Span::styled(format!("  {tags}"), Style::default().fg(Color::DarkGray)));
            }
            ListItem::new(Line::from(spans))
        })
        .collect();
    let title = if app.total > app.items.len() {
        format!("结果（{} / {}）", app.items.len(), app.total)
    } else {
        format!("结果（{}）", app.items.len())
    };
    let list = List::new(items)
        .block(Block::default().title(title).borders(Borders::ALL))
        .highlight_style(Style::default().fg(Color::Cyan).add_modifier(Modifier::REVERSED));
    let mut state = ListState::default();
    if !app.items.is_empty() {
        state.select(Some(app.selected));
    }
    frame.render_stateful_widget(list, chunks[1], &mut state);

    let footer = if app.status.is_empty() {
        "Enter 启动 · Ctrl+D 收藏/取消 · ↑↓ PgUp PgDn 选择 · Esc 退出"
    } else {
        app.status.as_str()
    };
    frame.render_widget(Paragraph::new(footer), chunks[2]);
}

/// 终端显示列宽：ASCII 1 列，宽字符（CJK 等）2 列。
fn display_cols(s: &str) -> u16 {
    s.chars()
        .map(|c| if is_wide(c) { 2u16 } else { 1 })
        .fold(0u16, |acc, w| acc.saturating_add(w))
}

fn is_wide(c: char) -> bool {
    matches!(
        c as u32,
        0x1100..=0x115F
            | 0x2329..=0x232A
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE10..=0xFE19
            | 0xFE30..=0xFE6F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6
            | 0x1F300..=0x1F64F
            | 0x1F900..=0x1F9FF
            | 0x20000..=0x3FFFD
    )
}

#[cfg(test)]
mod tests {
    use super::display_cols;

    #[test]
    fn display_cols_ascii_and_cjk() {
        assert_eq!(display_cols("ab"), 2);
        assert_eq!(display_cols("中"), 2);
        assert_eq!(display_cols("a中b"), 4);
        assert_eq!(display_cols(""), 0);
    }
}
