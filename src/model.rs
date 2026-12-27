use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Вид заметки.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Thought,
    Decision,
    Question,
    Finding,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Thought, Kind::Decision, Kind::Question, Kind::Finding];

    /// Значение для БД и JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Thought => "thought",
            Kind::Decision => "decision",
            Kind::Question => "question",
            Kind::Finding => "finding",
        }
    }

    /// Человеческое название по-русски.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Thought => "мысль",
            Kind::Decision => "решение",
            Kind::Question => "вопрос",
            Kind::Finding => "находка",
        }
    }

    /// Короткий символ для компактного вывода.
    pub fn mark(self) -> &'static str {
        match self {
            Kind::Thought => "·",
            Kind::Decision => "◆",
            Kind::Question => "?",
            Kind::Finding => "✦",
        }
    }
}

impl fmt::Display for Kind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Kind {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "thought" | "мысль" => Ok(Kind::Thought),
            "decision" | "решение" => Ok(Kind::Decision),
            "question" | "вопрос" => Ok(Kind::Question),
            "finding" | "находка" => Ok(Kind::Finding),
            other => Err(format!(
                "неизвестный вид заметки «{other}» (допустимо: thought, decision, question, finding)"
            )),
        }
    }
}

/// Заметка, прочитанная из базы.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    pub body: String,
    pub kind: Kind,
    pub thread_id: Option<i64>,
    pub thread: Option<String>,
    pub project: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
    pub archived: bool,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub visits: i64,
    pub last_visited_at: Option<DateTime<Utc>>,
}

/// Нить — тематическая линия заметок.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Thread {
    pub id: i64,
    pub name: String,
    pub summary: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Нить со счётчиками для списков.
#[derive(Debug, Clone, PartialEq)]
pub struct ThreadSummary {
    pub thread: Thread,
    /// Активные (неархивные) заметки.
    pub note_count: i64,
    pub archived_count: i64,
    pub last_note_at: Option<DateTime<Utc>>,
}

/// Данные для создания заметки.
#[derive(Debug, Clone)]
pub struct NewNote {
    pub body: String,
    pub kind: Kind,
    pub thread: Option<String>,
    pub project: Option<String>,
    pub tags: Vec<String>,
    pub pinned: bool,
}

impl NewNote {
    pub fn new(body: impl Into<String>) -> Self {
        Self {
            body: body.into(),
            kind: Kind::Thought,
            thread: None,
            project: None,
            tags: Vec::new(),
            pinned: false,
        }
    }

    pub fn thread(mut self, name: impl Into<String>) -> Self {
        self.thread = Some(name.into());
        self
    }

    pub fn project(mut self, name: impl Into<String>) -> Self {
        self.project = Some(name.into());
        self
    }

    pub fn kind(mut self, kind: Kind) -> Self {
        self.kind = kind;
        self
    }

    pub fn tags(mut self, tags: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.tags = tags.into_iter().map(Into::into).collect();
        self
    }

    pub fn pinned(mut self, pinned: bool) -> Self {
        self.pinned = pinned;
        self
    }
}

/// Какие заметки показывать: активные, архивные или все.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Scope {
    #[default]
    Active,
    Archived,
    All,
}

/// Фильтр списка заметок.
#[derive(Debug, Clone, Default)]
pub struct NoteFilter {
    pub scope: Scope,
    /// Имя нити или `#ID`.
    pub thread: Option<String>,
    pub tag: Option<String>,
    pub project: Option<String>,
    pub kind: Option<Kind>,
    pub pinned: Option<bool>,
    /// `None` — без ограничения.
    pub limit: Option<usize>,
}

impl NoteFilter {
    pub fn active() -> Self {
        Self::default()
    }

    pub fn archived() -> Self {
        Self {
            scope: Scope::Archived,
            ..Self::default()
        }
    }

    pub fn all() -> Self {
        Self {
            scope: Scope::All,
            ..Self::default()
        }
    }
}

/// Результат полнотекстового поиска.
#[derive(Debug, Clone)]
pub struct SearchHit {
    pub note: Note,
    /// Фрагмент текста с подсветкой совпадения скобками `[...]`.
    pub snippet: String,
}

/// Тег и число заметок с ним.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagCount {
    pub name: String,
    pub count: i64,
}

/// Сводные счётчики для TUI и статистики.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub active: i64,
    pub inbox: i64,
    pub pinned: i64,
    pub archived: i64,
}

/// Статистика «Нити».
#[derive(Debug, Clone)]
pub struct Stats {
    pub notes_total: i64,
    pub notes_active: i64,
    pub notes_archived: i64,
    pub notes_pinned: i64,
    pub threads: i64,
    pub tags: i64,
    pub projects: i64,
    pub words: i64,
    pub by_kind: Vec<(Kind, i64)>,
    pub notes_today: i64,
    pub notes_week: i64,
    pub oldest: Option<DateTime<Utc>>,
    pub newest: Option<DateTime<Utc>>,
}

/// Ключ нормализации: схлопнуть пробелы и привести к нижнему регистру (Unicode).
pub fn normalize_key(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Очистить имя (нить, проект): обрезать и схлопнуть пробелы.
pub fn clean_name(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Очистить тег: убрать ведущие `#`, пробелы по краям, схлопнуть внутренние.
pub fn clean_tag(s: &str) -> crate::error::Result<String> {
    let t = s.trim().trim_start_matches('#').trim();
    let cleaned = clean_name(t);
    if cleaned.is_empty() {
        return Err(crate::error::NitError::EmptyTag);
    }
    Ok(cleaned)
}

/// Разбить поисковый запрос на токены (по не-буквенным символам), в нижнем регистре.
pub fn query_tokens(query: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in query.split(|c: char| !c.is_alphanumeric()) {
        if part.is_empty() {
            continue;
        }
        let lower = part.to_lowercase();
        if !out.contains(&lower) {
            out.push(lower);
        }
    }
    out
}
