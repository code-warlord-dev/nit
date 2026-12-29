//! Экспорт «Нити»: Markdown по нитям и полный JSON-бэкап.

use crate::error::Result;
use crate::format::{format_full, format_short, parse_full_local, plural_ru};
use crate::model::{Confidence, Kind, Note, NoteFilter, Scope, Thread};
use crate::store::{ConfidenceChange, Store};
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Write;
use std::path::Path;

/// Служебный список файлов прошлого Markdown-экспорта (скрытый файл в каталоге экспорта).
const EXPORT_MANIFEST: &str = ".nit-export.json";

/// Текущая версия формата JSON-бэкапа.
/// 1 — без uid и журнала уверенности; 2 — uid заметок и `confidence_history`.
pub const JSON_VERSION: u32 = 2;

/// Полный JSON-бэкап.
#[derive(Debug, Serialize, Deserialize)]
pub struct JsonExport {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub threads: Vec<Thread>,
    pub notes: Vec<Note>,
    #[serde(default)]
    pub confidence_history: Vec<ConfidenceChange>,
}

/// Атомарно записать файл: временный файл в том же каталоге, fsync и rename.
pub fn write_file_atomic(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    tmp.write_all(content)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path).map_err(|err| err.error)?;
    #[cfg(unix)]
    {
        if let Ok(dir) = fs::File::open(parent) {
            let _ = dir.sync_all();
        }
    }
    Ok(())
}

/// Что получилось после Markdown-экспорта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSummary {
    pub files: Vec<String>,
    pub notes: usize,
    pub threads: usize,
}

/// Что получилось после экспорта Obsidian-vault.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObsidianSummary {
    pub files: usize,
    pub notes: usize,
    pub threads: usize,
    pub canvas: String,
    /// Файлы заметок, которые не перезаписаны/не удалены, потому что в vault
    /// есть ещё не импортированные правки (содержимое расходится с `sync_hash`).
    pub conflicts: Vec<String>,
}

/// Собрать данные для JSON-бэкапа (включая архив).
pub fn build_json_export(store: &Store, now: DateTime<Utc>) -> Result<JsonExport> {
    let mut threads: Vec<Thread> = store
        .list_threads()?
        .into_iter()
        .map(|summary| summary.thread)
        .collect();
    threads.sort_by_key(|thread| thread.id);
    let mut notes = store.list_notes(&NoteFilter {
        scope: Scope::All,
        ..Default::default()
    })?;
    notes.sort_by_key(|n| n.id);
    let confidence_history = store.confidence_history()?;
    Ok(JsonExport {
        version: JSON_VERSION,
        exported_at: now,
        threads,
        notes,
        confidence_history,
    })
}

/// JSON-бэкап в виде красиво отформатированной строки.
pub fn render_json(store: &Store, now: DateTime<Utc>) -> Result<String> {
    let export = build_json_export(store, now)?;
    let mut text = serde_json::to_string_pretty(&export)?;
    text.push('\n');
    Ok(text)
}

/// Экспортировать активные заметки в Markdown-файлы по нитям.
pub fn export_markdown(
    store: &Store,
    out_dir: &Path,
    now: DateTime<Utc>,
) -> Result<MarkdownSummary> {
    let mut thread_summaries = store.list_threads()?;
    thread_summaries.sort_by_key(|summary| summary.thread.id);
    let mut notes = store.list_notes(&NoteFilter {
        scope: Scope::Active,
        ..Default::default()
    })?;
    notes.sort_by(|a, b| {
        a.created_at
            .cmp(&b.created_at)
            .then_with(|| a.id.cmp(&b.id))
    });

    fs::create_dir_all(out_dir)?;
    let previous_files = load_previous_export(out_dir);
    let mut files = Vec::new();
    let mut index = String::new();
    index.push_str("# Нить\n\n");
    let total_notes = notes.iter().filter(|n| !n.archived).count();
    index.push_str(&format!(
        "_Экспорт от {}. Заметок: {} · нитей: {}._\n\n",
        format_full(&now),
        total_notes,
        thread_summaries.len()
    ));

    let inbox_notes: Vec<&Note> = notes.iter().filter(|n| n.thread_id.is_none()).collect();
    let inbox_path = out_dir.join("00-без-нити.md");
    if !inbox_notes.is_empty() {
        let content = render_inbox(&inbox_notes, &now);
        write_file_atomic(&inbox_path, content.as_bytes())?;
        files.push("00-без-нити.md".to_string());
        index.push_str(&format!(
            "- [Без нити](00-без-нити.md) — {}\n",
            plural_ru(inbox_notes.len() as i64, "заметка", "заметки", "заметок")
        ));
    } else if inbox_path.exists() {
        // Файл остался от прошлого экспорта, а заметок без нити больше нет.
        fs::remove_file(&inbox_path)?;
    }

    for summary in &thread_summaries {
        let thread = &summary.thread;
        let file_name = format!("{:02}-{}.md", thread.id, slugify(&thread.name));
        let thread_notes: Vec<&Note> = notes
            .iter()
            .filter(|n| n.thread_id == Some(thread.id))
            .collect();
        let content = render_thread(thread, &thread_notes, &now);
        write_file_atomic(&out_dir.join(&file_name), content.as_bytes())?;
        files.push(file_name.clone());
        let suffix = if summary.archived_count > 0 {
            format!(
                " (+{} в архиве)",
                plural_ru(summary.archived_count, "заметка", "заметки", "заметок")
            )
        } else {
            String::new()
        };
        index.push_str(&format!(
            "- [{}]({}) — {}{}\n",
            thread.name,
            file_name,
            plural_ru(thread_notes.len() as i64, "заметка", "заметки", "заметок"),
            suffix
        ));
    }

    if thread_summaries.is_empty() && inbox_notes.is_empty() {
        index.push_str("_Пока пусто._\n");
    }

    index.push_str(
        "\n---\n\n_Сформировано командой `nit export` · Нить — личная память, которая переживает сессию._\n",
    );
    write_file_atomic(&out_dir.join("README.md"), index.as_bytes())?;
    files.insert(0, "README.md".to_string());

    // Убираем устаревшие файлы прошлого экспорта (например, от старой нити или БД),
    // но не трогаем чужие файлы в каталоге — только то, что сами записали в манифест.
    for old in previous_files {
        if files.contains(&old) || !is_safe_export_file(&old) {
            continue;
        }
        let path = out_dir.join(&old);
        if path.is_file() {
            fs::remove_file(&path)?;
        }
    }
    let manifest = serde_json::json!({ "version": 1, "files": files });
    let mut manifest_text = serde_json::to_string_pretty(&manifest)?;
    manifest_text.push('\n');
    write_file_atomic(&out_dir.join(EXPORT_MANIFEST), manifest_text.as_bytes())?;

    let active_threads = thread_summaries.iter().filter(|s| s.note_count > 0).count();
    Ok(MarkdownSummary {
        files,
        notes: total_notes,
        threads: active_threads,
    })
}

fn load_previous_export(out_dir: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(out_dir.join(EXPORT_MANIFEST)) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) else {
        return Vec::new();
    };
    value
        .get("files")
        .and_then(|v| v.as_array())
        .map(|items| {
            items
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Удалять можно только простое имя файла в каталоге экспорта (без путей и скрытых файлов).
fn is_safe_export_file(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('.')
        && Path::new(name).file_name().and_then(|part| part.to_str()) == Some(name)
}

fn yaml_escape(value: &str) -> String {
    format!(
        "\"{}\"",
        value
            .replace('\\', "\\\\")
            .replace('"', "\\\"")
            .replace('\n', "\\n")
    )
}

fn note_file_stem(note: &Note) -> String {
    let collapsed = crate::format::collapse_ws(&note.body);
    let slug = slugify(&collapsed);
    format!("{:04}-{}", note.id, slug)
}

/// Достаёт `id` из YAML-frontmatter файла заметки Obsidian-экспорта.
fn obsidian_frontmatter_id(content: &str) -> Option<i64> {
    let rest = content.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    rest[..end]
        .lines()
        .find_map(|line| line.strip_prefix("id: ")?.trim().parse().ok())
}

/// Файл заметки, уже лежащий в `notes/` vault'а.
struct ExistingObsidianNote {
    path: std::path::PathBuf,
    stem: String,
    /// Содержимое файла расходится с тем, что было выгружено/лежит в базе:
    /// значит, в vault есть непринятые правки, и такой файл трогать нельзя.
    dirty: bool,
}

/// Просканировать существующие файлы заметок и определить, какие из них
/// безопасно перезаписывать/удалять, а какие содержат правки из Obsidian.
fn scan_existing_obsidian_notes(
    notes_dir: &Path,
    db_hashes: &HashMap<i64, String>,
) -> Result<HashMap<i64, Vec<ExistingObsidianNote>>> {
    let mut out: HashMap<i64, Vec<ExistingObsidianNote>> = HashMap::new();
    for entry in fs::read_dir(notes_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(id) = obsidian_frontmatter_id(&content) else {
            continue;
        };
        if id <= 0 {
            continue;
        }
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or(file_name)
            .to_string();
        let parsed = parse_obsidian_note(&content, Utc::now());
        let dirty = match &parsed {
            Some(note) => {
                let vault_hash = note.content_hash();
                let matches_db = db_hashes.get(&id).is_some_and(|hash| *hash == vault_hash);
                match note.exported_hash.as_deref() {
                    // Есть sync_hash: чисто, если содержимое ровно то, что
                    // было выгружено, или если оно уже совпадает с базой
                    // (правку из vault успели импортировать).
                    Some(baseline) => vault_hash != baseline && !matches_db,
                    // Старый файл без sync_hash: чисто, только если его
                    // содержимое совпадает с текущей базой.
                    None => !matches_db,
                }
            }
            // Не смогли разобрать frontmatter — консервативно считаем
            // файл изменённым вручную и не трогаем.
            None => true,
        };
        out.entry(id)
            .or_default()
            .push(ExistingObsidianNote { path, stem, dirty });
    }
    for files in out.values_mut() {
        files.sort_by(|a, b| a.stem.cmp(&b.stem));
    }
    Ok(out)
}

/// Удаляет устаревшие файлы заметок с тем же `id` (например, после смены текста/slug).
/// Файлы с неимпортированными правками (`protected`) не трогает.
fn remove_stale_obsidian_note_files(
    notes_dir: &Path,
    current: &HashMap<i64, String>,
    protected: &HashSet<std::path::PathBuf>,
) -> Result<()> {
    for entry in fs::read_dir(notes_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        if protected.contains(&path) {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        let Some(id) = obsidian_frontmatter_id(&content) else {
            continue;
        };
        if !file_name.starts_with(&format!("{id:04}-")) {
            continue;
        }
        let expected = current.get(&id).map(|stem| format!("{stem}.md"));
        if expected.as_deref() != Some(file_name) {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

/// Удаляет устаревшие MOC-файлы нитей (переименованных/удалённых) и «Без нити»,
/// если в базе больше нет таких нитей. Чужие файлы не трогает: удаляются только
/// сгенерированные файлы с frontmatter `type: thread` / `type: inbox`.
fn remove_stale_thread_mocs(threads_dir: &Path, current: &HashSet<String>) -> Result<()> {
    for entry in fs::read_dir(threads_dir)? {
        let entry = entry?;
        let path = entry.path();
        if !path.is_file() || path.extension().and_then(|s| s.to_str()) != Some("md") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if current.contains(stem) {
            continue;
        }
        let Ok(content) = fs::read_to_string(&path) else {
            continue;
        };
        if content.starts_with("---\ntype: thread\n") || content.starts_with("---\ntype: inbox\n") {
            fs::remove_file(&path)?;
        }
    }
    Ok(())
}

fn rewrite_links_to_obsidian(body: &str, names: &HashMap<i64, String>) -> String {
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut last = 0usize;
    let mut i = 0usize;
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
                    let id_opt = body[start..j].parse::<i64>().ok().filter(|id| *id > 0);
                    let mut k = j;
                    while k < bytes.len() && bytes[k].is_ascii_whitespace() {
                        k += 1;
                    }
                    let mut relation: Option<String> = None;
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
                        } else {
                            i += 1;
                            continue;
                        }
                    }
                    if k + 1 < bytes.len()
                        && bytes[k] == b']'
                        && bytes[k + 1] == b']'
                        && let Some(id) = id_opt
                    {
                        out.push_str(&body[last..i]);
                        if let Some(name) = names.get(&id) {
                            match &relation {
                                Some(rel) => {
                                    out.push_str(&format!("[[{name}|#{id} · {rel}]]"));
                                }
                                None => out.push_str(&format!("[[{name}|#{id}]]")),
                            }
                        } else {
                            out.push_str(&format!("#{id} (пока нет)"));
                        }
                        i = k + 2;
                        last = i;
                        continue;
                    }
                }
            }
        }
        i += 1;
    }
    out.push_str(&body[last..]);
    out
}

/// Экспорт в Obsidian-vault: по заметке на файл, wikilinks, нити-MOC, README и `.canvas`.
pub fn export_obsidian(
    store: &Store,
    out_dir: &Path,
    now: DateTime<Utc>,
) -> Result<ObsidianSummary> {
    let mut thread_summaries = store.list_threads()?;
    thread_summaries.sort_by_key(|s| s.thread.id);
    let mut notes = store.list_notes(&NoteFilter {
        scope: Scope::All,
        ..Default::default()
    })?;
    notes.sort_by_key(|n| n.id);

    let notes_dir = out_dir.join("notes");
    let threads_dir = out_dir.join("threads");
    fs::create_dir_all(&notes_dir)?;
    fs::create_dir_all(&threads_dir)?;
    let score_map = crate::insights::scores(store, now)?;

    let mut note_names: HashMap<i64, String> = HashMap::new();
    for note in &notes {
        note_names.insert(note.id, note_file_stem(note));
    }

    // Защита неимпортированных правок vault: перед перезаписью проверяем,
    // совпадает ли содержимое файла с его sync_hash (или, для старых файлов
    // без sync_hash, с текущей базой). Если файл меняли в Obsidian и ещё не
    // импортировали, оставляем его как есть и сообщаем о конфликте.
    let db_hashes: HashMap<i64, String> = notes
        .iter()
        .map(|note| (note.id, note.content_hash()))
        .collect();
    let existing = scan_existing_obsidian_notes(&notes_dir, &db_hashes)?;
    let mut conflicts: Vec<String> = Vec::new();
    let mut protected: HashSet<std::path::PathBuf> = HashSet::new();

    for (id, files) in &existing {
        if !db_hashes.contains_key(id) {
            // Заметки в базе уже нет: удалять можно только чистые
            // сгенерированные файлы; всё, что меняли в vault, сохраняем.
            for file in files {
                if file.dirty {
                    protected.insert(file.path.clone());
                    conflicts.push(format!("notes/{}.md", file.stem));
                }
            }
        }
    }
    for note in &notes {
        let desired = note_names[&note.id].clone();
        if let Some(files) = existing.get(&note.id)
            && let Some(dirty_file) = files.iter().find(|file| file.dirty)
        {
            for file in files {
                protected.insert(file.path.clone());
            }
            let chosen = files
                .iter()
                .find(|file| file.stem == desired)
                .unwrap_or(dirty_file);
            note_names.insert(note.id, chosen.stem.clone());
            conflicts.push(format!("notes/{}.md", chosen.stem));
        }
    }
    let mut thread_names: HashMap<i64, String> = HashMap::new();
    for summary in &thread_summaries {
        let stem = format!("{:04}-{}", summary.thread.id, slugify(&summary.thread.name));
        thread_names.insert(summary.thread.id, stem);
    }
    let inbox_stem = "без-нити".to_string();
    let has_inbox = notes.iter().any(|n| n.thread_id.is_none());

    // Файлы заметок.
    for note in &notes {
        let stem = &note_names[&note.id];
        // Файл с правками из vault не перезаписываем (см. проверку выше).
        if existing
            .get(&note.id)
            .is_some_and(|files| files.iter().any(|file| file.dirty))
        {
            continue;
        }
        let mut md = String::new();
        md.push_str("---\n");
        md.push_str(&format!("id: {}\n", note.id));
        md.push_str(&format!("uid: {}\n", yaml_escape(&note.uid)));
        md.push_str(&format!("kind: {}\n", note.kind.as_str()));
        md.push_str(&format!("confidence: {}\n", note.confidence.as_str()));
        match &note.thread {
            Some(thread) => md.push_str(&format!("thread: {}\n", yaml_escape(thread))),
            None => md.push_str("thread: null\n"),
        }
        match &note.project {
            Some(project) => md.push_str(&format!("project: {}\n", yaml_escape(project))),
            None => md.push_str("project: null\n"),
        }
        for (key, value) in [
            ("context", note.context.as_deref()),
            ("why", note.why.as_deref()),
            ("about", note.about.as_deref()),
        ] {
            match value {
                Some(val) => md.push_str(&format!("{key}: {}\n", yaml_escape(val))),
                None => md.push_str(&format!("{key}: null\n")),
            }
        }
        // Служебные теги для графа Obsidian: вид, уверенность, архив + личные теги.
        let mut all_tags: Vec<String> = vec![format!("нить/{}", note.kind.label())];
        if note.confidence != Confidence::Fact {
            all_tags.push(format!("нить/{}", note.confidence.label()));
        }
        if note.archived {
            all_tags.push("нить/архив".to_string());
        }
        if let Some(project) = &note.project {
            all_tags.push(format!("проект/{}", slugify(project)));
        }
        if let Some(thread) = &note.thread {
            all_tags.push(format!("поток/{}", slugify(thread)));
        }
        for tag in &note.tags {
            if !all_tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
                all_tags.push(tag.clone());
            }
        }
        md.push_str("tags:\n");
        for tag in &all_tags {
            md.push_str(&format!("  - {}\n", yaml_escape(tag)));
        }
        md.push_str(&format!("pinned: {}\n", note.pinned));
        md.push_str(&format!("archived: {}\n", note.archived));
        md.push_str(&format!("created: {}\n", note.created_at.to_rfc3339()));
        md.push_str(&format!("updated: {}\n", note.updated_at.to_rfc3339()));
        md.push_str(&format!(
            "sync_hash: {}\n",
            yaml_escape(&note.content_hash())
        ));
        md.push_str(&format!("visits: {}\n", note.visits));
        if let Some(score) = score_map.get(&note.id) {
            md.push_str(&format!("reliability: {:.3}\n", score.reliability));
            md.push_str(&format!("support: {:.2}\n", score.support));
            md.push_str(&format!("contradict: {:.2}\n", score.contradict));
            match score.maturity {
                Some(maturity) => md.push_str(&format!("maturity: {:.3}\n", maturity)),
                None => md.push_str("maturity: null\n"),
            }
        }
        md.push_str("---\n\n");
        md.push_str(&format!("# #{} · {}\n\n", note.id, note.kind.label()));
        let mut meta: Vec<String> = vec![format_full(&note.created_at)];
        if note.confidence != Confidence::Fact {
            meta.push(format!("уверенность: {}", note.confidence.label()));
        }
        if let Some(thread) = &note.thread {
            if let Some(tstem) = note.thread_id.and_then(|tid| thread_names.get(&tid)) {
                meta.push(format!("нить: [[threads/{tstem}|{thread}]]"));
            } else {
                meta.push(format!("нить: {thread}"));
            }
        }
        if let Some(project) = &note.project {
            meta.push(format!("проект: {project}"));
        }
        if note.pinned {
            meta.push("★ закреплено".to_string());
        }
        if note.archived {
            meta.push("в архиве".to_string());
        }
        md.push_str(&meta.join(" · "));
        md.push_str("\n\n");
        md.push_str(&rewrite_links_to_obsidian(&note.body, &note_names));
        md.push('\n');
        write_file_atomic(&notes_dir.join(format!("{stem}.md")), md.as_bytes())?;
    }
    remove_stale_obsidian_note_files(&notes_dir, &note_names, &protected)?;

    // MOC-файлы нитей.
    let mut moc_bodies: HashMap<Option<i64>, String> = HashMap::new();
    let mut current_mocs: HashSet<String> = thread_names.values().cloned().collect();
    if has_inbox {
        current_mocs.insert(inbox_stem.clone());
    }
    for summary in &thread_summaries {
        let thread = &summary.thread;
        let stem = &thread_names[&thread.id];
        let thread_notes: Vec<&Note> = notes
            .iter()
            .filter(|n| n.thread_id == Some(thread.id))
            .collect();
        let mut md = String::new();
        md.push_str("---\n");
        md.push_str("type: thread\n");
        md.push_str(&format!("name: {}\n", yaml_escape(&thread.name)));
        if !thread.summary.is_empty() {
            md.push_str(&format!("summary: {}\n", yaml_escape(&thread.summary)));
        }
        md.push_str("---\n\n");
        md.push_str(&format!("# {}\n\n", thread.name));
        if !thread.summary.is_empty() {
            md.push_str(&format!("> {}\n\n", thread.summary));
        }
        md.push_str(&format!(
            "_Заметок: {} · обновлена {}._\n\n",
            thread_notes.len(),
            format_full(&thread.updated_at)
        ));
        for note in &thread_notes {
            let nstem = &note_names[&note.id];
            let archived = if note.archived {
                " · в архиве"
            } else {
                ""
            };
            md.push_str(&format!(
                "- [[notes/{nstem}|#{} · {} · {}]]{}\n",
                note.id,
                note.kind.label(),
                format_date_short(&note.created_at),
                archived
            ));
        }
        write_file_atomic(&threads_dir.join(format!("{stem}.md")), md.as_bytes())?;
        moc_bodies.insert(Some(thread.id), stem.clone());
    }
    if has_inbox {
        let inbox_notes: Vec<&Note> = notes.iter().filter(|n| n.thread_id.is_none()).collect();
        let mut md = String::new();
        md.push_str("---\n");
        md.push_str("type: inbox\n");
        md.push_str("name: \"Без нити\"\n");
        md.push_str("---\n\n# Без нити\n\n");
        for note in &inbox_notes {
            let nstem = &note_names[&note.id];
            let archived = if note.archived {
                " · в архиве"
            } else {
                ""
            };
            md.push_str(&format!(
                "- [[notes/{nstem}|#{} · {} · {}]]{}\n",
                note.id,
                note.kind.label(),
                format_date_short(&note.created_at),
                archived
            ));
        }
        write_file_atomic(&threads_dir.join(format!("{inbox_stem}.md")), md.as_bytes())?;
    }
    remove_stale_thread_mocs(&threads_dir, &current_mocs)?;

    // README / точка входа.
    let mut index = String::new();
    index.push_str("# Нить · Obsidian vault\n\n");
    index.push_str(&format!(
        "_Экспорт от {}. Заметок: {} · нитей: {}._\n\n",
        format_full(&now),
        notes.len(),
        thread_summaries.len()
    ));
    index.push_str("Откройте этот каталог в Obsidian как хранилище (vault): по заметке на файл, связи — wikilinks `[[…]]`, нити — MOC-файлы, карта — `.canvas`.\n\n");
    index.push_str("## Карта\n\n- [[Карта.canvas|Карта заметок]]\n\n## Нити\n\n");
    for summary in &thread_summaries {
        let stem = &thread_names[&summary.thread.id];
        index.push_str(&format!(
            "- [[threads/{stem}|{}]] — {}\n",
            summary.thread.name,
            plural_ru(
                summary.note_count + summary.archived_count,
                "заметка",
                "заметки",
                "заметок"
            )
        ));
    }
    if has_inbox {
        index.push_str(&format!(
            "- [[threads/{inbox_stem}|Без нити]] — {}\n",
            plural_ru(
                notes.iter().filter(|n| n.thread_id.is_none()).count() as i64,
                "заметка",
                "заметки",
                "заметок"
            )
        ));
    }
    write_file_atomic(&out_dir.join("README.md"), index.as_bytes())?;

    // Canvas-карта: нить → заметки, плюс рёбра-ссылки между заметками.
    let mut nodes: Vec<serde_json::Value> = Vec::new();
    let mut edges: Vec<serde_json::Value> = Vec::new();
    let mut y_cursor = 0i32;
    let mut edge_id = 0usize;
    let add_block = |thread_id: Option<i64>,
                     header_stem: &str,
                     block_notes: &[&Note],
                     y: &mut i32,
                     nodes: &mut Vec<serde_json::Value>,
                     edges: &mut Vec<serde_json::Value>,
                     edge_id: &mut usize| {
        let header_id = match thread_id {
            Some(tid) => format!("thread-{tid}"),
            None => "thread-inbox".to_string(),
        };
        let rows = block_notes.len().div_ceil(3).max(1);
        let height = rows as i32 * 220;
        nodes.push(serde_json::json!({
            "id": header_id.clone(),
            "type": "file",
            "file": format!("threads/{header_stem}.md"),
            "x": 0,
            "y": *y + 40,
            "width": 300,
            "height": 90,
            "color": "4"
        }));
        for (idx, note) in block_notes.iter().enumerate() {
            let col = (idx % 3) as i32;
            let row = (idx / 3) as i32;
            let nid = format!("note-{}", note.id);
            let stem = note_file_stem(note);
            nodes.push(serde_json::json!({
                "id": nid,
                "type": "file",
                "file": format!("notes/{stem}.md"),
                "x": 420 + col * 340,
                "y": *y + row * 220,
                "width": 300,
                "height": 150
            }));
            edges.push(serde_json::json!({
                "id": format!("edge-{}", *edge_id),
                "fromNode": header_id,
                "fromSide": "right",
                "toNode": nid,
                "toSide": "left",
                "label": "в нити"
            }));
            *edge_id += 1;
            for target in crate::model::extract_note_links(&note.body) {
                if target != note.id && note_names.contains_key(&target) {
                    edges.push(serde_json::json!({
                        "id": format!("edge-{}", *edge_id),
                        "fromNode": nid,
                        "fromSide": "right",
                        "toNode": format!("note-{target}"),
                        "toSide": "left",
                        "label": "ссылка"
                    }));
                    *edge_id += 1;
                }
            }
        }
        *y += height + 80;
    };
    if has_inbox {
        let inbox_notes: Vec<&Note> = notes.iter().filter(|n| n.thread_id.is_none()).collect();
        add_block(
            None,
            &inbox_stem,
            &inbox_notes,
            &mut y_cursor,
            &mut nodes,
            &mut edges,
            &mut edge_id,
        );
    }
    for summary in &thread_summaries {
        let thread_notes: Vec<&Note> = notes
            .iter()
            .filter(|n| n.thread_id == Some(summary.thread.id))
            .collect();
        if thread_notes.is_empty() {
            continue;
        }
        let stem = &moc_bodies[&Some(summary.thread.id)];
        add_block(
            Some(summary.thread.id),
            stem,
            &thread_notes,
            &mut y_cursor,
            &mut nodes,
            &mut edges,
            &mut edge_id,
        );
    }
    let canvas_name = "Карта.canvas";
    let canvas = serde_json::json!({ "nodes": nodes, "edges": edges });
    let mut canvas_text = serde_json::to_string_pretty(&canvas)?;
    canvas_text.push('\n');
    write_file_atomic(&out_dir.join(canvas_name), canvas_text.as_bytes())?;

    // Настройки Obsidian по умолчанию: если пользователь уже настроил vault — не трогаем.
    let obsidian_dir = out_dir.join(".obsidian");
    fs::create_dir_all(&obsidian_dir)?;
    let app_path = obsidian_dir.join("app.json");
    if !app_path.exists() {
        write_file_atomic(
            &app_path,
            b"{\n  \"strictLineBreaks\": false,\n  \"readableLineLength\": true,\n  \"showInlineTitle\": false,\n  \"newLinkFormat\": \"shortest\",\n  \"useMarkdownLinks\": false,\n  \"alwaysUpdateLinks\": true\n}\n",
        )?;
    }
    let graph_path = obsidian_dir.join("graph.json");
    if !graph_path.exists() {
        let graph = serde_json::json!({
            "collapse-filter": false,
            "search": "",
            "showTags": true,
            "showAttachments": false,
            "hideUnresolved": false,
            "showOrphans": true,
            "collapse-color-groups": false,
            "colorGroups": [
                {"query": "tag:#нить/решение", "color": {"a": 1, "rgb": 0xE0A04Fu32}},
                {"query": "tag:#нить/вопрос", "color": {"a": 1, "rgb": 0x5B8DEFu32}},
                {"query": "tag:#нить/находка", "color": {"a": 1, "rgb": 0x6FAF7Au32}},
                {"query": "tag:#нить/мысль", "color": {"a": 1, "rgb": 0x9AA4B2u32}},
                {"query": "tag:#нить/гипотеза", "color": {"a": 1, "rgb": 0xD96161u32}},
                {"query": "tag:#нить/наблюдение", "color": {"a": 1, "rgb": 0x9B7FC7u32}},
                {"query": "path:threads", "color": {"a": 1, "rgb": 0xD6B36Au32}}
            ],
            "collapse-display": false,
            "showArrow": true,
            "textFadeMultiplier": 0,
            "nodeSizeMultiplier": 1,
            "lineSizeMultiplier": 1,
            "collapse-forces": false,
            "centerStrength": 0.518713248970312,
            "repelStrength": 10,
            "linkStrength": 1,
            "linkDistance": 250,
            "scale": 1,
            "close": true
        });
        let mut graph_text = serde_json::to_string_pretty(&graph)?;
        graph_text.push('\n');
        write_file_atomic(&graph_path, graph_text.as_bytes())?;
    }

    // Шаблоны заметок Obsidian (создаются один раз, пользовательские не трогаем).
    let templates_dir = out_dir.join("Templates");
    fs::create_dir_all(&templates_dir)?;
    let template_path = templates_dir.join("Нить — заметка.md");
    if !template_path.exists() {
        write_file_atomic(
            &template_path,
            "---\nid: 0\nkind: thought\nconfidence: fact\nthread: null\nproject: null\ntags:\n  - нить/мысль\npinned: false\narchived: false\ncreated: {{date:YYYY-MM-DDTHH:mm:ssZ}}\nupdated: {{date:YYYY-MM-DDTHH:mm:ssZ}}\nvisits: 0\n---\n\n# #0 · мысль\n\n"
                .as_bytes(),
        )?;
    }
    let templates_cfg = obsidian_dir.join("templates.json");
    if !templates_cfg.exists() {
        write_file_atomic(
            &templates_cfg,
            b"{\n  \"folder\": \"Templates\",\n  \"dateFormat\": \"YYYY-MM-DD\",\n  \"timeFormat\": \"HH:mm\"\n}\n",
        )?;
    }

    // Дашборд с запросами Dataview (генерируемый файл, обновляется при экспорте).
    let dashboard_path = out_dir.join("Дашборд.md");
    let dashboard = "# Нить · Дашборд\n\n> Если установлен плагин Dataview, ниже — живые таблицы по заметкам; без него видны только заголовки.\n\n## Вопросы без ответа\n\n```dataview\nTABLE id, kind, thread, created\nFROM \"notes\"\nWHERE kind = \"question\"\nSORT created DESC\n```\n\n## Гипотезы и наблюдения (не факты)\n\n```dataview\nTABLE id, confidence, reliability, support, contradict, thread, project, created\nFROM \"notes\"\nWHERE confidence != \"fact\"\nSORT reliability DESC\n```\n\n## Доказательства и достоверность\n\n```dataview\nTABLE id, kind, confidence, reliability, support, contradict, maturity\nFROM \"notes\"\nWHERE kind = \"decision\" OR confidence != \"fact\"\nSORT reliability DESC\n```\n\n## Решения\n\n```dataview\nTABLE id, confidence, reliability, maturity, thread, project, created\nFROM \"notes\"\nWHERE kind = \"decision\"\nSORT maturity DESC\n```\n\n## Последние заметки\n\n```dataview\nTABLE id, kind, confidence, thread, project, created\nFROM \"notes\"\nSORT created DESC\nLIMIT 20\n```\n\n## По проектам\n\n```dataview\nTABLE length(rows) AS \"Заметок\"\nFROM \"notes\"\nGROUP BY project\n```\n";
    write_file_atomic(&dashboard_path, dashboard.as_bytes())?;

    let files = notes.len() + thread_summaries.len() + usize::from(has_inbox) + 3;
    conflicts.sort();
    conflicts.dedup();
    Ok(ObsidianSummary {
        files,
        notes: notes.len(),
        threads: thread_summaries.len(),
        canvas: canvas_name.to_string(),
        conflicts,
    })
}

fn unquote_yaml(value: &str) -> String {
    let v = value.trim();
    if v == "null" || v == "~" {
        return String::new();
    }
    if v.len() >= 2 && v.starts_with('"') && v.ends_with('"') {
        let inner = &v[1..v.len() - 1];
        let mut out = String::with_capacity(inner.len());
        let mut chars = inner.chars();
        while let Some(ch) = chars.next() {
            if ch != '\\' {
                out.push(ch);
                continue;
            }
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        return out;
    }
    if v.len() >= 2 && v.starts_with('\'') && v.ends_with('\'') {
        return v[1..v.len() - 1].replace("''", "'");
    }
    v.to_string()
}

fn rewrite_obsidian_links_to_nit(body: &str) -> String {
    // [[NNNN-slug|#12]] → [[#12]]
    let bytes = body.as_bytes();
    let mut out = String::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'[' && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j] != b']' {
                j += 1;
            }
            if j + 1 < bytes.len() && bytes[j] == b']' && bytes[j + 1] == b']' {
                let inner = &body[i + 2..j];
                if let Some((_, alias)) = inner.split_once('|') {
                    if let Some(rest) = alias.trim().strip_prefix('#') {
                        let (id, relation) = match rest.split_once(" · ") {
                            Some((id, rel)) => (id.trim(), Some(rel.trim())),
                            None => (rest.trim(), None),
                        };
                        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
                            match relation.filter(|rel| !rel.is_empty()) {
                                Some(rel) => out.push_str(&format!("[[#{id}|{rel}]]")),
                                None => out.push_str(&format!("[[#{id}]]")),
                            }
                            i = j + 2;
                            continue;
                        }
                    }
                } else if let Some(id) = inner.trim().strip_prefix("#")
                    && !id.is_empty()
                    && id.chars().all(|c| c.is_ascii_digit())
                {
                    out.push_str(&format!("[[#{id}]]"));
                    i = j + 2;
                    continue;
                }
            }
        }
        // #99 (пока нет) → [[#99]]
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 1 && body[j..].starts_with(" (пока нет)") {
                out.push_str(&format!("[[#{}]]", &body[i + 1..j]));
                i = j + " (пока нет)".len();
                continue;
            }
        }
        let ch = body[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Разобрать Obsidian-vault «Нити» (`notes/*.md` с YAML frontmatter).
pub fn parse_obsidian_vault(dir: &Path, now: DateTime<Utc>) -> Result<Vec<Note>> {
    let notes_dir = dir.join("notes");
    let mut paths: Vec<_> = fs::read_dir(&notes_dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
        })
        .collect();
    paths.sort();
    let mut notes = Vec::new();
    for path in paths {
        let text = fs::read_to_string(&path)?;
        if let Some(note) = parse_obsidian_note(&text, now) {
            notes.push(note);
        }
    }
    Ok(notes)
}

fn parse_obsidian_note(text: &str, now: DateTime<Utc>) -> Option<Note> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    let header = &rest[..end];
    let body_part = &rest[end + 5..];

    let mut id = 0i64;
    let mut uid = String::new();
    let mut sync_hash: Option<String> = None;
    let mut kind = Kind::Thought;
    let mut confidence = Confidence::Fact;
    let mut thread: Option<String> = None;
    let mut project: Option<String> = None;
    let mut context: Option<String> = None;
    let mut why: Option<String> = None;
    let mut about: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut in_tags = false;
    let mut pinned = false;
    let mut archived = false;
    let mut created = now;
    let mut updated = now;
    let mut visits = 0i64;
    for line in header.lines() {
        if let Some(rest) = line.strip_prefix("  - ") {
            if in_tags {
                let tag = unquote_yaml(rest);
                let service = tag.starts_with("нить/")
                    || tag.starts_with("проект/")
                    || tag.starts_with("поток/");
                if !tag.is_empty() && !service && !tags.contains(&tag) {
                    tags.push(tag);
                }
            }
            continue;
        }
        in_tags = false;
        let Some((key, value)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let value = value.trim();
        match key {
            "id" => id = value.parse().unwrap_or(0),
            "uid" => uid = unquote_yaml(value),
            "sync_hash" => {
                let v = unquote_yaml(value);
                sync_hash = (!v.is_empty() && v != "null" && v != "~").then_some(v);
            }
            "kind" => {
                if let Ok(k) = value.parse::<Kind>() {
                    kind = k;
                }
            }
            "confidence" => {
                if let Ok(c) = value.parse::<Confidence>() {
                    confidence = c;
                }
            }
            "thread" => {
                let v = unquote_yaml(value);
                thread = if v == "null" || v.is_empty() {
                    None
                } else {
                    Some(v)
                };
            }
            "project" => {
                let v = unquote_yaml(value);
                project = if v == "null" || v.is_empty() {
                    None
                } else {
                    Some(v)
                };
            }
            "context" => {
                let v = unquote_yaml(value);
                context = if v == "null" || v.is_empty() {
                    None
                } else {
                    Some(v)
                };
            }
            "why" => {
                let v = unquote_yaml(value);
                why = if v == "null" || v.is_empty() {
                    None
                } else {
                    Some(v)
                };
            }
            "about" => {
                let v = unquote_yaml(value);
                about = if v == "null" || v.is_empty() {
                    None
                } else {
                    Some(v)
                };
            }
            "tags" => {
                in_tags = true;
                // На случай inline-списка tags: [a, b].
                if value.starts_with('[') && value.ends_with(']') {
                    for raw in value[1..value.len() - 1].split(',') {
                        let tag = unquote_yaml(raw);
                        let service = tag.starts_with("нить/")
                            || tag.starts_with("проект/")
                            || tag.starts_with("поток/");
                        if !tag.is_empty() && !service && !tags.contains(&tag) {
                            tags.push(tag);
                        }
                    }
                }
            }
            "pinned" => pinned = value == "true",
            "archived" => archived = value == "true",
            "created" => {
                if let Ok(dt) = DateTime::parse_from_rfc3339(&unquote_yaml(value)) {
                    created = dt.with_timezone(&Utc);
                }
            }
            "updated" => {
                if let Ok(dt) = DateTime::parse_from_rfc3339(&unquote_yaml(value)) {
                    updated = dt.with_timezone(&Utc);
                }
            }
            "visits" => visits = value.parse().unwrap_or(0),
            _ => {}
        }
    }

    let mut lines: Vec<&str> = body_part.lines().collect();
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    if lines
        .first()
        .is_some_and(|l| l.trim_start().starts_with("# #"))
    {
        lines.remove(0);
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    // Строка метаданных экспорта начинается с даты «27 декабря 2026, 15:39»;
    // дальше через « · » могут идти уверенность/нить/проект/флаги.
    if let Some(first) = lines.first() {
        let f = first.trim();
        let head = f.split(" · ").next().unwrap_or(f);
        if crate::format::parse_full_local(head).is_some() {
            lines.remove(0);
        }
    }
    while lines.first().is_some_and(|l| l.trim().is_empty()) {
        lines.remove(0);
    }
    let body = rewrite_obsidian_links_to_nit(lines.join("\n").trim());
    if body.trim().is_empty() {
        return None;
    }
    Some(Note {
        id,
        uid,
        body: body.trim().to_string(),
        kind,
        thread_id: None,
        thread,
        project,
        tags,
        pinned,
        archived,
        created_at: created,
        updated_at: updated,
        visits,
        last_visited_at: None,
        confidence,
        context,
        why,
        about,
        exported_hash: sync_hash,
    })
}

fn format_date_short(dt: &DateTime<Utc>) -> String {
    format!("{:02}.{:02}.{}", dt.day(), dt.month(), dt.year())
}

/// Разобрать файл Markdown-экспорта (`NN-slug.md` или `00-без-нити.md`).
pub fn parse_markdown_file(path: &Path, now: DateTime<Utc>) -> Result<(Vec<Thread>, Vec<Note>)> {
    let text = fs::read_to_string(path)?;
    parse_markdown_text(&text, now)
}

/// Разобрать каталог Markdown-экспорта (все `*.md`, кроме `README.md` и скрытых).
pub fn parse_markdown_dir(dir: &Path, now: DateTime<Utc>) -> Result<(Vec<Thread>, Vec<Note>)> {
    let mut paths: Vec<_> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| {
            path.is_file()
                && path
                    .extension()
                    .and_then(|e| e.to_str())
                    .is_some_and(|ext| ext.eq_ignore_ascii_case("md"))
                && path.file_name().and_then(|n| n.to_str()) != Some("README.md")
                && !path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with('.'))
        })
        .collect();
    paths.sort();
    let mut threads = Vec::new();
    let mut notes = Vec::new();
    for path in paths {
        let (mut t, mut n) = parse_markdown_file(&path, now)?;
        threads.append(&mut t);
        notes.append(&mut n);
    }
    Ok((threads, notes))
}

/// Разбор одного файла экспорта «Нити»: заголовок нити, описание, заметки `## #ID · вид · дата`.
pub fn parse_markdown_text(text: &str, now: DateTime<Utc>) -> Result<(Vec<Thread>, Vec<Note>)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut header_name: Option<String> = None;
    let mut summary_lines: Vec<String> = Vec::new();
    let mut body_start: Option<usize> = None;
    for (idx, raw) in lines.iter().enumerate() {
        let line = raw.trim();
        if line == "---" {
            body_start = Some(idx + 1);
            break;
        }
        if let Some(rest) = line.strip_prefix("# ")
            && header_name.is_none()
        {
            header_name = Some(rest.trim().to_string());
        } else if let Some(rest) = line.strip_prefix("> ") {
            summary_lines.push(rest.trim_end().to_string());
        }
    }
    let Some(body_start) = body_start else {
        return Ok((Vec::new(), Vec::new()));
    };
    let name = header_name.unwrap_or_else(|| "Без нити".to_string());
    let is_inbox = name == "Без нити";
    let summary = summary_lines.join("\n").trim().to_string();

    let mut notes: Vec<Note> = Vec::new();
    let mut section: Vec<String> = Vec::new();
    let push_section = |section: &mut Vec<String>, notes: &mut Vec<Note>| {
        if let Some(mut note) = parse_markdown_note(section, now) {
            note.thread = if is_inbox { None } else { Some(name.clone()) };
            notes.push(note);
        }
        section.clear();
    };

    let mut i = body_start;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        if trimmed == "---" {
            let next_non_empty = lines[i + 1..]
                .iter()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim());
            if next_non_empty.is_none_or(is_note_header) {
                push_section(&mut section, &mut notes);
            } else if !section.is_empty() {
                // Горизонтальная черта внутри тела заметки — часть текста.
                section.push(line.to_string());
            }
        } else if is_note_header(trimmed) && section.iter().all(|l| l.trim().is_empty()) {
            // Заголовок новой заметки. Такой же текст внутри тела (без
            // разделителя `---` перед ним) остаётся частью тела.
            section.clear();
            section.push(line.to_string());
        } else if !section.is_empty() {
            section.push(line.to_string());
        }
        i += 1;
    }
    push_section(&mut section, &mut notes);

    let mut threads = Vec::new();
    if !is_inbox {
        threads.push(Thread {
            id: 0,
            name: name.clone(),
            summary,
            created_at: notes.iter().map(|n| n.created_at).min().unwrap_or(now),
            updated_at: notes.iter().map(|n| n.created_at).max().unwrap_or(now),
        });
    }
    Ok((threads, notes))
}

/// Заголовок заметки экспорта: `## #ID · вид · дата`.
fn is_note_header(line: &str) -> bool {
    let Some(rest) = line.trim().strip_prefix("## #") else {
        return false;
    };
    let mut parts = rest.splitn(3, " · ");
    let Some(id_text) = parts.next() else {
        return false;
    };
    let Some(kind_label) = parts.next() else {
        return false;
    };
    let Some(date_text) = parts.next() else {
        return false;
    };
    let id_ok = !id_text.trim().is_empty()
        && id_text.trim().chars().all(|c| c.is_ascii_digit())
        && id_text.trim().parse::<i64>().is_ok_and(|id| id > 0);
    let kind_ok = matches!(
        kind_label.trim(),
        "мысль" | "решение" | "вопрос" | "находка"
    );
    id_ok && kind_ok && parse_full_local(date_text.trim()).is_some()
}

fn parse_markdown_note(lines: &[String], now: DateTime<Utc>) -> Option<Note> {
    let header = lines.first()?.trim();
    let header = header.strip_prefix("## #")?;
    let mut parts = header.splitn(3, " · ");
    let id_text = parts.next()?.trim();
    let id = id_text.parse::<i64>().unwrap_or(0);
    let kind_label = parts.next()?.trim();
    let date_text = parts.next()?.trim();
    let kind = match kind_label {
        "мысль" => Kind::Thought,
        "решение" => Kind::Decision,
        "вопрос" => Kind::Question,
        "находка" => Kind::Finding,
        _ => return None,
    };
    let created_at = parse_full_local(date_text).unwrap_or(now);
    let mut idx = 1usize;
    while idx < lines.len() && lines[idx].trim().is_empty() {
        idx += 1;
    }
    let mut project: Option<String> = None;
    let mut tags: Vec<String> = Vec::new();
    let mut confidence = Confidence::Fact;
    let mut context: Option<String> = None;
    let mut why: Option<String> = None;
    let mut about: Option<String> = None;
    let mut pinned = false;
    if idx < lines.len() && looks_like_meta_line(lines[idx].trim()) {
        for part in lines[idx].trim().split(" · ") {
            let part = part.trim();
            if let Some(value) = part.strip_prefix("Проект: ") {
                project = Some(value.trim().to_string());
            } else if let Some(value) = part.strip_prefix("Теги: ") {
                tags = value
                    .split(',')
                    .map(|t| t.trim().to_string())
                    .filter(|t| !t.is_empty())
                    .collect();
            } else if let Some(value) = part.strip_prefix("Уверенность: ") {
                confidence = value.trim().parse().unwrap_or(Confidence::Fact);
            } else if let Some(value) = part.strip_prefix("Контекст: ") {
                context = Some(value.trim().to_string());
            } else if let Some(value) = part.strip_prefix("Зачем: ") {
                why = Some(value.trim().to_string());
            } else if let Some(value) = part.strip_prefix("О чём: ") {
                about = Some(value.trim().to_string());
            } else if part == "★ закреплено" {
                pinned = true;
            }
        }
        idx += 1;
    }
    while idx < lines.len() && lines[idx].trim().is_empty() {
        idx += 1;
    }
    let body = lines
        .get(idx..)
        .unwrap_or(&[])
        .iter()
        .map(|line| unescape_markdown_body_line(line))
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string();
    if body.is_empty() {
        return None;
    }
    Some(Note {
        id,
        uid: String::new(),
        body,
        kind,
        thread_id: None,
        thread: None,
        project,
        tags,
        pinned,
        archived: false,
        created_at,
        updated_at: created_at,
        visits: 0,
        last_visited_at: None,
        confidence,
        context,
        why,
        about,
        exported_hash: None,
    })
}

fn looks_like_meta_line(line: &str) -> bool {
    line.starts_with("Проект: ")
        || line.starts_with("Теги: ")
        || line.starts_with("Уверенность: ")
        || line.starts_with("Контекст: ")
        || line.starts_with("Зачем: ")
        || line.starts_with("О чём: ")
        || line == "★ закреплено"
}

fn render_thread(thread: &Thread, notes: &[&Note], now: &DateTime<Utc>) -> String {
    let mut out = String::new();
    out.push_str(&format!("# {}\n\n", thread.name));
    if !thread.summary.is_empty() {
        for line in thread.summary.lines() {
            out.push_str(&format!("> {line}\n"));
        }
        out.push('\n');
    }
    out.push_str(&format!(
        "_Заметок: {} · обновлена {}._\n\n",
        notes.len(),
        format_short(&thread.updated_at, now)
    ));
    out.push_str("---\n\n");
    if notes.is_empty() {
        out.push_str("_В нити пока нет активных заметок._\n");
    } else {
        for note in notes {
            out.push_str(&render_note(note));
        }
    }
    out
}

fn render_inbox(notes: &[&Note], now: &DateTime<Utc>) -> String {
    let mut out = String::new();
    out.push_str("# Без нити\n\n");
    out.push_str(&format!(
        "_Заметок: {} · экспорт {}._\n\n",
        notes.len(),
        format_short(now, now)
    ));
    out.push_str("---\n\n");
    for note in notes {
        out.push_str(&render_note(note));
    }
    out
}

fn render_note(note: &Note) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "## #{} · {} · {}\n\n",
        note.id,
        note.kind.label(),
        format_full(&note.created_at)
    ));
    let mut meta: Vec<String> = Vec::new();
    if let Some(project) = &note.project {
        meta.push(format!("Проект: {project}"));
    }
    if !note.tags.is_empty() {
        meta.push(format!("Теги: {}", note.tags.join(", ")));
    }
    if note.confidence != Confidence::Fact {
        meta.push(format!("Уверенность: {}", note.confidence.label()));
    }
    if let Some(context) = &note.context {
        meta.push(format!("Контекст: {context}"));
    }
    if let Some(why) = &note.why {
        meta.push(format!("Зачем: {why}"));
    }
    if let Some(about) = &note.about {
        meta.push(format!("О чём: {about}"));
    }
    if note.pinned {
        meta.push("★ закреплено".to_string());
    }
    if !meta.is_empty() {
        out.push_str(&meta.join(" · "));
        out.push_str("\n\n");
    }
    for line in note.body.trim().lines() {
        out.push_str(&escape_markdown_body_line(line));
        out.push('\n');
    }
    out.push_str("\n---\n\n");
    out
}

/// Строка тела, которую парсер Markdown-импорта принял бы за разделитель
/// заметок или заголовок новой заметки.
fn is_markdown_structure_line(line: &str) -> bool {
    let trimmed = line.trim();
    trimmed == "---" || is_note_header(trimmed)
}

/// Экранировать структурные строки внутри тела (`---` и `## #…`):
/// ведущий `\` не даёт парсеру принять их за разметку, а при чтении снимается.
fn escape_markdown_body_line(line: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);
    let needs_escape = is_markdown_structure_line(rest)
        || rest
            .strip_prefix('\\')
            .is_some_and(is_markdown_structure_line);
    if needs_escape {
        format!("{indent}\\{rest}")
    } else {
        line.to_string()
    }
}

fn unescape_markdown_body_line(line: &str) -> String {
    let indent_len = line.len() - line.trim_start().len();
    let (indent, rest) = line.split_at(indent_len);
    if let Some(stripped) = rest.strip_prefix('\\')
        && (is_markdown_structure_line(stripped)
            || stripped
                .strip_prefix('\\')
                .is_some_and(is_markdown_structure_line))
    {
        return format!("{indent}{stripped}");
    }
    line.to_string()
}

/// Slug для имени файла: Unicode-буквы/цифры в нижнем регистре, остальное — дефис.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = false;
    for c in name.chars().flat_map(|c| c.to_lowercase()) {
        if c.is_alphanumeric() {
            out.push(c);
            last_dash = false;
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed: String = out
        .trim_matches('-')
        .chars()
        .take(48)
        .collect::<String>()
        .trim_matches('-')
        .to_string();
    if trimmed.is_empty() {
        "thread".to_string()
    } else {
        trimmed
    }
}

/// Дата экспорта в виде «2026-12-27» (для имён файлов, если понадобится).
#[allow(dead_code)]
pub fn iso_date(dt: &DateTime<Utc>) -> String {
    format!("{:04}-{:02}-{:02}", dt.year(), dt.month(), dt.day())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Kind, NewNote};
    use chrono::TimeZone;

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 12, day, hour, 0, 0).unwrap()
    }

    #[test]
    fn slugify_handles_cyrillic_and_punctuation() {
        assert_eq!(slugify("Память и мысли"), "память-и-мысли");
        assert_eq!(slugify("  Hello,   World!  "), "hello-world");
        assert_eq!(slugify("!!!"), "thread");
        assert_eq!(slugify("A_B/C"), "a-b-c");
    }

    #[test]
    fn markdown_export_creates_files_and_index() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(
                &NewNote::new("Первая мысль о памяти.")
                    .thread("Память")
                    .project("Nit")
                    .kind(Kind::Thought)
                    .tags(["память", "агенты"]),
                at(25, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("Решение: SQLite + FTS5.")
                    .thread("Память")
                    .kind(Kind::Decision)
                    .pinned(true),
                at(26, 10),
            )
            .unwrap();
        store
            .add_note(&NewNote::new("Заметка в инбоксе."), at(27, 10))
            .unwrap();
        let archived = store
            .add_note(
                &NewNote::new("Архивная заметка.").thread("Память"),
                at(27, 11),
            )
            .unwrap();
        store.set_archived(archived.id, true, at(27, 12)).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("export");
        let summary = export_markdown(&store, &out, at(27, 15)).unwrap();
        assert_eq!(summary.notes, 3);
        assert_eq!(
            summary.files,
            vec!["README.md", "00-без-нити.md", "01-память.md"]
        );

        let readme = fs::read_to_string(out.join("README.md")).unwrap();
        assert!(readme.contains("# Нить"));
        assert!(readme.contains("[Без нити](00-без-нити.md) — 1 заметка"));
        assert!(readme.contains("[Память](01-память.md) — 2 заметки (+1 заметка в архиве)"));

        let thread_md = fs::read_to_string(out.join("01-память.md")).unwrap();
        assert!(thread_md.contains("# Память"));
        assert!(thread_md.contains("## #1 · мысль"));
        assert!(thread_md.contains("Теги: агенты, память"));
        assert!(thread_md.contains("Проект: Nit"));
        assert!(thread_md.contains("## #2 · решение"));
        assert!(thread_md.contains("★ закреплено"));
        assert!(!thread_md.contains("Архивная заметка"));
        // Хронологический порядок внутри нити.
        let pos1 = thread_md.find("#1 ·").unwrap();
        let pos2 = thread_md.find("#2 ·").unwrap();
        assert!(pos1 < pos2);

        let inbox_md = fs::read_to_string(out.join("00-без-нити.md")).unwrap();
        assert!(inbox_md.contains("Заметка в инбоксе."));

        // Повторный экспорт после переноса заметки из инбокса убирает устаревший файл.
        store.move_note(3, Some("Память"), at(27, 16)).unwrap();
        let summary2 = export_markdown(&store, &out, at(27, 17)).unwrap();
        assert!(!summary2.files.contains(&"00-без-нити.md".to_string()));
        assert!(!out.join("00-без-нити.md").exists());
        let thread_md = fs::read_to_string(out.join("01-память.md")).unwrap();
        assert!(thread_md.contains("Заметка в инбоксе."));
    }

    #[test]
    fn markdown_export_removes_stale_files_but_keeps_foreign() {
        let mut store1 = Store::open_in_memory().unwrap();
        store1
            .add_note(&NewNote::new("Из старой нити").thread("Память"), at(25, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("export");
        let first = export_markdown(&store1, &out, at(25, 12)).unwrap();
        assert_eq!(first.files, vec!["README.md", "01-память.md"]);
        assert!(out.join("01-память.md").is_file());
        assert!(out.join(".nit-export.json").is_file());

        // Чужой файл в каталоге экспорта не трогаем.
        fs::write(out.join("заметки.md"), "чужой файл").unwrap();

        let mut store2 = Store::open_in_memory().unwrap();
        store2
            .add_note(&NewNote::new("Из новой нити").thread("Дом"), at(26, 10))
            .unwrap();
        let second = export_markdown(&store2, &out, at(26, 12)).unwrap();
        assert_eq!(second.files, vec!["README.md", "01-дом.md"]);
        assert!(!out.join("01-память.md").exists());
        assert!(out.join("01-дом.md").is_file());
        assert!(out.join("заметки.md").is_file());
        let manifest: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join(".nit-export.json")).unwrap())
                .unwrap();
        assert_eq!(
            manifest["files"],
            serde_json::json!(["README.md", "01-дом.md"])
        );
    }

    #[test]
    fn markdown_export_can_be_parsed_back() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .create_thread("Память", "Линия о памяти", at(25, 9))
            .unwrap();
        store
            .add_note(
                &NewNote::new("Первая мысль [[#2]].")
                    .thread("Память")
                    .project("Nit")
                    .kind(Kind::Decision)
                    .tags(["память", "агенты"])
                    .pinned(true)
                    .confidence(Confidence::Hypothesis),
                at(25, 10),
            )
            .unwrap();
        store
            .add_note(&NewNote::new("Вторая мысль.").thread("Память"), at(26, 10))
            .unwrap();
        store
            .add_note(
                &NewNote::new("Заметка в инбоксе.").kind(Kind::Question),
                at(27, 10),
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("export");
        export_markdown(&store, &out, at(27, 15)).unwrap();

        let (threads, notes) = parse_markdown_dir(&out, at(27, 16)).unwrap();
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].name, "Память");
        assert_eq!(threads[0].summary, "Линия о памяти");
        assert_eq!(notes.len(), 3);
        let first = notes.iter().find(|n| n.body.starts_with("Первая")).unwrap();
        assert_eq!(first.kind, Kind::Decision);
        assert_eq!(first.thread.as_deref(), Some("Память"));
        assert_eq!(first.project.as_deref(), Some("Nit"));
        assert_eq!(first.tags, vec!["агенты", "память"]);
        assert_eq!(first.confidence, Confidence::Hypothesis);
        assert!(first.pinned);
        assert_eq!(first.created_at, at(25, 10));
        let md = fs::read_to_string(out.join("01-память.md")).unwrap();
        assert!(md.contains("Уверенность: гипотеза"), "{md}");
        let inbox = notes
            .iter()
            .find(|n| n.body == "Заметка в инбоксе.")
            .unwrap();
        assert_eq!(inbox.kind, Kind::Question);
        assert!(inbox.thread.is_none());

        let mut restored = Store::open_in_memory().unwrap();
        let summary = restored.import_export(&threads, &notes).unwrap();
        assert_eq!(summary.notes_added, 3);
        assert_eq!(summary.threads_added, 1);
        let listed = restored.list_notes(&NoteFilter::all()).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(
            restored.get_thread("Память").unwrap().summary,
            "Линия о памяти"
        );
    }

    #[test]
    fn obsidian_export_makes_vault_and_canvas() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .create_thread("Память", "Линия о памяти", at(25, 9))
            .unwrap();
        store
            .add_note(
                &NewNote::new("Первая мысль")
                    .thread("Память")
                    .project("Nit")
                    .kind(Kind::Decision)
                    .tags(["память"])
                    .confidence(Confidence::Hypothesis)
                    .pinned(true),
                at(25, 10),
            )
            .unwrap();
        store
            .add_note(
                &NewNote::new("Продолжает [[#1|подтверждает]] и [[#99]]").thread("Память"),
                at(26, 10),
            )
            .unwrap();
        let archived = store
            .add_note(&NewNote::new("В архиве"), at(27, 10))
            .unwrap();
        store.set_archived(archived.id, true, at(27, 11)).unwrap();

        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("vault");
        let summary = export_obsidian(&store, &out, at(27, 15)).unwrap();
        assert_eq!(summary.notes, 3);
        assert_eq!(summary.threads, 1);
        assert_eq!(summary.canvas, "Карта.canvas");
        assert_eq!(summary.files, 8);
        assert!(out.join("README.md").is_file());
        assert!(out.join("threads/0001-память.md").is_file());
        assert!(out.join("threads/без-нити.md").is_file());

        let note1 = fs::read_to_string(out.join("notes/0001-первая-мысль.md")).unwrap();
        assert!(note1.contains("id: 1"), "{note1}");
        assert!(note1.contains("confidence: hypothesis"), "{note1}");
        assert!(note1.contains("- \"память\""), "{note1}");
        assert!(note1.contains("- \"нить/решение\""), "{note1}");
        assert!(note1.contains("- \"нить/гипотеза\""), "{note1}");
        assert!(note1.contains("[[threads/0001-память|Память]]"), "{note1}");
        assert!(note1.contains("Первая мысль"), "{note1}");
        assert!(out.join(".obsidian/app.json").is_file());
        let dashboard = fs::read_to_string(out.join("Дашборд.md")).unwrap();
        assert!(dashboard.contains("```dataview"), "{dashboard}");
        assert!(
            dashboard.contains("WHERE confidence != \"fact\""),
            "{dashboard}"
        );
        assert!(
            dashboard.contains("Доказательства и достоверность"),
            "{dashboard}"
        );
        assert!(note1.contains("reliability:"), "{note1}");
        assert!(note1.contains("support:"), "{note1}");
        assert!(note1.contains("contradict:"), "{note1}");
        let graph_text = fs::read_to_string(out.join(".obsidian/graph.json")).unwrap();
        assert!(graph_text.contains("tag:#нить/решение"), "{graph_text}");
        // Пользовательские настройки Obsidian не перезаписываются.
        fs::write(out.join(".obsidian/graph.json"), "{\"custom\": true}\n").unwrap();
        export_obsidian(&store, &out, at(27, 16)).unwrap();
        assert_eq!(
            fs::read_to_string(out.join(".obsidian/graph.json")).unwrap(),
            "{\"custom\": true}\n"
        );

        let note2_name = fs::read_dir(out.join("notes"))
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .find(|name| name.starts_with("0002-"))
            .unwrap();
        let note2 = fs::read_to_string(out.join("notes").join(note2_name)).unwrap();
        assert!(
            note2.contains("[[0001-первая-мысль|#1 · подтверждает]]"),
            "{note2}"
        );
        assert!(note2.contains("#99 (пока нет)"), "{note2}");

        let moc = fs::read_to_string(out.join("threads/0001-память.md")).unwrap();
        assert!(moc.contains("Линия о памяти"), "{moc}");
        assert!(
            moc.contains("[[notes/0001-первая-мысль|#1 · решение"),
            "{moc}"
        );
        let inbox_moc = fs::read_to_string(out.join("threads/без-нити.md")).unwrap();
        assert!(inbox_moc.contains("в архиве"), "{inbox_moc}");

        let canvas: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(out.join("Карта.canvas")).unwrap()).unwrap();
        assert_eq!(canvas["nodes"].as_array().unwrap().len(), 5);
        let edges = canvas["edges"].as_array().unwrap();
        assert!(
            edges
                .iter()
                .any(|e| e["fromNode"] == "note-2" && e["toNode"] == "note-1"),
            "{edges:?}"
        );
        assert!(
            edges
                .iter()
                .any(|e| e["fromNode"] == "thread-1" && e["toNode"] == "note-1"),
            "{edges:?}"
        );

        // Обратный разбор vault: frontmatter, служебные теги отфильтрованы, ссылки снова [[#ID]].
        let parsed = parse_obsidian_vault(&out, at(27, 17)).unwrap();
        assert_eq!(parsed.len(), 3);
        let p1 = parsed.iter().find(|n| n.id == 1).unwrap();
        assert_eq!(p1.body, "Первая мысль");
        assert_eq!(p1.kind, Kind::Decision);
        assert_eq!(p1.confidence, Confidence::Hypothesis);
        assert_eq!(p1.thread.as_deref(), Some("Память"));
        assert_eq!(p1.project.as_deref(), Some("Nit"));
        assert_eq!(p1.tags, vec!["память"]);
        assert!(p1.pinned);
        assert_eq!(p1.created_at, at(25, 10));
        let p2 = parsed.iter().find(|n| n.id == 2).unwrap();
        assert_eq!(p2.body, "Продолжает [[#1|подтверждает]] и [[#99]]");

        // Синхронизация обратно в базу: существующая заметка обновляется, новая — добавляется.
        let mut updated = p1.clone();
        updated.body = "Обновлённая мысль [[#2]]".to_string();
        updated.confidence = Confidence::Observation;
        updated.archived = true;
        let mut fresh = p2.clone();
        fresh.id = 99;
        fresh.uid.clear();
        fresh.exported_hash = None;
        fresh.body = "Новая заметка из Obsidian".to_string();
        fresh.created_at = at(28, 10);
        fresh.updated_at = at(28, 10);
        let summary = store.import_obsidian_notes(&[updated, fresh]).unwrap();
        assert_eq!(summary.notes_added, 1);
        assert_eq!(summary.notes_updated, 1);
        let n1 = store.get_note(1).unwrap();
        assert_eq!(n1.body, "Обновлённая мысль [[#2]]");
        assert_eq!(n1.confidence, Confidence::Observation);
        assert!(n1.archived);
        let n99 = store.get_note(99).unwrap();
        assert_eq!(n99.body, "Новая заметка из Obsidian");
        assert_eq!(n99.thread.as_deref(), Some("Память"));
        assert_eq!(store.incoming_links(2).unwrap()[0].id, 1);
    }

    #[test]
    fn obsidian_reexport_removes_stale_note_and_inbox_files() {
        let mut store = Store::open_in_memory().unwrap();
        store.create_thread("Т", "", at(25, 9)).unwrap();
        let note = store
            .add_note(&NewNote::new("Первая мысль"), at(25, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("vault");

        export_obsidian(&store, &out, at(27, 15)).unwrap();
        assert!(out.join("notes/0001-первая-мысль.md").is_file());
        assert!(out.join("threads/без-нити.md").is_file());

        store
            .update_body(note.id, "Совсем новый заголовок", at(27, 16))
            .unwrap();
        store.move_note(note.id, Some("Т"), at(27, 16)).unwrap();
        export_obsidian(&store, &out, at(27, 17)).unwrap();

        assert!(!out.join("notes/0001-первая-мысль.md").exists());
        assert!(out.join("notes/0001-совсем-новый-заголовок.md").is_file());
        assert!(!out.join("threads/без-нити.md").exists());
        assert!(out.join("threads/0001-т.md").is_file());
        let parsed = parse_obsidian_vault(&out, at(27, 18)).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].body, "Совсем новый заголовок");
    }

    #[test]
    fn markdown_roundtrip_keeps_separators_and_fake_headers_in_body() {
        let mut store = Store::open_in_memory().unwrap();
        let header_like = format!(
            "## #99 · мысль · {}",
            crate::format::format_full(&at(25, 12))
        );
        let tricky_body = format!(
            "Первая строка\n\n---\n\n{header_like}\n\n\\{header_like}\n\n\\---\n\nПосле разделителя\n---"
        );
        store
            .add_note(&NewNote::new(&tricky_body).thread("Т"), at(25, 10))
            .unwrap();
        store
            .add_note(&NewNote::new("Вторая заметка").thread("Т"), at(26, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("export");
        export_markdown(&store, &out, at(27, 15)).unwrap();
        let (_, notes) = parse_markdown_dir(&out, at(27, 16)).unwrap();
        assert_eq!(notes.len(), 2, "{notes:?}");
        let first = notes.iter().find(|n| n.id == 1).unwrap();
        assert_eq!(first.body, tricky_body);
        let second = notes.iter().find(|n| n.id == 2).unwrap();
        assert_eq!(second.body, "Вторая заметка");
    }

    #[test]
    fn obsidian_frontmatter_provides_uid_and_sync_hash() {
        let mut store = Store::open_in_memory().unwrap();
        let note = store
            .add_note(
                &NewNote::new("Текст с [[#2]]")
                    .thread("Нить")
                    .context("контекст")
                    .why("причина \"в кавычках\" и \\ слэш")
                    .about("тема"),
                at(25, 10),
            )
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("vault");
        export_obsidian(&store, &out, at(27, 15)).unwrap();
        let parsed = parse_obsidian_vault(&out, at(27, 16)).unwrap();
        let p = parsed.iter().find(|n| n.id == 1).unwrap();
        assert_eq!(p.uid, note.uid);
        assert_eq!(
            p.exported_hash.as_deref(),
            Some(note.content_hash().as_str())
        );
        assert_eq!(p.body, "Текст с [[#2]]");
        assert_eq!(p.context.as_deref(), Some("контекст"));
        assert_eq!(p.why.as_deref(), Some("причина \"в кавычках\" и \\ слэш"));
        assert_eq!(p.about.as_deref(), Some("тема"));
        assert_eq!(unquote_yaml("\"\\\\n\""), "\\n");
        assert_eq!(unquote_yaml("\"a\\nb\""), "a\nb");
        assert_eq!(unquote_yaml("\"\\\"q\\\"\""), "\"q\"");
    }

    fn note_files(dir: &Path) -> Vec<std::path::PathBuf> {
        let mut paths: Vec<_> = fs::read_dir(dir.join("notes"))
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|s| s.to_str()) == Some("md"))
            .collect();
        paths.sort();
        paths
    }

    #[test]
    fn obsidian_export_keeps_unimported_vault_edits() {
        let mut store = Store::open_in_memory().unwrap();
        let note = store
            .add_note(&NewNote::new("Исходная мысль"), at(25, 10))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("vault");
        let first = export_obsidian(&store, &out, at(27, 15)).unwrap();
        assert!(first.conflicts.is_empty(), "{:?}", first.conflicts);
        let path = note_files(&out).into_iter().next().unwrap();
        let original = fs::read_to_string(&path).unwrap();
        // Правим текст прямо в vault, не импортируя.
        fs::write(
            &path,
            original.replace("Исходная мысль", "Правка в Obsidian"),
        )
        .unwrap();

        // Повторный экспорт не затирает правку и сообщает о конфликте.
        let second = export_obsidian(&store, &out, at(27, 16)).unwrap();
        assert_eq!(second.conflicts.len(), 1, "{:?}", second.conflicts);
        let kept = fs::read_to_string(&path).unwrap();
        assert!(kept.contains("Правка в Obsidian"), "{kept}");
        assert_eq!(store.get_note(note.id).unwrap().body, "Исходная мысль");

        // После импорта правки файл уже совпадает с базой — экспорт снова
        // обновляет его (в частности sync_hash) без конфликта.
        let parsed = parse_obsidian_vault(&out, at(27, 17)).unwrap();
        let summary = store.import_obsidian_notes(&parsed).unwrap();
        assert_eq!(summary.notes_updated, 1);
        assert_eq!(store.get_note(note.id).unwrap().body, "Правка в Obsidian");
        let third = export_obsidian(&store, &out, at(27, 18)).unwrap();
        assert!(third.conflicts.is_empty(), "{:?}", third.conflicts);
        let new_files = note_files(&out);
        assert_eq!(new_files.len(), 1);
        assert!(
            new_files[0].ends_with("0001-правка-в-obsidian.md"),
            "{new_files:?}"
        );
        assert!(!path.exists(), "старый чистый файл должен быть удалён");
        let updated = fs::read_to_string(&new_files[0]).unwrap();
        assert!(updated.contains("Правка в Obsidian"), "{updated}");
        let current_hash = store.get_note(note.id).unwrap().content_hash();
        assert!(updated.contains(&current_hash), "{updated}");
    }

    #[test]
    fn obsidian_reexport_protects_dirty_stale_and_deleted_files() {
        let mut store = Store::open_in_memory().unwrap();
        let n1 = store
            .add_note(&NewNote::new("Первая мысль"), at(25, 10))
            .unwrap();
        let n2 = store
            .add_note(&NewNote::new("Вторая мысль"), at(25, 11))
            .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("vault");
        export_obsidian(&store, &out, at(27, 15)).unwrap();
        let files = note_files(&out);
        assert_eq!(files.len(), 2);
        let first_path = files
            .iter()
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("0001-")
            })
            .unwrap()
            .clone();
        let second_path = files
            .iter()
            .find(|p| {
                p.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with("0002-")
            })
            .unwrap()
            .clone();
        // Обе заметки правим в vault.
        for path in [&first_path, &second_path] {
            let text = fs::read_to_string(path).unwrap();
            fs::write(path, format!("{text}\nДописано в vault.\n")).unwrap();
        }
        // Заметку #1 меняем и в базе (расходящийся заголовок → новый slug),
        // заметку #2 удаляем из базы.
        store
            .update_body(n1.id, "Новый заголовок", at(27, 16))
            .unwrap();
        store.delete_note(n2.id).unwrap();

        let summary = export_obsidian(&store, &out, at(27, 17)).unwrap();
        assert_eq!(summary.conflicts.len(), 2, "{:?}", summary.conflicts);
        // Грязный старый файл #1 сохранён с правкой, новый файл не создан.
        assert!(first_path.exists());
        let kept1 = fs::read_to_string(&first_path).unwrap();
        assert!(kept1.contains("Дописано в vault."), "{kept1}");
        assert!(
            !out.join("notes/0001-новый-заголовок.md").exists(),
            "не должны создавать второй файл для заметки с грязным vault-файлом"
        );
        // Грязный файл удалённой заметки #2 тоже сохранён.
        assert!(second_path.exists());
        let kept2 = fs::read_to_string(&second_path).unwrap();
        assert!(kept2.contains("Дописано в vault."), "{kept2}");
        // MOC ссылается на сохранённый старый файл.
        let moc = fs::read_to_string(out.join("threads/без-нити.md")).unwrap();
        assert!(moc.contains("0001-первая-мысль"), "{moc}");
        assert!(!moc.contains("0002-"), "{moc}");

        // Чистый (не изменённый в vault) файл удалённой заметки удаляется.
        let dir2 = tempfile::tempdir().unwrap();
        let out2 = dir2.path().join("vault");
        let n3 = store
            .add_note(&NewNote::new("Третья мысль"), at(25, 12))
            .unwrap();
        export_obsidian(&store, &out2, at(27, 18)).unwrap();
        store.delete_note(n3.id).unwrap();
        let summary = export_obsidian(&store, &out2, at(27, 19)).unwrap();
        assert!(summary.conflicts.is_empty(), "{:?}", summary.conflicts);
        assert!(
            !note_files(&out2).iter().any(|p| p
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("0003-")),
            "чистый файл удалённой заметки #3 должен быть удалён"
        );
    }

    #[test]
    fn json_export_contains_everything() {
        let mut store = Store::open_in_memory().unwrap();
        store
            .add_note(&NewNote::new("мысль").thread("Т").tags(["t"]), at(25, 10))
            .unwrap();
        let n2 = store
            .add_note(&NewNote::new("в архиве"), at(26, 10))
            .unwrap();
        store.set_archived(n2.id, true, at(26, 11)).unwrap();
        store.mark_visited(1, at(26, 12)).unwrap();

        let now = at(27, 15);
        let text = render_json(&store, now).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(value["version"], JSON_VERSION);
        assert_eq!(value["exported_at"], "2026-12-27T15:00:00Z");
        assert!(value["confidence_history"].as_array().is_some());
        assert!(value["notes"][0]["uid"].as_str().is_some());
        assert_eq!(value["threads"].as_array().unwrap().len(), 1);
        assert_eq!(value["threads"][0]["name"], "Т");
        let notes = value["notes"].as_array().unwrap();
        assert_eq!(notes.len(), 2);
        assert_eq!(notes[0]["id"], 1);
        assert_eq!(notes[0]["kind"], "thought");
        assert_eq!(notes[0]["thread"], "Т");
        assert_eq!(notes[0]["tags"][0], "t");
        assert_eq!(notes[0]["visits"], 1);
        assert_eq!(notes[1]["archived"], true);
        assert_eq!(notes[1]["thread"], serde_json::Value::Null);
    }
}
