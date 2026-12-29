use chrono::{DateTime, Utc};
use clap::{Args, Parser, Subcommand, ValueEnum};
use nit::editor::{self, EditOutcome};
use nit::error::{NitError, Result};
use nit::export;
use nit::format::{collapse_ws, fit_left, format_full, format_short, plural_ru, truncate_chars};
use nit::insights;
use nit::model::{Confidence, Kind, NewNote, Note, NoteFilter, Scope};
use nit::store::Store;
use nit::tui;
use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Debug, Parser)]
#[command(
    name = "nit",
    version,
    about = "Нить — личная память, которая переживает сессию",
    after_help = "Примеры:\n  nit add \"Память — это умение возвращаться\" --thread \"Память\" --tag память\n  nit list --thread Память\n  nit search возвращаться\n  nit revisit\n  nit tui"
)]
struct Cli {
    /// Путь к базе SQLite (по умолчанию ~/.local/share/nit/nit.db)
    #[arg(long, global = true, env = "NIT_DB", value_name = "PATH")]
    db: Option<PathBuf>,

    /// Каталог резервных копий (снимок nit-ГГГГ-ММ-ДД.db после каждого изменения базы)
    #[arg(long, global = true, env = "NIT_BACKUP_DIR", value_name = "DIR")]
    backup_dir: Option<PathBuf>,

    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Записать заметку (текст из аргументов или stdin)
    Add(AddArgs),
    /// Показать заметки
    List(ListArgs),
    /// Показать заметку целиком (отмечает визит)
    Show {
        /// Номер заметки
        id: i64,
    },
    /// Показать связи заметки: исходящие ссылки и обратные
    Links {
        /// Номер заметки
        id: i64,
    },
    /// Сменить уверенность заметки (факт / гипотеза / наблюдение)
    Confidence {
        /// Номер заметки
        id: i64,
        /// fact/факт, hypothesis/гипотеза, observation/наблюдение
        #[arg(value_parser = parse_confidence)]
        confidence: Confidence,
    },
    /// Похожие заметки: TF-IDF по тексту + ссылки, общие теги и нить
    Related {
        /// Номер заметки
        id: i64,
        /// Сколько похожих показать
        #[arg(short, long, default_value_t = 5, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    /// Найти заметки (полнотекстовый поиск)
    Search(SearchArgs),
    /// Отредактировать текст заметки в $EDITOR
    Edit {
        /// Номер заметки
        id: i64,
    },
    /// Изменить теги заметки: +тег, -тег или заменить весь набор
    Tag {
        /// Номер заметки
        id: i64,
        /// Теги: «+тег» добавить, «-тег» убрать, «тег» заменить весь набор
        #[arg(required = true, value_name = "TAG", allow_hyphen_values = true)]
        tags: Vec<String>,
    },
    /// Закрепить заметку
    Pin {
        /// Номер заметки
        id: i64,
    },
    /// Открепить заметку
    Unpin {
        /// Номер заметки
        id: i64,
    },
    /// Убрать заметку в архив
    Archive {
        /// Номер заметки
        id: i64,
    },
    /// Вернуть заметку из архива
    Restore {
        /// Номер заметки
        id: i64,
    },
    /// Удалить заметку навсегда
    Rm {
        /// Номер заметки
        id: i64,
        /// Не спрашивать подтверждения
        #[arg(short, long)]
        force: bool,
    },
    /// Перенести заметку в нить или в инбокс
    Move {
        /// Номер заметки
        id: i64,
        /// Имя нити (создаётся при отсутствии)
        #[arg(required_unless_present = "inbox", conflicts_with = "inbox")]
        thread: Option<String>,
        /// Убрать из нити (в инбокс)
        #[arg(long)]
        inbox: bool,
    },
    /// Список нитей
    Threads,
    /// Работа с нитью
    Thread {
        #[command(subcommand)]
        cmd: ThreadCmd,
    },
    /// Список тегов
    Tags,
    /// Перечитать заметки, к которым давно не возвращались
    Revisit {
        /// Сколько заметок показать
        #[arg(short, long, default_value_t = 3, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
        /// Умный порядок: давность × PageRank × незавершённость (вопросы без ответа)
        #[arg(long)]
        smart: bool,
    },
    /// Статистика
    Stats,
    /// Аналитика: PageRank, достоверность, зрелость решений, вопросы без ответа
    Insights {
        /// Сколько записей показать в каждом разделе
        #[arg(short, long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=100))]
        limit: u16,
    },
    /// Экспорт в Markdown (по нитям) или JSON
    Export(ExportArgs),
    /// Импортировать заметки из JSON-бэкапа, Markdown- или Obsidian-экспорта
    Import {
        /// JSON-файл бэкапа, Markdown-файл или каталог Markdown/Obsidian-экспорта
        path: PathBuf,
        /// Полностью заменить базу содержимым JSON-бэкапа (восстановление)
        #[arg(long)]
        restore: bool,
    },
    /// Терминальный интерфейс
    Tui,
    /// Напечатать скрипт shell-дополнений (fish, bash, zsh)
    Completions {
        /// Оболочка
        #[arg(value_enum)]
        shell: Shell,
    },
}

#[derive(Debug, Subcommand)]
enum ThreadCmd {
    /// Создать нить
    New {
        /// Имя нити
        name: String,
        /// Описание нити
        #[arg(long)]
        summary: Option<String>,
    },
    /// Показать нить и её заметки
    Show {
        /// Имя или #ID нити
        key: String,
        /// Сколько заметок показать (0 — все)
        #[arg(short, long)]
        limit: Option<usize>,
    },
}

#[derive(Debug, Args)]
struct AddArgs {
    /// Текст заметки; «-» или пусто — читать stdin
    #[arg(value_name = "TEXT")]
    text: Vec<String>,
    /// Нить (создаётся, если её ещё нет)
    #[arg(short, long, value_name = "NAME")]
    thread: Option<String>,
    /// Тег (можно повторять)
    #[arg(long = "tag", value_name = "TAG")]
    tags: Vec<String>,
    /// Проект
    #[arg(short, long, value_name = "NAME")]
    project: Option<String>,
    /// Вид: thought, decision, question, finding (или по-русски)
    #[arg(short, long, value_parser = parse_kind, default_value = "thought")]
    kind: Kind,
    /// Уверенность: fact, hypothesis, observation (факт, гипотеза, наблюдение)
    #[arg(long, value_parser = parse_confidence, default_value = "fact")]
    confidence: Confidence,
    /// О чём думал / в каком контексте возникла мысль
    #[arg(long)]
    context: Option<String>,
    /// Зачем / что привело к этой мысли
    #[arg(long)]
    why: Option<String>,
    /// О чём вообще (тема, предмет)
    #[arg(long)]
    about: Option<String>,
    /// Сразу закрепить
    #[arg(long)]
    pin: bool,
}

#[derive(Debug, Args)]
struct ListArgs {
    /// Нить (имя или #ID)
    #[arg(short, long)]
    thread: Option<String>,
    /// Тег
    #[arg(long)]
    tag: Option<String>,
    /// Проект
    #[arg(short, long)]
    project: Option<String>,
    /// Вид: thought, decision, question, finding
    #[arg(short, long, value_parser = parse_kind)]
    kind: Option<Kind>,
    /// Уверенность: fact, hypothesis, observation (факт, гипотеза, наблюдение)
    #[arg(long, value_parser = parse_confidence)]
    confidence: Option<Confidence>,
    /// Только закреплённые
    #[arg(long)]
    pinned: bool,
    /// Только архивные
    #[arg(long)]
    archived: bool,
    /// Сколько показать (0 — все)
    #[arg(short, long, default_value_t = 20)]
    limit: usize,
}

#[derive(Debug, Args)]
struct SearchArgs {
    /// Поисковый запрос (слова через пробел)
    #[arg(required = true, value_name = "QUERY")]
    query: Vec<String>,
    /// Нить (имя или #ID)
    #[arg(short, long)]
    thread: Option<String>,
    /// Тег
    #[arg(long)]
    tag: Option<String>,
    /// Проект
    #[arg(short, long)]
    project: Option<String>,
    /// Вид: thought, decision, question, finding
    #[arg(short, long, value_parser = parse_kind)]
    kind: Option<Kind>,
    /// Уверенность: fact, hypothesis, observation (факт, гипотеза, наблюдение)
    #[arg(long, value_parser = parse_confidence)]
    confidence: Option<Confidence>,
    /// Искать и в архиве
    #[arg(long)]
    archived: bool,
    /// Сколько показать (0 — все)
    #[arg(short, long, default_value_t = 20)]
    limit: usize,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Shell {
    Fish,
    Bash,
    Zsh,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum ExportFormat {
    /// Markdown по нитям (каталог)
    Md,
    /// Полный JSON-бэкап (файл или stdout)
    Json,
    /// Obsidian-vault: заметки, wikilinks, MOC-нити, .canvas
    Obsidian,
}

#[derive(Debug, Args)]
struct ExportArgs {
    /// Каталог для Markdown/Obsidian или файл для JSON
    #[arg(short, long, value_name = "PATH")]
    out: Option<PathBuf>,
    /// Формат экспорта
    #[arg(short, long, value_enum, default_value_t = ExportFormat::Md)]
    format: ExportFormat,
}

fn parse_kind(s: &str) -> std::result::Result<Kind, String> {
    s.parse()
}

fn parse_confidence(s: &str) -> std::result::Result<Confidence, String> {
    s.parse()
}

#[cfg(unix)]
fn reset_sigpipe() {
    // Rust по умолчанию игнорирует SIGPIPE, и `nit list | head` падает с panic
    // при записи в закрытый канал. Возвращаем обычное поведение Unix CLI:
    // процесс завершается по SIGPIPE без сообщения об ошибке.
    // SAFETY: libc::signal(SIGPIPE, SIG_DFL) — стандартный POSIX-вызов с
    // константным обработчиком; возвращаемое значение не используется.
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
    }
}

#[cfg(not(unix))]
fn reset_sigpipe() {}

fn main() -> ExitCode {
    reset_sigpipe();
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("ошибка: {err}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let db_path = cli.db.unwrap_or_else(nit::default_db_path);
    let mut store = Store::open_with_backup(&db_path, cli.backup_dir.as_deref())?;
    match cli.cmd {
        Cmd::Add(args) => cmd_add(&mut store, args),
        Cmd::List(args) => cmd_list(&store, args),
        Cmd::Show { id } => cmd_show(&mut store, id),
        Cmd::Links { id } => cmd_links(&store, id),
        Cmd::Confidence { id, confidence } => {
            let old = store.get_note(id)?.confidence;
            let note = store.set_confidence(id, confidence, Utc::now())?;
            if old == note.confidence {
                println!(
                    "Уверенность заметки #{} уже {}.",
                    note.id,
                    note.confidence.label()
                );
            } else {
                println!(
                    "✓ Уверенность заметки #{}: {} → {}.",
                    note.id,
                    old.label(),
                    note.confidence.label()
                );
            }
            Ok(())
        }
        Cmd::Related { id, limit } => cmd_related(&store, id, limit as usize),
        Cmd::Search(args) => cmd_search(&store, args),
        Cmd::Edit { id } => cmd_edit(&mut store, id),
        Cmd::Tag { id, tags } => cmd_tag(&mut store, id, &tags),
        Cmd::Pin { id } => {
            let note = store.set_pinned(id, true, Utc::now())?;
            println!("★ Заметка #{} закреплена.", note.id);
            Ok(())
        }
        Cmd::Unpin { id } => {
            let note = store.set_pinned(id, false, Utc::now())?;
            println!("Заметка #{} откреплена.", note.id);
            Ok(())
        }
        Cmd::Archive { id } => {
            let note = store.set_archived(id, true, Utc::now())?;
            println!("Заметка #{} убрана в архив.", note.id);
            Ok(())
        }
        Cmd::Restore { id } => {
            let note = store.set_archived(id, false, Utc::now())?;
            println!("Заметка #{} возвращена из архива.", note.id);
            Ok(())
        }
        Cmd::Rm { id, force } => cmd_rm(&mut store, id, force),
        Cmd::Move { id, thread, inbox } => cmd_move(&mut store, id, thread, inbox),
        Cmd::Threads => cmd_threads(&store),
        Cmd::Thread { cmd } => match cmd {
            ThreadCmd::New { name, summary } => {
                cmd_thread_new(&mut store, &name, summary.as_deref())
            }
            ThreadCmd::Show { key, limit } => cmd_thread_show(&store, &key, limit),
        },
        Cmd::Tags => cmd_tags(&store),
        Cmd::Revisit { limit, smart } => cmd_revisit(&mut store, limit as usize, smart),
        Cmd::Stats => cmd_stats(&store),
        Cmd::Insights { limit } => cmd_insights(&store, limit as usize),
        Cmd::Export(args) => cmd_export(&store, args),
        Cmd::Import { path, restore } => cmd_import(&mut store, &path, restore),
        Cmd::Tui => tui::run(store),
        Cmd::Completions { shell } => {
            print!("{}", completions_script(shell));
            Ok(())
        }
    }
}

// ----------------------------------------------------------------------
// Команды
// ----------------------------------------------------------------------

fn cmd_add(store: &mut Store, args: AddArgs) -> Result<()> {
    let body = read_note_text(&args.text)?;
    let now = Utc::now();
    let thread_existed = match &args.thread {
        Some(name) => store.get_thread(name).is_ok(),
        None => true,
    };
    let new = NewNote {
        body,
        kind: args.kind,
        thread: args.thread,
        project: args.project,
        tags: args.tags,
        pinned: args.pin,
        confidence: args.confidence,
        context: args.context,
        why: args.why,
        about: args.about,
    };
    let note = store.add_note(&new, now)?;
    let mut parts: Vec<String> = Vec::new();
    if let Some(thread) = &note.thread {
        if thread_existed {
            parts.push(format!("нить «{thread}»"));
        } else {
            parts.push(format!("новая нить «{thread}»"));
        }
    }
    if !note.tags.is_empty() {
        parts.push(format!("теги: {}", note.tags.join(", ")));
    }
    if let Some(project) = &note.project {
        parts.push(format!("проект: {project}"));
    }
    if note.kind != Kind::Thought {
        parts.push(format!("вид: {}", note.kind.label()));
    }
    if note.confidence != Confidence::Fact {
        parts.push(format!("уверенность: {}", note.confidence.label()));
    }
    let suffix = if parts.is_empty() {
        String::new()
    } else {
        format!(" · {}", parts.join(" · "))
    };
    println!("✓ Заметка #{} записана{suffix}", note.id);
    Ok(())
}

fn read_note_text(parts: &[String]) -> Result<String> {
    let from_stdin = parts.is_empty() || (parts.len() == 1 && parts[0] == "-");
    let text = if from_stdin {
        if parts.is_empty() && std::io::stdin().is_terminal() {
            return Err(NitError::EmptyNote);
        }
        let mut buf = String::new();
        std::io::stdin().read_to_string(&mut buf)?;
        buf
    } else {
        parts.join(" ")
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(NitError::EmptyNote);
    }
    Ok(trimmed.to_string())
}

fn cmd_list(store: &Store, args: ListArgs) -> Result<()> {
    let filter = NoteFilter {
        scope: if args.archived {
            Scope::Archived
        } else {
            Scope::Active
        },
        thread: args.thread,
        tag: args.tag,
        project: args.project,
        kind: args.kind,
        confidence: args.confidence,
        pinned: if args.pinned { Some(true) } else { None },
        limit: if args.limit == 0 {
            None
        } else {
            Some(args.limit)
        },
    };
    let notes = store.list_notes(&filter)?;
    if notes.is_empty() {
        println!("Заметок не найдено.");
        return Ok(());
    }
    let now = Utc::now();
    print_note_list(&notes, &now);
    Ok(())
}

fn cmd_show(store: &mut Store, id: i64) -> Result<()> {
    let now = Utc::now();
    let note = store.show_note(id, now)?;
    print_note_full(&note, &now);
    let outgoing = store.outgoing_links(id)?;
    let incoming = store.incoming_links(id)?;
    if !outgoing.is_empty() || !incoming.is_empty() {
        println!();
        if !outgoing.is_empty() {
            let parts: Vec<String> = outgoing
                .iter()
                .map(|link| {
                    let mut text = if link.note.is_some() {
                        format!("#{}", link.id)
                    } else {
                        format!("#{} (пока нет)", link.id)
                    };
                    if let Some(rel) = &link.relation {
                        text.push_str(&format!(" [{rel}]"));
                    }
                    text
                })
                .collect();
            println!("Ссылается на: {}", parts.join(", "));
        }
        if !incoming.is_empty() {
            let parts: Vec<String> = incoming
                .iter()
                .map(|source| {
                    let relation = nit::model::extract_typed_links(&source.body)
                        .into_iter()
                        .find(|link| link.id == id)
                        .and_then(|link| link.relation);
                    match relation {
                        Some(rel) => format!("#{} [{rel}]", source.id),
                        None => format!("#{}", source.id),
                    }
                })
                .collect();
            println!("Ссылаются: {}", parts.join(", "));
        }
    }
    Ok(())
}

fn cmd_links(store: &Store, id: i64) -> Result<()> {
    let note = store.get_note(id)?;
    let outgoing = store.outgoing_links(id)?;
    let incoming = store.incoming_links(id)?;
    println!("Связи заметки #{} · {}", note.id, note.kind.label());
    if outgoing.is_empty() && incoming.is_empty() {
        println!("Связей нет. Чтобы сослаться на заметку, напишите в тексте [[#ID]].");
        return Ok(());
    }
    let now = Utc::now();
    if !outgoing.is_empty() {
        println!("Ссылается на:");
        for link in &outgoing {
            let suffix = match &link.relation {
                Some(rel) => format!(" {rel}"),
                None => String::new(),
            };
            match &link.note {
                Some(target) => print_link_line(target, &now),
                None => println!("  #{:<4} (заметка пока не создана)", link.id),
            }
            if !suffix.is_empty() {
                println!("      отношение:{suffix}");
            }
        }
    }
    if !incoming.is_empty() {
        println!("Ссылаются:");
        for source in &incoming {
            print_link_line(source, &now);
            if let Some(rel) = nit::model::extract_typed_links(&source.body)
                .into_iter()
                .find(|link| link.id == id)
                .and_then(|link| link.relation)
            {
                println!("      отношение: {rel}");
            }
        }
    }
    Ok(())
}

fn cmd_related(store: &Store, id: i64, limit: usize) -> Result<()> {
    let now = Utc::now();
    let note = store.get_note(id)?;
    let items = insights::related(store, id, limit)?;
    if items.is_empty() {
        println!("Похожих заметок для #{} не найдено.", note.id);
        return Ok(());
    }
    println!("Похожие заметки для #{}:\n", note.id);
    for item in &items {
        println!(
            "  #{:<4} {:.2}  {}  {}  {}",
            item.note.id,
            item.score,
            fit_left(item.note.kind.label(), 8),
            fit_left(item.note.thread.as_deref().unwrap_or("—"), 18),
            truncate_chars(&collapse_ws(&item.note.body), 56)
        );
        let mut reasons: Vec<String> = vec![format!("текст {:.2}", item.text_score)];
        if item.linked {
            reasons.push("ссылка +0.20".to_string());
        }
        if item.shared_tags > 0 {
            reasons.push(format!("общие теги: {}", item.shared_tags));
        }
        if item.same_thread {
            reasons.push("та же нить".to_string());
        }
        println!("      {}", reasons.join(" · "));
    }
    let _ = now;
    Ok(())
}

fn print_link_line(note: &Note, now: &DateTime<Utc>) {
    println!(
        "  #{:<4} {}  {}  {}  {}",
        note.id,
        fit_left(&format_short(&note.created_at, now), 18),
        fit_left(note.kind.label(), 8),
        fit_left(note.thread.as_deref().unwrap_or("—"), 18),
        truncate_chars(&collapse_ws(&note.body), 64)
    );
}

fn cmd_search(store: &Store, args: SearchArgs) -> Result<()> {
    let query = args.query.join(" ");
    let filter = NoteFilter {
        scope: if args.archived {
            Scope::All
        } else {
            Scope::Active
        },
        thread: args.thread,
        tag: args.tag,
        project: args.project,
        kind: args.kind,
        confidence: args.confidence,
        pinned: None,
        limit: None,
    };
    let limit = if args.limit == 0 {
        None
    } else {
        Some(args.limit)
    };
    let hits = store.search(&query, &filter, limit)?;
    if hits.is_empty() {
        println!("Ничего не найдено по запросу «{}».", query.trim());
        return Ok(());
    }
    let now = Utc::now();
    for hit in &hits {
        println!(
            "#{:<4} {}  {}  {}",
            hit.note.id,
            fit_left(&format_short(&hit.note.created_at, &now), 18),
            fit_left(hit.note.kind.label(), 8),
            hit.note.thread.as_deref().unwrap_or("—")
        );
        println!("      {}", hit.snippet);
    }
    Ok(())
}

fn cmd_edit(store: &mut Store, id: i64) -> Result<()> {
    let note = store.get_note(id)?;
    match editor::edit_text(&note.body)? {
        EditOutcome::Unchanged => {
            println!("Без изменений.");
            Ok(())
        }
        EditOutcome::Empty => {
            println!("Пустой текст — изменение отменено.");
            Ok(())
        }
        EditOutcome::Changed(text) => match store.update_body(id, &text, Utc::now()) {
            Ok(updated) => {
                println!("✓ Заметка #{} обновлена.", updated.id);
                Ok(())
            }
            Err(err) => match editor::preserve_draft(&text) {
                Ok(path) => Err(NitError::Other(format!(
                    "не удалось сохранить заметку #{id}: {err}; набранный текст сохранён в {}",
                    path.display()
                ))),
                Err(draft_err) => Err(NitError::Other(format!(
                    "не удалось сохранить заметку #{id}: {err}; черновик тоже не сохранился: {draft_err}"
                ))),
            },
        },
    }
}

fn cmd_tag(store: &mut Store, id: i64, ops: &[String]) -> Result<()> {
    let now = Utc::now();
    store.get_note(id)?;
    let has_plus = ops.iter().any(|t| t.starts_with('+'));
    let has_minus = ops.iter().any(|t| t.starts_with('-'));
    let incremental = ops.iter().all(|t| t.starts_with('+') || t.starts_with('-'));
    if !incremental && (has_plus || has_minus) {
        return Err(NitError::Other(
            "нельзя смешивать «+тег»/«-тег» с заменой всего набора".into(),
        ));
    }
    let note = if incremental {
        let mut add: Vec<String> = Vec::new();
        let mut remove: Vec<String> = Vec::new();
        for op in ops {
            if let Some(rest) = op.strip_prefix('+') {
                if !rest.trim().is_empty() {
                    add.push(rest.trim().to_string());
                }
            } else if let Some(rest) = op.strip_prefix('-')
                && !rest.trim().is_empty()
            {
                remove.push(rest.trim().to_string());
            }
        }
        if !remove.is_empty() {
            store.remove_tags(id, &remove, now)?;
        }
        if !add.is_empty() {
            store.add_tags(id, &add, now)?;
        }
        store.get_note(id)?
    } else {
        store.replace_tags(id, ops, now)?
    };
    if note.tags.is_empty() {
        println!("✓ У заметки #{} нет тегов.", note.id);
    } else {
        println!("✓ Теги заметки #{}: {}", note.id, note.tags.join(", "));
    }
    Ok(())
}

fn cmd_rm(store: &mut Store, id: i64, force: bool) -> Result<()> {
    let note = store.get_note(id)?;
    if !force {
        let prompt = format!(
            "Удалить заметку #{} «{}»? [y/N] ",
            note.id,
            truncate_chars(&collapse_ws(&note.body), 50)
        );
        if !confirm(&prompt)? {
            println!("Отменено.");
            return Ok(());
        }
    }
    store.delete_note(id)?;
    println!("Заметка #{} удалена.", id);
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool> {
    if !std::io::stdin().is_terminal() {
        return Err(NitError::Other(
            "для удаления нужно подтверждение; в неинтерактивном режиме добавьте --force".into(),
        ));
    }
    print!("{prompt}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    std::io::stdin().read_line(&mut line)?;
    let answer = line.trim().to_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes" | "д" | "да"))
}

fn cmd_move(store: &mut Store, id: i64, thread: Option<String>, inbox: bool) -> Result<()> {
    let now = Utc::now();
    let note = if inbox {
        store.move_note(id, None, now)?
    } else {
        let name = thread
            .as_deref()
            .ok_or_else(|| NitError::Other("укажите нить или флаг --inbox".into()))?;
        store.move_note(id, Some(name), now)?
    };
    match &note.thread {
        Some(name) => println!("✓ Заметка #{} перенесена в нить «{}».", note.id, name),
        None => println!("✓ Заметка #{} перенесена в инбокс (без нити).", note.id),
    }
    Ok(())
}

fn cmd_threads(store: &Store) -> Result<()> {
    let now = Utc::now();
    let threads = store.list_threads()?;
    if threads.is_empty() {
        println!("Нитей пока нет. Создать: nit thread new \"Название\"");
        return Ok(());
    }
    println!("Нити ({})", threads.len());
    for summary in &threads {
        let mut count = plural_ru(summary.note_count, "заметка", "заметки", "заметок");
        if summary.archived_count > 0 {
            count.push_str(&format!(" (+{} в архиве)", summary.archived_count));
        }
        let updated_at = summary.last_note_at.unwrap_or(summary.thread.updated_at);
        let mut details = vec![
            count,
            format!("обновлена {}", format_short(&updated_at, &now)),
        ];
        if !summary.thread.summary.is_empty() {
            details.push(format!(
                "«{}»",
                truncate_chars(&collapse_ws(&summary.thread.summary), 60)
            ));
        }
        println!(
            "  #{:<3} {}  {}",
            summary.thread.id,
            fit_left(&summary.thread.name, 22),
            details.join(" · ")
        );
    }
    Ok(())
}

fn cmd_thread_new(store: &mut Store, name: &str, summary: Option<&str>) -> Result<()> {
    let now = Utc::now();
    let thread = store.create_thread(name, summary.unwrap_or(""), now)?;
    let suffix = if thread.summary.is_empty() {
        String::new()
    } else {
        format!(" · {}", collapse_ws(&thread.summary))
    };
    println!("✓ Нить #{} «{}» создана{suffix}", thread.id, thread.name);
    Ok(())
}

fn cmd_thread_show(store: &Store, key: &str, limit: Option<usize>) -> Result<()> {
    let now = Utc::now();
    let thread = store.get_thread(key)?;
    let summaries = store.list_threads()?;
    let summary = summaries.iter().find(|s| s.thread.id == thread.id);
    let active = summary.map(|s| s.note_count).unwrap_or(0);
    let archived = summary.map(|s| s.archived_count).unwrap_or(0);

    let limit = match limit {
        Some(0) | None => None,
        Some(n) => Some(n),
    };
    let notes = store.list_notes(&NoteFilter {
        thread: Some(format!("#{}", thread.id)),
        limit,
        ..Default::default()
    })?;

    println!("Нить #{} · {}", thread.id, thread.name);
    if !thread.summary.is_empty() {
        println!("«{}»", collapse_ws(&thread.summary));
    }
    let mut meta = format!(
        "{} · создана {} · обновлена {}",
        plural_ru(active, "заметка", "заметки", "заметок"),
        format_short(&thread.created_at, &now),
        format_short(&thread.updated_at, &now)
    );
    if archived > 0 {
        meta.push_str(&format!(" · в архиве {archived}"));
    }
    println!("{meta}");
    println!();
    if notes.is_empty() {
        println!(
            "В нити пока нет активных заметок. Добавить: nit add \"…\" --thread \"{}\"",
            thread.name
        );
    } else {
        print_note_list(&notes, &now);
    }
    Ok(())
}

fn cmd_tags(store: &Store) -> Result<()> {
    let tags = store.list_tags()?;
    if tags.is_empty() {
        println!("Тегов пока нет.");
        return Ok(());
    }
    println!("Теги ({})", tags.len());
    for tag in &tags {
        println!(
            "  {}  {}",
            fit_left(&tag.name, 22),
            plural_ru(tag.count, "заметка", "заметки", "заметок")
        );
    }
    Ok(())
}

fn cmd_revisit(store: &mut Store, limit: usize, smart: bool) -> Result<()> {
    let now = Utc::now();
    if smart {
        let candidates = insights::smart_revisit(store, now)?;
        if candidates.is_empty() {
            println!("Активных заметок нет — запишите первую: nit add \"…\"");
            return Ok(());
        }
        let count_text = plural_ru(
            candidates.len().min(limit) as i64,
            "заметка",
            "заметки",
            "заметок",
        );
        let mut chars = count_text.chars();
        let heading = match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => count_text,
        };
        println!("{heading} — умный порядок (давность × PageRank × незавершённость):\n");
        for item in candidates.into_iter().take(limit) {
            let reason = if item.unfinished {
                nit::model::RevisitReason::UnansweredQuestion
            } else if item.note.visits == 0 {
                nit::model::RevisitReason::NeverVisited
            } else {
                nit::model::RevisitReason::NotVisitedLong
            };
            let shown = store.show_note(item.note.id, now)?;
            println!("{}", "─".repeat(56));
            print_note_full(&shown, &now);
            println!(
                "Причина возврата: {}\nОценка: {:.2} (давность {:.1} дн · центральность {:.2}{})",
                reason.label(),
                item.score,
                item.stale_days,
                item.centrality,
                if item.unfinished {
                    " · вопрос без ответа"
                } else {
                    ""
                }
            );
            println!();
        }
        println!("Эти заметки отмечены просмотренными.");
        return Ok(());
    }
    let items = store.revisit_items(limit, now)?;
    if items.is_empty() {
        println!("Активных заметок нет — запишите первую: nit add \"…\"");
        return Ok(());
    }
    let count_text = plural_ru(items.len() as i64, "заметка", "заметки", "заметок");
    let mut chars = count_text.chars();
    let heading = match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => count_text,
    };
    println!("{heading}, к которым стоит вернуться:\n");
    for item in &items {
        println!("{}", "─".repeat(56));
        print_note_full(&item.note, &now);
        println!("Причина возврата: {}", item.reason.label());
        println!();
    }
    println!("Эти заметки отмечены просмотренными.");
    Ok(())
}

fn cmd_stats(store: &Store) -> Result<()> {
    let now = Utc::now();
    let stats = store.stats(now)?;
    println!("Нить · статистика\n");
    println!(
        "Заметок:          {} (активных {} · в архиве {} · закреплено {})",
        stats.notes_total, stats.notes_active, stats.notes_archived, stats.notes_pinned
    );
    println!("Нитей:            {}", stats.threads);
    println!("Тегов:            {}", stats.tags);
    println!("Проектов:         {}", stats.projects);
    println!("Слов:             {}", stats.words);
    let kinds: Vec<String> = stats
        .by_kind
        .iter()
        .map(|(kind, count)| format!("{} {}", kind.label(), count))
        .collect();
    println!("По видам:         {}", kinds.join(" · "));
    println!("Сегодня:          {}", stats.notes_today);
    println!("За 7 дней:        {}", stats.notes_week);
    match stats.oldest {
        Some(dt) => println!("Самая старая:     {}", format_full(&dt)),
        None => println!("Самая старая:     —"),
    }
    match stats.newest {
        Some(dt) => println!("Последняя:        {}", format_full(&dt)),
        None => println!("Последняя:        —"),
    }
    Ok(())
}

fn cmd_insights(store: &Store, limit: usize) -> Result<()> {
    let now = Utc::now();
    let data = insights::compute(store, now, limit)?;
    println!("Нить · инсайты\n");
    println!(
        "Заметок:          {} (активных {})",
        data.notes_total, data.active
    );
    println!("Связей:           {}", data.edges);

    println!("\nСамые связные (PageRank):");
    if data.top.is_empty() {
        println!("  —");
    }
    for item in &data.top {
        println!(
            "  #{:<4} {:.4}  {}  {}  {}",
            item.note.id,
            item.score,
            fit_left(item.note.kind.label(), 8),
            fit_left(item.note.thread.as_deref().unwrap_or("—"), 18),
            truncate_chars(&collapse_ws(&item.note.body), 54)
        );
    }

    println!(
        "\nВопросы без ответа ({}):",
        data.unanswered_questions.len()
    );
    if data.unanswered_questions.is_empty() {
        println!("  —");
    }
    for note in &data.unanswered_questions {
        println!(
            "  #{:<4} {}  {}",
            note.id,
            fit_left(note.thread.as_deref().unwrap_or("—"), 18),
            truncate_chars(&collapse_ws(&note.body), 64)
        );
    }

    println!("\nГипотезы и наблюдения (не факты):");
    if data.non_facts.is_empty() {
        println!("  —");
    }
    for item in &data.non_facts {
        println!(
            "  #{:<4} [{}] достоверность {:.2} (за: {:.1} · против: {:.1})  {}",
            item.note.id,
            item.note.confidence.label(),
            item.reliability,
            item.support,
            item.contradict,
            truncate_chars(&collapse_ws(&item.note.body), 54)
        );
    }

    println!("\nКалибровка уверенности:");
    println!(
        "  сейчас: фактов {} · гипотез {} · наблюдений {}",
        data.calibration.current_facts,
        data.calibration.current_hypotheses,
        data.calibration.current_observations
    );
    let rate = if data.calibration.hypotheses_total > 0 {
        data.calibration.moved_to_fact as f64 / data.calibration.hypotheses_total as f64 * 100.0
    } else {
        0.0
    };
    println!(
        "  гипотез всего: {} · переведены в факт: {} ({:.0}%)",
        data.calibration.hypotheses_total, data.calibration.moved_to_fact, rate
    );
    println!(
        "  (перевод — смена уверенности, а не проверка; доказательства — \
         входящие ссылки «подтверждает»/«опровергает»)"
    );

    println!("\nЗрелость решений (топ):");
    if data.mature_decisions.is_empty() {
        println!("  —");
    }
    for item in &data.mature_decisions {
        println!(
            "  #{:<4} зрелость {:.2} · достоверность {:.2} · за/против {:.1}/{:.1}  {}",
            item.note.id,
            item.maturity.unwrap_or(0.0),
            item.reliability,
            item.support,
            item.contradict,
            truncate_chars(&collapse_ws(&item.note.body), 46)
        );
    }
    Ok(())
}

fn cmd_export(store: &Store, args: ExportArgs) -> Result<()> {
    let now = Utc::now();
    match args.format {
        ExportFormat::Md => {
            let out = args.out.unwrap_or_else(|| PathBuf::from("nit-export"));
            let summary = export::export_markdown(store, &out, now)?;
            println!(
                "✓ Экспорт Markdown: {} · {} → {}",
                plural_ru(summary.notes as i64, "заметка", "заметки", "заметок"),
                plural_ru(summary.threads as i64, "нить", "нити", "нитей"),
                out.display()
            );
            for file in &summary.files {
                println!("  {file}");
            }
        }
        ExportFormat::Json => match args.out {
            Some(path) => {
                let data = export::build_json_export(store, now)?;
                let count = data.notes.len() as i64;
                let mut text = serde_json::to_string_pretty(&data)?;
                text.push('\n');
                export::write_file_atomic(&path, text.as_bytes())?;
                println!(
                    "✓ JSON-бэкап: {} → {}",
                    plural_ru(count, "заметка", "заметки", "заметок"),
                    path.display()
                );
            }
            None => {
                print!("{}", export::render_json(store, now)?);
            }
        },
        ExportFormat::Obsidian => {
            let out = args.out.unwrap_or_else(|| PathBuf::from("nit-obsidian"));
            let summary = export::export_obsidian(store, &out, now)?;
            println!(
                "✓ Экспорт Obsidian: {} · {} → {}",
                plural_ru(summary.notes as i64, "заметка", "заметки", "заметок"),
                plural_ru(summary.threads as i64, "нить", "нити", "нитей"),
                out.display()
            );
            println!("  файлов: {}", summary.files);
            println!("  карта:  {}", out.join(&summary.canvas).display());
            if !summary.conflicts.is_empty() {
                println!(
                    "⚠ Не перезаписано файлов с неимпортированными правками: {}",
                    summary.conflicts.len()
                );
                for file in &summary.conflicts {
                    println!("  {file}");
                }
                println!("  Сначала выполните: nit import {}", out.display());
            }
        }
    }
    Ok(())
}

fn completions_script(shell: Shell) -> &'static str {
    match shell {
        Shell::Fish => {
            r#"# Дополнения для «Нити» (nit): добавьте в ~/.config/fish/completions/nit.fish
complete -c nit -f
complete -c nit -n "__fish_use_subcommand" -a add -d "Записать заметку"
complete -c nit -n "__fish_use_subcommand" -a list -d "Показать заметки"
complete -c nit -n "__fish_use_subcommand" -a show -d "Показать заметку целиком"
complete -c nit -n "__fish_use_subcommand" -a links -d "Связи заметки"
complete -c nit -n "__fish_use_subcommand" -a related -d "Похожие заметки"
complete -c nit -n "__fish_use_subcommand" -a confidence -d "Сменить уверенность"
complete -c nit -n "__fish_use_subcommand" -a search -d "Полнотекстовый поиск"
complete -c nit -n "__fish_use_subcommand" -a edit -d "Редактировать в \$EDITOR"
complete -c nit -n "__fish_use_subcommand" -a tag -d "Изменить теги"
complete -c nit -n "__fish_use_subcommand" -a pin -d "Закрепить"
complete -c nit -n "__fish_use_subcommand" -a unpin -d "Открепить"
complete -c nit -n "__fish_use_subcommand" -a archive -d "В архив"
complete -c nit -n "__fish_use_subcommand" -a restore -d "Из архива"
complete -c nit -n "__fish_use_subcommand" -a rm -d "Удалить заметку"
complete -c nit -n "__fish_use_subcommand" -a move -d "Перенести в нить"
complete -c nit -n "__fish_use_subcommand" -a threads -d "Список нитей"
complete -c nit -n "__fish_use_subcommand" -a thread -d "Работа с нитью"
complete -c nit -n "__fish_use_subcommand" -a tags -d "Список тегов"
complete -c nit -n "__fish_use_subcommand" -a revisit -d "Перечитать забытое"
complete -c nit -n "__fish_seen_subcommand_from revisit" -l smart -d "Умный порядок"
complete -c nit -n "__fish_use_subcommand" -a stats -d "Статистика"
complete -c nit -n "__fish_use_subcommand" -a insights -d "Аналитика и PageRank"
complete -c nit -n "__fish_use_subcommand" -a export -d "Экспорт"
complete -c nit -n "__fish_use_subcommand" -a import -d "Импорт"
complete -c nit -n "__fish_use_subcommand" -a tui -d "Терминальный интерфейс"
complete -c nit -n "__fish_use_subcommand" -a completions -d "Shell-дополнения"
complete -c nit -n "__fish_seen_subcommand_from thread" -a "new show" -d "Подкоманда нити"
complete -c nit -n "__fish_seen_subcommand_from add" -s t -l thread -r -d "Нить"
complete -c nit -n "__fish_seen_subcommand_from add" -l tag -r -d "Тег"
complete -c nit -n "__fish_seen_subcommand_from add" -s p -l project -r -d "Проект"
complete -c nit -n "__fish_seen_subcommand_from add" -s k -l kind -a "thought decision question finding мысль решение вопрос находка" -d "Вид"
complete -c nit -n "__fish_seen_subcommand_from add" -l confidence -a "fact hypothesis observation факт гипотеза наблюдение" -d "Уверенность"
complete -c nit -n "__fish_seen_subcommand_from add" -l context -r -d "О чём думал"
complete -c nit -n "__fish_seen_subcommand_from add" -l why -r -d "Зачем / что привело"
complete -c nit -n "__fish_seen_subcommand_from add" -l about -r -d "О чём вообще"
complete -c nit -n "__fish_seen_subcommand_from add" -l pin -d "Закрепить"
complete -c nit -n "__fish_seen_subcommand_from list" -s t -l thread -r -d "Нить"
complete -c nit -n "__fish_seen_subcommand_from list" -l tag -r -d "Тег"
complete -c nit -n "__fish_seen_subcommand_from list" -s p -l project -r -d "Проект"
complete -c nit -n "__fish_seen_subcommand_from list" -s k -l kind -a "thought decision question finding мысль решение вопрос находка" -d "Вид"
complete -c nit -n "__fish_seen_subcommand_from list" -l confidence -a "fact hypothesis observation факт гипотеза наблюдение" -d "Уверенность"
complete -c nit -n "__fish_seen_subcommand_from list" -l pinned -d "Только закреплённые"
complete -c nit -n "__fish_seen_subcommand_from list" -l archived -d "Только архивные"
complete -c nit -n "__fish_seen_subcommand_from list" -s l -l limit -r -d "Сколько показать"
complete -c nit -n "__fish_seen_subcommand_from search" -s t -l thread -r -d "Нить"
complete -c nit -n "__fish_seen_subcommand_from search" -l tag -r -d "Тег"
complete -c nit -n "__fish_seen_subcommand_from search" -s p -l project -r -d "Проект"
complete -c nit -n "__fish_seen_subcommand_from search" -s k -l kind -a "thought decision question finding мысль решение вопрос находка" -d "Вид"
complete -c nit -n "__fish_seen_subcommand_from search" -l confidence -a "fact hypothesis observation факт гипотеза наблюдение" -d "Уверенность"
complete -c nit -n "__fish_seen_subcommand_from search" -l archived -d "Искать и в архиве"
complete -c nit -n "__fish_seen_subcommand_from search" -s l -l limit -r -d "Сколько показать"
complete -c nit -n "__fish_seen_subcommand_from export" -s o -l out -r -d "Путь"
complete -c nit -n "__fish_seen_subcommand_from export" -s f -l format -a "md json obsidian" -d "Формат"
complete -c nit -n "__fish_seen_subcommand_from import" -a "(__fish_complete_path)" -d "Файл или каталог"
complete -c nit -n "__fish_seen_subcommand_from completions" -a "fish bash zsh" -d "Оболочка"
complete -c nit -l db -r -d "Путь к базе"
complete -c nit -l backup-dir -r -d "Каталог резервных копий"
complete -c nit -l version -d "Версия"
complete -c nit -l help -d "Справка"
"#
        }
        Shell::Bash => {
            r#"# Дополнения для «Нити» (nit): добавьте в ~/.bashrc или /etc/bash_completion.d/nit
_nit_completion() {
    local cur prev words subcmd
    cur="${COMP_WORDS[COMP_CWORD]}"
    prev="${COMP_WORDS[COMP_CWORD-1]}"
    subcmd="${COMP_WORDS[1]}"
    local cmds="add list show links related confidence search edit tag pin unpin archive restore rm move threads thread tags revisit stats insights export import tui completions"
    local global="--db --backup-dir --version --help"
    if [[ $COMP_CWORD -eq 1 ]]; then
        COMPREPLY=( $(compgen -W "$cmds $global" -- "$cur") )
        return 0
    fi
    local opts="$global"
    case "$subcmd" in
        add) opts="--thread -t --tag --project -p --kind -k --confidence --pin $global" ;;
        list) opts="--thread -t --tag --project -p --kind -k --confidence --pinned --archived --limit -l $global" ;;
        search) opts="--thread -t --tag --project -p --kind -k --confidence --archived --limit -l $global" ;;
        thread) opts="new show $global" ;;
        export) opts="--out -o --format -f md json obsidian $global" ;;
        import) COMPREPLY=( $(compgen -f -- "$cur") ); return 0 ;;
        completions) opts="fish bash zsh $global" ;;
        *) opts="$global" ;;
    esac
    COMPREPLY=( $(compgen -W "$opts" -- "$cur") )
    return 0
}
complete -F _nit_completion nit
"#
        }
        Shell::Zsh => {
            r#"#compdef nit
# Дополнения для «Нити» (nit): положите в файл _nit в каталог $fpath
_nit() {
    local -a commands
    commands=(
        'add:Записать заметку'
        'list:Показать заметки'
        'show:Показать заметку целиком'
        'links:Связи заметки'
        'related:Похожие заметки'
        'confidence:Сменить уверенность'
        'search:Полнотекстовый поиск'
        'edit:Редактировать в $EDITOR'
        'tag:Изменить теги'
        'pin:Закрепить'
        'unpin:Открепить'
        'archive:В архив'
        'restore:Из архива'
        'rm:Удалить заметку'
        'move:Перенести в нить'
        'threads:Список нитей'
        'thread:Работа с нитью'
        'tags:Список тегов'
        'revisit:Перечитать забытое'
        'stats:Статистика'
        'insights:Аналитика и PageRank'
        'export:Экспорт'
        'import:Импорт'
        'tui:Терминальный интерфейс'
        'completions:Shell-дополнения'
    )
    _arguments -C \
        '--db[Путь к базе]:file:_files' \
        '--backup-dir[Каталог резервных копий]:dir:_directories' \
        '--version[Версия]' \
        '--help[Справка]' \
        '1: :->command' \
        '*::arg:->args'
    case $state in
        command)
            _describe 'команда nit' commands
            ;;
        args)
            case $words[1] in
                add)
                    _arguments '--thread[Нить]:thread:' '--tag[Тег]:tag:' '--project[Проект]:project:' \
                        '--kind[Вид]:kind:(thought decision question finding мысль решение вопрос находка)' \
                        '--confidence[Уверенность]:confidence:(fact hypothesis observation факт гипотеза наблюдение)' \
                        '--pin[Закрепить]'
                    ;;
                list|search)
                    _arguments '--thread[Нить]:thread:' '--tag[Тег]:tag:' '--project[Проект]:project:' \
                        '--kind[Вид]:kind:(thought decision question finding мысль решение вопрос находка)' \
                        '--confidence[Уверенность]:confidence:(fact hypothesis observation факт гипотеза наблюдение)' \
                        '--archived[В архиве]' '--limit[Сколько]:n:'
                    ;;
                export)
                    _arguments '--out[Путь]:path:_files' '--format[Формат]:format:(md json obsidian)'
                    ;;
                import)
                    _files
                    ;;
                completions)
                    _values 'оболочка' fish bash zsh
                    ;;
                thread)
                    _values 'подкоманда' new show
                    ;;
            esac
            ;;
    esac
}
_nit "$@"
"#
        }
    }
}

fn cmd_import(store: &mut Store, path: &Path, restore: bool) -> Result<()> {
    let now = Utc::now();
    let is_json = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
    if restore {
        if path.is_dir() || !is_json {
            return Err(NitError::Other(
                "восстановление (--restore) возможно только из JSON-бэкапа".into(),
            ));
        }
        let text = std::fs::read_to_string(path)?;
        let export: export::JsonExport = serde_json::from_str(&text)?;
        if export.version == 0 || export.version > export::JSON_VERSION {
            return Err(NitError::Other(format!(
                "неподдерживаемая версия JSON-бэкапа: {} (поддерживается 1..={})",
                export.version,
                export::JSON_VERSION
            )));
        }
        let summary =
            store.restore_export(&export.threads, &export.notes, &export.confidence_history)?;
        println!(
            "✓ Восстановление JSON: заметок {}, нитей {}, записей журнала уверенности {}.",
            summary.notes_added,
            summary.threads_added,
            export.confidence_history.len()
        );
        return Ok(());
    }
    if path.is_dir() && path.join(".obsidian").is_dir() {
        let notes = export::parse_obsidian_vault(path, now)?;
        let summary = store.import_obsidian_notes(&notes)?;
        let conflicts = if summary.notes_conflicts > 0 {
            format!(", конфликтов {}", summary.notes_conflicts)
        } else {
            String::new()
        };
        println!(
            "✓ Импорт Obsidian: добавлено заметок {}, обновлено {}{}.",
            summary.notes_added, summary.notes_updated, conflicts
        );
        return Ok(());
    }
    if path.is_dir() {
        let (threads, notes) = export::parse_markdown_dir(path, now)?;
        let summary = store.import_export(&threads, &notes)?;
        println!(
            "✓ Импорт Markdown: заметок добавлено {} (пропущено {}), нитей добавлено {}.",
            summary.notes_added, summary.notes_skipped, summary.threads_added
        );
        return Ok(());
    }
    if is_json {
        let text = std::fs::read_to_string(path)?;
        let export: export::JsonExport = serde_json::from_str(&text)?;
        if export.version == 0 || export.version > export::JSON_VERSION {
            return Err(NitError::Other(format!(
                "неподдерживаемая версия JSON-бэкапа: {} (поддерживается 1..={})",
                export.version,
                export::JSON_VERSION
            )));
        }
        let summary = store.import_export_with_history(
            &export.threads,
            &export.notes,
            &export.confidence_history,
        )?;
        println!(
            "✓ Импорт JSON: заметок добавлено {} (пропущено {}), нитей добавлено {}.",
            summary.notes_added, summary.notes_skipped, summary.threads_added
        );
        return Ok(());
    }
    let (threads, notes) = export::parse_markdown_file(path, now)?;
    let summary = store.import_export(&threads, &notes)?;
    println!(
        "✓ Импорт Markdown: заметок добавлено {} (пропущено {}), нитей добавлено {}.",
        summary.notes_added, summary.notes_skipped, summary.threads_added
    );
    Ok(())
}

// ----------------------------------------------------------------------
// Вывод заметок
// ----------------------------------------------------------------------

fn print_note_list(notes: &[Note], now: &DateTime<Utc>) {
    for note in notes {
        let pin = if note.pinned { "★" } else { " " };
        let thread = note.thread.as_deref().unwrap_or("—");
        println!(
            "#{:<4} {} {}  {}  {}  {}",
            note.id,
            pin,
            fit_left(&format_short(&note.created_at, now), 18),
            fit_left(note.kind.label(), 8),
            fit_left(&truncate_chars(thread, 18), 18),
            truncate_chars(&collapse_ws(&note.body), 64)
        );
        let mut meta: Vec<String> = Vec::new();
        if !note.tags.is_empty() {
            meta.push(format!("теги: {}", note.tags.join(", ")));
        }
        if let Some(project) = &note.project {
            meta.push(format!("проект: {project}"));
        }
        if note.confidence != Confidence::Fact {
            meta.push(format!("уверенность: {}", note.confidence.label()));
        }
        if !meta.is_empty() {
            println!("      {}", meta.join(" · "));
        }
    }
}

fn print_note_full(note: &Note, _now: &DateTime<Utc>) {
    let mut header = format!(
        "#{} · {} · {}",
        note.id,
        note.kind.label(),
        format_full(&note.created_at)
    );
    if note.pinned {
        header.push_str(" · ★ закреплено");
    }
    if note.archived {
        header.push_str(" · в архиве");
    }
    println!("{header}");

    let mut meta: Vec<String> = Vec::new();
    match &note.thread {
        Some(thread) => meta.push(format!("Нить: {thread}")),
        None => meta.push("Без нити".to_string()),
    }
    if let Some(project) = &note.project {
        meta.push(format!("Проект: {project}"));
    }
    println!("{}", meta.join(" · "));
    if !note.tags.is_empty() {
        println!("Теги: {}", note.tags.join(", "));
    }
    if note.confidence != Confidence::Fact {
        println!("Уверенность: {}", note.confidence.label());
    }
    if let Some(context) = &note.context {
        println!("Контекст: {context}");
    }
    if let Some(why) = &note.why {
        println!("Зачем: {why}");
    }
    if let Some(about) = &note.about {
        println!("О чём: {about}");
    }
    if note.updated_at > note.created_at {
        println!("Изменена: {}", format_full(&note.updated_at));
    }
    println!();
    println!("{}", note.body);
    println!();
    let mut visits = format!("Просмотров: {}", note.visits);
    if let Some(last) = &note.last_visited_at {
        visits.push_str(&format!(" · последний раз {}", format_full(last)));
    }
    println!("{visits}");
}
