use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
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

/// Степень уверенности у записи: факт, гипотеза или наблюдение.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    #[default]
    Fact,
    Hypothesis,
    Observation,
}

impl Confidence {
    pub fn as_str(self) -> &'static str {
        match self {
            Confidence::Fact => "fact",
            Confidence::Hypothesis => "hypothesis",
            Confidence::Observation => "observation",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Confidence::Fact => "факт",
            Confidence::Hypothesis => "гипотеза",
            Confidence::Observation => "наблюдение",
        }
    }
}

impl fmt::Display for Confidence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Confidence {
    type Err = String;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s.trim().to_lowercase().as_str() {
            "fact" | "факт" => Ok(Confidence::Fact),
            "hypothesis" | "гипотеза" => Ok(Confidence::Hypothesis),
            "observation" | "наблюдение" => Ok(Confidence::Observation),
            other => Err(format!(
                "неизвестная уверенность «{other}» (допустимо: fact, hypothesis, observation; факт, гипотеза, наблюдение)"
            )),
        }
    }
}

/// Заметка, прочитанная из базы.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Note {
    pub id: i64,
    /// Постоянный идентификатор заметки (не зависит от числового номера в базе).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub uid: String,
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
    #[serde(default)]
    pub confidence: Confidence,
    /// О чём думал / в каком контексте возникла мысль.
    #[serde(default)]
    pub context: Option<String>,
    /// Зачем / что привело к этой мысли.
    #[serde(default)]
    pub why: Option<String>,
    /// О чём вообще (тема, предмет).
    #[serde(default)]
    pub about: Option<String>,
    /// Хеш состояния заметки в момент экспорта (только для чтения из Obsidian frontmatter).
    #[serde(skip)]
    pub exported_hash: Option<String>,
}

impl Note {
    /// Стабильный SHA-256 хеш содержимого заметки для обнаружения двусторонних
    /// изменений при синхронизации с Obsidian. Исключает числовой `id`, `uid`,
    /// `updated_at` (Obsidian не обновляет его при правке текста),
    /// `last_visited_at` и производные показатели.
    pub fn content_hash(&self) -> String {
        let mut hasher = Sha256::new();
        let mut field = |value: &str| {
            hasher.update((value.len() as u64).to_be_bytes());
            hasher.update(value.as_bytes());
        };
        // `uid` намеренно не входит в хеш содержимого: он служит для поиска
        // той же заметки, а не для обнаружения правок, и старые vault без
        // uid должны сравниваться с базой корректно.
        field(&self.body);
        field(self.kind.as_str());
        field(self.confidence.as_str());
        field(self.thread.as_deref().unwrap_or(""));
        field(self.project.as_deref().unwrap_or(""));
        field(self.context.as_deref().unwrap_or(""));
        field(self.why.as_deref().unwrap_or(""));
        field(self.about.as_deref().unwrap_or(""));
        let mut tags = self.tags.clone();
        tags.sort();
        field(&tags.join("\u{0}"));
        field(if self.pinned { "1" } else { "0" });
        field(if self.archived { "1" } else { "0" });
        field(&self.created_at.to_rfc3339());
        format!("{:x}", hasher.finalize())
    }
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
    pub confidence: Confidence,
    pub context: Option<String>,
    pub why: Option<String>,
    pub about: Option<String>,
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
            confidence: Confidence::Fact,
            context: None,
            why: None,
            about: None,
        }
    }

    pub fn confidence(mut self, confidence: Confidence) -> Self {
        self.confidence = confidence;
        self
    }

    pub fn context(mut self, value: impl Into<String>) -> Self {
        self.context = Some(value.into());
        self
    }

    pub fn why(mut self, value: impl Into<String>) -> Self {
        self.why = Some(value.into());
        self
    }

    pub fn about(mut self, value: impl Into<String>) -> Self {
        self.about = Some(value.into());
        self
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
    pub confidence: Option<Confidence>,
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

/// Исходящая ссылка заметки `[[#ID]]` или `[[#ID|отношение]]`.
#[derive(Debug, Clone, PartialEq)]
pub struct LinkRef {
    pub id: i64,
    /// `None`, если заметка с таким ID ещё не создана (висячая ссылка).
    pub note: Option<Note>,
    /// Отношение из `[[#ID|подтверждает]]` (если указано).
    pub relation: Option<String>,
}

/// Почему заметка попала в очередь «Перечитать».
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevisitReason {
    /// Вопрос, на который ещё не сослались решением или находкой.
    UnansweredQuestion,
    /// Заметку ещё ни разу не открывали.
    NeverVisited,
    /// Заметку открывали, но давно не возвращались.
    NotVisitedLong,
}

impl RevisitReason {
    pub fn label(self) -> &'static str {
        match self {
            RevisitReason::UnansweredQuestion => "вопрос без ответа",
            RevisitReason::NeverVisited => "ещё не открывали",
            RevisitReason::NotVisitedLong => "давно не возвращались",
        }
    }
}

/// Элемент очереди «Перечитать»: заметка и причина возврата.
#[derive(Debug, Clone, PartialEq)]
pub struct RevisitItem {
    pub note: Note,
    pub reason: RevisitReason,
}

/// Итог импорта JSON-бэкапа.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ImportSummary {
    pub threads_added: usize,
    pub notes_added: usize,
    pub notes_skipped: usize,
    pub notes_updated: usize,
    /// Заметки, пропущенные из-за конфликта версий (например, устаревший Obsidian-vault).
    pub notes_conflicts: usize,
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

/// Ссылка с необязательным отношением: `[[#12]]` или `[[#12|подтверждает]]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TypedLink {
    pub id: i64,
    pub relation: Option<String>,
}

/// Извлечь ссылки вида `[[#12]]` / `[[#12|подтверждает]]` (допускаются пробелы
/// внутри скобок: `[[ #12 ]]`). ID в порядке появления, без повторов.
pub fn extract_typed_links(body: &str) -> Vec<TypedLink> {
    let bytes = body.as_bytes();
    let mut out: Vec<TypedLink> = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && bytes[j] == b'#' {
                j += 1;
                let start = j;
                while j < bytes.len() && bytes[j].is_ascii_digit() {
                    j += 1;
                }
                if j > start {
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    let mut relation: Option<String> = None;
                    let mut end = k;
                    if k < bytes.len() && bytes[k] == b'|' {
                        k += 1;
                        let rel_start = k;
                        while k + 1 < bytes.len() && !(bytes[k] == b']' && bytes[k + 1] == b']') {
                            k += 1;
                        }
                        if k + 1 < bytes.len() && bytes[k] == b']' && bytes[k + 1] == b']' {
                            let rel = body[rel_start..k].trim();
                            if !rel.is_empty() {
                                relation = Some(rel.to_string());
                            }
                            end = k;
                        } else {
                            i += 1;
                            continue;
                        }
                    }
                    if end + 1 < bytes.len()
                        && bytes[end] == b']'
                        && bytes[end + 1] == b']'
                        && let Ok(id) = body[start..j].parse::<i64>()
                        && id > 0
                        && !out.iter().any(|link| link.id == id)
                    {
                        out.push(TypedLink { id, relation });
                        i = end + 2;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out
}

/// Извлечь из текста заметки ссылки вида `[[#12]]` (допускаются пробелы внутри
/// скобок и `|отношение`). Возвращает ID в порядке появления, без повторов;
/// ссылки на несуществующие заметки не отбрасываются, самоссылки не исключаются
/// здесь (это делает хранилище).
pub fn extract_note_links(body: &str) -> Vec<i64> {
    extract_typed_links(body)
        .into_iter()
        .map(|link| link.id)
        .collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_note_links_parses_valid_references() {
        assert_eq!(
            extract_note_links("См. [[#1]], потом [[#2]] и снова [[#1]]."),
            vec![1, 2]
        );
        assert_eq!(extract_note_links("Пробелы [[ #12 ]] тоже ок"), vec![12]);
        assert_eq!(extract_note_links("Соседние [[#3]][[#4]]"), vec![3, 4]);
        assert_eq!(
            extract_note_links("Кириллица вокруг: мысль [[#5]] — продолжение."),
            vec![5]
        );
    }

    #[test]
    fn confidence_parses_and_labels() {
        assert_eq!("факт".parse::<Confidence>().unwrap(), Confidence::Fact);
        assert_eq!(
            "hypothesis".parse::<Confidence>().unwrap(),
            Confidence::Hypothesis
        );
        assert_eq!(
            "наблюдение".parse::<Confidence>().unwrap(),
            Confidence::Observation
        );
        assert_eq!(Confidence::Hypothesis.label(), "гипотеза");
        assert!("сомнение".parse::<Confidence>().is_err());
    }

    #[test]
    fn extract_typed_links_reads_relations() {
        assert_eq!(
            extract_typed_links("См. [[#1|подтверждает]] и [[#2]] и [[ #3 | выросло из ]]"),
            vec![
                TypedLink {
                    id: 1,
                    relation: Some("подтверждает".to_string())
                },
                TypedLink {
                    id: 2,
                    relation: None
                },
                TypedLink {
                    id: 3,
                    relation: Some("выросло из".to_string())
                },
            ]
        );
        assert_eq!(extract_note_links("[[#1|опровергает]] и [[#1]]"), vec![1]);
    }

    #[test]
    fn extract_note_links_ignores_malformed_and_zero() {
        assert!(extract_note_links("").is_empty());
        assert!(extract_note_links("[[1]] [[#]] [[#abc]] [[#0]] [[#-2]] [#3]").is_empty());
        assert!(extract_note_links("[[#7 и ещё").is_empty());
        assert_eq!(extract_note_links("[[#7]] и [[#7"), vec![7]);
        assert_eq!(
            extract_note_links("#12 — это заголовок, а не ссылка"),
            Vec::<i64>::new()
        );
    }
}
