//! Хранилище «Нити»: SQLite + FTS5.

use crate::backup;
use crate::error::{NitError, Result};
use crate::format::words_count;
use crate::model::{
    Confidence, Counts, ImportSummary, Kind, LinkRef, NewNote, Note, NoteFilter, RevisitItem,
    RevisitReason, Scope, SearchHit, Stats, TagCount, Thread, ThreadSummary, clean_name, clean_tag,
    extract_note_links, normalize_key, query_tokens,
};
use chrono::{DateTime, Local, SecondsFormat, Timelike, Utc};
use rusqlite::types::Value;
use rusqlite::{Connection, OptionalExtension, Row, TransactionBehavior, params, params_from_iter};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

const SCHEMA_VERSION: i64 = 6;

const SCHEMA_V1: &str = r#"
CREATE TABLE threads (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL UNIQUE,
    summary TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);

CREATE TABLE notes (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL,
    body TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'thought'
        CHECK (kind IN ('thought','decision','question','finding')),
    project TEXT,
    project_key TEXT,
    pinned INTEGER NOT NULL DEFAULT 0 CHECK (pinned IN (0,1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0,1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    visits INTEGER NOT NULL DEFAULT 0,
    last_visited_at TEXT
);

CREATE TABLE tags (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    name TEXT NOT NULL,
    name_key TEXT NOT NULL UNIQUE
);

CREATE TABLE note_tags (
    note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE,
    PRIMARY KEY (note_id, tag_id)
);

CREATE INDEX idx_notes_thread ON notes(thread_id);
CREATE INDEX idx_notes_created ON notes(created_at);
CREATE INDEX idx_notes_project ON notes(project_key);
CREATE INDEX idx_notes_last_visited ON notes(last_visited_at);

CREATE VIRTUAL TABLE notes_fts USING fts5(
    body,
    content='notes',
    content_rowid='id',
    tokenize='trigram'
);

CREATE TRIGGER notes_ai AFTER INSERT ON notes BEGIN
    INSERT INTO notes_fts(rowid, body) VALUES (new.id, new.body);
END;

CREATE TRIGGER notes_ad AFTER DELETE ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, body) VALUES('delete', old.id, old.body);
END;

CREATE TRIGGER notes_au AFTER UPDATE OF body ON notes BEGIN
    INSERT INTO notes_fts(notes_fts, rowid, body) VALUES('delete', old.id, old.body);
    INSERT INTO notes_fts(rowid, body) VALUES (new.id, new.body);
END;
"#;

const SCHEMA_V2: &str = r#"
CREATE TABLE note_links (
    from_note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE,
    to_note_id INTEGER NOT NULL,
    PRIMARY KEY (from_note_id, to_note_id)
);
CREATE INDEX idx_note_links_to ON note_links(to_note_id);
"#;

const NOTE_COLUMNS: &str = "n.id, n.body, n.kind, n.thread_id, th.name, n.project, n.pinned, \
     n.archived, n.created_at, n.updated_at, n.visits, n.last_visited_at, n.confidence, \
     n.context, n.why, n.about, n.uid";

const NOTE_SELECT: &str = "SELECT n.id, n.body, n.kind, n.thread_id, th.name, n.project, n.pinned, \
     n.archived, n.created_at, n.updated_at, n.visits, n.last_visited_at, n.confidence, \
     n.context, n.why, n.about, n.uid \
     FROM notes n LEFT JOIN threads th ON th.id = n.thread_id";

/// Запись журнала изменений уверенности.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfidenceChange {
    pub note_id: i64,
    pub old: Option<String>,
    pub new: String,
    pub changed_at: String,
}

/// Хранилище заметок.
pub struct Store {
    conn: Connection,
    backup_dir: Option<PathBuf>,
}

impl Store {
    /// Открыть (или создать) базу по пути.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::from_connection(conn)
    }

    /// Открыть базу и включить автоматические резервные копии в `backup_dir`:
    /// после каждого успешного изменения базы делается дневной снимок.
    /// Перед миграцией существующей базы на новую схему снимается уникальный
    /// страховочный снимок старой версии.
    pub fn open_with_backup(path: &Path, backup_dir: Option<&Path>) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        Self::from_connection_with_backup(conn, backup_dir.map(Path::to_path_buf))
    }

    /// Открыть базу в памяти (для тестов и экспериментов).
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory()?;
        Self::from_connection(conn)
    }

    fn from_connection(conn: Connection) -> Result<Self> {
        Self::from_connection_with_backup(conn, None)
    }

    fn from_connection_with_backup(
        mut conn: Connection,
        backup_dir: Option<PathBuf>,
    ) -> Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
        // WAL для файловых баз; для :memory: SQLite сам вернёт "memory".
        // Ошибку PRAGMA не глотаем: если режим не включился, сообщаем об этом.
        let journal_mode: String =
            conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !journal_mode.eq_ignore_ascii_case("wal") && !journal_mode.eq_ignore_ascii_case("memory")
        {
            eprintln!(
                "предупреждение: не удалось включить режим WAL (journal_mode={journal_mode})"
            );
        }
        // Все транзакции по умолчанию — IMMEDIATE: блокировка на запись берётся
        // в начале транзакции и ждёт busy_timeout, а не падает с SQLITE_BUSY
        // после чтения (важно для параллельных процессов `nit add`).
        conn.set_transaction_behavior(TransactionBehavior::Immediate);
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(NitError::Other(format!(
                "база создана более новой версией nit (схема {version}, поддерживается {SCHEMA_VERSION})"
            )));
        }
        let mut store = Self { conn, backup_dir };
        if version > 0 && version < SCHEMA_VERSION {
            store.backup_before_destructive();
        }
        Self::migrate(&mut store.conn)?;
        Ok(store)
    }

    /// Сделать дневной снимок после успешной записи. Ошибка резервной копии
    /// не должна отменять изменение: предупреждаем в stderr и продолжаем.
    fn backup_after_write(&self) {
        let Some(dir) = self.backup_dir.as_deref() else {
            return;
        };
        match backup::daily_snapshot(&self.conn, dir, Local::now()) {
            Ok(Some(_)) => {}
            Ok(None) => eprintln!(
                "предупреждение: резервная копия не сделана — каталог {} недоступен",
                dir.display()
            ),
            Err(err) => eprintln!("предупреждение: резервная копия не сделана: {err}"),
        }
    }

    /// Сделать уникальный страховочный снимок перед разрушающей операцией
    /// (`rm`, импорт, полное восстановление). Ошибка копии не отменяет операцию,
    /// но предупреждает пользователя.
    fn backup_before_destructive(&self) {
        let Some(dir) = self.backup_dir.as_deref() else {
            return;
        };
        match backup::safety_snapshot(&self.conn, dir, Local::now()) {
            Ok(Some(_)) => {}
            Ok(None) => eprintln!(
                "предупреждение: резервная копия не сделана — каталог {} недоступен",
                dir.display()
            ),
            Err(err) => eprintln!("предупреждение: резервная копия не сделана: {err}"),
        }
    }

    fn has_any_data(&self) -> Result<bool> {
        let value: i64 = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM notes) OR EXISTS(SELECT 1 FROM threads)",
            [],
            |row| row.get(0),
        )?;
        Ok(value != 0)
    }

    fn backup_before_destructive_if_needed(&self) -> Result<()> {
        if self.has_any_data()? {
            self.backup_before_destructive();
        }
        Ok(())
    }

    fn migrate(conn: &mut Connection) -> Result<()> {
        let version: i64 = conn.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(NitError::Other(format!(
                "база создана более новой версией nit (схема {version}, поддерживается {SCHEMA_VERSION})"
            )));
        }
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        // Миграция сериализуется IMMEDIATE-транзакцией: два процесса на новой
        // базе не должны одновременно создавать таблицы. Версию перепроверяем
        // под блокировкой — второй процесс увидит уже готовую схему.
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut version: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
        if version > SCHEMA_VERSION {
            return Err(NitError::Other(format!(
                "база создана более новой версией nit (схема {version}, поддерживается {SCHEMA_VERSION})"
            )));
        }
        if version == 0 {
            tx.execute_batch(SCHEMA_V1)?;
            version = 1;
            tx.pragma_update(None, "user_version", version)?;
        }
        if version < 2 {
            tx.execute_batch(SCHEMA_V2)?;
            backfill_links(&tx)?;
            version = 2;
            tx.pragma_update(None, "user_version", version)?;
        }
        if version < 3 {
            tx.execute_batch(
                "ALTER TABLE notes ADD COLUMN confidence TEXT NOT NULL DEFAULT 'fact';",
            )?;
            version = 3;
            tx.pragma_update(None, "user_version", version)?;
        }
        if version < 4 {
            tx.execute_batch(
                "ALTER TABLE notes ADD COLUMN context TEXT; \
                 ALTER TABLE notes ADD COLUMN why TEXT; \
                 ALTER TABLE notes ADD COLUMN about TEXT;",
            )?;
            version = 4;
            tx.pragma_update(None, "user_version", version)?;
        }
        if version < 5 {
            tx.execute_batch(
                "CREATE TABLE confidence_history ( \
                    id INTEGER PRIMARY KEY AUTOINCREMENT, \
                    note_id INTEGER NOT NULL REFERENCES notes(id) ON DELETE CASCADE, \
                    old_confidence TEXT, \
                    new_confidence TEXT NOT NULL, \
                    changed_at TEXT NOT NULL \
                 ); \
                 CREATE INDEX idx_confidence_history_note ON confidence_history(note_id);",
            )?;
            version = 5;
            tx.pragma_update(None, "user_version", version)?;
        }
        if version < 6 {
            tx.execute_batch("ALTER TABLE notes ADD COLUMN uid TEXT;")?;
            tx.execute(
                "UPDATE notes SET uid = lower(hex(randomblob(16))) WHERE uid IS NULL OR uid = ''",
                [],
            )?;
            tx.execute_batch("CREATE UNIQUE INDEX idx_notes_uid ON notes(uid);")?;
            version = 6;
            tx.pragma_update(None, "user_version", version)?;
        }
        tx.commit()?;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Заметки
    // ------------------------------------------------------------------

    /// Добавить заметку. Несуществующая нить создаётся автоматически.
    pub fn add_note(&mut self, new: &NewNote, now: DateTime<Utc>) -> Result<Note> {
        let body = validate_body(&new.body)?;
        let project = new
            .project
            .as_deref()
            .map(clean_name)
            .filter(|s| !s.is_empty());
        let project_key = project.as_deref().map(normalize_key);
        let tags = normalize_tags(&new.tags)?;

        let tx = self.conn.transaction()?;
        let thread_id = match new.thread.as_deref() {
            Some(name) => Some(ensure_thread_conn(&tx, name, now)?),
            None => None,
        };
        let clean_opt =
            |value: &Option<String>| value.as_deref().map(clean_name).filter(|s| !s.is_empty());
        let context = clean_opt(&new.context);
        let why = clean_opt(&new.why);
        let about = clean_opt(&new.about);
        let uid = new_uid(&tx)?;
        tx.execute(
            "INSERT INTO notes (thread_id, body, kind, project, project_key, pinned, created_at, updated_at, confidence, context, why, about, uid) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                thread_id,
                body,
                new.kind.as_str(),
                project,
                project_key,
                new.pinned as i64,
                ts(now),
                new.confidence.as_str(),
                context,
                why,
                about,
                uid,
            ],
        )?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
             VALUES (?1, NULL, ?2, ?3)",
            params![id, new.confidence.as_str(), ts(now)],
        )?;
        for tag in &tags {
            attach_tag(&tx, id, tag)?;
        }
        sync_links(&tx, id, &body)?;
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    /// Получить заметку по id (без отметки визита).
    pub fn get_note(&self, id: i64) -> Result<Note> {
        self.get_note_opt(id)?.ok_or(NitError::NoteNotFound(id))
    }

    fn get_note_opt(&self, id: i64) -> Result<Option<Note>> {
        fetch_note_conn(&self.conn, id)
    }

    /// Список заметок по фильтру.
    pub fn list_notes(&self, filter: &NoteFilter) -> Result<Vec<Note>> {
        let mut sql = format!("{NOTE_SELECT} WHERE 1=1");
        let mut params = Vec::new();
        self.push_note_filters(&mut sql, &mut params, "n", filter)?;
        sql.push_str(" ORDER BY n.pinned DESC, n.created_at DESC, n.id DESC");
        if let Some(limit) = filter.limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), note_from_row)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row?);
        }
        self.attach_tags_batch(&mut notes)?;
        Ok(notes)
    }

    /// Отметить визит: увеличить счётчик и записать время.
    pub fn mark_visited(&mut self, id: i64, now: DateTime<Utc>) -> Result<()> {
        let changed = self.conn.execute(
            "UPDATE notes SET visits = visits + 1, last_visited_at = ?1 WHERE id = ?2",
            params![ts(now), id],
        )?;
        if changed == 0 {
            return Err(NitError::NoteNotFound(id));
        }
        Ok(())
    }

    /// Получить заметку и отметить визит.
    pub fn show_note(&mut self, id: i64, now: DateTime<Utc>) -> Result<Note> {
        self.mark_visited(id, now)?;
        self.get_note(id)
    }

    /// Заменить текст заметки (и пересобрать её исходящие ссылки).
    pub fn update_body(&mut self, id: i64, body: &str, now: DateTime<Utc>) -> Result<Note> {
        let body = validate_body(body)?;
        let tx = self.conn.transaction()?;
        let changed = tx.execute(
            "UPDATE notes SET body = ?1, updated_at = ?2 WHERE id = ?3",
            params![body, ts(now), id],
        )?;
        if changed == 0 {
            return Err(NitError::NoteNotFound(id));
        }
        sync_links(&tx, id, &body)?;
        bump_thread_of_note(&tx, id, now)?;
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    /// Закрепить или открепить заметку.
    pub fn set_pinned(&mut self, id: i64, pinned: bool, now: DateTime<Utc>) -> Result<Note> {
        self.set_flag(id, "pinned", pinned, now)?;
        self.get_note(id)
    }

    /// Убрать заметку в архив или вернуть из архива.
    pub fn set_archived(&mut self, id: i64, archived: bool, now: DateTime<Utc>) -> Result<Note> {
        self.set_flag(id, "archived", archived, now)?;
        self.get_note(id)
    }

    fn set_flag(&mut self, id: i64, column: &str, value: bool, now: DateTime<Utc>) -> Result<()> {
        debug_assert!(column == "pinned" || column == "archived");
        let sql = format!("UPDATE notes SET {column} = ?1, updated_at = ?2 WHERE id = ?3");
        let changed = self
            .conn
            .execute(&sql, params![value as i64, ts(now), id])?;
        if changed == 0 {
            return Err(NitError::NoteNotFound(id));
        }
        self.backup_after_write();
        Ok(())
    }

    /// Слить нити и заметки из JSON-бэкапа или Markdown-экспорта в текущую базу.
    /// Повторный импорт пропускает уже существующие заметки (по `uid` или сигнатуре).
    /// В непустую базу заметки добавляются с новыми номерами, а ссылки `[[#ID]]`
    /// в импортируемом тексте переписываются по карте `old_id → new_id`; таким
    /// образом импорт не ломает связи и не указывает на чужие заметки.
    pub fn import_export(&mut self, threads: &[Thread], notes: &[Note]) -> Result<ImportSummary> {
        self.import_export_with_history(threads, notes, &[])
    }

    /// То же, что [`Store::import_export`], но с журналом уверенности из JSON v2.
    pub fn import_export_with_history(
        &mut self,
        threads: &[Thread],
        notes: &[Note],
        history: &[ConfidenceChange],
    ) -> Result<ImportSummary> {
        validate_history(history)?;
        let mut summary = ImportSummary::default();
        self.backup_before_destructive_if_needed()?;
        let tx = self.conn.transaction()?;
        let notes_empty: i64 = tx.query_row("SELECT COUNT(*) FROM notes", [], |row| row.get(0))?;
        let threads_empty: i64 =
            tx.query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?;
        let preserve_note_ids = notes_empty == 0;
        let preserve_thread_ids = threads_empty == 0;

        let mut used_thread_ids: HashSet<i64> = HashSet::new();
        for thread in threads {
            let clean = clean_name(&thread.name);
            if clean.is_empty() {
                continue;
            }
            let key = normalize_key(&clean);
            if thread_exists_conn(&tx, &key)? {
                continue;
            }
            if preserve_thread_ids && thread.id > 0 && !used_thread_ids.contains(&thread.id) {
                tx.execute(
                    "INSERT INTO threads (id, name, name_key, summary, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        thread.id,
                        clean,
                        key,
                        thread.summary.trim(),
                        ts(thread.created_at),
                        ts(thread.updated_at),
                    ],
                )?;
                used_thread_ids.insert(thread.id);
            } else {
                tx.execute(
                    "INSERT INTO threads (name, name_key, summary, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        clean,
                        key,
                        thread.summary.trim(),
                        ts(thread.created_at),
                        ts(thread.updated_at),
                    ],
                )?;
            }
            summary.threads_added += 1;
        }

        struct PendingImport {
            target_id: i64,
            body: String,
            confidence: Confidence,
            created_at: DateTime<Utc>,
        }
        let mut pending: Vec<PendingImport> = Vec::new();
        let mut id_map: HashMap<i64, i64> = HashMap::new();
        let mut added_map: HashMap<i64, i64> = HashMap::new();
        let mut used_source_ids: HashSet<i64> = HashSet::new();

        for note in notes {
            let body = validate_body(&note.body)?;
            let thread_id = import_thread_id(&tx, note, &mut summary)?;
            if let Some(existing_id) = find_duplicate_note(&tx, note, &body, thread_id)? {
                if note.id > 0 {
                    id_map.entry(note.id).or_insert(existing_id);
                }
                summary.notes_skipped += 1;
                continue;
            }
            let project = note
                .project
                .as_deref()
                .map(clean_name)
                .filter(|s| !s.is_empty());
            let project_key = project.as_deref().map(normalize_key);
            let last_visited = note.last_visited_at.map(ts);
            let uid = if note.uid.trim().is_empty() {
                new_uid(&tx)?
            } else {
                note.uid.trim().to_string()
            };
            let explicit_id = preserve_note_ids
                && note.id > 0
                && !used_source_ids.contains(&note.id)
                && !note_id_exists(&tx, note.id)?;
            let target_id = if explicit_id {
                tx.execute(
                    "INSERT INTO notes (id, thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        note.id,
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        last_visited,
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                note.id
            } else {
                tx.execute(
                    "INSERT INTO notes (thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        last_visited,
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                tx.last_insert_rowid()
            };
            if note.id > 0 {
                used_source_ids.insert(note.id);
                id_map.entry(note.id).or_insert(target_id);
                added_map.entry(note.id).or_insert(target_id);
            }
            let tags = normalize_tags(&note.tags)?;
            for tag in &tags {
                attach_tag(&tx, target_id, tag)?;
            }
            pending.push(PendingImport {
                target_id,
                body,
                confidence: note.confidence,
                created_at: note.created_at,
            });
            summary.notes_added += 1;
        }

        // Ссылки на отсутствующие в бэкапе заметки не должны случайно указывать
        // на чужие заметки с тем же номером в принимающей базе: если номер уже
        // занят — уводим ссылку на зарезервированный свободный номер. Если номер
        // свободен, оставляем его висячим, но поднимаем AUTOINCREMENT выше всех
        // упомянутых номеров, чтобы будущие заметки его не заняли.
        let mut referenced: Vec<i64> = Vec::new();
        for item in &pending {
            for target in extract_note_links(&item.body) {
                if !referenced.contains(&target) {
                    referenced.push(target);
                }
            }
        }
        let max_existing: i64 =
            tx.query_row("SELECT COALESCE(MAX(id), 0) FROM notes", [], |row| {
                row.get::<_, i64>(0)
            })?;
        let mut seq_floor = max_existing;
        let mut next_reserved = max_existing + 1;
        let mut reserved_used = false;
        for old_id in referenced {
            if id_map.contains_key(&old_id) {
                continue;
            }
            if note_id_exists(&tx, old_id)? {
                id_map.insert(old_id, next_reserved);
                seq_floor = seq_floor.max(next_reserved);
                next_reserved += 1;
                reserved_used = true;
            } else {
                seq_floor = seq_floor.max(old_id);
            }
        }
        if reserved_used || seq_floor > max_existing {
            reserve_autoincrement(&tx, "notes", seq_floor + 1)?;
        }

        for item in &pending {
            let rewritten = rewrite_link_ids(&item.body, &id_map);
            if rewritten != item.body {
                tx.execute(
                    "UPDATE notes SET body = ?1 WHERE id = ?2",
                    params![rewritten, item.target_id],
                )?;
            }
            sync_links(&tx, item.target_id, &rewritten)?;
        }

        let mut history_recorded: HashSet<i64> = HashSet::new();
        for change in history {
            let Some(target_id) = added_map.get(&change.note_id).copied() else {
                continue;
            };
            let old = change.old.as_deref().map(strict_confidence).transpose()?;
            let new = strict_confidence(&change.new)?;
            tx.execute(
                "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    target_id,
                    old.map(Confidence::as_str),
                    new.as_str(),
                    change.changed_at
                ],
            )?;
            history_recorded.insert(target_id);
        }
        for item in &pending {
            if !history_recorded.contains(&item.target_id) {
                tx.execute(
                    "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                     VALUES (?1, NULL, ?2, ?3)",
                    params![
                        item.target_id,
                        item.confidence.as_str(),
                        ts(item.created_at)
                    ],
                )?;
            }
        }

        tx.commit()?;
        if summary.notes_added > 0 || summary.threads_added > 0 {
            self.backup_after_write();
        }
        Ok(summary)
    }

    /// Полностью заменить содержимое базы данными JSON-бэкапа (восстановление).
    /// Перед очисткой делается страховочный снимок; номера, `uid`, теги, связи
    /// и журнал уверенности восстанавливаются один в один.
    pub fn restore_export(
        &mut self,
        threads: &[Thread],
        notes: &[Note],
        history: &[ConfidenceChange],
    ) -> Result<ImportSummary> {
        // Проверяем бэкап целиком до удаления текущих данных и до страховочного
        // снимка: повреждённый файл не должен трогать базу.
        validate_history(history)?;
        let mut seen_uids: HashSet<String> = HashSet::new();
        let mut seen_note_ids: HashSet<i64> = HashSet::new();
        for note in notes {
            validate_body(&note.body)?;
            let uid = note.uid.trim();
            if !uid.is_empty() && !seen_uids.insert(uid.to_string()) {
                return Err(NitError::Other(format!(
                    "повреждённый JSON-бэкап: повторяется uid заметки «{uid}»"
                )));
            }
            if note.id > 0 && !seen_note_ids.insert(note.id) {
                return Err(NitError::Other(format!(
                    "повреждённый JSON-бэкап: повторяется номер заметки #{}",
                    note.id
                )));
            }
            normalize_tags(&note.tags)?;
        }
        let mut seen_thread_names: HashSet<String> = HashSet::new();
        let mut seen_thread_ids: HashSet<i64> = HashSet::new();
        for thread in threads {
            let clean = clean_name(&thread.name);
            if clean.is_empty() {
                continue;
            }
            if !seen_thread_names.insert(normalize_key(&clean)) {
                return Err(NitError::Other(format!(
                    "повреждённый JSON-бэкап: повторяется нить «{clean}»"
                )));
            }
            if thread.id > 0 && !seen_thread_ids.insert(thread.id) {
                return Err(NitError::Other(format!(
                    "повреждённый JSON-бэкап: повторяется номер нити #{}",
                    thread.id
                )));
            }
        }

        let mut summary = ImportSummary::default();
        self.backup_before_destructive_if_needed()?;
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM note_links", [])?;
        tx.execute("DELETE FROM confidence_history", [])?;
        tx.execute("DELETE FROM note_tags", [])?;
        tx.execute("DELETE FROM notes", [])?;
        tx.execute("DELETE FROM threads", [])?;
        tx.execute("DELETE FROM tags", [])?;
        tx.execute(
            "DELETE FROM sqlite_sequence WHERE name IN ('notes','threads','tags','confidence_history')",
            [],
        )?;

        let mut used_thread_ids: HashSet<i64> = HashSet::new();
        for thread in threads {
            let clean = clean_name(&thread.name);
            if clean.is_empty() {
                continue;
            }
            let key = normalize_key(&clean);
            if thread_exists_conn(&tx, &key)? {
                continue;
            }
            if thread.id > 0 && !used_thread_ids.contains(&thread.id) {
                tx.execute(
                    "INSERT INTO threads (id, name, name_key, summary, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![
                        thread.id,
                        clean,
                        key,
                        thread.summary.trim(),
                        ts(thread.created_at),
                        ts(thread.updated_at),
                    ],
                )?;
                used_thread_ids.insert(thread.id);
            } else {
                tx.execute(
                    "INSERT INTO threads (name, name_key, summary, created_at, updated_at) \
                     VALUES (?1, ?2, ?3, ?4, ?5)",
                    params![
                        clean,
                        key,
                        thread.summary.trim(),
                        ts(thread.created_at),
                        ts(thread.updated_at),
                    ],
                )?;
            }
            summary.threads_added += 1;
        }

        struct RestoredNote {
            target_id: i64,
            body: String,
            confidence: Confidence,
            created_at: DateTime<Utc>,
        }
        let mut restored: Vec<RestoredNote> = Vec::new();
        let mut id_map: HashMap<i64, i64> = HashMap::new();
        let mut used_ids: HashSet<i64> = HashSet::new();
        for note in notes {
            let body = validate_body(&note.body)?;
            let thread_id = import_thread_id(&tx, note, &mut summary)?;
            let project = note
                .project
                .as_deref()
                .map(clean_name)
                .filter(|s| !s.is_empty());
            let project_key = project.as_deref().map(normalize_key);
            let uid = if note.uid.trim().is_empty() {
                new_uid(&tx)?
            } else {
                note.uid.trim().to_string()
            };
            let explicit_id = note.id > 0 && !used_ids.contains(&note.id);
            let target_id = if explicit_id {
                tx.execute(
                    "INSERT INTO notes (id, thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        note.id,
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        note.last_visited_at.map(ts),
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                note.id
            } else {
                tx.execute(
                    "INSERT INTO notes (thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        note.last_visited_at.map(ts),
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                tx.last_insert_rowid()
            };
            if note.id > 0 {
                used_ids.insert(note.id);
                id_map.entry(note.id).or_insert(target_id);
            }
            let tags = normalize_tags(&note.tags)?;
            for tag in &tags {
                attach_tag(&tx, target_id, tag)?;
            }
            restored.push(RestoredNote {
                target_id,
                body,
                confidence: note.confidence,
                created_at: note.created_at,
            });
            summary.notes_added += 1;
        }

        let mut seq_floor: i64 =
            tx.query_row("SELECT COALESCE(MAX(id), 0) FROM notes", [], |row| {
                row.get(0)
            })?;
        for item in &restored {
            for target in extract_note_links(&item.body) {
                if !id_map.contains_key(&target) {
                    seq_floor = seq_floor.max(target);
                }
            }
            let rewritten = rewrite_link_ids(&item.body, &id_map);
            if rewritten != item.body {
                tx.execute(
                    "UPDATE notes SET body = ?1 WHERE id = ?2",
                    params![rewritten, item.target_id],
                )?;
            }
            sync_links(&tx, item.target_id, &rewritten)?;
        }
        // Висячие ссылки на удалённые/будущие номера не должны «оживать»
        // после следующих добавлений заметок.
        reserve_autoincrement(&tx, "notes", seq_floor + 1)?;

        let mut history_recorded: HashSet<i64> = HashSet::new();
        for change in history {
            let Some(target_id) = id_map.get(&change.note_id).copied() else {
                continue;
            };
            let old = change.old.as_deref().map(strict_confidence).transpose()?;
            let new = strict_confidence(&change.new)?;
            tx.execute(
                "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    target_id,
                    old.map(Confidence::as_str),
                    new.as_str(),
                    change.changed_at
                ],
            )?;
            history_recorded.insert(target_id);
        }
        for item in &restored {
            if !history_recorded.contains(&item.target_id) {
                tx.execute(
                    "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                     VALUES (?1, NULL, ?2, ?3)",
                    params![
                        item.target_id,
                        item.confidence.as_str(),
                        ts(item.created_at)
                    ],
                )?;
            }
        }

        tx.commit()?;
        self.backup_after_write();
        Ok(summary)
    }

    /// Сменить уверенность заметки, записав переход в журнал `confidence_history`.
    pub fn set_confidence(
        &mut self,
        id: i64,
        confidence: Confidence,
        now: DateTime<Utc>,
    ) -> Result<Note> {
        let tx = self.conn.transaction()?;
        let old: String = tx
            .query_row("SELECT confidence FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(NitError::NoteNotFound(id))?;
        let old_confidence = strict_confidence(&old)?;
        let changed = old_confidence != confidence;
        if changed {
            tx.execute(
                "UPDATE notes SET confidence = ?1, updated_at = ?2 WHERE id = ?3",
                params![confidence.as_str(), ts(now), id],
            )?;
            tx.execute(
                "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, old.as_str(), confidence.as_str(), ts(now)],
            )?;
        }
        tx.commit()?;
        if changed {
            self.backup_after_write();
        }
        self.get_note(id)
    }

    /// Журнал изменений уверенности.
    pub fn confidence_history(&self) -> Result<Vec<ConfidenceChange>> {
        let mut stmt = self.conn.prepare(
            "SELECT note_id, old_confidence, new_confidence, changed_at \
             FROM confidence_history ORDER BY id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(ConfidenceChange {
                note_id: row.get(0)?,
                old: row.get(1)?,
                new: row.get(2)?,
                changed_at: row.get(3)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Получить заметку и обновить поля контекста/зачем/о чём (None — очистить).
    pub fn set_context_fields(
        &mut self,
        id: i64,
        context: Option<&str>,
        why: Option<&str>,
        about: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<Note> {
        let clean = |value: Option<&str>| value.map(clean_name).filter(|s| !s.is_empty());
        let changed = self.conn.execute(
            "UPDATE notes SET context = ?1, why = ?2, about = ?3, updated_at = ?4 WHERE id = ?5",
            params![clean(context), clean(why), clean(about), ts(now), id],
        )?;
        if changed == 0 {
            return Err(NitError::NoteNotFound(id));
        }
        self.backup_after_write();
        self.get_note(id)
    }

    /// Импорт/синхронизация заметок из Obsidian-vault.
    ///
    /// Совпадение ищется по постоянному `uid` (для старых vault без `uid` — по `id`).
    /// Если в frontmatter есть `sync_hash`, сравниваются три состояния: база,
    /// выгруженный снимок и файл vault. При двусторонних изменениях или устаревшем
    /// vault побеждает база, а заметка учитывается как конфликт (`notes_conflicts`).
    /// Перед импортом делается страховочный снимок базы.
    pub fn import_obsidian_notes(&mut self, notes: &[Note]) -> Result<ImportSummary> {
        let mut summary = ImportSummary::default();
        self.backup_before_destructive_if_needed()?;
        let tx = self.conn.transaction()?;
        let mut id_map: HashMap<i64, i64> = HashMap::new();
        let mut pending_links: Vec<(i64, String)> = Vec::new();

        for note in notes {
            let body = validate_body(&note.body)?;
            let tags = normalize_tags(&note.tags)?;
            let project = note
                .project
                .as_deref()
                .map(clean_name)
                .filter(|s| !s.is_empty());
            let project_key = project.as_deref().map(normalize_key);

            let mut existing_id: Option<i64> = None;
            if !note.uid.trim().is_empty() {
                existing_id = tx
                    .query_row(
                        "SELECT id FROM notes WHERE uid = ?1",
                        [note.uid.trim()],
                        |row| row.get(0),
                    )
                    .optional()?;
            }
            if existing_id.is_none() && note.uid.trim().is_empty() && note.id > 0 {
                // Legacy-vault без uid: считаем тот же id той же заметкой, только
                // если совпадает дата создания. Чужую заметку с тем же номером
                // не перезаписываем — добавляем как новую.
                let by_id: Option<(i64, String)> = tx
                    .query_row(
                        "SELECT id, created_at FROM notes WHERE id = ?1",
                        [note.id],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                if let Some((id, created_at)) = by_id
                    && parse_dt(&created_at)? == note.created_at
                {
                    existing_id = Some(id);
                }
            }
            if existing_id.is_none() {
                // Старый vault без uid и с чужим/сдвинутым номером: ищем ту же
                // заметку по сигнатуре, чтобы повторный импорт не плодил дубли.
                let dup_thread_id = match note.thread.as_deref() {
                    Some(name) => find_thread_id_conn(&tx, name)?,
                    None => None,
                };
                existing_id = find_duplicate_note(&tx, note, &body, dup_thread_id)?;
            }

            if let Some(existing_id) = existing_id {
                if note.id > 0 {
                    id_map.entry(note.id).or_insert(existing_id);
                }
                let existing = fetch_note_conn(&tx, existing_id)?
                    .ok_or(NitError::NoteNotFound(existing_id))?;
                let incoming_hash = note.content_hash();
                let db_hash = existing.content_hash();
                if incoming_hash == db_hash && !existing.uid.trim().is_empty() {
                    // Содержимое совпадает: повторный импорт не должен ничего
                    // переписывать (legacy-заметке без uid uid всё же назначим).
                    summary.notes_skipped += 1;
                    continue;
                }
                let can_update = match note.exported_hash.as_deref() {
                    // С sync_hash: vault можно применять, только если база
                    // осталась такой же, как при экспорте (иначе — двусторонний
                    // конфликт или устаревший vault, побеждает база).
                    Some(baseline) => db_hash == baseline,
                    None => {
                        if note.updated_at > existing.updated_at {
                            true
                        } else if note.updated_at < existing.updated_at {
                            // База менялась после экспорта старого vault (без
                            // sync_hash) — устаревший файл не затирает правки.
                            false
                        } else {
                            // Отметка времени та же: база после экспорта не
                            // менялась (любое изменение поднимает updated_at),
                            // значит отличие содержимого — правка в vault.
                            true
                        }
                    }
                };
                if !can_update {
                    summary.notes_conflicts += 1;
                    continue;
                }

                let thread_id = import_thread_id(&tx, note, &mut summary)?;
                let target_uid = if existing.uid.trim().is_empty() {
                    if note.uid.trim().is_empty() {
                        new_uid(&tx)?
                    } else {
                        note.uid.trim().to_string()
                    }
                } else {
                    existing.uid.clone()
                };
                // Если содержимое действительно изменилось, а vault не принёс
                // более свежую отметку времени (Obsidian её не обновляет), фиксируем
                // момент импорта: иначе устаревшая копия файла с тем же временем
                // могла бы потом перезаписать правку.
                let content_changed = note.content_hash() != existing.content_hash();
                let updated_at = if content_changed && note.updated_at <= existing.updated_at {
                    Utc::now()
                } else {
                    note.updated_at
                };
                tx.execute(
                    "UPDATE notes SET uid = ?1, thread_id = ?2, body = ?3, kind = ?4, \
                     project = ?5, project_key = ?6, pinned = ?7, archived = ?8, \
                     created_at = ?9, updated_at = ?10, confidence = ?11, context = ?12, \
                     why = ?13, about = ?14 WHERE id = ?15",
                    params![
                        target_uid,
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(updated_at),
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        existing_id,
                    ],
                )?;
                tx.execute("DELETE FROM note_tags WHERE note_id = ?1", [existing_id])?;
                for tag in &tags {
                    attach_tag(&tx, existing_id, tag)?;
                }
                cleanup_tags(&tx)?;
                if existing.confidence != note.confidence {
                    tx.execute(
                        "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                         VALUES (?1, ?2, ?3, ?4)",
                        params![
                            existing_id,
                            existing.confidence.as_str(),
                            note.confidence.as_str(),
                            ts(updated_at)
                        ],
                    )?;
                }
                pending_links.push((existing_id, body));
                summary.notes_updated += 1;
                continue;
            }

            // Новая для этой базы заметка.
            let thread_id = import_thread_id(&tx, note, &mut summary)?;
            let uid = if note.uid.trim().is_empty() {
                new_uid(&tx)?
            } else {
                note.uid.trim().to_string()
            };
            let explicit_id = note.id > 0 && !note_id_exists(&tx, note.id)?;
            let target_id = if explicit_id {
                tx.execute(
                    "INSERT INTO notes (id, thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17)",
                    params![
                        note.id,
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        note.last_visited_at.map(ts),
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                note.id
            } else {
                tx.execute(
                    "INSERT INTO notes (thread_id, body, kind, project, project_key, pinned, \
                     archived, created_at, updated_at, visits, last_visited_at, confidence, \
                     context, why, about, uid) \
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
                    params![
                        thread_id,
                        body,
                        note.kind.as_str(),
                        project,
                        project_key,
                        note.pinned as i64,
                        note.archived as i64,
                        ts(note.created_at),
                        ts(note.updated_at),
                        note.visits,
                        note.last_visited_at.map(ts),
                        note.confidence.as_str(),
                        note.context,
                        note.why,
                        note.about,
                        uid,
                    ],
                )?;
                tx.last_insert_rowid()
            };
            if note.id > 0 {
                id_map.entry(note.id).or_insert(target_id);
            }
            tx.execute(
                "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                 VALUES (?1, NULL, ?2, ?3)",
                params![target_id, note.confidence.as_str(), ts(note.created_at)],
            )?;
            for tag in &tags {
                attach_tag(&tx, target_id, tag)?;
            }
            pending_links.push((target_id, body));
            summary.notes_added += 1;
        }

        for (target_id, body) in pending_links {
            let rewritten = rewrite_link_ids(&body, &id_map);
            if rewritten != body {
                tx.execute(
                    "UPDATE notes SET body = ?1 WHERE id = ?2",
                    params![rewritten, target_id],
                )?;
            }
            sync_links(&tx, target_id, &rewritten)?;
        }

        tx.commit()?;
        if summary.notes_added > 0 || summary.notes_updated > 0 || summary.threads_added > 0 {
            self.backup_after_write();
        }
        Ok(summary)
    }

    /// Удалить заметку навсегда. Осиротевшие теги вычищаются.
    /// Входящие ссылки из других заметок сохраняются как висячие (`[[#ID]]`),
    /// чтобы не терять историю связей; перед удалением делается страховочный снимок.
    pub fn delete_note(&mut self, id: i64) -> Result<()> {
        let exists: Option<i64> = self
            .conn
            .query_row("SELECT id FROM notes WHERE id = ?1", [id], |row| row.get(0))
            .optional()?;
        if exists.is_none() {
            return Err(NitError::NoteNotFound(id));
        }
        self.backup_before_destructive();
        let tx = self.conn.transaction()?;
        let thread_id: Option<Option<i64>> = tx
            .query_row("SELECT thread_id FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?;
        let Some(thread_id) = thread_id else {
            return Err(NitError::NoteNotFound(id));
        };
        // Исходящие ссылки удалятся каскадом по from_note_id; входящие строки
        // note_links(to_note_id = id) принадлежат другим заметкам и остаются
        // висячими ссылками, как и ссылки на ещё не созданную заметку.
        tx.execute("DELETE FROM notes WHERE id = ?1", [id])?;
        cleanup_tags(&tx)?;
        if let Some(tid) = thread_id {
            touch_thread(&tx, tid, Utc::now())?;
        }
        tx.commit()?;
        self.backup_after_write();
        Ok(())
    }

    /// Перенести заметку в нить (`Some(name)`, создаётся при отсутствии) или в инбокс (`None`).
    pub fn move_note(&mut self, id: i64, thread: Option<&str>, now: DateTime<Utc>) -> Result<Note> {
        let tx = self.conn.transaction()?;
        let old_thread: Option<i64> = tx
            .query_row("SELECT thread_id FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?
            .ok_or(NitError::NoteNotFound(id))?;
        let new_thread = match thread {
            Some(name) => Some(ensure_thread_conn(&tx, name, now)?),
            None => None,
        };
        tx.execute(
            "UPDATE notes SET thread_id = ?1, updated_at = ?2 WHERE id = ?3",
            params![new_thread, ts(now), id],
        )?;
        if let Some(tid) = old_thread
            && Some(tid) != new_thread
        {
            touch_thread(&tx, tid, now)?;
        }
        if let Some(tid) = new_thread {
            touch_thread(&tx, tid, now)?;
        }
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    // ------------------------------------------------------------------
    // Теги
    // ------------------------------------------------------------------

    /// Заменить набор тегов заметки.
    pub fn replace_tags(&mut self, id: i64, tags: &[String], now: DateTime<Utc>) -> Result<Note> {
        let tags = normalize_tags(tags)?;
        let tx = self.conn.transaction()?;
        ensure_note_exists(&tx, id)?;
        tx.execute("DELETE FROM note_tags WHERE note_id = ?1", [id])?;
        for tag in &tags {
            attach_tag(&tx, id, tag)?;
        }
        cleanup_tags(&tx)?;
        tx.execute(
            "UPDATE notes SET updated_at = ?1 WHERE id = ?2",
            params![ts(now), id],
        )?;
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    /// Добавить теги к заметке.
    pub fn add_tags(&mut self, id: i64, tags: &[String], now: DateTime<Utc>) -> Result<Note> {
        let tags = normalize_tags(tags)?;
        let tx = self.conn.transaction()?;
        ensure_note_exists(&tx, id)?;
        for tag in &tags {
            attach_tag(&tx, id, tag)?;
        }
        tx.execute(
            "UPDATE notes SET updated_at = ?1 WHERE id = ?2",
            params![ts(now), id],
        )?;
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    /// Убрать теги с заметки.
    pub fn remove_tags(&mut self, id: i64, tags: &[String], now: DateTime<Utc>) -> Result<Note> {
        let keys: Vec<String> = tags
            .iter()
            .map(|t| clean_tag(t).map(|c| normalize_key(&c)))
            .collect::<Result<Vec<_>>>()?;
        let tx = self.conn.transaction()?;
        ensure_note_exists(&tx, id)?;
        for key in &keys {
            tx.execute(
                "DELETE FROM note_tags WHERE note_id = ?1 AND tag_id IN (SELECT id FROM tags WHERE name_key = ?2)",
                params![id, key],
            )?;
        }
        cleanup_tags(&tx)?;
        tx.execute(
            "UPDATE notes SET updated_at = ?1 WHERE id = ?2",
            params![ts(now), id],
        )?;
        tx.commit()?;
        self.backup_after_write();
        self.get_note(id)
    }

    /// Все теги активных заметок с количеством.
    pub fn list_tags(&self) -> Result<Vec<TagCount>> {
        let mut stmt = self.conn.prepare(
            "SELECT tg.name, COUNT(n.id) AS cnt \
             FROM tags tg \
             JOIN note_tags nt ON nt.tag_id = tg.id \
             JOIN notes n ON n.id = nt.note_id AND n.archived = 0 \
             GROUP BY tg.id \
             ORDER BY cnt DESC, tg.name_key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(TagCount {
                name: row.get(0)?,
                count: row.get(1)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    fn attach_tags_batch(&self, notes: &mut [Note]) -> Result<()> {
        if notes.is_empty() {
            return Ok(());
        }
        // Ограничиваем размер запроса: SQLite имеет лимит на число параметров.
        const CHUNK: usize = 500;
        let mut map: HashMap<i64, Vec<String>> = HashMap::new();
        for chunk in notes.chunks(CHUNK) {
            let placeholders = std::iter::repeat_n("?", chunk.len())
                .collect::<Vec<_>>()
                .join(",");
            let sql = format!(
                "SELECT nt.note_id, tg.name FROM note_tags nt \
                 JOIN tags tg ON tg.id = nt.tag_id \
                 WHERE nt.note_id IN ({placeholders}) \
                 ORDER BY nt.note_id ASC, tg.name_key ASC"
            );
            let mut stmt = self.conn.prepare(&sql)?;
            let ids: Vec<i64> = chunk.iter().map(|n| n.id).collect();
            let rows = stmt.query_map(params_from_iter(ids.iter()), |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (id, name) = row?;
                map.entry(id).or_default().push(name);
            }
        }
        for note in notes {
            note.tags = map.remove(&note.id).unwrap_or_default();
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Связи
    // ------------------------------------------------------------------

    /// Исходящие ссылки заметки: цели `[[#ID]]` из её текста.
    pub fn outgoing_links(&self, id: i64) -> Result<Vec<LinkRef>> {
        let source = self.get_note(id)?;
        let typed = crate::model::extract_typed_links(&source.body);
        let mut stmt = self.conn.prepare(
            "SELECT to_note_id FROM note_links WHERE from_note_id = ?1 ORDER BY to_note_id ASC",
        )?;
        let ids = stmt
            .query_map([id], |row| row.get::<_, i64>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut out = Vec::with_capacity(ids.len());
        for target in ids {
            let relation = typed
                .iter()
                .find(|link| link.id == target)
                .and_then(|link| link.relation.clone());
            out.push(LinkRef {
                id: target,
                note: self.get_note_opt(target)?,
                relation,
            });
        }
        Ok(out)
    }

    /// Входящие ссылки (обратные): заметки, в тексте которых есть `[[#id]]`.
    pub fn incoming_links(&self, id: i64) -> Result<Vec<Note>> {
        self.get_note(id)?;
        let sql = format!(
            "{NOTE_SELECT} JOIN note_links l ON l.from_note_id = n.id \
             WHERE l.to_note_id = ?1 ORDER BY n.created_at ASC, n.id ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([id], note_from_row)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row?);
        }
        self.attach_tags_batch(&mut notes)?;
        Ok(notes)
    }

    // ------------------------------------------------------------------
    // Нити
    // ------------------------------------------------------------------

    /// Создать нить. Имя уникально без учёта регистра (Unicode).
    pub fn create_thread(
        &mut self,
        name: &str,
        summary: &str,
        now: DateTime<Utc>,
    ) -> Result<Thread> {
        let clean = clean_name(name);
        if clean.is_empty() {
            return Err(NitError::EmptyThreadName);
        }
        let key = normalize_key(&clean);
        let summary = summary.trim();
        let tx = self.conn.transaction()?;
        if thread_exists_conn(&tx, &key)? {
            return Err(NitError::ThreadExists(clean));
        }
        tx.execute(
            "INSERT INTO threads (name, name_key, summary, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![clean, key, summary, ts(now)],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        self.backup_after_write();
        self.thread_by_id(id)
    }

    /// Найти нить по имени или `#ID`.
    pub fn get_thread(&self, key: &str) -> Result<Thread> {
        self.resolve_thread_id(key)?
            .map(|id| self.thread_by_id(id))
            .unwrap_or_else(|| Err(NitError::ThreadNotFound(key.to_string())))
    }

    fn thread_by_id(&self, id: i64) -> Result<Thread> {
        self.conn
            .query_row(
                "SELECT id, name, summary, created_at, updated_at FROM threads WHERE id = ?1",
                [id],
                thread_from_row,
            )
            .optional()?
            .ok_or_else(|| NitError::ThreadNotFound(format!("#{id}")))
    }

    fn resolve_thread_id(&self, key: &str) -> Result<Option<i64>> {
        let cleaned = clean_name(key);
        let name_key = normalize_key(&cleaned);
        let by_name: Option<i64> = self
            .conn
            .query_row(
                "SELECT id FROM threads WHERE name_key = ?1",
                [&name_key],
                |row| row.get(0),
            )
            .optional()?;
        if by_name.is_some() {
            return Ok(by_name);
        }
        let numeric = cleaned.trim_start_matches('#');
        if let Ok(id) = numeric.parse::<i64>() {
            let exists: Option<i64> = self
                .conn
                .query_row("SELECT id FROM threads WHERE id = ?1", [id], |row| {
                    row.get(0)
                })
                .optional()?;
            return Ok(exists);
        }
        Ok(None)
    }

    /// Все нити со счётчиками.
    pub fn list_threads(&self) -> Result<Vec<ThreadSummary>> {
        let mut stmt = self.conn.prepare(
            "SELECT t.id, t.name, t.summary, t.created_at, t.updated_at, \
                 (SELECT COUNT(*) FROM notes n WHERE n.thread_id = t.id AND n.archived = 0), \
                 (SELECT COUNT(*) FROM notes n WHERE n.thread_id = t.id AND n.archived = 1), \
                 (SELECT MAX(n.updated_at) FROM notes n WHERE n.thread_id = t.id) \
             FROM threads t ORDER BY t.name_key ASC",
        )?;
        let rows = stmt.query_map([], |row| {
            let last_note: Option<String> = row.get(7)?;
            Ok((
                thread_from_row(row)?,
                row.get::<_, i64>(5)?,
                row.get::<_, i64>(6)?,
                last_note,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (thread, note_count, archived_count, last_note) = row?;
            out.push(ThreadSummary {
                thread,
                note_count,
                archived_count,
                last_note_at: last_note.as_deref().map(parse_dt).transpose()?,
            });
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Поиск
    // ------------------------------------------------------------------

    /// Полнотекстовый поиск с учётом фильтров.
    pub fn search(
        &self,
        query: &str,
        filter: &NoteFilter,
        limit: Option<usize>,
    ) -> Result<Vec<SearchHit>> {
        let tokens = query_tokens(query);
        if tokens.is_empty() {
            return Err(NitError::EmptyQuery);
        }
        let all_long = tokens.iter().all(|t| t.chars().count() >= 3);
        if all_long {
            self.search_fts(&tokens, filter, limit)
        } else {
            self.search_short(&tokens, filter, limit)
        }
    }

    fn search_fts(
        &self,
        tokens: &[String],
        filter: &NoteFilter,
        limit: Option<usize>,
    ) -> Result<Vec<SearchHit>> {
        let match_expr = tokens
            .iter()
            .map(|t| format!("\"{}\"", t.replace('"', "\"\"")))
            .collect::<Vec<_>>()
            .join(" AND ");

        let mut sql = format!(
            "SELECT {NOTE_COLUMNS}, snippet(notes_fts, 0, '[', ']', '…', 32) AS snip \
             FROM notes_fts JOIN notes n ON n.id = notes_fts.rowid \
             LEFT JOIN threads th ON th.id = n.thread_id \
             WHERE notes_fts MATCH ?"
        );
        let mut params: Vec<Value> = vec![Value::Text(match_expr)];
        self.push_note_filters(&mut sql, &mut params, "n", filter)?;
        sql.push_str(" ORDER BY bm25(notes_fts), n.created_at DESC, n.id DESC");
        if let Some(limit) = limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(params.iter()), |row| {
            let note = note_from_row(row)?;
            let snip: String = row.get(17)?;
            Ok((note, snip))
        })?;
        let mut hits = Vec::new();
        for row in rows {
            let (note, snip) = row?;
            hits.push(SearchHit {
                note,
                snippet: crate::format::collapse_ws(&snip),
            });
        }
        let mut notes: Vec<Note> = hits.iter().map(|hit| hit.note.clone()).collect();
        self.attach_tags_batch(&mut notes)?;
        for (hit, note) in hits.iter_mut().zip(notes) {
            hit.note.tags = note.tags;
        }
        Ok(hits)
    }

    fn search_short(
        &self,
        tokens: &[String],
        filter: &NoteFilter,
        limit: Option<usize>,
    ) -> Result<Vec<SearchHit>> {
        let filter = NoteFilter {
            limit: None,
            ..filter.clone()
        };
        let notes = self.list_notes(&filter)?;
        let mut hits = Vec::new();
        for note in notes {
            let folded = note.body.to_lowercase();
            if tokens.iter().all(|t| folded.contains(t)) {
                let snippet = make_snippet(&note.body, tokens);
                hits.push(SearchHit { note, snippet });
                if let Some(limit) = limit
                    && hits.len() >= limit
                {
                    break;
                }
            }
        }
        Ok(hits)
    }

    fn push_note_filters(
        &self,
        sql: &mut String,
        params: &mut Vec<Value>,
        alias: &str,
        filter: &NoteFilter,
    ) -> Result<()> {
        match filter.scope {
            Scope::Active => sql.push_str(&format!(" AND {alias}.archived = 0")),
            Scope::Archived => sql.push_str(&format!(" AND {alias}.archived = 1")),
            Scope::All => {}
        }
        if let Some(thread) = &filter.thread {
            let tid = self
                .resolve_thread_id(thread)?
                .ok_or_else(|| NitError::ThreadNotFound(thread.clone()))?;
            sql.push_str(&format!(" AND {alias}.thread_id = ?"));
            params.push(Value::Integer(tid));
        }
        if let Some(tag) = &filter.tag {
            let key = normalize_key(&clean_tag(tag)?);
            sql.push_str(&format!(
                " AND EXISTS (SELECT 1 FROM note_tags nt JOIN tags tg ON tg.id = nt.tag_id \
                  WHERE nt.note_id = {alias}.id AND tg.name_key = ?)"
            ));
            params.push(Value::Text(key));
        }
        if let Some(project) = &filter.project {
            sql.push_str(&format!(" AND {alias}.project_key = ?"));
            params.push(Value::Text(normalize_key(project)));
        }
        if let Some(kind) = filter.kind {
            sql.push_str(&format!(" AND {alias}.kind = ?"));
            params.push(Value::Text(kind.as_str().to_string()));
        }
        if let Some(confidence) = filter.confidence {
            sql.push_str(&format!(" AND {alias}.confidence = ?"));
            params.push(Value::Text(confidence.as_str().to_string()));
        }
        if let Some(pinned) = filter.pinned {
            if pinned {
                sql.push_str(&format!(" AND {alias}.pinned = 1"));
            } else {
                sql.push_str(&format!(" AND {alias}.pinned = 0"));
            }
        }
        Ok(())
    }

    /// Все рёбра графа ссылок (from_note_id, to_note_id) — для аналитики.
    pub fn all_links(&self) -> Result<Vec<(i64, i64)>> {
        let mut stmt = self
            .conn
            .prepare("SELECT from_note_id, to_note_id FROM note_links")?;
        let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // ------------------------------------------------------------------
    // Перечитывание
    // ------------------------------------------------------------------

    /// Активные заметки в порядке «к которым давно не возвращались».
    pub fn revisit_candidates(&self, limit: Option<usize>) -> Result<Vec<Note>> {
        let mut sql = format!(
            "{NOTE_SELECT} WHERE n.archived = 0 \
             ORDER BY COALESCE(n.last_visited_at, '') ASC, n.created_at ASC, n.id ASC"
        );
        if let Some(limit) = limit {
            sql.push_str(&format!(" LIMIT {limit}"));
        }
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map([], note_from_row)?;
        let mut notes = Vec::new();
        for row in rows {
            notes.push(row?);
        }
        self.attach_tags_batch(&mut notes)?;
        Ok(notes)
    }

    /// Подробная очередь «Перечитать»: заметка и причина, почему стоит вернуться.
    /// Причина вычисляется до отметки визита.
    pub fn revisit_items(&mut self, limit: usize, now: DateTime<Utc>) -> Result<Vec<RevisitItem>> {
        let candidates = self.revisit_candidates(Some(limit))?;
        let mut out = Vec::with_capacity(candidates.len());
        for candidate in candidates {
            let reason =
                if candidate.kind == Kind::Question && !self.question_has_answer(candidate.id)? {
                    RevisitReason::UnansweredQuestion
                } else if candidate.visits == 0 {
                    RevisitReason::NeverVisited
                } else {
                    RevisitReason::NotVisitedLong
                };
            let note = self.show_note(candidate.id, now)?;
            out.push(RevisitItem { note, reason });
        }
        Ok(out)
    }

    /// Вопрос считается отвеченным, если на него ссылается решение или находка.
    fn question_has_answer(&self, id: i64) -> Result<bool> {
        let count: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM note_links l JOIN notes src ON src.id = l.from_note_id \
             WHERE l.to_note_id = ?1 AND src.kind IN ('decision', 'finding')",
            [id],
            |row| row.get(0),
        )?;
        Ok(count > 0)
    }

    /// Показать до `limit` самых «забытых» заметок и отметить их визит.
    pub fn revisit(&mut self, limit: usize, now: DateTime<Utc>) -> Result<Vec<Note>> {
        Ok(self
            .revisit_items(limit, now)?
            .into_iter()
            .map(|item| item.note)
            .collect())
    }

    // ------------------------------------------------------------------
    // Сводки
    // ------------------------------------------------------------------

    /// Счётчики для боковой панели TUI.
    pub fn counts(&self) -> Result<Counts> {
        let counts = self.conn.query_row(
            "SELECT \
                COALESCE(SUM(CASE WHEN archived = 0 THEN 1 ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN archived = 0 AND thread_id IS NULL THEN 1 ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN archived = 0 AND pinned = 1 THEN 1 ELSE 0 END), 0), \
                COALESCE(SUM(CASE WHEN archived = 1 THEN 1 ELSE 0 END), 0) \
             FROM notes",
            [],
            |row| {
                Ok(Counts {
                    active: row.get(0)?,
                    inbox: row.get(1)?,
                    pinned: row.get(2)?,
                    archived: row.get(3)?,
                })
            },
        )?;
        Ok(counts)
    }

    /// Статистика по всем заметкам.
    pub fn stats(&self, now: DateTime<Utc>) -> Result<Stats> {
        let counts = self.counts()?;
        let threads: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM threads", [], |row| row.get(0))?;
        let tags: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM tags", [], |row| row.get(0))?;
        let projects: i64 = self.conn.query_row(
            "SELECT COUNT(DISTINCT project_key) FROM notes WHERE project_key IS NOT NULL",
            [],
            |row| row.get(0),
        )?;

        let mut stmt = self
            .conn
            .prepare("SELECT body, kind, created_at FROM notes")?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?;

        let start_today = local_midnight_utc(now);
        let week_ago = now - chrono::Duration::days(7);
        let mut words = 0i64;
        let mut by_kind: Vec<(Kind, i64)> = Kind::ALL.iter().map(|k| (*k, 0)).collect();
        let mut notes_today = 0i64;
        let mut notes_week = 0i64;
        let mut oldest: Option<DateTime<Utc>> = None;
        let mut newest: Option<DateTime<Utc>> = None;

        for row in rows {
            let (body, kind_str, created_str) = row?;
            words += words_count(&body);
            if let Ok(kind) = kind_str.parse::<Kind>()
                && let Some(entry) = by_kind.iter_mut().find(|(k, _)| *k == kind)
            {
                entry.1 += 1;
            }
            let created = parse_dt(&created_str)?;
            if created >= start_today {
                notes_today += 1;
            }
            if created >= week_ago {
                notes_week += 1;
            }
            if oldest.is_none_or(|o| created < o) {
                oldest = Some(created);
            }
            if newest.is_none_or(|n| created > n) {
                newest = Some(created);
            }
        }

        Ok(Stats {
            notes_total: counts.active + counts.archived,
            notes_active: counts.active,
            notes_archived: counts.archived,
            notes_pinned: counts.pinned,
            threads,
            tags,
            projects,
            words,
            by_kind,
            notes_today,
            notes_week,
            oldest,
            newest,
        })
    }
}

// ----------------------------------------------------------------------
// Вспомогательные функции
// ----------------------------------------------------------------------

fn ts(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn parse_dt(s: &str) -> rusqlite::Result<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(s)
        .map(|d| d.with_timezone(&Utc))
        .map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
}

fn parse_kind(s: &str) -> rusqlite::Result<Kind> {
    s.parse::<Kind>().map_err(|_| {
        rusqlite::Error::InvalidColumnType(0, "kind".to_string(), rusqlite::types::Type::Text)
    })
}

fn note_from_row(row: &Row<'_>) -> rusqlite::Result<Note> {
    let kind_str: String = row.get(2)?;
    let pinned: i64 = row.get(6)?;
    let archived: i64 = row.get(7)?;
    let created_at = parse_dt(&row.get::<_, String>(8)?)?;
    let updated_at = parse_dt(&row.get::<_, String>(9)?)?;
    let last_visited: Option<String> = row.get(11)?;
    let confidence_str: String = row.get(12)?;
    Ok(Note {
        id: row.get(0)?,
        uid: row.get(16)?,
        body: row.get(1)?,
        kind: parse_kind(&kind_str)?,
        thread_id: row.get(3)?,
        thread: row.get(4)?,
        project: row.get(5)?,
        tags: Vec::new(),
        pinned: pinned != 0,
        archived: archived != 0,
        created_at,
        updated_at,
        visits: row.get(10)?,
        last_visited_at: last_visited.as_deref().map(parse_dt).transpose()?,
        confidence: parse_confidence_sql(&confidence_str)?,
        context: row.get(13)?,
        why: row.get(14)?,
        about: row.get(15)?,
        exported_hash: None,
    })
}

fn strict_confidence(s: &str) -> Result<Confidence> {
    s.parse::<Confidence>().map_err(|_| {
        NitError::Other(format!(
            "повреждённые данные: неизвестная уверенность «{s}» (допустимо: fact, hypothesis, observation)"
        ))
    })
}

/// Проверить журнал уверенности до записи: значения должны быть известны.
fn validate_history(history: &[ConfidenceChange]) -> Result<()> {
    for change in history {
        if let Some(old) = change.old.as_deref() {
            strict_confidence(old)?;
        }
        strict_confidence(&change.new)?;
    }
    Ok(())
}

fn find_thread_id_conn(conn: &Connection, name: &str) -> Result<Option<i64>> {
    let clean = clean_name(name);
    if clean.is_empty() {
        return Ok(None);
    }
    let key = normalize_key(&clean);
    Ok(conn
        .query_row(
            "SELECT id FROM threads WHERE name_key = ?1",
            [&key],
            |row| row.get::<_, i64>(0),
        )
        .optional()?)
}

fn parse_confidence_sql(s: &str) -> rusqlite::Result<Confidence> {
    strict_confidence(s).map_err(|err| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                err.to_string(),
            )),
        )
    })
}

fn new_uid(conn: &Connection) -> Result<String> {
    for _ in 0..16 {
        let uid: String =
            conn.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        if !note_uid_exists(conn, &uid)? {
            return Ok(uid);
        }
    }
    Err(NitError::Other(
        "не удалось сгенерировать уникальный uid заметки".into(),
    ))
}

fn note_uid_exists(conn: &Connection, uid: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT id FROM notes WHERE uid = ?1", [uid], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(found.is_some())
}

fn note_id_exists(conn: &Connection, id: i64) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT id FROM notes WHERE id = ?1", [id], |row| row.get(0))
        .optional()?;
    Ok(found.is_some())
}

fn thread_exists_conn(conn: &Connection, key: &str) -> Result<bool> {
    let found: Option<i64> = conn
        .query_row("SELECT id FROM threads WHERE name_key = ?1", [key], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(found.is_some())
}

fn bump_thread_of_note(conn: &Connection, note_id: i64, now: DateTime<Utc>) -> Result<()> {
    conn.execute(
        "UPDATE threads SET updated_at = ?1 WHERE id = (SELECT thread_id FROM notes WHERE id = ?2)",
        params![ts(now), note_id],
    )?;
    Ok(())
}

fn fetch_note_conn(conn: &Connection, id: i64) -> Result<Option<Note>> {
    let mut note = conn
        .query_row(
            &format!("{NOTE_SELECT} WHERE n.id = ?1"),
            [id],
            note_from_row,
        )
        .optional()?;
    if let Some(ref mut note) = note {
        note.tags = load_tags_conn(conn, note.id)?;
    }
    Ok(note)
}

fn load_tags_conn(conn: &Connection, note_id: i64) -> Result<Vec<String>> {
    let mut stmt = conn.prepare(
        "SELECT tg.name FROM tags tg \
         JOIN note_tags nt ON nt.tag_id = tg.id \
         WHERE nt.note_id = ?1 \
         ORDER BY tg.name_key ASC",
    )?;
    let rows = stmt.query_map([note_id], |row| row.get::<_, String>(0))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

fn import_thread_id(
    conn: &Connection,
    note: &Note,
    summary: &mut ImportSummary,
) -> Result<Option<i64>> {
    let Some(name) = note.thread.as_deref() else {
        return Ok(None);
    };
    let clean = clean_name(name);
    if clean.is_empty() {
        return Ok(None);
    }
    let key = normalize_key(&clean);
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM threads WHERE name_key = ?1",
            [&key],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(Some(id));
    }
    conn.execute(
        "INSERT INTO threads (name, name_key, summary, created_at, updated_at) \
         VALUES (?1, ?2, '', ?3, ?3)",
        params![clean, key, ts(note.created_at)],
    )?;
    summary.threads_added += 1;
    Ok(Some(conn.last_insert_rowid()))
}

/// Подставить/заменить числовые ID в ссылках `[[#ID]]` и `[[#ID|отношение]]`.
fn map_link_ids(body: &str, map: impl Fn(i64) -> Option<String>) -> String {
    let bytes = body.as_bytes();
    let mut out = String::with_capacity(body.len());
    let mut last = 0usize;
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'['
            && let Some((end, id, id_start, id_end)) = typed_link_at(body, i)
        {
            if let Some(replacement) = map(id) {
                out.push_str(&body[last..id_start]);
                out.push_str(&replacement);
                last = id_end;
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.push_str(&body[last..]);
    out
}

fn typed_link_at(body: &str, i: usize) -> Option<(usize, i64, usize, usize)> {
    let bytes = body.as_bytes();
    if i + 1 >= bytes.len() || bytes[i] != b'[' || bytes[i + 1] != b'[' {
        return None;
    }
    let mut j = i + 2;
    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
        j += 1;
    }
    if j >= bytes.len() || bytes[j] != b'#' {
        return None;
    }
    j += 1;
    let start = j;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j == start {
        return None;
    }
    let id: i64 = body[start..j].parse().ok().filter(|id| *id > 0)?;
    let mut k = j;
    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
        k += 1;
    }
    if k + 1 < bytes.len() && bytes[k] == b']' && bytes[k + 1] == b']' {
        return Some((k + 2, id, start, j));
    }
    if k < bytes.len() && bytes[k] == b'|' {
        let mut m = k + 1;
        while m + 1 < bytes.len() && !(bytes[m] == b']' && bytes[m + 1] == b']') {
            m += 1;
        }
        if m + 1 < bytes.len() && bytes[m] == b']' && bytes[m + 1] == b']' {
            return Some((m + 2, id, start, j));
        }
    }
    None
}

fn rewrite_link_ids(body: &str, ids: &HashMap<i64, i64>) -> String {
    map_link_ids(body, |id| {
        ids.get(&id)
            .copied()
            .filter(|new_id| *new_id > 0 && *new_id != id)
            .map(|new_id| new_id.to_string())
    })
}

/// Текст с обезличенными номерами ссылок — для сравнения дублей при импорте.
fn normalize_link_ids(body: &str) -> String {
    map_link_ids(body, |id| (id != 0).then(|| "0".to_string()))
}

fn find_duplicate_note(
    conn: &Connection,
    note: &Note,
    body: &str,
    thread_id: Option<i64>,
) -> Result<Option<i64>> {
    let uid = note.uid.trim();
    if !uid.is_empty()
        && let Some(id) = conn
            .query_row("SELECT id FROM notes WHERE uid = ?1", [uid], |row| {
                row.get::<_, i64>(0)
            })
            .optional()?
    {
        return Ok(Some(id));
    }
    if let Some(id) = conn
        .query_row(
            "SELECT id FROM notes WHERE body = ?1 AND kind = ?2 AND created_at = ?3 \
             AND thread_id IS ?4",
            params![body, note.kind.as_str(), ts(note.created_at), thread_id],
            |row| row.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(Some(id));
    }
    let normalized = normalize_link_ids(body);
    let mut stmt = conn.prepare(
        "SELECT id, body FROM notes WHERE kind = ?1 AND created_at = ?2 AND thread_id IS ?3",
    )?;
    let rows = stmt.query_map(
        params![note.kind.as_str(), ts(note.created_at), thread_id],
        |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
    )?;
    for row in rows {
        let (id, stored_body) = row?;
        if normalize_link_ids(&stored_body) == normalized {
            return Ok(Some(id));
        }
    }
    Ok(None)
}

fn reserve_autoincrement(conn: &Connection, table: &str, min_next: i64) -> Result<()> {
    let target = min_next - 1;
    let current: Option<i64> = conn
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = ?1",
            [table],
            |row| row.get(0),
        )
        .optional()?;
    match current {
        Some(seq) => {
            if seq < target {
                conn.execute(
                    "UPDATE sqlite_sequence SET seq = ?1 WHERE name = ?2",
                    params![target, table],
                )?;
            }
        }
        None => {
            conn.execute(
                "INSERT INTO sqlite_sequence (name, seq) VALUES (?1, ?2)",
                params![table, target],
            )?;
        }
    }
    Ok(())
}

fn thread_from_row(row: &Row<'_>) -> rusqlite::Result<Thread> {
    Ok(Thread {
        id: row.get(0)?,
        name: row.get(1)?,
        summary: row.get(2)?,
        created_at: parse_dt(&row.get::<_, String>(3)?)?,
        updated_at: parse_dt(&row.get::<_, String>(4)?)?,
    })
}

fn validate_body(body: &str) -> Result<String> {
    let trimmed = body.trim();
    if trimmed.is_empty() {
        return Err(NitError::EmptyNote);
    }
    Ok(trimmed.to_string())
}

fn normalize_tags(tags: &[String]) -> Result<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for raw in tags {
        let clean = clean_tag(raw)?;
        let key = normalize_key(&clean);
        if !seen.contains(&key) {
            seen.push(key);
            out.push(clean);
        }
    }
    Ok(out)
}

fn attach_tag(conn: &Connection, note_id: i64, tag: &str) -> Result<()> {
    let key = normalize_key(tag);
    let existing: Option<i64> = conn
        .query_row("SELECT id FROM tags WHERE name_key = ?1", [&key], |row| {
            row.get(0)
        })
        .optional()?;
    let tag_id = match existing {
        Some(id) => id,
        None => {
            conn.execute(
                "INSERT INTO tags (name, name_key) VALUES (?1, ?2)",
                params![tag, key],
            )?;
            conn.last_insert_rowid()
        }
    };
    conn.execute(
        "INSERT OR IGNORE INTO note_tags (note_id, tag_id) VALUES (?1, ?2)",
        params![note_id, tag_id],
    )?;
    Ok(())
}

fn cleanup_tags(conn: &Connection) -> Result<()> {
    conn.execute(
        "DELETE FROM tags WHERE NOT EXISTS (SELECT 1 FROM note_tags nt WHERE nt.tag_id = tags.id)",
        [],
    )?;
    Ok(())
}

/// Пересобрать исходящие ссылки заметки из её текста.
fn sync_links(conn: &Connection, from_id: i64, body: &str) -> Result<()> {
    conn.execute("DELETE FROM note_links WHERE from_note_id = ?1", [from_id])?;
    for target in extract_note_links(body) {
        if target == from_id {
            continue;
        }
        conn.execute(
            "INSERT OR IGNORE INTO note_links (from_note_id, to_note_id) VALUES (?1, ?2)",
            params![from_id, target],
        )?;
    }
    Ok(())
}

/// Заполнить `note_links` по текстам существующих заметок (миграция v1 → v2).
fn backfill_links(conn: &Connection) -> Result<()> {
    let mut stmt = conn.prepare("SELECT id, body FROM notes")?;
    let rows = stmt.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut pairs: Vec<(i64, i64)> = Vec::new();
    for row in rows {
        let (id, body) = row?;
        for target in extract_note_links(&body) {
            if target != id {
                pairs.push((id, target));
            }
        }
    }
    drop(stmt);
    for (from_id, to_id) in pairs {
        conn.execute(
            "INSERT OR IGNORE INTO note_links (from_note_id, to_note_id) VALUES (?1, ?2)",
            params![from_id, to_id],
        )?;
    }
    Ok(())
}

fn ensure_note_exists(conn: &Connection, id: i64) -> Result<()> {
    let found: Option<i64> = conn
        .query_row("SELECT id FROM notes WHERE id = ?1", [id], |row| row.get(0))
        .optional()?;
    if found.is_none() {
        return Err(NitError::NoteNotFound(id));
    }
    Ok(())
}

fn ensure_thread_conn(conn: &Connection, name: &str, now: DateTime<Utc>) -> Result<i64> {
    let clean = clean_name(name);
    if clean.is_empty() {
        return Err(NitError::EmptyThreadName);
    }
    let key = normalize_key(&clean);
    let existing: Option<i64> = conn
        .query_row(
            "SELECT id FROM threads WHERE name_key = ?1",
            [&key],
            |row| row.get(0),
        )
        .optional()?;
    if let Some(id) = existing {
        touch_thread(conn, id, now)?;
        return Ok(id);
    }
    conn.execute(
        "INSERT INTO threads (name, name_key, summary, created_at, updated_at) VALUES (?1, ?2, '', ?3, ?3)",
        params![clean, key, ts(now)],
    )?;
    Ok(conn.last_insert_rowid())
}

fn touch_thread(conn: &Connection, id: i64, now: DateTime<Utc>) -> Result<()> {
    conn.execute(
        "UPDATE threads SET updated_at = ?1 WHERE id = ?2",
        params![ts(now), id],
    )?;
    Ok(())
}

fn local_midnight_utc(now: DateTime<Utc>) -> DateTime<Utc> {
    let local = now.with_timezone(&Local);
    let naive = local
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .expect("полночь всегда существует");
    naive
        .and_local_timezone(Local)
        .single()
        .map(|dt| dt.with_timezone(&Utc))
        .unwrap_or_else(|| now - chrono::Duration::seconds(now.second() as i64))
}

/// Понизить регистр посимвольно (длина в символах сохраняется) — для сниппетов.
fn fold_chars(s: &str) -> Vec<char> {
    s.chars()
        .map(|c| c.to_lowercase().next().unwrap_or(c))
        .collect()
}

/// Сниппет для случая коротких токенов: `…текст [совпадение] текст…`.
fn make_snippet(body: &str, tokens: &[String]) -> String {
    let collapsed = crate::format::collapse_ws(body);
    let original: Vec<char> = collapsed.chars().collect();
    let folded = fold_chars(&collapsed);
    let folded_tokens: Vec<Vec<char>> = tokens.iter().map(|t| fold_chars(t)).collect();

    let mut found: Option<(usize, usize)> = None;
    'outer: for (i, _) in folded.iter().enumerate() {
        for token in &folded_tokens {
            if !token.is_empty()
                && folded.len() >= i + token.len()
                && folded[i..i + token.len()] == token[..]
            {
                found = Some((i, token.len()));
                break 'outer;
            }
        }
    }

    let Some((pos, len)) = found else {
        return crate::format::truncate_chars(&collapsed, 90);
    };

    let radius = 36usize;
    let start = pos.saturating_sub(radius);
    let end = (pos + len + radius).min(original.len());
    let mut out = String::new();
    if start > 0 {
        out.push('…');
    }
    out.extend(&original[start..pos]);
    out.push('[');
    out.extend(&original[pos..pos + len]);
    out.push(']');
    out.extend(&original[pos + len..end]);
    if end < original.len() {
        out.push('…');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::clean_tag;
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    fn add(store: &mut Store, body: &str, day: u32) -> Note {
        store
            .add_note(&NewNote::new(body), at(day, 12))
            .expect("заметка добавляется")
    }

    #[test]
    fn add_and_get_note() {
        let mut store = Store::open_in_memory().unwrap();
        let new = NewNote::new("  Первая мысль  ")
            .thread("Память")
            .project("Nit")
            .kind(Kind::Decision)
            .tags(["Память", "#память", "агенты"])
            .pinned(true);
        let note = store.add_note(&new, at(27, 15)).unwrap();
        assert_eq!(note.id, 1);
        assert_eq!(note.body, "Первая мысль");
        assert_eq!(note.thread.as_deref(), Some("Память"));
        assert_eq!(note.project.as_deref(), Some("Nit"));
        assert_eq!(note.kind, Kind::Decision);
        assert_eq!(note.tags, vec!["агенты", "Память"]);
        assert!(note.pinned);
        assert!(!note.archived);
        assert_eq!(note.created_at, at(27, 15));
        assert_eq!(note.visits, 0);
        assert!(note.last_visited_at.is_none());

        let loaded = store.get_note(1).unwrap();
        assert_eq!(loaded, note);
        assert_eq!(
            store.get_note(99).unwrap_err().to_string(),
            "заметка #99 не найдена"
        );
    }

    #[test]
    fn rejects_empty_note() {
        let mut store = Store::open_in_memory().unwrap();
        let err = store
            .add_note(&NewNote::new("   \n  "), at(27, 12))
            .unwrap_err();
        assert!(matches!(err, NitError::EmptyNote));
    }

    #[test]
    fn thread_is_created_and_reused_case_insensitively() {
        let mut store = Store::open_in_memory().unwrap();
        let a = store
            .add_note(&NewNote::new("раз").thread("Память"), at(27, 10))
            .unwrap();
        let b = store
            .add_note(&NewNote::new("два").thread("  память "), at(27, 11))
            .unwrap();
        assert_eq!(a.thread_id, b.thread_id);
        assert_eq!(b.thread.as_deref(), Some("Память"));
        let threads = store.list_threads().unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].note_count, 2);

        let err = store.create_thread("ПАМЯТЬ", "", at(27, 12)).unwrap_err();
        assert!(matches!(err, NitError::ThreadExists(_)));
        assert!(matches!(
            store.create_thread("   ", "", at(27, 12)).unwrap_err(),
            NitError::EmptyThreadName
        ));
    }

    #[test]
    fn get_thread_by_name_and_id() {
        let mut store = Store::open_in_memory().unwrap();
        let t = store
            .create_thread("Начало", "Первая нить", at(27, 10))
            .unwrap();
        assert_eq!(t.summary, "Первая нить");
        assert_eq!(store.get_thread("начало").unwrap().id, t.id);
        assert_eq!(store.get_thread("#1").unwrap().id, t.id);
        assert_eq!(store.get_thread("1").unwrap().id, t.id);
        assert!(matches!(
            store.get_thread("нет такой").unwrap_err(),
            NitError::ThreadNotFound(_)
        ));
    }

    #[test]
    fn list_filters_and_order() {
        let mut store = Store::open_in_memory().unwrap();
        let n1 = store
            .add_note(
                &NewNote::new("первая")
                    .thread("Работа")
                    .kind(Kind::Thought)
                    .tags(["тег1"]),
                at(25, 10),
            )
            .unwrap();
        let n2 = store
            .add_note(
                &NewNote::new("вторая")
                    .thread("Дом")
                    .project("Nit")
                    .kind(Kind::Question)
                    .pinned(true),
                at(26, 10),
            )
            .unwrap();
        let n3 = store
            .add_note(&NewNote::new("третья").tags(["тег1", "тег2"]), at(27, 10))
            .unwrap();

        let all = store.list_notes(&NoteFilter::active()).unwrap();
        // Закреплённая — первой, дальше по убыванию даты.
        assert_eq!(
            all.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![n2.id, n3.id, n1.id]
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    pinned: Some(true),
                    ..Default::default()
                })
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    thread: Some("работа".into()),
                    ..Default::default()
                })
                .unwrap()
                .iter()
                .map(|n| n.id)
                .collect::<Vec<_>>(),
            vec![n1.id]
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    tag: Some("#ТЕГ1".into()),
                    ..Default::default()
                })
                .unwrap()
                .len(),
            2
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    project: Some("nit".into()),
                    ..Default::default()
                })
                .unwrap()[0]
                .id,
            n2.id
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    kind: Some(Kind::Question),
                    ..Default::default()
                })
                .unwrap()[0]
                .id,
            n2.id
        );
        assert_eq!(
            store
                .list_notes(&NoteFilter {
                    limit: Some(2),
                    ..Default::default()
                })
                .unwrap()
                .len(),
            2
        );
        assert!(matches!(
            store.list_notes(&NoteFilter {
                thread: Some("нет".into()),
                ..Default::default()
            }),
            Err(NitError::ThreadNotFound(_))
        ));
    }

    #[test]
    fn archive_scope_and_flags() {
        let mut store = Store::open_in_memory().unwrap();
        let n = add(&mut store, "заметка", 27);
        assert!(store.set_pinned(n.id, true, at(27, 13)).unwrap().pinned);
        let archived = store.set_archived(n.id, true, at(27, 13)).unwrap();
        assert!(archived.archived);
        assert!(store.list_notes(&NoteFilter::active()).unwrap().is_empty());
        assert_eq!(store.list_notes(&NoteFilter::archived()).unwrap().len(), 1);
        assert_eq!(store.list_notes(&NoteFilter::all()).unwrap().len(), 1);
        assert_eq!(store.counts().unwrap().archived, 1);
        assert_eq!(store.counts().unwrap().active, 0);
        let restored = store.set_archived(n.id, false, at(27, 14)).unwrap();
        assert!(!restored.archived);
        assert!(matches!(
            store.set_pinned(99, true, at(27, 14)).unwrap_err(),
            NitError::NoteNotFound(99)
        ));
    }

    #[test]
    fn visits_are_tracked() {
        let mut store = Store::open_in_memory().unwrap();
        let n = add(&mut store, "заметка", 27);
        store.mark_visited(n.id, at(27, 13)).unwrap();
        store.mark_visited(n.id, at(27, 14)).unwrap();
        let shown = store.show_note(n.id, at(27, 15)).unwrap();
        assert_eq!(shown.visits, 3);
        assert_eq!(shown.last_visited_at, Some(at(27, 15)));
        assert!(matches!(
            store.mark_visited(42, at(27, 15)).unwrap_err(),
            NitError::NoteNotFound(42)
        ));
    }

    #[test]
    fn update_body_and_triggers() {
        let mut store = Store::open_in_memory().unwrap();
        let n = add(&mut store, "старый текст про память", 27);
        assert_eq!(
            store
                .search("память", &NoteFilter::active(), None)
                .unwrap()
                .len(),
            1
        );
        let updated = store
            .update_body(n.id, "новый текст про нить", at(27, 13))
            .unwrap();
        assert_eq!(updated.body, "новый текст про нить");
        assert_eq!(updated.created_at, n.created_at);
        assert_eq!(updated.updated_at, at(27, 13));
        assert!(
            store
                .search("память", &NoteFilter::active(), None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .search("нить", &NoteFilter::active(), None)
                .unwrap()
                .len(),
            1
        );
        assert!(matches!(
            store.update_body(n.id, "  ", at(27, 13)).unwrap_err(),
            NitError::EmptyNote
        ));
        assert!(matches!(
            store.update_body(99, "текст", at(27, 13)).unwrap_err(),
            NitError::NoteNotFound(99)
        ));
    }

    #[test]
    fn tags_operations_and_cleanup() {
        let mut store = Store::open_in_memory().unwrap();
        let n = add(&mut store, "заметка", 27);
        let with_tags = store
            .add_tags(n.id, &["Альфа".into(), "бета".into()], at(27, 13))
            .unwrap();
        assert_eq!(with_tags.tags, vec!["Альфа", "бета"]);
        let removed = store
            .remove_tags(n.id, &["альфа".into()], at(27, 14))
            .unwrap();
        assert_eq!(removed.tags, vec!["бета"]);
        let replaced = store
            .replace_tags(n.id, &["#гамма".into(), "Бета".into()], at(27, 15))
            .unwrap();
        // Написание уже существующего тега сохраняется («бета»).
        assert_eq!(replaced.tags, vec!["бета", "гамма"]);

        // Тег «альфа» больше не используется — вычищен.
        let tags = store.list_tags().unwrap();
        let names: Vec<_> = tags.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, vec!["бета", "гамма"]);
        assert!(tags.iter().all(|t| t.count == 1));

        assert_eq!(
            clean_tag("  ##Тег  с  пробелом ").unwrap(),
            "Тег с пробелом"
        );
        assert!(matches!(clean_tag(" # ").unwrap_err(), NitError::EmptyTag));
    }

    #[test]
    fn delete_note_cascades() {
        let mut store = Store::open_in_memory().unwrap();
        let n = store
            .add_note(
                &NewNote::new("удалить меня").thread("Т").tags(["тег"]),
                at(27, 10),
            )
            .unwrap();
        assert_eq!(store.list_tags().unwrap().len(), 1);
        store.delete_note(n.id).unwrap();
        assert!(matches!(
            store.get_note(n.id).unwrap_err(),
            NitError::NoteNotFound(_)
        ));
        assert!(store.list_tags().unwrap().is_empty());
        assert!(
            store
                .search("удалить", &NoteFilter::all(), None)
                .unwrap()
                .is_empty()
        );
        assert!(matches!(
            store.delete_note(n.id).unwrap_err(),
            NitError::NoteNotFound(_)
        ));
        // Нить остаётся, но пустая.
        let threads = store.list_threads().unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].note_count, 0);
    }

    #[test]
    fn move_note_between_threads_and_inbox() {
        let mut store = Store::open_in_memory().unwrap();
        let n = add(&mut store, "заметка", 27);
        assert!(n.thread_id.is_none());
        let moved = store.move_note(n.id, Some("Работа"), at(27, 13)).unwrap();
        assert_eq!(moved.thread.as_deref(), Some("Работа"));
        let moved2 = store.move_note(n.id, Some("Дом"), at(27, 14)).unwrap();
        assert_eq!(moved2.thread.as_deref(), Some("Дом"));
        assert_eq!(store.counts().unwrap().inbox, 0);
        let inbox = store.move_note(n.id, None, at(27, 15)).unwrap();
        assert!(inbox.thread_id.is_none());
        assert_eq!(store.counts().unwrap().inbox, 1);
        assert_eq!(store.list_threads().unwrap().len(), 2);
        assert!(matches!(
            store.move_note(99, None, at(27, 15)).unwrap_err(),
            NitError::NoteNotFound(99)
        ));
    }

    #[test]
    fn search_russian_case_insensitive_and_substring() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(
                &NewNote::new("Память — это умение возвращаться к важному.").thread("Память"),
                at(25, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("SQLite FTS5 отлично ищет подстроки."),
                at(26, 10),
            )
            .unwrap();
        let archived = store
            .add_note(&NewNote::new("Архивная заметка про память"), at(27, 10))
            .unwrap();
        store.set_archived(archived.id, true, at(27, 11)).unwrap();

        let hits = store.search("ПАМЯТЬ", &NoteFilter::active(), None).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].note.id, 1);
        assert!(hits[0].snippet.contains("[Память]"), "{}", hits[0].snippet);

        // Подстрока (не только целое слово).
        let hits = store.search("умение", &NoteFilter::active(), None).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[умение]"), "{}", hits[0].snippet);

        // Короткий токен (< 3 символов) уходит в fallback-поиск.
        let hits = store.search("ум", &NoteFilter::active(), None).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("[ум]"), "{}", hits[0].snippet);
        let hits = store.search("SQL", &NoteFilter::active(), None).unwrap();
        // «SQL» — 3 символа, FTS; находит SQLite.
        assert_eq!(hits.len(), 1);

        // AND по токенам.
        assert!(
            store
                .search("память возвращаться", &NoteFilter::active(), None)
                .unwrap()
                .len()
                == 1
        );
        assert!(
            store
                .search("память sqlite", &NoteFilter::active(), None)
                .unwrap()
                .is_empty()
        );

        // Архивные находятся только с Scope::Archived / All.
        assert!(
            store
                .search("архивная", &NoteFilter::active(), None)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            store
                .search("архивная", &NoteFilter::archived(), None)
                .unwrap()
                .len(),
            1
        );

        // Фильтры работают и в поиске.
        assert!(
            store
                .search(
                    "память",
                    &NoteFilter {
                        thread: Some("память".into()),
                        ..Default::default()
                    },
                    None
                )
                .unwrap()
                .len()
                == 1
        );
        assert!(
            store
                .search(
                    "память",
                    &NoteFilter {
                        kind: Some(Kind::Question),
                        ..Default::default()
                    },
                    None
                )
                .unwrap()
                .is_empty()
        );

        assert!(matches!(
            store
                .search("  !! ", &NoteFilter::active(), None)
                .unwrap_err(),
            NitError::EmptyQuery
        ));
        assert_eq!(
            store
                .search("память sqlite", &NoteFilter::active(), Some(0))
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn revisit_rotates_least_recently_visited() {
        let mut store = Store::open_in_memory().unwrap();
        let n1 = add(&mut store, "первая", 20);
        let n2 = add(&mut store, "вторая", 21);
        let n3 = add(&mut store, "третья", 22);

        let first = store.revisit(2, at(27, 10)).unwrap();
        assert_eq!(
            first.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![n1.id, n2.id]
        );
        assert_eq!(first[0].visits, 1);
        assert_eq!(first[0].last_visited_at, Some(at(27, 10)));

        let second = store.revisit(2, at(27, 11)).unwrap();
        assert_eq!(
            second.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![n3.id, n1.id]
        );

        let third = store.revisit(2, at(27, 12)).unwrap();
        assert_eq!(
            third.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![n2.id, n1.id]
        );

        assert!(store.revisit(0, at(27, 13)).unwrap().is_empty());
    }

    #[test]
    fn revisit_items_explain_reasons() {
        let mut store = Store::open_in_memory().unwrap();
        let question = store
            .add_note(
                &NewNote::new("Почему небо синее?").kind(Kind::Question),
                at(20, 10),
            )
            .unwrap();
        let answered = store
            .add_note(
                &NewNote::new("А этот вопрос отвечен?").kind(Kind::Question),
                at(21, 10),
            )
            .unwrap();
        let decision = store
            .add_note(
                &NewNote::new("Ответ: потому что рассеяние [[#2]]").kind(Kind::Decision),
                at(22, 10),
            )
            .unwrap();

        let items = store.revisit_items(10, at(27, 10)).unwrap();
        let find = |id: i64| {
            items
                .iter()
                .find(|item| item.note.id == id)
                .unwrap()
                .clone()
        };
        assert_eq!(find(question.id).reason, RevisitReason::UnansweredQuestion);
        assert_eq!(find(answered.id).reason, RevisitReason::NeverVisited);
        assert_eq!(find(decision.id).reason, RevisitReason::NeverVisited);

        // После визита отвеченный вопрос и решение получают причину «давно не возвращались»,
        // а вопрос без ответа остаётся вопросом без ответа.
        let items2 = store.revisit_items(10, at(27, 11)).unwrap();
        let find2 = |id: i64| {
            items2
                .iter()
                .find(|item| item.note.id == id)
                .unwrap()
                .clone()
        };
        assert_eq!(find2(question.id).reason, RevisitReason::UnansweredQuestion);
        assert_eq!(find2(answered.id).reason, RevisitReason::NotVisitedLong);
        assert_eq!(find2(decision.id).reason, RevisitReason::NotVisitedLong);
    }

    #[test]
    fn threads_summary_and_tags_counts() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(&NewNote::new("а").thread("Память").tags(["x"]), at(25, 10))
            .unwrap();
        store
            .add_note(
                &NewNote::new("б").thread("Память").tags(["x", "y"]),
                at(26, 10),
            )
            .unwrap();
        store
            .add_note(&NewNote::new("в").thread("Дом").tags(["y"]), at(27, 10))
            .unwrap();
        let n4 = store
            .add_note(&NewNote::new("г").thread("Дом"), at(27, 11))
            .unwrap();
        store.set_archived(n4.id, true, at(27, 12)).unwrap();

        let threads = store.list_threads().unwrap();
        assert_eq!(threads.len(), 2);
        let dom = threads.iter().find(|t| t.thread.name == "Дом").unwrap();
        assert_eq!(dom.note_count, 1);
        assert_eq!(dom.archived_count, 1);
        assert_eq!(dom.last_note_at, Some(at(27, 12)));

        let tags = store.list_tags().unwrap();
        assert_eq!(
            tags[0],
            TagCount {
                name: "x".into(),
                count: 2
            }
        );
        assert_eq!(
            tags[1],
            TagCount {
                name: "y".into(),
                count: 2
            }
        );

        let counts = store.counts().unwrap();
        assert_eq!(counts.active, 3);
        assert_eq!(counts.inbox, 0);
        assert_eq!(counts.archived, 1);
    }

    #[test]
    fn stats_counts_everything() {
        let mut store = Store::open_in_memory().unwrap();
        let now = Utc::now();
        store
            .add_note(
                &NewNote::new("одна две три")
                    .thread("Т")
                    .project("Nit")
                    .kind(Kind::Finding)
                    .tags(["a"]),
                now,
            )
            .unwrap();
        store
            .add_note(&NewNote::new("четыре").project("Rezka"), now)
            .unwrap();
        let n3 = store
            .add_note(&NewNote::new("пять"), now - chrono::Duration::days(30))
            .unwrap();
        store.set_archived(n3.id, true, now).unwrap();
        store.set_pinned(1, true, now).unwrap();

        let stats = store.stats(now).unwrap();
        assert_eq!(stats.notes_total, 3);
        assert_eq!(stats.notes_active, 2);
        assert_eq!(stats.notes_archived, 1);
        assert_eq!(stats.notes_pinned, 1);
        assert_eq!(stats.threads, 1);
        assert_eq!(stats.tags, 1);
        assert_eq!(stats.projects, 2);
        assert_eq!(stats.words, 5);
        assert_eq!(stats.notes_today, 2);
        assert_eq!(stats.notes_week, 2);
        assert_eq!(
            stats.by_kind,
            vec![
                (Kind::Thought, 2),
                (Kind::Decision, 0),
                (Kind::Question, 0),
                (Kind::Finding, 1),
            ]
        );
        assert!(stats.oldest.is_some());
        assert!(stats.newest.is_some());
    }

    #[test]
    fn links_and_backlinks_follow_bodies() {
        let mut store = Store::open_in_memory().unwrap();
        let n1 = add(&mut store, "Первая мысль", 20);
        let n2 = store
            .add_note(
                &NewNote::new(
                    "Ссылается на [[#1]], на будущую [[#3]] и снова [[#1]]; на себя [[#2]]",
                ),
                at(21, 12),
            )
            .unwrap();

        let outgoing = store.outgoing_links(n2.id).unwrap();
        assert_eq!(
            outgoing.iter().map(|link| link.id).collect::<Vec<_>>(),
            vec![n1.id, 3]
        );
        assert!(outgoing[0].note.is_some());
        assert!(outgoing[1].note.is_none(), "висячая ссылка хранится");

        let incoming = store.incoming_links(n1.id).unwrap();
        assert_eq!(
            incoming.iter().map(|note| note.id).collect::<Vec<_>>(),
            vec![n2.id]
        );
        assert!(store.incoming_links(n2.id).unwrap().is_empty());

        // Появилась заметка #3 — висячая ссылка разрешилась, а #3 ссылается обратно.
        let n3 = store
            .add_note(&NewNote::new("Третья, отвечает на [[#2]]"), at(22, 12))
            .unwrap();
        assert_eq!(n3.id, 3);
        let outgoing = store.outgoing_links(n2.id).unwrap();
        assert!(outgoing[1].note.is_some());
        let incoming = store.incoming_links(n2.id).unwrap();
        assert_eq!(
            incoming.iter().map(|note| note.id).collect::<Vec<_>>(),
            vec![n3.id]
        );

        // Изменение текста пересобирает исходящие ссылки.
        store
            .update_body(n2.id, "Теперь только [[#3]]", at(23, 12))
            .unwrap();
        let outgoing = store.outgoing_links(n2.id).unwrap();
        assert_eq!(
            outgoing.iter().map(|link| link.id).collect::<Vec<_>>(),
            vec![3]
        );
        assert!(store.incoming_links(n1.id).unwrap().is_empty());

        store.update_body(n2.id, "Без ссылок", at(24, 12)).unwrap();
        assert!(store.outgoing_links(n2.id).unwrap().is_empty());
        assert!(store.incoming_links(n3.id).unwrap().is_empty());

        // Удаление цели сохраняет входящие ссылки как висячие: текст `[[#3]]`
        // остаётся, поэтому связи не должны молча исчезать из индекса.
        let n4 = store
            .add_note(&NewNote::new("Ещё одна ссылка на [[#3]]"), at(25, 12))
            .unwrap();
        assert_eq!(store.incoming_links(n3.id).unwrap().len(), 1);
        store.delete_note(n3.id).unwrap();
        assert!(store.outgoing_links(n2.id).unwrap().is_empty());
        let outgoing4 = store.outgoing_links(n4.id).unwrap();
        assert_eq!(outgoing4.len(), 1);
        assert_eq!(outgoing4[0].id, 3);
        assert!(outgoing4[0].note.is_none());
        // Удаление источника убирает его исходящие ссылки каскадом.
        store.delete_note(n4.id).unwrap();
        assert!(store.outgoing_links(n4.id).is_err());
        let link_rows: i64 = store
            .conn
            .query_row("SELECT COUNT(*) FROM note_links", [], |row| row.get(0))
            .unwrap();
        assert_eq!(link_rows, 0);

        assert_eq!(
            store.outgoing_links(999).unwrap_err().to_string(),
            "заметка #999 не найдена"
        );
    }

    const LEGACY_SCHEMA: [&str; 6] = [
        include_str!("../tests/fixtures/legacy/v1.sql"),
        include_str!("../tests/fixtures/legacy/v2.sql"),
        include_str!("../tests/fixtures/legacy/v3.sql"),
        include_str!("../tests/fixtures/legacy/v4.sql"),
        include_str!("../tests/fixtures/legacy/v5.sql"),
        include_str!("../tests/fixtures/legacy/v6.sql"),
    ];

    #[test]
    fn legacy_schema_fixtures_migrate_from_every_version() {
        for start in 1..=6i64 {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join(format!("v{start}.db"));
            let backups = dir.path().join("backups");
            let created = ts(at(25, 10));
            {
                let conn = Connection::open(&path).unwrap();
                for script in &LEGACY_SCHEMA[..start as usize] {
                    conn.execute_batch(script).unwrap();
                }
                conn.execute(
                    "INSERT INTO threads (id, name, name_key, summary, created_at, updated_at) \
                     VALUES (1, 'Память', 'память', 'Старая нить', ?1, ?1)",
                    [&created],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO notes (id, thread_id, body, kind, created_at, updated_at) \
                     VALUES (1, 1, 'Старая заметка', 'thought', ?1, ?1)",
                    [&created],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO notes (id, thread_id, body, kind, archived, created_at, updated_at) \
                     VALUES (2, NULL, 'Вторая со ссылкой [[#1]]', 'question', 1, ?1, ?1)",
                    [&created],
                )
                .unwrap();
                conn.execute(
                    "INSERT INTO tags (id, name, name_key) VALUES (1, 'старое', 'старое')",
                    [],
                )
                .unwrap();
                conn.execute("INSERT INTO note_tags (note_id, tag_id) VALUES (1, 1)", [])
                    .unwrap();
                if start >= 2 {
                    conn.execute(
                        "INSERT INTO note_links (from_note_id, to_note_id) VALUES (2, 1)",
                        [],
                    )
                    .unwrap();
                }
                if start >= 3 {
                    conn.execute(
                        "UPDATE notes SET confidence = 'hypothesis' WHERE id = 1",
                        [],
                    )
                    .unwrap();
                }
                if start >= 4 {
                    conn.execute(
                        "UPDATE notes SET context = 'старый контекст', why = 'причина', about = 'тема' WHERE id = 1",
                        [],
                    )
                    .unwrap();
                }
                if start >= 5 {
                    conn.execute(
                        "INSERT INTO confidence_history (note_id, old_confidence, new_confidence, changed_at) \
                         VALUES (1, NULL, 'hypothesis', ?1)",
                        [&created],
                    )
                    .unwrap();
                }
                if start >= 6 {
                    conn.execute(
                        "UPDATE notes SET uid = CASE id WHEN 1 THEN 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa' ELSE 'bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb' END",
                        [],
                    )
                    .unwrap();
                }
                conn.pragma_update(None, "user_version", start).unwrap();
            }
            let store = Store::open_with_backup(&path, Some(&backups)).unwrap();
            let version: i64 = store
                .conn
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            assert_eq!(version, SCHEMA_VERSION, "старт v{start}");
            let n1 = store.get_note(1).unwrap();
            assert_eq!(n1.body, "Старая заметка");
            assert!(!n1.uid.is_empty(), "v{start}: uid должен быть заполнен");
            assert_eq!(n1.tags, vec!["старое"]);
            assert_eq!(
                n1.confidence,
                if start >= 3 {
                    Confidence::Hypothesis
                } else {
                    Confidence::Fact
                }
            );
            assert_eq!(
                n1.context.as_deref(),
                if start >= 4 {
                    Some("старый контекст")
                } else {
                    None
                }
            );
            let n2 = store.get_note(2).unwrap();
            assert!(n2.archived, "v{start}: архивный флаг сохраняется");
            assert!(!n2.uid.is_empty());
            let outgoing = store.outgoing_links(2).unwrap();
            assert_eq!(
                outgoing.iter().map(|l| l.id).collect::<Vec<_>>(),
                vec![1],
                "v{start}: ссылка сохранена"
            );
            if start >= 5 {
                assert_eq!(store.confidence_history().unwrap().len(), 1);
            }
            if start < SCHEMA_VERSION {
                let snapshots: Vec<_> = std::fs::read_dir(&backups)
                    .unwrap()
                    .map(|entry| entry.unwrap().path())
                    .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("db"))
                    .collect();
                assert_eq!(snapshots.len(), 1, "v{start}: страховочный снимок");
                let snap = Connection::open(&snapshots[0]).unwrap();
                let snap_version: i64 = snap
                    .pragma_query_value(None, "user_version", |row| row.get(0))
                    .unwrap();
                assert_eq!(snap_version, start);
            } else {
                assert!(!backups.exists(), "v{start}: миграции нет, снимок не нужен");
            }
        }
    }

    #[test]
    fn legacy_json_fixtures_import_and_restore() {
        let v1: crate::export::JsonExport =
            serde_json::from_str(include_str!("../tests/fixtures/legacy/export-v1.json")).unwrap();
        assert_eq!(v1.version, 1);
        assert!(v1.confidence_history.is_empty());
        let mut store = Store::open_in_memory().unwrap();
        let summary = store
            .import_export_with_history(&v1.threads, &v1.notes, &v1.confidence_history)
            .unwrap();
        assert_eq!(summary.notes_added, 2);
        let n1 = store.get_note(1).unwrap();
        assert_eq!(n1.body, "Первая заметка из JSON v1");
        assert!(!n1.uid.is_empty());
        assert_eq!(n1.confidence, Confidence::Fact);
        assert_eq!(store.outgoing_links(2).unwrap()[0].id, 1);
        assert_eq!(store.confidence_history().unwrap().len(), 2);

        let v2: crate::export::JsonExport =
            serde_json::from_str(include_str!("../tests/fixtures/legacy/export-v2.json")).unwrap();
        assert_eq!(v2.version, 2);
        assert_eq!(v2.confidence_history.len(), 3);
        let mut restored = Store::open_in_memory().unwrap();
        restored
            .add_note(&NewNote::new("Чужая"), at(20, 10))
            .unwrap();
        let summary = restored
            .restore_export(&v2.threads, &v2.notes, &v2.confidence_history)
            .unwrap();
        assert_eq!(summary.notes_added, 1);
        let n = restored.get_note(1).unwrap();
        assert_eq!(n.uid, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        assert_eq!(n.kind, Kind::Decision);
        assert_eq!(n.confidence, Confidence::Hypothesis);
        assert_eq!(n.context.as_deref(), Some("разбор аудита"));
        assert_eq!(n.why.as_deref(), Some("нужна устойчивость"));
        assert_eq!(n.about.as_deref(), Some("nit"));
        assert_eq!(
            restored.confidence_history().unwrap(),
            v2.confidence_history
        );
    }

    #[test]
    fn migrates_v1_links_from_existing_bodies() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nit.db");
        let now = ts(at(27, 10));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO notes (id, body, kind, created_at, updated_at) \
                 VALUES (1, 'Первая', 'thought', ?1, ?1)",
                [&now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO notes (id, body, kind, created_at, updated_at) \
                 VALUES (2, 'Продолжает [[#1]] и [[#7]]', 'thought', ?1, ?1)",
                [&now],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO notes (id, body, kind, created_at, updated_at) \
                 VALUES (3, 'На себя [[#3]]', 'thought', ?1, ?1)",
                [&now],
            )
            .unwrap();
        }

        let store = Store::open(&path).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        let old = store.get_note(1).unwrap();
        assert_eq!(old.confidence, Confidence::Fact);
        assert!(!old.uid.is_empty(), "миграция v6 должна заполнить uid");
        assert!(old.context.is_none() && old.why.is_none() && old.about.is_none());
        let outgoing = store.outgoing_links(2).unwrap();
        assert_eq!(
            outgoing.iter().map(|link| link.id).collect::<Vec<_>>(),
            vec![1, 7]
        );
        assert!(outgoing[0].note.is_some());
        assert!(outgoing[1].note.is_none());
        let incoming = store.incoming_links(1).unwrap();
        assert_eq!(
            incoming.iter().map(|note| note.id).collect::<Vec<_>>(),
            vec![2]
        );
        assert!(store.outgoing_links(3).unwrap().is_empty());
    }

    #[test]
    fn migration_with_backup_takes_safety_snapshot_before_upgrading() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nit.db");
        let backups = dir.path().join("backups");
        let now = ts(at(27, 10));
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(SCHEMA_V1).unwrap();
            conn.pragma_update(None, "user_version", 1).unwrap();
            conn.execute(
                "INSERT INTO notes (id, body, kind, created_at, updated_at) \
                 VALUES (1, 'Старая заметка', 'thought', ?1, ?1)",
                [&now],
            )
            .unwrap();
        }

        let store = Store::open_with_backup(&path, Some(&backups)).unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        assert_eq!(store.get_note(1).unwrap().body, "Старая заметка");

        let snapshots: Vec<_> = std::fs::read_dir(&backups)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|p| {
                let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                name.starts_with("nit-") && name.ends_with(".db")
            })
            .collect();
        assert_eq!(snapshots.len(), 1, "{snapshots:?}");
        let snapshot = Connection::open(&snapshots[0]).unwrap();
        let old_version: i64 = snapshot
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(old_version, 1);
        let old_body: String = snapshot
            .query_row("SELECT body FROM notes WHERE id = 1", [], |row| row.get(0))
            .unwrap();
        assert_eq!(old_body, "Старая заметка");
    }

    #[test]
    fn schema_version_is_set() {
        let store = Store::open_in_memory().unwrap();
        let version: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);
        // Повторное открытие не пытается пересоздать таблицы.
        let _store2 = Store::from_connection(store.conn).unwrap();
    }

    #[test]
    fn file_database_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested").join("nit.db");
        {
            let mut store = Store::open(&path).unwrap();
            store
                .add_note(&NewNote::new("в файле"), at(27, 10))
                .unwrap();
        }
        let store = Store::open(&path).unwrap();
        assert_eq!(store.list_notes(&NoteFilter::active()).unwrap().len(), 1);
        let mode: String = store
            .conn
            .query_row("PRAGMA journal_mode", [], |row| row.get(0))
            .unwrap();
        assert!(mode.eq_ignore_ascii_case("wal"), "journal_mode={mode}");
    }

    #[test]
    fn restore_export_preserves_identity_history_and_links() {
        let mut src = Store::open_in_memory().unwrap();
        src.create_thread("Память", "Линия", at(25, 9)).unwrap();
        let n1 = src
            .add_note(
                &NewNote::new("Первая [[#2]]")
                    .thread("Память")
                    .tags(["память"])
                    .confidence(Confidence::Hypothesis),
                at(25, 10),
            )
            .unwrap();
        let n2 = src
            .add_note(
                &NewNote::new("Вторая [[#1|подтверждает]] и [[#99]]").thread("Память"),
                at(26, 10),
            )
            .unwrap();
        let n3 = src
            .add_note(&NewNote::new("Временная"), at(26, 11))
            .unwrap();
        src.delete_note(n3.id).unwrap();
        src.mark_visited(n1.id, at(26, 12)).unwrap();
        src.set_confidence(n1.id, Confidence::Observation, at(27, 10))
            .unwrap();
        src.set_archived(n2.id, true, at(27, 11)).unwrap();
        let exported = crate::export::build_json_export(&src, at(27, 15)).unwrap();
        assert_eq!(exported.notes.len(), 2);
        assert_eq!(exported.confidence_history.len(), 3);

        let mut dst = Store::open_in_memory().unwrap();
        dst.add_note(&NewNote::new("Чужая"), at(20, 10)).unwrap();
        let summary = dst
            .restore_export(
                &exported.threads,
                &exported.notes,
                &exported.confidence_history,
            )
            .unwrap();
        assert_eq!(summary.notes_added, 2);
        assert!(dst.get_note(3).is_err());
        let r1 = dst.get_note(1).unwrap();
        assert_eq!(r1.uid, n1.uid);
        assert_eq!(r1.body, "Первая [[#2]]");
        assert_eq!(r1.tags, vec!["память"]);
        assert_eq!(r1.visits, 1);
        assert_eq!(r1.last_visited_at, Some(at(26, 12)));
        assert_eq!(r1.confidence, Confidence::Observation);
        let r2 = dst.get_note(2).unwrap();
        assert_eq!(r2.uid, n2.uid);
        assert!(r2.archived);
        let links = dst.outgoing_links(2).unwrap();
        assert_eq!(
            links.iter().map(|link| link.id).collect::<Vec<_>>(),
            vec![1, 99]
        );
        assert_eq!(links[0].relation.as_deref(), Some("подтверждает"));
        assert_eq!(dst.incoming_links(1).unwrap()[0].id, 2);
        assert_eq!(
            dst.confidence_history().unwrap(),
            exported.confidence_history
        );
        // Висячая ссылка на #99 не должна «оживать» при следующем добавлении.
        let next = dst.add_note(&NewNote::new("Новая"), at(28, 10)).unwrap();
        assert!(next.id >= 100, "id={}", next.id);
    }

    #[test]
    fn restore_rejects_corrupt_backup_without_touching_db() {
        let mut src = Store::open_in_memory().unwrap();
        src.add_note(&NewNote::new("Живая"), at(25, 10)).unwrap();
        let exported = crate::export::build_json_export(&src, at(27, 15)).unwrap();

        let mut dst = Store::open_in_memory().unwrap();
        dst.add_note(&NewNote::new("Не трогать"), at(26, 10))
            .unwrap();

        // Повтор uid.
        let mut dup_uid = exported.notes.clone();
        let mut clone = dup_uid[0].clone();
        clone.id = 2;
        dup_uid.push(clone);
        let err = dst
            .restore_export(&exported.threads, &dup_uid, &exported.confidence_history)
            .unwrap_err();
        assert!(err.to_string().contains("uid"), "{err}");

        // Повтор номера.
        let mut dup_id = exported.notes.clone();
        let mut clone = dup_id[0].clone();
        clone.uid = "another-uid".into();
        dup_id.push(clone);
        let err = dst
            .restore_export(&exported.threads, &dup_id, &exported.confidence_history)
            .unwrap_err();
        assert!(err.to_string().contains("номер заметки"), "{err}");

        // Неизвестная уверенность в журнале.
        let bad_history = vec![ConfidenceChange {
            note_id: 1,
            old: None,
            new: "maybe".into(),
            changed_at: "2026-12-27T15:00:00Z".into(),
        }];
        let err = dst
            .restore_export(&exported.threads, &exported.notes, &bad_history)
            .unwrap_err();
        assert!(err.to_string().contains("неизвестная уверенность"), "{err}");

        // Пустое тело.
        let mut empty_body = exported.notes.clone();
        empty_body[0].body = "   ".into();
        let err = dst
            .restore_export(&exported.threads, &empty_body, &exported.confidence_history)
            .unwrap_err();
        assert!(matches!(err, NitError::EmptyNote));

        // База не изменилась после всех неудачных попыток.
        let notes = dst.list_notes(&NoteFilter::all()).unwrap();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].body, "Не трогать");
    }

    #[test]
    fn import_merge_rewrites_links_and_reserves_dangling_ids() {
        let mut src = Store::open_in_memory().unwrap();
        let s1 = src
            .add_note(&NewNote::new("Первая").tags(["a"]), at(25, 10))
            .unwrap();
        let s2 = src
            .add_note(
                &NewNote::new("Ссылка на [[#1]], на [[#3]] и [[#99]]"),
                at(26, 10),
            )
            .unwrap();
        let s3 = src.add_note(&NewNote::new("Третья"), at(26, 11)).unwrap();
        src.set_confidence(s2.id, Confidence::Observation, at(27, 10))
            .unwrap();
        let exported = crate::export::build_json_export(&src, at(27, 15)).unwrap();
        assert_eq!(exported.confidence_history.len(), 4);

        let mut dst = Store::open_in_memory().unwrap();
        dst.add_note(&NewNote::new("Чужая заметка"), at(20, 10))
            .unwrap();
        let summary = dst
            .import_export_with_history(
                &exported.threads,
                &exported.notes,
                &exported.confidence_history,
            )
            .unwrap();
        assert_eq!(summary.notes_added, 3);
        assert_eq!(summary.notes_skipped, 0);
        // Чужая заметка не тронута и не перезаписана.
        assert_eq!(dst.get_note(1).unwrap().body, "Чужая заметка");
        let r1 = dst.get_note(2).unwrap();
        assert_eq!(r1.body, "Первая");
        assert_eq!(r1.uid, s1.uid);
        assert_eq!(r1.tags, vec!["a"]);
        let r2 = dst.get_note(3).unwrap();
        assert_eq!(r2.uid, s2.uid);
        assert_eq!(r2.body, "Ссылка на [[#2]], на [[#4]] и [[#99]]");
        let r3 = dst.get_note(4).unwrap();
        assert_eq!(r3.uid, s3.uid);
        let links = dst.outgoing_links(3).unwrap();
        assert_eq!(
            links.iter().map(|link| link.id).collect::<Vec<_>>(),
            vec![2, 4, 99]
        );
        assert!(links[0].note.is_some());
        assert!(links[1].note.is_some());
        assert!(links[2].note.is_none());
        let hist = dst.confidence_history().unwrap();
        // 1 запись у «Чужой заметки» + 4 импортированные.
        assert_eq!(hist.len(), 5);
        assert_eq!(
            hist.iter().filter(|h| h.note_id != 1).count(),
            4,
            "{hist:?}"
        );
        assert!(
            hist.iter()
                .any(|h| h.note_id == 3 && h.new == "observation")
        );
        // Номера зарезервированы: следующий INSERT не занимает #99.
        let next = dst.add_note(&NewNote::new("Новая"), at(28, 10)).unwrap();
        assert!(next.id >= 100, "id={}", next.id);

        // Повторный импорт идемпотентен.
        let again = dst
            .import_export_with_history(
                &exported.threads,
                &exported.notes,
                &exported.confidence_history,
            )
            .unwrap();
        assert_eq!(again.notes_added, 0);
        assert_eq!(again.notes_skipped, 3);
        assert_eq!(again.threads_added, 0);
        assert_eq!(
            dst.get_note(3).unwrap().body,
            "Ссылка на [[#2]], на [[#4]] и [[#99]]"
        );
        assert_eq!(dst.list_notes(&NoteFilter::all()).unwrap().len(), 5);
    }

    #[test]
    fn import_v1_without_uids_generates_them_and_history() {
        let mut src = Store::open_in_memory().unwrap();
        src.add_note(&NewNote::new("Первая"), at(25, 10)).unwrap();
        src.add_note(&NewNote::new("Вторая [[#1]]"), at(26, 10))
            .unwrap();
        let threads: Vec<Thread> = src
            .list_threads()
            .unwrap()
            .into_iter()
            .map(|summary| summary.thread)
            .collect();
        let mut notes = src.list_notes(&NoteFilter::all()).unwrap();
        for note in &mut notes {
            note.uid.clear();
        }
        let mut dst = Store::open_in_memory().unwrap();
        let summary = dst.import_export(&threads, &notes).unwrap();
        assert_eq!(summary.notes_added, 2);
        let restored = dst.list_notes(&NoteFilter::all()).unwrap();
        assert!(restored.iter().all(|n| !n.uid.is_empty()));
        assert_eq!(dst.get_note(2).unwrap().body, "Вторая [[#1]]");
        assert_eq!(dst.incoming_links(1).unwrap()[0].id, 2);
        assert_eq!(dst.confidence_history().unwrap().len(), 2);
    }

    #[test]
    fn obsidian_import_protects_db_and_applies_one_sided_edits() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_thread("Память", "", at(25, 9)).unwrap();
        let n1 = store
            .add_note(&NewNote::new("Исходная мысль").thread("Память"), at(25, 10))
            .unwrap();
        store
            .add_note(&NewNote::new("Ссылка [[#1]]"), at(26, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        crate::export::export_obsidian(&store, &vault, at(27, 15)).unwrap();
        let original = crate::export::parse_obsidian_vault(&vault, at(27, 16)).unwrap();
        assert_eq!(original.len(), 2);
        let p1 = original.iter().find(|n| n.id == 1).unwrap();
        assert_eq!(p1.uid, n1.uid);
        assert_eq!(
            p1.exported_hash.as_deref(),
            Some(n1.content_hash().as_str())
        );

        // 1. База изменена после экспорта, vault не трогали -> база побеждает.
        store.update_body(1, "Правка в базе", at(27, 16)).unwrap();
        let summary = store.import_obsidian_notes(&original).unwrap();
        assert_eq!(summary.notes_conflicts, 1);
        assert_eq!(store.get_note(1).unwrap().body, "Правка в базе");
        assert_eq!(store.get_note(2).unwrap().body, "Ссылка [[#1]]");

        // 2. Изменены и база, и vault -> конфликт, база побеждает.
        let mut both = original.clone();
        both.iter_mut().find(|n| n.id == 1).unwrap().body = "Правка в vault".into();
        let summary = store.import_obsidian_notes(&both).unwrap();
        assert_eq!(summary.notes_conflicts, 1);
        assert_eq!(store.get_note(1).unwrap().body, "Правка в базе");

        // 3. Свежий экспорт, правим только vault -> правка применяется.
        let vault2 = dir.path().join("vault2");
        crate::export::export_obsidian(&store, &vault2, at(27, 17)).unwrap();
        let mut fresh = crate::export::parse_obsidian_vault(&vault2, at(27, 18)).unwrap();
        let stale = fresh.clone();
        fresh.iter_mut().find(|n| n.id == 1).unwrap().body = "Правка в vault".into();
        let updated_before = store.get_note(1).unwrap().updated_at;
        let summary = store.import_obsidian_notes(&fresh).unwrap();
        assert_eq!(summary.notes_updated, 1);
        assert_eq!(summary.notes_skipped, 1);
        assert_eq!(summary.notes_conflicts, 0);
        let n = store.get_note(1).unwrap();
        assert_eq!(n.body, "Правка в vault");
        assert!(n.updated_at > updated_before);

        // Повторный импорт того же изменённого файла — уже без обновлений и конфликтов.
        let again = store.import_obsidian_notes(&fresh).unwrap();
        assert_eq!(again.notes_updated, 0);
        assert_eq!(again.notes_skipped, 2);
        assert_eq!(again.notes_conflicts, 0);

        // 4. После применённой правки старый файл vault уже не откатывает базу.
        let summary = store.import_obsidian_notes(&stale).unwrap();
        assert_eq!(summary.notes_conflicts, 1);
        assert_eq!(store.get_note(1).unwrap().body, "Правка в vault");

        // 5. Чужой vault с тем же id не затирает заметку базы, а добавляет свою;
        //    ссылки внутри импортированных заметок переписываются на новые номера.
        let mut foreign = Store::open_in_memory().unwrap();
        foreign
            .add_note(&NewNote::new("Чужая заметка"), at(20, 10))
            .unwrap();
        let summary = foreign.import_obsidian_notes(&stale).unwrap();
        assert_eq!(summary.notes_conflicts, 0);
        assert_eq!(summary.notes_added, 2);
        assert_eq!(foreign.get_note(1).unwrap().body, "Чужая заметка");
        assert_eq!(foreign.get_note(2).unwrap().body, "Правка в базе");
        assert_eq!(foreign.get_note(3).unwrap().body, "Ссылка [[#2]]");
    }

    #[test]
    fn obsidian_legacy_vault_without_uid_is_synced_without_duplicates() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(&NewNote::new("Мысль").thread("Т"), at(25, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let vault = dir.path().join("vault");
        crate::export::export_obsidian(&store, &vault, at(27, 15)).unwrap();
        let mut legacy = crate::export::parse_obsidian_vault(&vault, at(27, 16)).unwrap();
        for note in &mut legacy {
            note.uid.clear();
            note.exported_hash = None;
        }
        legacy[0].body = "Правка из старого vault".into();
        let summary = store.import_obsidian_notes(&legacy).unwrap();
        assert_eq!(summary.notes_updated, 1);
        assert_eq!(summary.notes_added, 0);
        let note = store.get_note(1).unwrap();
        assert_eq!(note.body, "Правка из старого vault");
        assert!(!note.uid.is_empty());

        // Повторный импорт того же старого файла ничего не меняет и не плодит дубль.
        let summary = store.import_obsidian_notes(&legacy).unwrap();
        assert_eq!(summary.notes_added, 0);
        assert_eq!(summary.notes_conflicts, 0);
        assert_eq!(summary.notes_skipped, 1);
        assert_eq!(store.get_note(1).unwrap().body, "Правка из старого vault");
        assert_eq!(store.list_notes(&NoteFilter::all()).unwrap().len(), 1);

        // А устаревшая копия с прежним текстом не откатывает правку.
        let mut stale = legacy.clone();
        stale[0].body = "Мысль".into();
        let summary = store.import_obsidian_notes(&stale).unwrap();
        assert_eq!(summary.notes_added, 0);
        assert_eq!(summary.notes_conflicts, 1);
        assert_eq!(store.get_note(1).unwrap().body, "Правка из старого vault");
    }

    #[test]
    fn corrupted_confidence_is_error_not_fact() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(&NewNote::new("Нормальная"), at(25, 10))
            .unwrap();
        store
            .conn
            .execute(
                "INSERT INTO notes (body, kind, created_at, updated_at, confidence, uid) \
                 VALUES ('Битая', 'thought', ?1, ?1, 'uncertain', lower(hex(randomblob(16))))",
                [ts(at(25, 11))],
            )
            .unwrap();
        let err = store.get_note(2).unwrap_err().to_string();
        assert!(err.contains("неизвестная уверенность"), "{err}");
        assert!(store.list_notes(&NoteFilter::all()).is_err());
    }
}
