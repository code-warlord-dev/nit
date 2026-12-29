//! Терминальный интерфейс «Нити»: нити, заметки, предпросмотр, захват, поиск, чтение.

use crate::editor::{self, EditOutcome};
use crate::error::Result;
use crate::format::{collapse_ws, fit_left, format_full, format_short, truncate_chars};
use crate::model::{Confidence, Kind, NewNote, Note, NoteFilter, Scope, query_tokens};
use crate::store::Store;
use chrono::Utc;
use ratatui::crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::layout::{Alignment, Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Clear, Paragraph, Wrap};
use ratatui::{DefaultTerminal, Frame};

/// Запустить TUI. Возвращает управление после выхода (`q` / Ctrl+C).
pub fn run(store: Store) -> Result<()> {
    let mut app = App::new(store);
    let mut terminal = ratatui::init();
    let result = event_loop(&mut terminal, &mut app);
    ratatui::restore();
    result
}

fn event_loop(terminal: &mut DefaultTerminal, app: &mut App) -> Result<()> {
    while !app.should_quit {
        terminal.draw(|frame| render(frame, app))?;
        let event = event::read()?;
        if let Event::Key(key) = event {
            app.handle_key(key);
            if let Some(id) = app.pending_edit.take() {
                edit_note_external(terminal, app, id);
            }
        }
    }
    Ok(())
}

fn edit_note_external(terminal: &mut DefaultTerminal, app: &mut App, id: i64) {
    let note = match app.store.get_note(id) {
        Ok(note) => note,
        Err(err) => {
            app.status = Some(format!("Ошибка: {err}"));
            return;
        }
    };
    ratatui::restore();
    let outcome = editor::edit_text(&note.body);
    *terminal = ratatui::init();
    match outcome {
        Ok(EditOutcome::Changed(text)) => match app.store.update_body(id, &text, Utc::now()) {
            Ok(_) => {
                app.reload_sidebar();
                app.reload_notes();
                app.status = Some(format!("✓ Заметка #{id} обновлена."));
            }
            Err(err) => {
                app.status = Some(match editor::preserve_draft(&text) {
                    Ok(path) => format!(
                        "Ошибка сохранения: {err}; текст сохранён в {}",
                        path.display()
                    ),
                    Err(draft_err) => {
                        format!("Ошибка сохранения: {err}; черновик не сохранился: {draft_err}")
                    }
                });
            }
        },
        Ok(EditOutcome::Unchanged) => app.status = Some("Без изменений.".into()),
        Ok(EditOutcome::Empty) => app.status = Some("Пустой текст — изменение отменено.".into()),
        Err(err) => app.status = Some(format!("Ошибка редактора: {err}")),
    }
}

// ----------------------------------------------------------------------
// Состояние
// ----------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
enum Filter {
    All,
    Inbox,
    Pinned,
    Revisit,
    Archived,
    Thread { id: i64, name: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SidebarItem {
    filter: Filter,
    label: String,
    count: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Sidebar,
    Notes,
}

#[derive(Debug, Clone)]
enum Mode {
    Normal,
    Search {
        input: String,
        previous: String,
    },
    NewNote {
        input: String,
        thread: Option<String>,
    },
    NewThread {
        input: String,
    },
    ConfirmDelete {
        id: i64,
    },
    Help,
    Reading {
        note: Box<Note>,
        scroll: u16,
    },
}

struct App {
    store: Store,
    focus: Focus,
    sidebar: Vec<SidebarItem>,
    sidebar_selected: usize,
    notes: Vec<Note>,
    note_selected: usize,
    search: String,
    preview_scroll: u16,
    mode: Mode,
    status: Option<String>,
    should_quit: bool,
    pending_edit: Option<i64>,
}

fn build_sidebar(store: &Store) -> Result<Vec<SidebarItem>> {
    let counts = store.counts()?;
    let threads = store.list_threads()?;
    let mut items = vec![
        SidebarItem {
            filter: Filter::All,
            label: "Все заметки".into(),
            count: counts.active,
        },
        SidebarItem {
            filter: Filter::Inbox,
            label: "Без нити".into(),
            count: counts.inbox,
        },
        SidebarItem {
            filter: Filter::Pinned,
            label: "Закреплённые".into(),
            count: counts.pinned,
        },
        SidebarItem {
            filter: Filter::Revisit,
            label: "Перечитать".into(),
            count: counts.active,
        },
        SidebarItem {
            filter: Filter::Archived,
            label: "Архив".into(),
            count: counts.archived,
        },
    ];
    for summary in threads {
        items.push(SidebarItem {
            filter: Filter::Thread {
                id: summary.thread.id,
                name: summary.thread.name.clone(),
            },
            label: summary.thread.name,
            count: summary.note_count,
        });
    }
    Ok(items)
}

impl App {
    fn new(store: Store) -> Self {
        let mut app = Self {
            store,
            focus: Focus::Notes,
            sidebar: Vec::new(),
            sidebar_selected: 0,
            notes: Vec::new(),
            note_selected: 0,
            search: String::new(),
            preview_scroll: 0,
            mode: Mode::Normal,
            status: None,
            should_quit: false,
            pending_edit: None,
        };
        app.reload_sidebar();
        app.reload_notes();
        app
    }

    fn reload_sidebar(&mut self) {
        let prev = self
            .sidebar
            .get(self.sidebar_selected)
            .map(|i| i.filter.clone());
        match build_sidebar(&self.store) {
            Ok(items) => {
                self.sidebar = items;
                if let Some(prev) = prev {
                    self.sidebar_selected = self
                        .sidebar
                        .iter()
                        .position(|item| item.filter == prev)
                        .unwrap_or(0);
                } else {
                    self.sidebar_selected = 0;
                }
            }
            Err(err) => self.status = Some(format!("Ошибка: {err}")),
        }
    }

    fn current_filter(&self) -> Filter {
        self.sidebar
            .get(self.sidebar_selected)
            .map(|item| item.filter.clone())
            .unwrap_or(Filter::All)
    }

    fn load_notes_for_filter(&self) -> Result<Vec<Note>> {
        match self.current_filter() {
            Filter::All => self.store.list_notes(&NoteFilter::active()),
            Filter::Inbox => {
                let mut notes = self.store.list_notes(&NoteFilter::active())?;
                notes.retain(|note| note.thread_id.is_none());
                Ok(notes)
            }
            Filter::Pinned => self.store.list_notes(&NoteFilter {
                scope: Scope::Active,
                pinned: Some(true),
                ..Default::default()
            }),
            Filter::Revisit => self.store.revisit_candidates(None),
            Filter::Archived => self.store.list_notes(&NoteFilter::archived()),
            Filter::Thread { id, .. } => self.store.list_notes(&NoteFilter {
                scope: Scope::Active,
                thread: Some(format!("#{id}")),
                ..Default::default()
            }),
        }
    }

    fn load_notes(&self) -> Result<Vec<Note>> {
        if !self.search.is_empty() {
            let hits = self
                .store
                .search(&self.search, &NoteFilter::active(), None)?;
            return Ok(hits.into_iter().map(|hit| hit.note).collect());
        }
        self.load_notes_for_filter()
    }

    /// Перечитать список заметок, по возможности сохранив выбранную заметку.
    fn reload_notes(&mut self) {
        let prev_id = self.notes.get(self.note_selected).map(|note| note.id);
        match self.load_notes() {
            Ok(notes) => {
                self.notes = notes;
                if let Some(id) = prev_id
                    && let Some(pos) = self.notes.iter().position(|note| note.id == id)
                {
                    self.note_selected = pos;
                } else if self.note_selected >= self.notes.len() {
                    self.note_selected = self.notes.len().saturating_sub(1);
                }
                self.preview_scroll = 0;
            }
            Err(err) => {
                self.notes.clear();
                self.note_selected = 0;
                self.preview_scroll = 0;
                self.status = Some(format!("Ошибка: {err}"));
            }
        }
    }

    fn select_sidebar(&mut self, index: usize) {
        if self.sidebar.is_empty() {
            return;
        }
        let index = index.min(self.sidebar.len() - 1);
        let changed = index != self.sidebar_selected || !self.search.is_empty();
        self.sidebar_selected = index;
        if changed {
            self.search.clear();
            self.note_selected = 0;
            self.preview_scroll = 0;
            self.notes.clear();
            self.reload_notes();
        }
    }

    fn move_sidebar(&mut self, delta: isize) {
        if self.sidebar.is_empty() {
            return;
        }
        let next = self.sidebar_selected as isize + delta;
        let next = next.clamp(0, self.sidebar.len() as isize - 1) as usize;
        if next != self.sidebar_selected {
            self.select_sidebar(next);
        }
    }

    fn move_note(&mut self, delta: isize) {
        if self.notes.is_empty() {
            return;
        }
        let next = (self.note_selected as isize + delta).clamp(0, self.notes.len() as isize - 1);
        let next = next as usize;
        if next != self.note_selected {
            self.note_selected = next;
            self.preview_scroll = 0;
        }
    }

    fn start_new_note(&mut self) {
        let thread = match self.current_filter() {
            Filter::Thread { name, .. } => Some(name),
            _ => None,
        };
        self.mode = Mode::NewNote {
            input: String::new(),
            thread,
        };
    }

    fn open_selected(&mut self) {
        let Some(note) = self.notes.get(self.note_selected).cloned() else {
            return;
        };
        match self.store.show_note(note.id, Utc::now()) {
            Ok(visited) => {
                self.mode = Mode::Reading {
                    note: Box::new(visited),
                    scroll: 0,
                };
                self.reload_sidebar();
                self.reload_notes();
            }
            Err(err) => self.status = Some(format!("Ошибка: {err}")),
        }
    }

    fn toggle_pin_selected(&mut self) {
        let Some(note) = self.notes.get(self.note_selected).cloned() else {
            return;
        };
        let target = !note.pinned;
        match self.store.set_pinned(note.id, target, Utc::now()) {
            Ok(_) => {
                self.reload_sidebar();
                self.reload_notes();
                self.status = Some(if target {
                    format!("★ Заметка #{} закреплена.", note.id)
                } else {
                    format!("Заметка #{} откреплена.", note.id)
                });
            }
            Err(err) => self.status = Some(format!("Ошибка: {err}")),
        }
    }

    fn toggle_archive_selected(&mut self) {
        let Some(note) = self.notes.get(self.note_selected).cloned() else {
            return;
        };
        let target = !note.archived;
        match self.store.set_archived(note.id, target, Utc::now()) {
            Ok(_) => {
                self.reload_sidebar();
                self.reload_notes();
                self.status = Some(if target {
                    format!("Заметка #{} убрана в архив.", note.id)
                } else {
                    format!("Заметка #{} возвращена из архива.", note.id)
                });
            }
            Err(err) => self.status = Some(format!("Ошибка: {err}")),
        }
    }

    fn preview_search(&mut self, input: &str) {
        let query = input.trim();
        let result = if query_tokens(query).is_empty() {
            self.load_notes_for_filter()
        } else {
            self.store
                .search(query, &NoteFilter::active(), None)
                .map(|hits| hits.into_iter().map(|hit| hit.note).collect())
        };
        match result {
            Ok(notes) => self.notes = notes,
            Err(_) => self.notes.clear(),
        }
        self.note_selected = 0;
        self.preview_scroll = 0;
    }

    fn project_search(&mut self, input: &str) -> String {
        let trimmed = input.trim();
        if query_tokens(trimmed).is_empty() {
            self.status = if trimmed.is_empty() {
                Some("Поиск сброшен.".into())
            } else {
                Some("Пустой поисковый запрос — поиск сброшен.".into())
            };
            self.search.clear();
            String::new()
        } else {
            self.search = trimmed.to_string();
            self.search.clone()
        }
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if key.kind == KeyEventKind::Release {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('c')) {
            self.should_quit = true;
            return;
        }
        self.status = None;
        let mode = self.mode.clone();
        match mode {
            Mode::Normal => self.handle_normal(key),
            Mode::Search { input, previous } => self.handle_search_key(key, input, previous),
            Mode::NewNote { input, thread } => self.handle_new_note_key(key, input, thread),
            Mode::NewThread { input } => self.handle_new_thread_key(key, input),
            Mode::ConfirmDelete { id } => self.handle_confirm_key(key, id),
            Mode::Help => {
                if matches!(
                    key.code,
                    KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('?') | KeyCode::Enter
                ) {
                    self.mode = Mode::Normal;
                }
            }
            Mode::Reading { note, scroll } => self.handle_reading_key(key, note, scroll),
        }
    }

    fn handle_normal(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Char('q') => {
                self.should_quit = true;
                return;
            }
            KeyCode::Char('?') => {
                self.mode = Mode::Help;
                return;
            }
            KeyCode::Char('/') => {
                let previous = self.search.clone();
                self.mode = Mode::Search {
                    input: previous.clone(),
                    previous,
                };
                return;
            }
            KeyCode::Tab | KeyCode::BackTab => {
                self.focus = match self.focus {
                    Focus::Sidebar => Focus::Notes,
                    Focus::Notes => Focus::Sidebar,
                };
                return;
            }
            KeyCode::Esc => {
                if !self.search.is_empty() {
                    self.search.clear();
                    self.note_selected = 0;
                    self.reload_notes();
                    self.status = Some("Поиск сброшен.".into());
                }
                return;
            }
            _ => {}
        }

        match self.focus {
            Focus::Sidebar => match key.code {
                KeyCode::Char('j') | KeyCode::Down => self.move_sidebar(1),
                KeyCode::Char('k') | KeyCode::Up => self.move_sidebar(-1),
                KeyCode::Char('g') => self.select_sidebar(0),
                KeyCode::Char('G') => {
                    let last = self.sidebar.len().saturating_sub(1);
                    self.select_sidebar(last);
                }
                KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => self.focus = Focus::Notes,
                KeyCode::Char('n') => self.start_new_note(),
                KeyCode::Char('N') => {
                    self.mode = Mode::NewThread {
                        input: String::new(),
                    }
                }
                _ => {}
            },
            Focus::Notes => match key.code {
                KeyCode::Char('j') | KeyCode::Down => self.move_note(1),
                KeyCode::Char('k') | KeyCode::Up => self.move_note(-1),
                KeyCode::Char('g') => {
                    self.note_selected = 0;
                    self.preview_scroll = 0;
                }
                KeyCode::Char('G') => {
                    if !self.notes.is_empty() {
                        self.note_selected = self.notes.len() - 1;
                        self.preview_scroll = 0;
                    }
                }
                KeyCode::Char('h') | KeyCode::Left => self.focus = Focus::Sidebar,
                KeyCode::Char('l') | KeyCode::Right | KeyCode::Enter => self.open_selected(),
                KeyCode::PageDown => self.preview_scroll = self.preview_scroll.saturating_add(10),
                KeyCode::PageUp => self.preview_scroll = self.preview_scroll.saturating_sub(10),
                KeyCode::Char('d') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.preview_scroll = self.preview_scroll.saturating_add(10);
                }
                KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                    self.preview_scroll = self.preview_scroll.saturating_sub(10);
                }
                KeyCode::Char('n') => self.start_new_note(),
                KeyCode::Char('p') => self.toggle_pin_selected(),
                KeyCode::Char('a') => self.toggle_archive_selected(),
                KeyCode::Char('d') => {
                    if let Some(note) = self.notes.get(self.note_selected) {
                        self.mode = Mode::ConfirmDelete { id: note.id };
                    }
                }
                KeyCode::Char('e') => {
                    if let Some(note) = self.notes.get(self.note_selected) {
                        self.pending_edit = Some(note.id);
                    }
                }
                _ => {}
            },
        }
    }

    fn handle_search_key(&mut self, key: KeyEvent, mut input: String, previous: String) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.search = previous;
                self.note_selected = 0;
                self.reload_notes();
            }
            KeyCode::Enter => {
                self.mode = Mode::Normal;
                self.focus = Focus::Notes;
                self.note_selected = 0;
                self.project_search(&input);
                self.reload_notes();
            }
            KeyCode::Backspace => {
                input.pop();
                self.preview_search(&input);
                self.mode = Mode::Search { input, previous };
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
                self.preview_search(&input);
                self.mode = Mode::Search { input, previous };
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                input.push(c);
                self.preview_search(&input);
                self.mode = Mode::Search { input, previous };
            }
            _ => self.mode = Mode::Search { input, previous },
        }
    }

    fn handle_new_note_key(&mut self, key: KeyEvent, mut input: String, thread: Option<String>) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.status = Some("Отмена.".into());
            }
            KeyCode::Enter => {
                let body = input.trim().to_string();
                if body.is_empty() {
                    self.mode = Mode::Normal;
                    self.status = Some("Пустая заметка — отмена.".into());
                    return;
                }
                let new = NewNote {
                    body,
                    kind: Kind::Thought,
                    thread: thread.clone(),
                    project: None,
                    tags: Vec::new(),
                    pinned: false,
                    confidence: Confidence::Fact,
                    context: None,
                    why: None,
                    about: None,
                };
                match self.store.add_note(&new, Utc::now()) {
                    Ok(note) => {
                        self.mode = Mode::Normal;
                        self.reload_sidebar();
                        self.reload_notes();
                        if let Some(pos) = self.notes.iter().position(|n| n.id == note.id) {
                            self.note_selected = pos;
                            self.preview_scroll = 0;
                        }
                        let suffix = match &thread {
                            Some(name) => format!(" · нить «{name}»"),
                            None => String::new(),
                        };
                        self.status = Some(format!("✓ Заметка #{} записана{suffix}.", note.id));
                    }
                    Err(err) => self.status = Some(format!("Ошибка: {err}")),
                }
            }
            KeyCode::Backspace => {
                input.pop();
                self.mode = Mode::NewNote { input, thread };
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
                self.mode = Mode::NewNote { input, thread };
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                input.push(c);
                self.mode = Mode::NewNote { input, thread };
            }
            _ => self.mode = Mode::NewNote { input, thread },
        }
    }

    fn handle_new_thread_key(&mut self, key: KeyEvent, mut input: String) {
        match key.code {
            KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.status = Some("Отмена.".into());
            }
            KeyCode::Enter => {
                let name = input.trim().to_string();
                if name.is_empty() {
                    self.mode = Mode::Normal;
                    self.status = Some("Пустое имя нити — отмена.".into());
                    return;
                }
                match self.store.create_thread(&name, "", Utc::now()) {
                    Ok(thread) => {
                        self.mode = Mode::Normal;
                        self.reload_sidebar();
                        if let Some(pos) = self.sidebar.iter().position(|item| {
                            item.filter
                                == (Filter::Thread {
                                    id: thread.id,
                                    name: thread.name.clone(),
                                })
                        }) {
                            self.sidebar_selected = pos;
                        }
                        self.search.clear();
                        self.note_selected = 0;
                        self.reload_notes();
                        self.status = Some(format!("✓ Нить «{}» создана.", thread.name));
                    }
                    Err(err) => self.status = Some(format!("Ошибка: {err}")),
                }
            }
            KeyCode::Backspace => {
                input.pop();
                self.mode = Mode::NewThread { input };
            }
            KeyCode::Char('u') if key.modifiers.contains(KeyModifiers::CONTROL) => {
                input.clear();
                self.mode = Mode::NewThread { input };
            }
            KeyCode::Char(c)
                if !key.modifiers.contains(KeyModifiers::CONTROL)
                    && !key.modifiers.contains(KeyModifiers::ALT) =>
            {
                input.push(c);
                self.mode = Mode::NewThread { input };
            }
            _ => self.mode = Mode::NewThread { input },
        }
    }

    fn handle_confirm_key(&mut self, key: KeyEvent, id: i64) {
        match key.code {
            KeyCode::Char('y')
            | KeyCode::Char('Y')
            | KeyCode::Char('д')
            | KeyCode::Char('Д')
            | KeyCode::Enter => {
                self.mode = Mode::Normal;
                match self.store.delete_note(id) {
                    Ok(()) => {
                        self.reload_sidebar();
                        self.reload_notes();
                        self.status = Some(format!("Заметка #{id} удалена."));
                    }
                    Err(err) => self.status = Some(format!("Ошибка: {err}")),
                }
            }
            KeyCode::Char('n')
            | KeyCode::Char('N')
            | KeyCode::Char('н')
            | KeyCode::Char('Н')
            | KeyCode::Esc => {
                self.mode = Mode::Normal;
                self.status = Some("Удаление отменено.".into());
            }
            _ => self.mode = Mode::ConfirmDelete { id },
        }
    }

    fn handle_reading_key(&mut self, key: KeyEvent, note: Box<Note>, scroll: u16) {
        let new_scroll = match key.code {
            KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                self.mode = Mode::Normal;
                return;
            }
            KeyCode::Char('j') | KeyCode::Down => scroll.saturating_add(1),
            KeyCode::Char('k') | KeyCode::Up => scroll.saturating_sub(1),
            KeyCode::Char(' ') | KeyCode::PageDown => scroll.saturating_add(10),
            KeyCode::PageUp => scroll.saturating_sub(10),
            KeyCode::Char('g') => 0,
            _ => scroll,
        };
        self.mode = Mode::Reading {
            note,
            scroll: new_scroll,
        };
    }
}

// ----------------------------------------------------------------------
// Отрисовка
// ----------------------------------------------------------------------

fn render(frame: &mut Frame, app: &App) {
    let area = frame.area();
    if area.width < 80 || area.height < 17 {
        let message = format!(
            "Нить · нужен терминал не меньше 80×17 (сейчас {}×{})\n\nq — выход",
            area.width, area.height
        );
        frame.render_widget(
            Paragraph::new(message)
                .alignment(Alignment::Center)
                .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let chunks = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(0),
        Constraint::Length(1),
    ])
    .split(area);

    render_header(frame, chunks[0], app);
    match &app.mode {
        Mode::Reading { note, scroll } => render_reading(frame, chunks[1], app, note, *scroll),
        _ => render_main(frame, chunks[1], app),
    }
    render_footer(frame, chunks[2], app);

    match &app.mode {
        Mode::Search { input, .. } => render_input_popup(
            frame,
            area,
            "Поиск",
            input,
            "Enter — применить · Esc — отменить",
        ),
        Mode::NewNote { input, thread } => {
            let title = match thread {
                Some(name) => format!("Новая заметка → нить «{name}»"),
                None => "Новая заметка (без нити)".to_string(),
            };
            render_input_popup(
                frame,
                area,
                &title,
                input,
                "Enter — сохранить · Esc — отменить",
            );
        }
        Mode::NewThread { input } => render_input_popup(
            frame,
            area,
            "Новая нить",
            input,
            "Enter — создать · Esc — отменить",
        ),
        Mode::ConfirmDelete { id } => render_confirm_popup(frame, area, app, *id),
        Mode::Help => render_help_popup(frame, area),
        _ => {}
    }
}

fn render_header(frame: &mut Frame, area: Rect, app: &App) {
    let mut spans: Vec<Span> = vec![
        Span::styled(
            " ✦ Нить",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            " · личная память · ",
            Style::default().add_modifier(Modifier::DIM),
        ),
    ];
    if !app.search.is_empty() {
        spans.push(Span::styled(
            format!("Поиск: «{}»", app.search),
            Style::default().add_modifier(Modifier::BOLD),
        ));
    } else {
        let label = app
            .sidebar
            .get(app.sidebar_selected)
            .map(|item| item.label.clone())
            .unwrap_or_default();
        spans.push(Span::styled(
            label,
            Style::default().add_modifier(Modifier::BOLD),
        ));
    }
    let right = format!("Заметок: {} ", app.notes.len());
    let right_width = right.chars().count() as u16;
    let chunks =
        Layout::horizontal([Constraint::Min(0), Constraint::Length(right_width)]).split(area);
    frame.render_widget(Paragraph::new(Line::from(spans)), chunks[0]);
    frame.render_widget(
        Paragraph::new(right)
            .alignment(Alignment::Right)
            .style(Style::default().add_modifier(Modifier::DIM)),
        chunks[1],
    );
}

fn render_footer(frame: &mut Frame, area: Rect, app: &App) {
    let line = if let Some(status) = &app.status {
        Line::styled(format!(" {status}"), Style::default().fg(Color::Yellow))
    } else {
        let hint = match &app.mode {
            Mode::Normal => match app.focus {
                Focus::Sidebar => {
                    " Tab · j/k · Enter к заметкам · n заметка · N нить · / поиск · ? справка · q выход"
                }
                Focus::Notes => {
                    " Tab · j/k · Enter читать · n новая · / поиск · p · a · d · e · ? справка · q выход"
                }
            },
            Mode::Reading { .. } => " j/k прокрутка · PgUp/PgDn · Esc/q назад",
            Mode::Search { .. } => " Введите запрос · Enter применить · Esc отменить",
            Mode::NewNote { .. } => " Введите заметку · Enter сохранить · Esc отменить",
            Mode::NewThread { .. } => " Введите имя нити · Enter создать · Esc отменить",
            Mode::ConfirmDelete { .. } => " y — удалить · n/Esc — отменить",
            Mode::Help => " Esc/q — закрыть справку",
        };
        Line::styled(hint, Style::default().add_modifier(Modifier::DIM))
    };
    frame.render_widget(Paragraph::new(line), area);
}

fn render_main(frame: &mut Frame, area: Rect, app: &App) {
    let columns = Layout::horizontal([
        Constraint::Length(26),
        Constraint::Percentage(38),
        Constraint::Percentage(38),
    ])
    .split(area);
    render_sidebar(frame, columns[0], app);
    render_notes(frame, columns[1], app);
    render_preview(frame, columns[2], app);
}

fn render_sidebar(frame: &mut Frame, area: Rect, app: &App) {
    let block = Block::bordered().title(Span::styled(
        " Нити ",
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let height = inner.height as usize;
    let width = inner.width as usize;
    if height == 0 || width == 0 || app.sidebar.is_empty() {
        return;
    }
    let selected = app.sidebar_selected.min(app.sidebar.len() - 1);
    let start = selected
        .saturating_sub(height / 2)
        .min(app.sidebar.len().saturating_sub(height));
    let mut lines: Vec<Line> = Vec::new();
    for (idx, item) in app.sidebar.iter().enumerate().skip(start).take(height) {
        let is_selected = idx == selected;
        let marker = if is_selected { "▸ " } else { "  " };
        let count = item.count.to_string();
        let label_width = width.saturating_sub(2 + count.chars().count() + 1);
        let label = fit_left(&truncate_chars(&item.label, label_width), label_width);
        let text = format!("{marker}{label} {count}");
        let style = if is_selected && app.focus == Focus::Sidebar {
            Style::default().add_modifier(Modifier::REVERSED | Modifier::BOLD)
        } else if is_selected {
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default()
        };
        lines.push(Line::styled(text, style));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn render_notes(frame: &mut Frame, area: Rect, app: &App) {
    let title = if app.search.is_empty() {
        format!(" Заметки · {} ", app.notes.len())
    } else {
        format!(" Поиск · {} ", app.notes.len())
    };
    let focused = app.focus == Focus::Notes;
    let title_style = if focused {
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().add_modifier(Modifier::DIM)
    };
    let block = Block::bordered().title(Span::styled(title, title_style));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    if inner.height == 0 || inner.width == 0 {
        return;
    }
    if app.notes.is_empty() {
        let message = if !app.search.is_empty() {
            "Ничего не найдено.\nEsc — сбросить поиск."
        } else {
            "Пока пусто.\nНажмите n, чтобы записать мысль."
        };
        frame.render_widget(
            Paragraph::new(message)
                .style(Style::default().add_modifier(Modifier::DIM))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }
    let now = Utc::now();
    let width = inner.width as usize;
    let height = inner.height as usize;
    let visible = (height / 2).max(1);
    let selected = app.note_selected.min(app.notes.len() - 1);
    let start = selected
        .saturating_sub(visible / 2)
        .min(app.notes.len().saturating_sub(visible));
    let mut lines: Vec<Line> = Vec::new();
    for (idx, note) in app.notes.iter().enumerate().skip(start).take(visible) {
        let is_selected = idx == selected;
        let base_style = if is_selected && app.focus == Focus::Notes {
            Style::default().add_modifier(Modifier::REVERSED)
        } else if is_selected {
            Style::default().fg(Color::Cyan)
        } else {
            Style::default()
        };
        let pin = if note.pinned { "★ " } else { "" };
        let header = format!(
            "#{:<3} {}{} · {}",
            note.id,
            pin,
            note.kind.label(),
            format_short(&note.created_at, &now)
        );
        let body = truncate_chars(&collapse_ws(&note.body), width.saturating_sub(4).max(8));
        lines.push(Line::styled(
            fit_left(&header, width),
            base_style.add_modifier(Modifier::BOLD),
        ));
        lines.push(Line::styled(
            fit_left(&format!("  {body}"), width),
            base_style,
        ));
    }
    frame.render_widget(Paragraph::new(lines), inner);
}

fn link_style() -> Style {
    Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::UNDERLINED)
}

fn code_style() -> Style {
    Style::default().fg(Color::Yellow)
}

fn heading_style() -> Style {
    Style::default()
        .fg(Color::Cyan)
        .add_modifier(Modifier::BOLD)
}

/// Разбить строку на подсвеченные сегменты: `[[#ID]]`, `# заголовок`, `` `код` ``.
fn highlight_segments(line: &str) -> Vec<(String, Style)> {
    let trimmed = line.trim_start();
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) && trimmed.chars().nth(hashes).is_some_and(|c| c == ' ') {
        return vec![(line.to_string(), heading_style())];
    }
    let chars: Vec<char> = line.chars().collect();
    let mut out: Vec<(String, Style)> = Vec::new();
    let mut buf = String::new();
    let mut i = 0usize;
    let flush = |buf: &mut String, out: &mut Vec<(String, Style)>| {
        if !buf.is_empty() {
            out.push((std::mem::take(buf), Style::default()));
        }
    };
    while i < chars.len() {
        if chars[i] == '['
            && i + 1 < chars.len()
            && chars[i + 1] == '['
            && let Some(rel) = chars[i + 2..].windows(2).position(|w| w == [']', ']'])
        {
            let end = i + 2 + rel + 2;
            let inner: String = chars[i + 2..end - 2].iter().collect();
            if inner.trim_start().starts_with('#') {
                flush(&mut buf, &mut out);
                out.push((chars[i..end].iter().collect(), link_style()));
                i = end;
                continue;
            }
        }
        if chars[i] == '`'
            && let Some(rel) = chars[i + 1..].iter().position(|c| *c == '`')
        {
            let end = i + 1 + rel + 1;
            flush(&mut buf, &mut out);
            out.push((chars[i..end].iter().collect(), code_style()));
            i = end;
            continue;
        }
        buf.push(chars[i]);
        i += 1;
    }
    flush(&mut buf, &mut out);
    out
}

fn highlight_line(line: &str) -> Line<'static> {
    Line::from(
        highlight_segments(line)
            .into_iter()
            .map(|(text, style)| Span::styled(text, style))
            .collect::<Vec<_>>(),
    )
}

fn render_preview(frame: &mut Frame, area: Rect, app: &App) {
    let note = app.notes.get(app.note_selected);
    let title = match note {
        Some(note) => format!(" #{} · {} ", note.id, note.kind.label()),
        None => " Предпросмотр ".to_string(),
    };
    let block = Block::bordered().title(Span::styled(
        title,
        Style::default().add_modifier(Modifier::BOLD),
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);
    let Some(note) = note else {
        frame.render_widget(
            Paragraph::new("Выберите заметку.")
                .style(Style::default().add_modifier(Modifier::DIM))
                .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    };

    let now = Utc::now();
    let mut lines: Vec<Line> = Vec::new();
    let mut meta1: Vec<String> = Vec::new();
    match &note.thread {
        Some(thread) => meta1.push(format!("Нить: {thread}")),
        None => meta1.push("Без нити".to_string()),
    }
    if let Some(project) = &note.project {
        meta1.push(format!("Проект: {project}"));
    }
    lines.push(Line::styled(
        meta1.join(" · "),
        Style::default().add_modifier(Modifier::DIM),
    ));
    let mut meta2: Vec<String> = vec![format_short(&note.created_at, &now)];
    if !note.tags.is_empty() {
        meta2.push(format!("теги: {}", note.tags.join(", ")));
    }
    if note.confidence != Confidence::Fact {
        meta2.push(note.confidence.label().to_string());
    }
    if note.pinned {
        meta2.push("★ закреплено".into());
    }
    if note.archived {
        meta2.push("в архиве".into());
    }
    lines.push(Line::styled(
        meta2.join(" · "),
        Style::default().add_modifier(Modifier::DIM),
    ));
    if let Some(links) = links_summary(&app.store, note.id) {
        lines.push(Line::styled(
            links,
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    lines.push(Line::from(""));
    for line in note.body.lines() {
        lines.push(highlight_line(line));
    }
    lines.push(Line::from(""));
    lines.push(Line::styled(
        format!("Просмотров: {}", note.visits),
        Style::default().add_modifier(Modifier::DIM),
    ));
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .scroll((app.preview_scroll, 0)),
        inner,
    );
}

/// Короткая строка связей для предпросмотра и чтения: `→ #2 · ← #3`.
fn links_summary(store: &Store, id: i64) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Ok(outgoing) = store.outgoing_links(id)
        && !outgoing.is_empty()
    {
        let ids: Vec<String> = outgoing
            .iter()
            .map(|link| {
                if link.note.is_some() {
                    format!("#{}", link.id)
                } else {
                    format!("#{}?", link.id)
                }
            })
            .collect();
        parts.push(format!("→ {}", ids.join(", ")));
    }
    if let Ok(incoming) = store.incoming_links(id)
        && !incoming.is_empty()
    {
        let ids: Vec<String> = incoming
            .iter()
            .map(|note| format!("#{}", note.id))
            .collect();
        parts.push(format!("← {}", ids.join(", ")));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" · "))
    }
}

fn render_reading(frame: &mut Frame, area: Rect, app: &App, note: &Note, scroll: u16) {
    let block = Block::bordered().title(Span::styled(
        format!(" Чтение · #{} · {} ", note.id, note.kind.label()),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let mut lines: Vec<Line> = Vec::new();
    let mut title = format!(
        "#{} · {} · {}",
        note.id,
        note.kind.label(),
        format_full(&note.created_at)
    );
    if note.pinned {
        title.push_str(" · ★ закреплено");
    }
    if note.archived {
        title.push_str(" · в архиве");
    }
    lines.push(Line::styled(
        title,
        Style::default().add_modifier(Modifier::BOLD),
    ));
    let mut meta: Vec<String> = Vec::new();
    match &note.thread {
        Some(thread) => meta.push(format!("Нить: {thread}")),
        None => meta.push("Без нити".to_string()),
    }
    if let Some(project) = &note.project {
        meta.push(format!("Проект: {project}"));
    }
    lines.push(Line::styled(
        meta.join(" · "),
        Style::default().add_modifier(Modifier::DIM),
    ));
    if !note.tags.is_empty() {
        lines.push(Line::styled(
            format!("Теги: {}", note.tags.join(", ")),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if note.confidence != Confidence::Fact {
        lines.push(Line::styled(
            format!("Уверенность: {}", note.confidence.label()),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if let Some(context) = &note.context {
        lines.push(Line::styled(
            format!("Контекст: {context}"),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if let Some(why) = &note.why {
        lines.push(Line::styled(
            format!("Зачем: {why}"),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if let Some(about) = &note.about {
        lines.push(Line::styled(
            format!("О чём: {about}"),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if note.updated_at > note.created_at {
        lines.push(Line::styled(
            format!("Изменена: {}", format_full(&note.updated_at)),
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    if let Some(links) = links_summary(&app.store, note.id) {
        lines.push(Line::styled(
            links,
            Style::default().add_modifier(Modifier::DIM),
        ));
    }
    lines.push(Line::from(""));
    for line in note.body.lines() {
        lines.push(highlight_line(line));
    }
    lines.push(Line::from(""));
    let mut visits = format!("Просмотров: {}", note.visits);
    if let Some(last) = &note.last_visited_at {
        visits.push_str(&format!(" · последний раз {}", format_full(last)));
    }
    lines.push(Line::styled(
        visits,
        Style::default().add_modifier(Modifier::DIM),
    ));

    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        inner,
    );
}

fn centered_rect(width: u16, height: u16, area: Rect) -> Rect {
    let w = width.min(area.width);
    let h = height.min(area.height);
    let x = area.x + (area.width - w) / 2;
    let y = area.y + (area.height - h) / 2;
    Rect::new(x, y, w, h)
}

fn render_input_popup(frame: &mut Frame, area: Rect, title: &str, input: &str, hint: &str) {
    let max_w = area.width.saturating_sub(8);
    let width = max_w.min(76).max(40.min(area.width));
    let popup = centered_rect(width, 5, area);
    frame.render_widget(Clear, popup);
    let block = Block::bordered().title(Span::styled(
        format!(" {title} "),
        Style::default()
            .fg(Color::Cyan)
            .add_modifier(Modifier::BOLD),
    ));
    let text = Text::from(vec![
        Line::from(format!("{input}▏")),
        Line::styled(
            hint.to_string(),
            Style::default().add_modifier(Modifier::DIM),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(text).block(block).wrap(Wrap { trim: false }),
        popup,
    );
}

fn render_confirm_popup(frame: &mut Frame, area: Rect, app: &App, id: i64) {
    let text = match app.notes.iter().find(|note| note.id == id) {
        Some(note) => format!(
            "Удалить заметку #{} навсегда?\n\n«{}»\n\ny — удалить · n/Esc — отменить",
            note.id,
            truncate_chars(&collapse_ws(&note.body), 60)
        ),
        None => format!("Удалить заметку #{id} навсегда?\n\ny — удалить · n/Esc — отменить"),
    };
    let max_w = area.width.saturating_sub(8);
    let width = max_w.min(64).max(40.min(area.width));
    let popup = centered_rect(width, 9, area);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(text)
            .block(
                Block::bordered()
                    .title(" Подтверждение ")
                    .border_style(Style::default().fg(Color::Red)),
            )
            .wrap(Wrap { trim: true }),
        popup,
    );
}

fn render_help_popup(frame: &mut Frame, area: Rect) {
    let rows: [(&str, &str); 14] = [
        ("Tab / Shift+Tab", "переключить панель (Нити ↔ Заметки)"),
        ("j/k, ↑/↓", "выбор в текущей панели"),
        ("g / G", "в начало / в конец"),
        (
            "Enter",
            "читать заметку (отмечает визит); из нитей — к заметкам",
        ),
        ("/", "поиск (живой), Enter — применить"),
        ("Esc", "сбросить поиск / назад"),
        ("n", "новая заметка (в выбранную нить)"),
        ("N", "новая нить (в панели нитей)"),
        ("p", "закрепить / открепить"),
        ("a", "в архив / из архива"),
        ("d", "удалить (с подтверждением)"),
        ("e", "редактировать текст в $EDITOR"),
        ("PgUp / PgDn", "прокрутка предпросмотра / текста"),
        ("? / q", "справка / выход"),
    ];
    let mut lines: Vec<Line> = vec![
        Line::styled(
            "Нить · клавиши",
            Style::default()
                .fg(Color::Cyan)
                .add_modifier(Modifier::BOLD),
        ),
        Line::from(""),
    ];
    for (key, description) in rows {
        lines.push(Line::from(vec![
            Span::styled(
                fit_left(key, 17),
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(description),
        ]));
    }
    let height = (lines.len() as u16 + 2).min(area.height);
    let max_w = area.width.saturating_sub(8);
    let width = max_w.min(72).max(40.min(area.width));
    let popup = centered_rect(width, height, area);
    frame.render_widget(Clear, popup);
    frame.render_widget(
        Paragraph::new(Text::from(lines))
            .block(
                Block::bordered().title(Span::styled(
                    " Справка ",
                    Style::default()
                        .fg(Color::Cyan)
                        .add_modifier(Modifier::BOLD),
                )),
            )
            .wrap(Wrap { trim: true }),
        popup,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Kind;
    use crate::store::Store;
    use chrono::Utc;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(app: &mut App, text: &str) {
        for ch in text.chars() {
            app.handle_key(key(KeyCode::Char(ch)));
        }
    }

    fn seeded_app() -> (App, i64, i64, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        let a = store
            .add_note(
                &NewNote::new("Первая мысль о памяти")
                    .thread("Память")
                    .tags(["тег"]),
                now,
            )
            .unwrap();
        let b = store
            .add_note(&NewNote::new("Вторая заметка в инбоксе"), now)
            .unwrap();
        let c = store
            .add_note(
                &NewNote::new("Третья заметка в другой нити").thread("Работа"),
                now,
            )
            .unwrap();
        let app = App::new(store);
        (app, a.id, b.id, c.id)
    }

    #[test]
    fn highlight_marks_links_code_and_headings() {
        let segs = highlight_segments("Смотри [[#12]] и `код` тут");
        let texts: Vec<&str> = segs.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(texts, vec!["Смотри ", "[[#12]]", " и ", "`код`", " тут"]);
        assert!(segs[1].1.add_modifier.contains(Modifier::UNDERLINED));
        assert_eq!(segs[3].1.fg, Some(Color::Yellow));
        let head = highlight_segments("## Заголовок");
        assert_eq!(head.len(), 1);
        assert!(head[0].1.add_modifier.contains(Modifier::BOLD));
        // Не-ссылка в скобках остаётся обычным текстом.
        let plain = highlight_segments("[[не ссылка]]");
        assert_eq!(plain.len(), 1);
    }

    #[test]
    fn initial_state_shows_all_notes_and_sidebar() {
        let (app, a, b, c) = seeded_app();
        assert_eq!(app.sidebar.len(), 7); // 5 системных + 2 нити
        assert_eq!(app.sidebar[0].label, "Все заметки");
        assert_eq!(app.sidebar[0].count, 3);
        assert_eq!(app.sidebar[1].count, 1); // Без нити
        assert_eq!(app.notes.len(), 3);
        assert_eq!(app.focus, Focus::Notes);
        let ids: Vec<i64> = app.notes.iter().map(|n| n.id).collect();
        assert!(ids.contains(&a) && ids.contains(&b) && ids.contains(&c));
    }

    #[test]
    fn filter_navigation_switches_notes() {
        let (mut app, a, b, c) = seeded_app();
        // Tab → панель нитей, вниз → «Без нити».
        app.handle_key(key(KeyCode::Tab));
        assert_eq!(app.focus, Focus::Sidebar);
        app.handle_key(key(KeyCode::Char('j')));
        assert_eq!(app.current_filter(), Filter::Inbox);
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].id, b);

        // Найдём нить «Память» и выберем её.
        let memory_idx = app
            .sidebar
            .iter()
            .position(|item| item.label == "Память")
            .unwrap();
        app.select_sidebar(memory_idx);
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].id, a);

        // «Работа» и «Архив».
        let work_idx = app
            .sidebar
            .iter()
            .position(|item| item.label == "Работа")
            .unwrap();
        app.select_sidebar(work_idx);
        assert_eq!(app.notes[0].id, c);
        let archive_idx = app
            .sidebar
            .iter()
            .position(|item| item.filter == Filter::Archived)
            .unwrap();
        app.select_sidebar(archive_idx);
        assert!(app.notes.is_empty());
    }

    #[test]
    fn quick_add_note_to_selected_thread() {
        let (mut app, a, _, _) = seeded_app();
        let memory_idx = app
            .sidebar
            .iter()
            .position(|item| item.label == "Память")
            .unwrap();
        app.select_sidebar(memory_idx);
        assert_eq!(app.notes.len(), 1);

        app.handle_key(key(KeyCode::Char('n')));
        assert!(matches!(app.mode, Mode::NewNote { thread: Some(ref t), .. } if t == "Память"));
        type_text(&mut app, "Новая мысль");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.notes.len(), 2);
        let newest = app.notes.iter().find(|n| n.body == "Новая мысль").unwrap();
        assert_eq!(newest.thread.as_deref(), Some("Память"));
        // Новая заметка выбрана.
        assert_eq!(app.notes[app.note_selected].id, newest.id);
        assert!(app.status.as_deref().unwrap().contains("записана"));
        // В базе тоже две заметки в нити «Память».
        let in_thread = app
            .store
            .list_notes(&NoteFilter {
                thread: Some("Память".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(in_thread.len(), 2);
        assert!(in_thread.iter().any(|n| n.id == a));
    }

    #[test]
    fn empty_new_note_is_cancelled() {
        let (mut app, _, _, _) = seeded_app();
        let before = app.store.counts().unwrap().active;
        app.handle_key(key(KeyCode::Char('n')));
        app.handle_key(key(KeyCode::Enter));
        assert_eq!(app.store.counts().unwrap().active, before);
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn live_search_and_escape() {
        let (mut app, a, _, _) = seeded_app();
        app.handle_key(key(KeyCode::Char('/')));
        assert!(matches!(app.mode, Mode::Search { .. }));
        type_text(&mut app, "памят");
        // Живой поиск: осталась только заметка про память.
        assert_eq!(app.notes.len(), 1);
        assert_eq!(app.notes[0].id, a);
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.search, "памят");
        assert_eq!(app.notes.len(), 1);
        // Esc сбрасывает поиск.
        app.handle_key(key(KeyCode::Esc));
        assert!(app.search.is_empty());
        assert_eq!(app.notes.len(), 3);
    }

    #[test]
    fn search_escape_restores_previous_results() {
        let (mut app, _, _, _) = seeded_app();
        app.handle_key(key(KeyCode::Char('/')));
        type_text(&mut app, "инбокс");
        assert_eq!(app.notes.len(), 1);
        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::Normal));
        assert!(app.search.is_empty());
        assert_eq!(app.notes.len(), 3);
    }

    #[test]
    fn reading_marks_visit_and_scrolls() {
        let (mut app, a, _, _) = seeded_app();
        // Выберем заметку a (первая в списке — самая новая: c, a, b? найдём по id).
        let pos = app.notes.iter().position(|n| n.id == a).unwrap();
        app.note_selected = pos;
        app.handle_key(key(KeyCode::Enter));
        match &app.mode {
            Mode::Reading { note, scroll } => {
                assert_eq!(note.id, a);
                assert_eq!(note.visits, 1);
                assert_eq!(*scroll, 0);
            }
            other => panic!("ожидался режим чтения, получено {other:?}"),
        }
        app.handle_key(key(KeyCode::PageDown));
        match &app.mode {
            Mode::Reading { scroll, .. } => assert_eq!(*scroll, 10),
            _ => panic!("всё ещё чтение"),
        }
        app.handle_key(key(KeyCode::Char('k')));
        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(app.store.get_note(a).unwrap().visits, 1);
    }

    #[test]
    fn pin_archive_delete_from_keyboard() {
        let (mut app, a, _, _) = seeded_app();
        let pos = app.notes.iter().position(|n| n.id == a).unwrap();
        app.note_selected = pos;

        app.handle_key(key(KeyCode::Char('p')));
        assert!(app.store.get_note(a).unwrap().pinned);

        app.handle_key(key(KeyCode::Char('a')));
        let archived = app.store.get_note(a).unwrap();
        assert!(archived.archived);
        assert!(!app.notes.iter().any(|n| n.id == a));

        // В архиве — заметка видна, можно вернуть.
        let archive_idx = app
            .sidebar
            .iter()
            .position(|item| item.filter == Filter::Archived)
            .unwrap();
        app.select_sidebar(archive_idx);
        assert_eq!(app.notes.len(), 1);
        app.handle_key(key(KeyCode::Char('a')));
        assert!(!app.store.get_note(a).unwrap().archived);
        assert!(app.notes.is_empty());

        // Удаление с подтверждением: сначала n — отмена, потом d + y — удалить.
        let all_idx = app
            .sidebar
            .iter()
            .position(|item| item.filter == Filter::All)
            .unwrap();
        app.select_sidebar(all_idx);
        let pos = app.notes.iter().position(|n| n.id == a).unwrap();
        app.note_selected = pos;
        app.handle_key(key(KeyCode::Char('d')));
        assert!(matches!(app.mode, Mode::ConfirmDelete { id } if id == a));
        app.handle_key(key(KeyCode::Char('n')));
        assert!(app.store.get_note(a).is_ok());

        app.handle_key(key(KeyCode::Char('d')));
        app.handle_key(key(KeyCode::Char('y')));
        assert!(app.store.get_note(a).is_err());
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn create_thread_from_sidebar() {
        let (mut app, _, _, _) = seeded_app();
        app.handle_key(key(KeyCode::Tab));
        app.handle_key(key(KeyCode::Char('N')));
        assert!(matches!(app.mode, Mode::NewThread { .. }));
        type_text(&mut app, "Новая нить");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Normal));
        assert_eq!(
            app.current_filter(),
            Filter::Thread {
                id: 3,
                name: "Новая нить".into()
            }
        );
        let thread = app.store.get_thread("Новая нить").unwrap();
        assert_eq!(thread.id, 3);
        // Дубликат — ошибка, режим остаётся.
        app.handle_key(key(KeyCode::Char('N')));
        type_text(&mut app, "новая нить");
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::NewThread { .. }));
        assert!(app.status.as_deref().unwrap().contains("уже существует"));
        app.handle_key(key(KeyCode::Esc));
        assert!(matches!(app.mode, Mode::Normal));
    }

    #[test]
    fn revisit_filter_orders_and_marks_visits() {
        let (mut app, a, b, c) = seeded_app();
        let revisit_idx = app
            .sidebar
            .iter()
            .position(|item| item.filter == Filter::Revisit)
            .unwrap();
        app.select_sidebar(revisit_idx);
        // Все три заметки имеют одинаковое created_at (Utc::now), порядок по id.
        let ids: Vec<i64> = app.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids, vec![a, b, c]);
        app.handle_key(key(KeyCode::Enter));
        assert!(matches!(app.mode, Mode::Reading { .. }));
        app.handle_key(key(KeyCode::Esc));
        // Прочитанная заметка переместилась в конец очереди.
        let ids: Vec<i64> = app.notes.iter().map(|n| n.id).collect();
        assert_eq!(ids.last(), Some(&a));
        assert_eq!(app.store.get_note(a).unwrap().visits, 1);
    }

    #[test]
    fn help_and_small_terminal_render() {
        let (mut app, _, _, _) = seeded_app();
        app.handle_key(key(KeyCode::Char('?')));
        assert!(matches!(app.mode, Mode::Help));

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let buffer = terminal.backend().buffer();
        let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
        assert!(text.contains("Нить"), "в кадре нет заголовка: {text}");
        assert!(text.contains("Справка"));

        // Основной экран без справки.
        app.handle_key(key(KeyCode::Esc));
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Нити"));
        assert!(text.contains("Заметки"));
        assert!(text.contains("Первая мысль о памяти"));

        // Слишком маленький терминал — подсказка, без паники.
        let backend = TestBackend::new(40, 10);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("80×17"));
    }

    #[test]
    fn reading_view_renders_and_popup_input() {
        let (mut app, _, _, _) = seeded_app();
        app.handle_key(key(KeyCode::Enter));
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Чтение"));
        assert!(text.contains("Просмотров: 1"));

        app.handle_key(key(KeyCode::Esc));
        app.handle_key(key(KeyCode::Char('n')));
        type_text(&mut app, "черновик");
        terminal.draw(|frame| render(frame, &app)).unwrap();
        let text: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        assert!(text.contains("Новая заметка"));
        assert!(text.contains("черновик"));
    }

    #[test]
    fn kind_display_is_used_in_preview_title() {
        // Небольшая проверка, что виды отображаются по-русски.
        assert_eq!(Kind::Decision.label(), "решение");
    }
}
