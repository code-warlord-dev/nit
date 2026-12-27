//! Экспорт «Нити»: Markdown по нитям и полный JSON-бэкап.

use crate::error::Result;
use crate::format::{format_full, format_short, parse_full_local, plural_ru};
use crate::model::{Confidence, Kind, Note, NoteFilter, Scope, Thread};
use crate::store::Store;
use chrono::{DateTime, Datelike, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Служебный список файлов прошлого Markdown-экспорта (скрытый файл в каталоге экспорта).
const EXPORT_MANIFEST: &str = ".nit-export.json";

/// Полный JSON-бэкап.
#[derive(Debug, Serialize, Deserialize)]
pub struct JsonExport {
    pub version: u32,
    pub exported_at: DateTime<Utc>,
    pub threads: Vec<Thread>,
    pub notes: Vec<Note>,
}

/// Что получилось после Markdown-экспорта.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MarkdownSummary {
    pub files: Vec<String>,
    pub notes: usize,
    pub threads: usize,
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
    Ok(JsonExport {
        version: 1,
        exported_at: now,
        threads,
        notes,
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
        fs::write(&inbox_path, content)?;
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
        fs::write(out_dir.join(&file_name), content)?;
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
    fs::write(out_dir.join("README.md"), &index)?;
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
    fs::write(out_dir.join(EXPORT_MANIFEST), manifest_text)?;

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
        if line.trim_start().starts_with("## #") {
            push_section(&mut section, &mut notes);
            section.push(line.to_string());
        } else if line.trim() == "---" {
            let next_is_note = lines[i + 1..]
                .iter()
                .find(|l| !l.trim().is_empty())
                .map(|l| l.trim_start().starts_with("## #"))
                .unwrap_or(true);
            if next_is_note {
                push_section(&mut section, &mut notes);
            } else if !section.is_empty() {
                section.push(line.to_string());
            }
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

fn parse_markdown_note(lines: &[String], now: DateTime<Utc>) -> Option<Note> {
    let header = lines.first()?.trim();
    let header = header.strip_prefix("## #")?;
    let mut parts = header.splitn(3, " · ");
    let _id = parts.next()?.trim();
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
        .join("\n")
        .trim()
        .to_string();
    if body.is_empty() {
        return None;
    }
    Some(Note {
        id: 0,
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
    })
}

fn looks_like_meta_line(line: &str) -> bool {
    line.starts_with("Проект: ")
        || line.starts_with("Теги: ")
        || line.starts_with("Уверенность: ")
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
    if note.pinned {
        meta.push("★ закреплено".to_string());
    }
    if !meta.is_empty() {
        out.push_str(&meta.join(" · "));
        out.push_str("\n\n");
    }
    out.push_str(note.body.trim());
    out.push_str("\n\n---\n\n");
    out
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
        assert_eq!(value["version"], 1);
        assert_eq!(value["exported_at"], "2026-12-27T15:00:00Z");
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
