//! Интеграционные тесты бинарника `nit`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

struct Ctx {
    dir: TempDir,
}

/// Команда `nit` в изолированном окружении: переменные пользователя
/// (`NIT_DB`, `NIT_BACKUP_DIR` и редактор) не должны влиять на тесты.
fn isolated_command() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_nit"));
    cmd.env_remove("NIT_DB")
        .env_remove("NIT_BACKUP_DIR")
        .env_remove("VISUAL")
        .env_remove("EDITOR")
        .env_remove("XDG_DATA_HOME");
    cmd
}

impl Ctx {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn db(&self) -> PathBuf {
        self.dir.path().join("nit.db")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut cmd = isolated_command();
        cmd.arg("--db").arg(self.db()).args(args);
        cmd
    }

    fn output(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn ok(&self, args: &[&str]) -> String {
        let out = self.output(args);
        assert!(
            out.status.success(),
            "команда {args:?} завершилась с {:?}\nstdout: {}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }

    fn fail(&self, args: &[&str]) -> (Option<i32>, String) {
        let out = self.output(args);
        let code = out.status.code();
        assert!(
            !out.status.success(),
            "команда {args:?} неожиданно успешна:\n{}",
            String::from_utf8_lossy(&out.stdout)
        );
        let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
        (code, stderr)
    }

    fn ok_stdin(&self, args: &[&str], input: &str) -> String {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "команда {args:?} со stdin завершилась с {:?}\nstderr: {}",
            out.status.code(),
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).unwrap();
    }
    path
}

#[test]
fn add_list_show_and_visits() {
    let ctx = Ctx::new();
    let out = ctx.ok(&[
        "add",
        "Память — это умение возвращаться к важному.",
        "--thread",
        "Память",
        "--tag",
        "память",
        "--tag",
        "агенты",
        "--project",
        "Nit",
        "--kind",
        "решение",
        "--pin",
    ]);
    assert!(out.contains("✓ Заметка #1 записана"), "{out}");
    assert!(out.contains("новая нить «Память»"), "{out}");
    assert!(out.contains("теги: агенты, память"), "{out}");
    assert!(out.contains("проект: Nit"), "{out}");
    assert!(out.contains("вид: решение"), "{out}");

    // Повторное использование существующей нити (без учёта регистра).
    let out = ctx.ok(&[
        "add",
        "Вторая мысль",
        "--thread",
        "память",
        "--tag",
        "память",
    ]);
    assert!(out.contains("✓ Заметка #2 записана"), "{out}");
    assert!(out.contains("нить «Память»"), "{out}");
    assert!(!out.contains("новая нить"), "{out}");

    let list = ctx.ok(&["list"]);
    assert!(list.contains("#1"), "{list}");
    assert!(list.contains("★"), "{list}");
    assert!(list.contains("решение"), "{list}");
    assert!(list.contains("Память"), "{list}");
    assert!(list.contains("Память — это умение возвращаться"), "{list}");
    // Закреплённая заметка идёт первой.
    let p1 = list.find("#1").unwrap();
    let p2 = list.find("#2").unwrap();
    assert!(p1 < p2, "закреплённая заметка должна быть выше:\n{list}");

    // Фильтры списка.
    let only_thread = ctx.ok(&["list", "--thread", "Память", "--limit", "1"]);
    assert_eq!(
        only_thread.matches("Заметка #").count() + only_thread.matches("#1").count(),
        1
    );
    assert!(only_thread.contains("#1"), "{only_thread}");
    let by_tag = ctx.ok(&["list", "--tag", "агенты"]);
    assert!(by_tag.contains("#1") && !by_tag.contains("#2"), "{by_tag}");
    let by_project = ctx.ok(&["list", "--project", "nit"]);
    assert!(by_project.contains("#1") && !by_project.contains("#2"));
    let by_kind = ctx.ok(&["list", "--kind", "мысль"]);
    assert!(by_kind.contains("#2") && !by_kind.contains("#1"));
    let pinned = ctx.ok(&["list", "--pinned"]);
    assert!(pinned.contains("#1") && !pinned.contains("#2"));

    // show отмечает визит.
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("#1 · решение"), "{show}");
    assert!(show.contains("Нить: Память"), "{show}");
    assert!(show.contains("Теги: агенты, память"), "{show}");
    assert!(show.contains("Проект: Nit"), "{show}");
    assert!(show.contains("★ закреплено"), "{show}");
    assert!(show.contains("Память — это умение возвращаться к важному."));
    assert!(show.contains("Просмотров: 1"), "{show}");
    let show2 = ctx.ok(&["show", "1"]);
    assert!(show2.contains("Просмотров: 2"), "{show2}");
}

#[test]
fn add_from_stdin_and_rejects_empty_note() {
    let ctx = Ctx::new();
    let out = ctx.ok_stdin(
        &["add", "-", "--tag", "stdin"],
        "Мысль из stdin\nв две строки\n",
    );
    assert!(out.contains("✓ Заметка #1 записана"), "{out}");
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Мысль из stdin\nв две строки"), "{show}");
}

#[test]
fn empty_stdin_is_error() {
    let ctx = Ctx::new();
    let mut child = ctx
        .command(&["add", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(b"   \n").unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("пустая заметка"), "{stderr}");
}

#[test]
fn search_russian_substring_bm25_and_short_tokens() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Память — это умение возвращаться к важному.",
        "--thread",
        "Память",
        "--tag",
        "память",
    ]);
    ctx.ok(&[
        "add",
        "Решение: хранить всё в SQLite с FTS5.",
        "--kind",
        "decision",
        "--pin",
    ]);
    ctx.ok(&[
        "add",
        "Находка: триграммы FTS5 ищут по русским подстрокам.",
        "--thread",
        "Нити",
    ]);

    // Регистронезависимый поиск по подстроке.
    let out = ctx.ok(&["search", "память"]);
    assert!(out.contains("#1"), "{out}");
    assert!(out.contains("[Память]"), "{out}");
    assert!(!out.contains("#2"), "{out}");

    // Поиск по английскому слову.
    let out = ctx.ok(&["search", "SQLITE"]);
    assert!(out.contains("#2"), "{out}");
    assert!(out.contains("[SQLite]"), "{out}");

    // Короткий токен (< 3 символов) — fallback.
    let out = ctx.ok(&["search", "ум"]);
    assert!(out.contains("#1"), "{out}");
    assert!(out.contains("[ум]ение"), "{out}");

    // Несколько слов — И.
    let out = ctx.ok(&["search", "триграммы", "подстрокам"]);
    assert!(out.contains("#3"), "{out}");
    assert!(!out.contains("#1") && !out.contains("#2"), "{out}");

    // Фильтр по нити.
    let out = ctx.ok(&["search", "FTS5", "--thread", "Нити"]);
    assert!(out.contains("#3") && !out.contains("#2"), "{out}");

    // Пустой результат — не ошибка.
    let out = ctx.ok(&["search", "несуществующееслово"]);
    assert!(out.contains("Ничего не найдено"), "{out}");

    // Архивные скрыты по умолчанию, с --archived — видны.
    ctx.ok(&["archive", "3"]);
    let out = ctx.ok(&["search", "триграммы"]);
    assert!(out.contains("Ничего не найдено"), "{out}");
    let out = ctx.ok(&["search", "триграммы", "--archived"]);
    assert!(out.contains("#3"), "{out}");
}

#[test]
fn tag_operations() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Заметка с тегами", "--tag", "альфа", "--tag", "бета"]);
    let out = ctx.ok(&["tag", "1", "+гамма", "-альфа"]);
    assert!(out.contains("бета, гамма"), "{out}");
    // Замена всего набора; регистр существующего тега сохраняется.
    let out = ctx.ok(&["tag", "1", "БЕТА", "#дельта"]);
    assert!(out.contains("бета, дельта"), "{out}");
    // Убрать все теги.
    let out = ctx.ok(&["tag", "1", "-бета", "-дельта"]);
    assert!(out.contains("нет тегов"), "{out}");
    // Смешивать нельзя.
    let (code, stderr) = ctx.fail(&["tag", "1", "+x", "y"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("нельзя смешивать"), "{stderr}");

    let tags = ctx.ok(&["tags"]);
    assert!(tags.contains("Тегов пока нет"), "{tags}");
    ctx.ok(&["tag", "1", "+один", "+два"]);
    let tags = ctx.ok(&["tags"]);
    assert!(tags.contains("один") && tags.contains("два"), "{tags}");
}

#[test]
fn pin_archive_restore_and_lists() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Первая"]);
    ctx.ok(&["add", "Вторая"]);

    let out = ctx.ok(&["pin", "1"]);
    assert!(out.contains("★ Заметка #1 закреплена"), "{out}");
    let out = ctx.ok(&["unpin", "1"]);
    assert!(out.contains("откреплена"), "{out}");

    let out = ctx.ok(&["archive", "2"]);
    assert!(out.contains("#2 убрана в архив"), "{out}");
    let active = ctx.ok(&["list"]);
    assert!(active.contains("#1") && !active.contains("#2"), "{active}");
    let archived = ctx.ok(&["list", "--archived"]);
    assert!(
        archived.contains("#2") && !archived.contains("#1"),
        "{archived}"
    );

    let out = ctx.ok(&["restore", "2"]);
    assert!(out.contains("#2 возвращена из архива"), "{out}");
    let active = ctx.ok(&["list"]);
    assert!(active.contains("#1") && active.contains("#2"), "{active}");
}

#[test]
fn move_between_threads_and_inbox() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Без нити"]);
    let out = ctx.ok(&["move", "1", "Память"]);
    assert!(out.contains("перенесена в нить «Память»"), "{out}");
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Нить: Память"), "{show}");

    let out = ctx.ok(&["move", "1", "--inbox"]);
    assert!(out.contains("перенесена в инбокс"), "{out}");
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Без нити"), "{show}");

    // Несуществующая заметка.
    let (code, stderr) = ctx.fail(&["move", "99", "Память"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("заметка #99 не найдена"), "{stderr}");
}

#[test]
fn rm_requires_force_when_not_a_tty() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Удаляемая заметка"]);
    let (code, stderr) = ctx.fail(&["rm", "1"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("--force"), "{stderr}");
    // Заметка на месте.
    assert!(ctx.ok(&["show", "1"]).contains("Удаляемая заметка"));

    let out = ctx.ok(&["rm", "1", "--force"]);
    assert!(out.contains("Заметка #1 удалена"), "{out}");
    let (code, stderr) = ctx.fail(&["show", "1"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("заметка #1 не найдена"), "{stderr}");
}

#[test]
fn threads_and_thread_show() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Мысль первая", "--thread", "Память"]);
    ctx.ok(&["add", "Мысль вторая", "--thread", "Память"]);
    ctx.ok(&["add", "Мысль про работу", "--thread", "Работа"]);

    let out = ctx.ok(&["thread", "new", "Идеи", "--summary", "Позже подумать"]);
    assert!(out.contains("✓ Нить #3 «Идеи» создана"), "{out}");
    assert!(out.contains("Позже подумать"), "{out}");

    // Дубликат (без учёта регистра) — ошибка.
    let (code, stderr) = ctx.fail(&["thread", "new", "память"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("уже существует"), "{stderr}");

    let list = ctx.ok(&["threads"]);
    assert!(list.contains("Нити (3)"), "{list}");
    assert!(list.contains("Память"), "{list}");
    assert!(list.contains("2 заметки"), "{list}");
    assert!(list.contains("Работа"), "{list}");

    let show = ctx.ok(&["thread", "show", "память"]);
    assert!(show.contains("Нить #1 · Память"), "{show}");
    assert!(show.contains("2 заметки"), "{show}");
    assert!(
        show.contains("Мысль первая") && show.contains("Мысль вторая"),
        "{show}"
    );
    assert!(!show.contains("Мысль про работу"), "{show}");

    let show_id = ctx.ok(&["thread", "show", "#1"]);
    assert!(show_id.contains("Нить #1 · Память"), "{show_id}");

    let show_limit = ctx.ok(&["thread", "show", "Память", "--limit", "1"]);
    assert_eq!(
        show_limit
            .lines()
            .filter(|line| line.starts_with('#'))
            .filter(|line| line.contains("мысль"))
            .count(),
        1,
        "{show_limit}"
    );

    let (code, stderr) = ctx.fail(&["thread", "show", "Нет такой"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("не найдена"), "{stderr}");

    // Пустой список нитей.
    let empty = Ctx::new();
    assert!(empty.ok(&["threads"]).contains("Нитей пока нет"));
}

#[test]
fn revisit_rotates_least_recently_visited() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Первая"]);
    ctx.ok(&["add", "Вторая"]);
    ctx.ok(&["add", "Третья"]);

    let first = ctx.ok(&["revisit", "--limit", "2"]);
    assert!(first.contains("#1") && first.contains("#2"), "{first}");
    assert!(!first.contains("#3"), "{first}");
    assert!(first.contains("2 заметки"), "{first}");
    // Визит отмечается сразу при показе.
    assert!(first.contains("Просмотров: 1"), "{first}");

    // #1 и #2 отмечены визитом, теперь очередь #3 и снова #1.
    let second = ctx.ok(&["revisit", "--limit", "2"]);
    assert!(second.contains("#3"), "{second}");
    assert!(second.contains("#1"), "{second}");
    assert!(!second.contains("#2"), "{second}");

    let out = ctx.ok(&["revisit", "--limit", "5"]);
    assert!(out.contains("#2"), "{out}");
    assert!(out.contains("Эти заметки отмечены просмотренными"), "{out}");

    let empty = Ctx::new();
    assert!(empty.ok(&["revisit"]).contains("Активных заметок нет"));
}

#[test]
fn revisit_explains_why_to_return() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Почему меня зовут Кай?", "--kind", "вопрос"]);
    ctx.ok(&["add", "Отвеченный вопрос?", "--kind", "вопрос"]);
    ctx.ok(&["add", "Решение: это ссылка на [[#2]]", "--kind", "решение"]);

    let out = ctx.ok(&["revisit", "--limit", "3"]);
    assert!(out.contains("к которым стоит вернуться"), "{out}");
    assert!(out.contains("Причина возврата: вопрос без ответа"), "{out}");
    assert!(out.contains("Причина возврата: ещё не открывали"), "{out}");
    // #1 — вопрос без ответа, #2 — отвеченный вопрос (есть ссылка из решения #3).
    let unanswered_pos = out.find("#1").unwrap();
    let answer_pos = out.find("Решение: это ссылка на [[#2]]").unwrap();
    assert!(unanswered_pos < answer_pos, "{out}");

    // После первого визита отвеченный вопрос уже «давно не возвращались».
    let out2 = ctx.ok(&["revisit", "--limit", "3"]);
    assert!(
        out2.contains("Причина возврата: давно не возвращались"),
        "{out2}"
    );
}

#[test]
fn stats_counts_everything() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Первая мысль про память",
        "--thread",
        "Память",
        "--project",
        "Nit",
        "--tag",
        "память",
    ]);
    ctx.ok(&[
        "add",
        "Решение про SQLite",
        "--kind",
        "решение",
        "--pin",
        "--project",
        "Nit",
    ]);
    ctx.ok(&["archive", "1"]);

    let out = ctx.ok(&["stats"]);
    assert!(out.contains("Заметок:          2"), "{out}");
    assert!(out.contains("активных 1"), "{out}");
    assert!(out.contains("в архиве 1"), "{out}");
    assert!(out.contains("закреплено 1"), "{out}");
    assert!(out.contains("Нитей:            1"), "{out}");
    assert!(out.contains("Тегов:            1"), "{out}");
    assert!(out.contains("Проектов:         1"), "{out}");
    assert!(out.contains("решение 1"), "{out}");
    assert!(out.contains("мысль 1"), "{out}");
    assert!(out.contains("Сегодня:          2"), "{out}");
    assert!(out.contains("За 7 дней:        2"), "{out}");
    assert!(!out.contains("Самая старая:     —"), "{out}");
}

#[test]
fn export_markdown_and_json() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Мысль в нити",
        "--thread",
        "Память",
        "--tag",
        "память",
        "--project",
        "Nit",
    ]);
    ctx.ok(&["add", "Заметка без нити"]);
    ctx.ok(&[
        "add",
        "Решение в другой нити",
        "--thread",
        "Работа",
        "--kind",
        "решение",
    ]);
    ctx.ok(&["archive", "2"]);

    let out_dir = ctx.dir.path().join("export");
    let out = ctx.ok(&["export", "--out", out_dir.to_str().unwrap()]);
    assert!(
        out.contains("Экспорт Markdown: 2 заметки · 2 нити"),
        "{out}"
    );
    assert!(out_dir.join("README.md").is_file());
    assert!(out_dir.join("01-память.md").is_file());
    assert!(out_dir.join("02-работа.md").is_file());
    // Единственная заметка без нити — в архиве, поэтому файл инбокса не создаётся.
    assert!(!out_dir.join("00-без-нити.md").exists());

    let index = std::fs::read_to_string(out_dir.join("README.md")).unwrap();
    assert!(index.contains("# Нить"), "{index}");
    assert!(!index.contains("Без нити"), "{index}");
    assert!(
        index.contains("[Память](01-память.md) — 1 заметка"),
        "{index}"
    );
    assert!(
        index.contains("[Работа](02-работа.md) — 1 заметка"),
        "{index}"
    );

    let memory = std::fs::read_to_string(out_dir.join("01-память.md")).unwrap();
    assert!(memory.contains("# Память"), "{memory}");
    assert!(memory.contains("## #1 · мысль"), "{memory}");
    assert!(memory.contains("Проект: Nit · Теги: память"), "{memory}");
    assert!(memory.contains("Мысль в нити"), "{memory}");

    // JSON в stdout.
    let json_text = ctx.ok(&["export", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(value["version"], 2);
    assert_eq!(value["threads"].as_array().unwrap().len(), 2);
    assert_eq!(value["notes"].as_array().unwrap().len(), 3);
    let archived: Vec<_> = value["notes"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|n| n["archived"] == true)
        .collect();
    assert_eq!(archived.len(), 1);
    assert_eq!(archived[0]["id"], 2);

    // JSON в файл (создаётся недостающий каталог).
    let json_path = ctx.dir.path().join("backups").join("nit.json");
    let out = ctx.ok(&[
        "export",
        "--format",
        "json",
        "--out",
        json_path.to_str().unwrap(),
    ]);
    assert!(out.contains("JSON-бэкап: 3 заметки"), "{out}");
    let written: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(written["notes"].as_array().unwrap().len(), 3);
}

#[test]
fn import_json_restores_notes_and_skips_duplicates() {
    let src = Ctx::new();
    src.ok(&[
        "add",
        "Первая мысль",
        "--thread",
        "Память",
        "--tag",
        "память",
        "--project",
        "Nit",
        "--kind",
        "решение",
        "--pin",
    ]);
    src.ok(&["add", "Продолжает [[#1]]", "--thread", "Память"]);
    src.ok(&["archive", "2"]);
    let json_path = src.dir.path().join("backup.json");
    src.ok(&[
        "export",
        "--format",
        "json",
        "--out",
        json_path.to_str().unwrap(),
    ]);

    let dst = Ctx::new();
    let out = dst.ok(&["import", json_path.to_str().unwrap()]);
    assert!(
        out.contains("заметок добавлено 2 (пропущено 0), нитей добавлено 1"),
        "{out}"
    );

    let list = dst.ok(&["list", "--limit", "0"]);
    assert!(list.contains("Первая мысль"), "{list}");
    assert!(!list.contains("Продолжает"), "{list}");
    let archived = dst.ok(&["list", "--archived"]);
    assert!(archived.contains("Продолжает"), "{archived}");
    let show1 = dst.ok(&["show", "1"]);
    assert!(show1.contains("★ закреплено"), "{show1}");
    assert!(show1.contains("Теги: память"), "{show1}");
    assert!(show1.contains("Ссылаются: #2"), "{show1}");
    let show2 = dst.ok(&["show", "2"]);
    assert!(show2.contains("Ссылается на: #1"), "{show2}");

    // Повторный импорт идемпотентен.
    let again = dst.ok(&["import", json_path.to_str().unwrap()]);
    assert!(
        again.contains("заметок добавлено 0 (пропущено 2), нитей добавлено 0"),
        "{again}"
    );

    // Битая JSON-посылка — ошибка с кодом 1.
    let bad_ctx = Ctx::new();
    let bad = bad_ctx.dir.path().join("bad.json");
    std::fs::write(&bad, "{не json").unwrap();
    let (code, stderr) = bad_ctx.fail(&["import", bad.to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("ошибка:"), "{stderr}");
}

#[test]
fn confidence_marks_hypothesis_and_filters() {
    let ctx = Ctx::new();
    let out = ctx.ok(&["add", "Гипотеза о памяти", "--confidence", "гипотеза"]);
    assert!(out.contains("уверенность: гипотеза"), "{out}");
    ctx.ok(&["add", "Твёрдый факт о памяти"]);

    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Уверенность: гипотеза"), "{show}");
    let show_fact = ctx.ok(&["show", "2"]);
    assert!(!show_fact.contains("Уверенность:"), "{show_fact}");

    let hypo = ctx.ok(&["list", "--confidence", "гипотеза"]);
    assert!(hypo.contains("Гипотеза о памяти"), "{hypo}");
    assert!(!hypo.contains("Твёрдый факт"), "{hypo}");
    let facts = ctx.ok(&["list", "--confidence", "факт"]);
    assert!(facts.contains("Твёрдый факт"), "{facts}");
    assert!(!facts.contains("Гипотеза"), "{facts}");
    let search = ctx.ok(&["search", "гипотеза", "--confidence", "hypothesis"]);
    assert!(search.contains("#1"), "{search}");
    assert!(search.contains("Гипотеза"), "{search}");
    assert!(!search.contains("#2"), "{search}");
    assert!(!search.contains("Твёрдый факт"), "{search}");

    let json = ctx.ok(&["export", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["notes"][0]["confidence"], "hypothesis");
    assert_eq!(value["notes"][1]["confidence"], "fact");

    let export_dir = ctx.dir.path().join("export-conf");
    ctx.ok(&["export", "--out", export_dir.to_str().unwrap()]);
    let md = std::fs::read_to_string(export_dir.join("00-без-нити.md")).unwrap();
    assert!(md.contains("Уверенность: гипотеза"), "{md}");

    let dst = Ctx::new();
    dst.ok(&["import", export_dir.to_str().unwrap()]);
    let restored = dst.ok(&["show", "1"]);
    assert!(restored.contains("Уверенность: гипотеза"), "{restored}");

    let (code, stderr) = ctx.fail(&["add", "текст", "--confidence", "сомнение"]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("неизвестная уверенность"), "{stderr}");
}

#[test]
fn import_markdown_roundtrip_directory_and_file() {
    let src = Ctx::new();
    src.ok(&["thread", "new", "Память", "--summary", "Линия о памяти"]);
    src.ok(&[
        "add",
        "Первая мысль",
        "--thread",
        "Память",
        "--tag",
        "память",
        "--project",
        "Nit",
        "--kind",
        "решение",
        "--pin",
    ]);
    src.ok(&["add", "Продолжает [[#1]]", "--thread", "Память"]);
    src.ok(&["add", "Вопрос без нити", "--kind", "вопрос"]);
    let export_dir = src.dir.path().join("md-export");
    src.ok(&["export", "--out", export_dir.to_str().unwrap()]);

    let dst = Ctx::new();
    let out = dst.ok(&["import", export_dir.to_str().unwrap()]);
    assert!(
        out.contains("Импорт Markdown: заметок добавлено 3 (пропущено 0), нитей добавлено 1"),
        "{out}"
    );
    let list = dst.ok(&["list", "--limit", "0"]);
    assert!(list.contains("Первая мысль"), "{list}");
    assert!(list.contains("Вопрос без нити"), "{list}");
    // Номера заметок из Markdown-экспорта сохраняются, поэтому связи не рвутся.
    let show1 = dst.ok(&["show", "1"]);
    assert!(show1.contains("Первая мысль"), "{show1}");
    assert!(show1.contains("★ закреплено"), "{show1}");
    assert!(show1.contains("Теги: память"), "{show1}");
    assert!(show1.contains("Проект: Nit"), "{show1}");
    assert!(show1.contains("Нить: Память"), "{show1}");
    let show2 = dst.ok(&["show", "2"]);
    assert!(show2.contains("Продолжает [[#1]]"), "{show2}");
    assert!(show2.contains("Ссылается на: #1"), "{show2}");
    let show3 = dst.ok(&["show", "3"]);
    assert!(show3.contains("Вопрос без нити"), "{show3}");
    let threads = dst.ok(&["threads"]);
    assert!(threads.contains("Память"), "{threads}");
    assert!(threads.contains("Линия о памяти"), "{threads}");

    // Повторный импорт каталога идемпотентен.
    let again = dst.ok(&["import", export_dir.to_str().unwrap()]);
    assert!(
        again.contains("заметок добавлено 0 (пропущено 3)"),
        "{again}"
    );

    // Можно импортировать и один Markdown-файл.
    let single = Ctx::new();
    let file = export_dir.join("00-без-нити.md");
    let out = single.ok(&["import", file.to_str().unwrap()]);
    assert!(
        out.contains("Импорт Markdown: заметок добавлено 1"),
        "{out}"
    );
    // Импорт одиночного файла в пустую базу тоже сохраняет номер из экспорта.
    let show = single.ok(&["show", "3"]);
    assert!(show.contains("Вопрос без нити"), "{show}");
    assert!(show.contains("вид") || show.contains("вопрос"), "{show}");
}

#[test]
fn export_obsidian_vault() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Первая мысль",
        "--thread",
        "Память",
        "--tag",
        "память",
    ]);
    ctx.ok(&["add", "Ссылка [[#1]]"]);
    ctx.ok(&[
        "add",
        "Гипотеза",
        "--kind",
        "вопрос",
        "--confidence",
        "гипотеза",
    ]);

    let vault = ctx.dir.path().join("vault");
    let out = ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    assert!(
        out.contains("Экспорт Obsidian: 3 заметки · 1 нить"),
        "{out}"
    );
    assert!(out.contains("Карта.canvas"), "{out}");
    assert!(vault.join("README.md").is_file());
    assert!(vault.join("Карта.canvas").is_file());
    assert!(vault.join("notes").is_dir());
    assert!(vault.join("threads/0001-память.md").is_file());

    // README ссылается на карту и нить.
    let readme = std::fs::read_to_string(vault.join("README.md")).unwrap();
    assert!(
        readme.contains("[[Карта.canvas|Карта заметок]]"),
        "{readme}"
    );
    assert!(
        readme.contains("[[threads/0001-память|Память]]"),
        "{readme}"
    );

    // Canvas — валидный JSON с узлами и рёбрами.
    let canvas: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(vault.join("Карта.canvas")).unwrap())
            .unwrap();
    assert!(canvas["nodes"].as_array().unwrap().len() >= 4);
    assert!(!canvas["edges"].as_array().unwrap().is_empty());
}

#[test]
fn import_obsidian_vault_syncs_edits_and_new_notes() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Исходная мысль",
        "--thread",
        "Память",
        "--tag",
        "память",
        "--project",
        "Nit",
        "--confidence",
        "гипотеза",
    ]);
    ctx.ok(&["add", "Ссылка на [[#1]]"]);
    let vault = ctx.dir.path().join("vault");
    ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);

    // Проверяем новые теги, шаблон и настройки Obsidian.
    let notes_dir = vault.join("notes");
    let note1_file = std::fs::read_dir(&notes_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("0001-")
        })
        .unwrap();
    let note1 = std::fs::read_to_string(&note1_file).unwrap();
    assert!(note1.contains("- \"проект/nit\""), "{note1}");
    assert!(note1.contains("- \"поток/память\""), "{note1}");
    assert!(
        note1.contains("- \"нить/решение\"") || note1.contains("- \"нить/мысль\""),
        "{note1}"
    );
    assert!(vault.join("Templates/Нить — заметка.md").is_file());
    assert!(vault.join(".obsidian/templates.json").is_file());

    // Правим заметку в vault, как это сделал бы человек в Obsidian.
    let edited = note1.replace("Исходная мысль", "Исправленная мысль в Obsidian [[#2]]");
    std::fs::write(&note1_file, edited).unwrap();
    // Добавляем новую заметку в формате Obsidian.
    let fresh = vault.join("notes/0099-obsidian.md");
    std::fs::write(
        &fresh,
        "---\nid: 99\nkind: finding\nconfidence: observation\nthread: \"Память\"\nproject: Nit\ntags:\n  - \"obsidian\"\n  - \"нить/находка\"\npinned: true\narchived: false\ncreated: 2026-12-27T19:00:00Z\nupdated: 2026-12-27T19:05:00Z\nvisits: 0\n---\n\n# #99 · находка\n\nНовая мысль из Obsidian, ссылается на [[0001-мысль|#1]].\n",
    )
    .unwrap();

    let out = ctx.ok(&["import", vault.to_str().unwrap()]);
    assert!(
        out.contains("Импорт Obsidian: добавлено заметок 1, обновлено 1"),
        "{out}"
    );
    let show1 = ctx.ok(&["show", "1"]);
    assert!(
        show1.contains("Исправленная мысль в Obsidian [[#2]]"),
        "{show1}"
    );
    assert!(show1.contains("Уверенность: гипотеза"), "{show1}");
    assert!(show1.contains("Ссылаются:"), "{show1}");
    assert!(show1.contains("#2"), "{show1}");
    assert!(show1.contains("#99"), "{show1}");
    let show99 = ctx.ok(&["show", "99"]);
    assert!(show99.contains("Новая мысль из Obsidian"), "{show99}");
    assert!(show99.contains("ссылается на [[#1]]"), "{show99}");
    assert!(show99.contains("Уверенность: наблюдение"), "{show99}");
    assert!(show99.contains("Нить: Память"), "{show99}");
    assert!(show99.contains("★ закреплено"), "{show99}");
    assert!(show99.contains("obsidian"), "{show99}");
}

#[test]
fn completions_for_fish_bash_zsh() {
    let ctx = Ctx::new();
    let fish = ctx.ok(&["completions", "fish"]);
    assert!(fish.contains("complete -c nit"));
    assert!(fish.contains("__fish_use_subcommand"));
    assert!(fish.contains("-l confidence"));
    let bash = ctx.ok(&["completions", "bash"]);
    assert!(bash.contains("_nit_completion"));
    assert!(bash.contains("complete -F _nit_completion nit"));
    let zsh = ctx.ok(&["completions", "zsh"]);
    assert!(zsh.contains("#compdef nit"));
    assert!(zsh.contains("_describe"));
    let (code, _) = ctx.fail(&["completions", "powershell"]);
    assert_eq!(code, Some(2));
}

#[test]
fn insights_show_graph_and_decision_analysis() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Почему небо синее?", "--kind", "вопрос"]);
    ctx.ok(&[
        "add",
        "Решение: рассеяние света [[#1]]",
        "--kind",
        "решение",
        "--confidence",
        "факт",
    ]);
    ctx.ok(&[
        "add",
        "Находка: эксперимент подтверждает [[#2]]",
        "--kind",
        "находка",
        "--confidence",
        "наблюдение",
    ]);
    ctx.ok(&["add", "Ещё один открытый вопрос?"]);

    let out = ctx.ok(&["insights", "--limit", "5"]);
    assert!(out.contains("Нить · инсайты"), "{out}");
    assert!(out.contains("Самые связные (PageRank)"), "{out}");
    assert!(out.contains("Вопросы без ответа"), "{out}");
    assert!(out.contains("#4"), "{out}");
    assert!(out.contains("Гипотезы и наблюдения"), "{out}");
    assert!(out.contains("Зрелость решений"), "{out}");
    assert!(out.contains("зрелость"), "{out}");
    assert!(out.contains("#2"), "{out}");
    let (code, _) = ctx.fail(&["insights", "--limit", "0"]);
    assert_eq!(code, Some(2));
}

#[test]
fn related_finds_similar_notes() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "SQLite FTS5 триграммы и поиск по памяти",
        "--thread",
        "Память",
        "--tag",
        "поиск",
    ]);
    ctx.ok(&[
        "add",
        "SQLite FTS5 поиск по русским подстрокам",
        "--thread",
        "Память",
        "--tag",
        "поиск",
    ]);
    ctx.ok(&["add", "Рецепт борща со сметаной"]);
    let out = ctx.ok(&["related", "1", "--limit", "3"]);
    assert!(out.contains("Похожие заметки для #1"), "{out}");
    assert!(out.contains("#2"), "{out}");
    assert!(out.contains("текст"), "{out}");
    assert!(out.contains("общие теги"), "{out}");
    assert!(!out.contains("Рецепт борща"), "{out}");
    let (code, stderr) = ctx.fail(&["related", "99"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("заметка #99 не найдена"), "{stderr}");
}

#[test]
fn typed_links_show_relations() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Базовая мысль"]);
    ctx.ok(&[
        "add",
        "Вывод: подтверждает [[#1|подтверждает]]",
        "--kind",
        "решение",
    ]);
    ctx.ok(&[
        "add",
        "Опровержение: [[#1|опровергает]]",
        "--kind",
        "находка",
    ]);

    let show1 = ctx.ok(&["show", "1"]);
    assert!(show1.contains("#2 [подтверждает]"), "{show1}");
    assert!(show1.contains("#3 [опровергает]"), "{show1}");
    let show2 = ctx.ok(&["show", "2"]);
    assert!(show2.contains("Ссылается на: #1 [подтверждает]"), "{show2}");
    let links2 = ctx.ok(&["links", "2"]);
    assert!(links2.contains("отношение: подтверждает"), "{links2}");
    let links1 = ctx.ok(&["links", "1"]);
    assert!(links1.contains("подтверждает"), "{links1}");
    assert!(links1.contains("опровергает"), "{links1}");
}

#[test]
fn context_why_about_roundtrip() {
    let ctx = Ctx::new();
    ctx.ok(&[
        "add",
        "Мысль с контекстом",
        "--context",
        "разговор с Юрием",
        "--why",
        "понять, как хранить память",
        "--about",
        "память и связи",
    ]);
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Контекст: разговор с Юрием"), "{show}");
    assert!(show.contains("Зачем: понять, как хранить память"), "{show}");
    assert!(show.contains("О чём: память и связи"), "{show}");

    let json = ctx.ok(&["export", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["notes"][0]["context"], "разговор с Юрием");
    assert_eq!(value["notes"][0]["why"], "понять, как хранить память");
    assert_eq!(value["notes"][0]["about"], "память и связи");

    let md_dir = ctx.dir.path().join("md");
    ctx.ok(&["export", "--out", md_dir.to_str().unwrap()]);
    let md = std::fs::read_to_string(md_dir.join("00-без-нити.md")).unwrap();
    assert!(md.contains("Контекст: разговор с Юрием"), "{md}");
    assert!(md.contains("Зачем: понять, как хранить память"), "{md}");
    assert!(md.contains("О чём: память и связи"), "{md}");
    let from_md = Ctx::new();
    from_md.ok(&["import", md_dir.to_str().unwrap()]);
    let show = from_md.ok(&["show", "1"]);
    assert!(show.contains("Контекст: разговор с Юрием"), "{show}");
    assert!(show.contains("О чём: память и связи"), "{show}");

    let vault = ctx.dir.path().join("vault");
    ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    let note_file = std::fs::read_dir(vault.join("notes"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("0001-")
        })
        .unwrap();
    let note_text = std::fs::read_to_string(note_file).unwrap();
    assert!(
        note_text.contains("context: \"разговор с Юрием\""),
        "{note_text}"
    );
    assert!(
        note_text.contains("why: \"понять, как хранить память\""),
        "{note_text}"
    );
    assert!(
        note_text.contains("about: \"память и связи\""),
        "{note_text}"
    );
    let from_vault = Ctx::new();
    from_vault.ok(&["import", vault.to_str().unwrap()]);
    let show = from_vault.ok(&["show", "1"]);
    assert!(show.contains("Контекст: разговор с Юрием"), "{show}");
    assert!(show.contains("Зачем: понять, как хранить память"), "{show}");
    assert!(show.contains("О чём: память и связи"), "{show}");
}

#[test]
fn revisit_smart_prefers_unfinished_questions() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Обычная старая мысль"]);
    ctx.ok(&["add", "Открытый вопрос?", "--kind", "вопрос"]);
    let out = ctx.ok(&["revisit", "--smart", "--limit", "2"]);
    assert!(out.contains("умный порядок"), "{out}");
    assert!(out.contains("#2"), "{out}");
    assert!(out.contains("Оценка:"), "{out}");
    assert!(out.contains("вопрос без ответа"), "{out}");
    // Вопрос без ответа должен идти первым.
    let q_pos = out.find("#2").unwrap();
    let n_pos = out.find("#1").unwrap();
    assert!(q_pos < n_pos, "{out}");
    let (code, _) = ctx.fail(&["revisit", "--smart", "--limit", "0"]);
    assert_eq!(code, Some(2));
}

#[test]
fn confidence_command_and_calibration() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Гипотеза о памяти", "--confidence", "гипотеза"]);
    let out = ctx.ok(&["confidence", "1", "факт"]);
    assert!(out.contains("гипотеза → факт"), "{out}");
    let same = ctx.ok(&["confidence", "1", "факт"]);
    assert!(same.contains("уже факт"), "{same}");
    let (code, _) = ctx.fail(&["confidence", "1", "сомнение"]);
    assert_eq!(code, Some(2));
    let insights = ctx.ok(&["insights", "--limit", "5"]);
    assert!(insights.contains("Калибровка уверенности"), "{insights}");
    assert!(
        insights.contains("сейчас: фактов 1 · гипотез 0 · наблюдений 0"),
        "{insights}"
    );
    assert!(
        insights.contains("гипотез всего: 1 · переведены в факт: 1 (100%)"),
        "{insights}"
    );
    assert!(
        insights.contains("перевод — смена уверенности, а не проверка; доказательства"),
        "{insights}"
    );
}

#[test]
fn edit_uses_editor_and_handles_cancel() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Старый текст"]);

    // Редактор заменяет текст.
    let script = write_script(
        ctx.dir.path(),
        "edit.sh",
        "#!/bin/sh\nprintf 'Новый текст\\n' > \"$1\"\n",
    );
    let out = ctx
        .command(&["edit", "1"])
        .env("EDITOR", &script)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Заметка #1 обновлена"));
    assert!(ctx.ok(&["show", "1"]).contains("Новый текст"));

    // Ничего не меняет — «Без изменений».
    let noop = write_script(ctx.dir.path(), "noop.sh", "#!/bin/sh\nexit 0\n");
    let out = ctx
        .command(&["edit", "1"])
        .env("EDITOR", &noop)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("Без изменений"));

    // Очищает файл — отмена, текст остаётся прежним.
    let clear = write_script(ctx.dir.path(), "clear.sh", "#!/bin/sh\n: > \"$1\"\n");
    let out = ctx
        .command(&["edit", "1"])
        .env("EDITOR", &clear)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(String::from_utf8_lossy(&out.stdout).contains("изменение отменено"));
    assert!(ctx.ok(&["show", "1"]).contains("Новый текст"));

    // Редактор падает — ошибка с кодом 1.
    let bad = write_script(ctx.dir.path(), "bad.sh", "#!/bin/sh\nexit 3\n");
    let out = ctx
        .command(&["edit", "1"])
        .env("EDITOR", &bad)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("редактор завершился с ошибкой"), "{stderr}");
}

#[test]
fn errors_and_clap_exit_codes() {
    let ctx = Ctx::new();

    let (code, stderr) = ctx.fail(&["show", "42"]);
    assert_eq!(code, Some(1));
    assert!(
        stderr.contains("ошибка: заметка #42 не найдена"),
        "{stderr}"
    );

    let (code, stderr) = ctx.fail(&["add", "текст", "--kind", "фантазия"]);
    assert_eq!(code, Some(2));
    assert!(stderr.contains("неизвестный вид"), "{stderr}");

    let (code, _) = ctx.fail(&["list", "--limit", "abc"]);
    assert_eq!(code, Some(2));

    let (code, _) = ctx.fail(&["move", "1"]);
    assert_eq!(code, Some(2));

    let (code, _) = ctx.fail(&["move", "1", "Нить", "--inbox"]);
    assert_eq!(code, Some(2));

    let (code, _) = ctx.fail(&["revisit", "--limit", "0"]);
    assert_eq!(code, Some(2));
}

#[test]
fn version_help_and_empty_database_behaviour() {
    let ctx = Ctx::new();
    let version = ctx.ok(&["--version"]);
    let expected = format!("nit {}", env!("CARGO_PKG_VERSION"));
    assert!(version.contains(&expected), "{version}");
    let help = ctx.ok(&["--help"]);
    assert!(help.contains("Нить"), "{help}");
    assert!(help.contains("add") && help.contains("tui"), "{help}");

    let list = ctx.ok(&["list"]);
    assert!(list.contains("Заметок не найдено"), "{list}");
    let show = ctx.ok(&["stats"]);
    assert!(show.contains("Заметок:          0"), "{show}");
}

#[test]
fn concurrent_adds_do_not_lose_notes() {
    let ctx = Ctx::new();
    let db = ctx.db();
    let workers = 8usize;
    let rounds = 12usize;

    // Первый раунд идёт на новую базу (гонка миграции), остальные — на «тёплой».
    for round in 0..rounds {
        let mut children = Vec::with_capacity(workers);
        for j in 0..workers {
            let child = isolated_command()
                .arg("--db")
                .arg(&db)
                .args(["add", &format!("параллельная заметка {round}-{j}")])
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            children.push(child);
        }
        for (j, child) in children.into_iter().enumerate() {
            let out = child.wait_with_output().unwrap();
            assert!(
                out.status.success(),
                "раунд {round}, процесс {j}: код {:?}\nstderr: {}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            );
        }
    }

    // Ни одна заметка не потерялась и все попали в FTS-индекс.
    let json_text = ctx.ok(&["export", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(value["notes"].as_array().unwrap().len(), workers * rounds);

    let found = ctx.ok(&["search", "параллельная", "--limit", "0"]);
    let hits = found.lines().filter(|line| line.starts_with('#')).count();
    assert_eq!(hits, workers * rounds);
}

#[test]
fn backup_is_created_on_add_and_readable_as_database() {
    let ctx = Ctx::new();
    let backup_dir = ctx.dir.path().join("backups");
    std::fs::create_dir_all(&backup_dir).unwrap();

    let out = ctx
        .command(&["add", "Заметка для резервной копии"])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(String::from_utf8_lossy(&out.stdout).contains("✓ Заметка #1 записана"));

    let files: Vec<PathBuf> = std::fs::read_dir(&backup_dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "ожидался один дневной снимок: {files:?}");
    let snapshot = &files[0];
    let name = snapshot.file_name().unwrap().to_string_lossy();
    assert!(name.starts_with("nit-") && name.ends_with(".db"), "{name}");
    assert_eq!(name.len(), "nit-2026-12-27.db".len(), "{name}");

    // Снимок — полноценная база со свежей заметкой.
    let listed = isolated_command()
        .arg("--db")
        .arg(snapshot)
        .args(["list", "--limit", "0"])
        .output()
        .unwrap();
    assert!(listed.status.success());
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(text.contains("Заметка для резервной копии"), "{text}");

    // Второе добавление в тот же день перезаписывает тот же снимок, а не плодит файлы.
    let second = ctx
        .command(&[
            "--backup-dir",
            backup_dir.to_str().unwrap(),
            "add",
            "Вторая заметка",
        ])
        .output()
        .unwrap();
    assert!(
        second.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(std::fs::read_dir(&backup_dir).unwrap().count(), 1);

    let listed = isolated_command()
        .arg("--db")
        .arg(snapshot)
        .args(["list", "--limit", "0"])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&listed.stdout);
    assert!(text.contains("Заметка для резервной копии"), "{text}");
    assert!(text.contains("Вторая заметка"), "{text}");
}

#[test]
fn unavailable_backup_dir_warns_but_does_not_break_add() {
    let ctx = Ctx::new();
    let missing_parent = ctx.dir.path().join("MEGA");
    let backup_dir = missing_parent.join("nit");

    let out = ctx
        .command(&["add", "Заметка без бэкапа"])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stdout.contains("✓ Заметка #1 записана"), "{stdout}");
    assert!(
        stderr.contains("предупреждение: резервная копия не сделана"),
        "{stderr}"
    );
    assert!(
        !missing_parent.exists(),
        "родительский каталог не должен создаваться"
    );

    // Сама заметка при этом на месте.
    let listed = ctx.ok(&["list", "--limit", "0"]);
    assert!(listed.contains("Заметка без бэкапа"), "{listed}");
}

#[test]
fn reads_do_not_create_backups() {
    let ctx = Ctx::new();
    let backup_dir = ctx.dir.path().join("backups");
    std::fs::create_dir_all(&backup_dir).unwrap();
    ctx.ok(&["add", "Заметка"]);

    let out = ctx
        .command(&["list"])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(std::fs::read_dir(&backup_dir).unwrap().count(), 0);
}

#[test]
fn links_command_and_show_relations() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Первая мысль"]);
    ctx.ok(&[
        "add",
        "Продолжает [[#1]] и заглядывает в [[#9]]; повтор [[ #1 ]]",
    ]);

    let show2 = ctx.ok(&["show", "2"]);
    assert!(show2.contains("Ссылается на: #1, #9 (пока нет)"), "{show2}");
    assert!(!show2.contains("Ссылаются:"), "{show2}");

    let links2 = ctx.ok(&["links", "2"]);
    assert!(links2.contains("Связи заметки #2"), "{links2}");
    assert!(links2.contains("Ссылается на:"), "{links2}");
    assert!(links2.contains("#1"), "{links2}");
    assert!(links2.contains("заметка пока не создана"), "{links2}");

    let links1 = ctx.ok(&["links", "1"]);
    assert!(links1.contains("Ссылаются:"), "{links1}");
    assert!(links1.contains("#2"), "{links1}");

    let show1 = ctx.ok(&["show", "1"]);
    assert!(show1.contains("Ссылаются: #2"), "{show1}");

    ctx.ok(&["add", "Третья без связей"]);
    let links3 = ctx.ok(&["links", "3"]);
    assert!(links3.contains("Связей нет"), "{links3}");

    let (code, stderr) = ctx.fail(&["links", "99"]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("заметка #99 не найдена"), "{stderr}");
}

#[test]
fn broken_pipe_does_not_panic() {
    let ctx = Ctx::new();
    // Одна большая заметка, чтобы JSON-экспорт не поместился в буфер канала.
    let big = "а".repeat(200_000);
    ctx.ok_stdin(&["add", "-"], &big);

    let mut child = ctx
        .command(&["export", "--format", "json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdout = child.stdout.take().unwrap();
    let mut buf = [0u8; 16];
    {
        use std::io::Read;
        stdout.read_exact(&mut buf).unwrap();
    }
    drop(stdout); // закрываем читающий конец канала — писатель получит EPIPE/SIGPIPE

    let out = child.wait_with_output().unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stderr.contains("panicked"),
        "не должно быть panic:\n{stderr}"
    );
    assert!(
        !stderr.contains("Broken pipe"),
        "не должно быть сообщения о Broken pipe:\n{stderr}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        assert_eq!(
            out.status.signal(),
            Some(13),
            "ожидался SIGPIPE, статус: {:?}",
            out.status
        );
    }
}

#[test]
fn database_is_created_at_given_path_and_env_var_works() {
    let ctx = Ctx::new();
    let db = ctx.dir.path().join("nested").join("dir").join("app.db");
    let out = isolated_command()
        .env("NIT_DB", &db)
        .args(["add", "Через NIT_DB"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(db.is_file(), "база должна быть создана по NIT_DB");
    let list = isolated_command()
        .env("NIT_DB", &db)
        .args(["list"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&list.stdout).contains("Через NIT_DB"));
}

fn edit_via_editor(ctx: &Ctx, id: &str, text: &str) {
    let escaped = text.replace('\'', "'\\''");
    let script = write_script(
        ctx.dir.path(),
        &format!("edit-{id}.sh"),
        &format!("#!/bin/sh\nprintf '%s\\n' '{escaped}' > \"$1\"\n"),
    );
    let out = ctx
        .command(&["edit", id])
        .env("EDITOR", &script)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "edit {id}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn list_dir_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[cfg(unix)]
#[test]
fn read_only_backup_dir_warns_but_write_succeeds() {
    use std::os::unix::fs::PermissionsExt;
    // SAFETY: geteuid — простой системный вызов без указателей.
    if unsafe { libc::geteuid() } == 0 {
        return; // root игнорирует режим каталога
    }
    let ctx = Ctx::new();
    let backup_dir = ctx.dir.path().join("backups");
    std::fs::create_dir(&backup_dir).unwrap();
    let mut perms = std::fs::metadata(&backup_dir).unwrap().permissions();
    perms.set_mode(0o555);
    std::fs::set_permissions(&backup_dir, perms).unwrap();

    let out = ctx
        .command(&["add", "Запись при недоступном бэкапе"])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    let mut perms = std::fs::metadata(&backup_dir).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&backup_dir, perms).unwrap();

    assert!(out.status.success(), "{:?}", out.status);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("предупреждение: резервная копия не сделана"),
        "{stderr}"
    );
    let list = ctx.ok(&["list"]);
    assert!(list.contains("Запись при недоступном бэкапе"), "{list}");
}

#[test]
fn delete_preserves_incoming_links_and_creates_safety_snapshot() {
    let ctx = Ctx::new();
    let backup_dir = ctx.dir.path().join("backups");
    std::fs::create_dir_all(&backup_dir).unwrap();
    ctx.ok(&["add", "Первая мысль"]);
    ctx.ok(&["add", "Ссылка на [[#1]]"]);

    let out = ctx
        .command(&["rm", "1", "--force"])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let names = list_dir_names(&backup_dir);
    let safety = names
        .iter()
        .find(|name| name.starts_with("nit-") && name.contains('T') && name.ends_with(".db"))
        .cloned()
        .unwrap_or_else(|| panic!("нет страховочного снимка: {names:?}"));
    let daily = names
        .iter()
        .find(|name| name.starts_with("nit-") && !name.contains('T') && name.ends_with(".db"))
        .cloned()
        .unwrap_or_else(|| panic!("нет дневного снимка: {names:?}"));
    assert_ne!(safety, daily);

    // В страховочном снимке удалённая заметка ещё есть, в дневном — уже нет.
    let run_on = |db: &Path, args: &[&str]| {
        isolated_command()
            .arg("--db")
            .arg(db)
            .args(args)
            .output()
            .unwrap()
    };
    let safety_show = run_on(&backup_dir.join(&safety), &["show", "1"]);
    assert!(
        safety_show.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&safety_show.stderr)
    );
    assert!(
        String::from_utf8_lossy(&safety_show.stdout).contains("Первая мысль"),
        "{}",
        String::from_utf8_lossy(&safety_show.stdout)
    );
    let daily_show = run_on(&backup_dir.join(&daily), &["show", "1"]);
    assert!(
        !daily_show.status.success(),
        "дневной снимок должен быть после удаления"
    );

    // Входящая ссылка сохранилась как висячая.
    let links = ctx.ok(&["links", "2"]);
    assert!(links.contains("#1"), "{links}");
    assert!(links.contains("заметка пока не создана"), "{links}");
    let show2 = ctx.ok(&["show", "2"]);
    assert!(show2.contains("Ссылается на: #1 (пока нет)"), "{show2}");
}

#[test]
fn json_restore_replaces_db_and_keeps_safety_snapshot() {
    let ctx = Ctx::new();
    let backup_dir = ctx.dir.path().join("backups");
    std::fs::create_dir_all(&backup_dir).unwrap();
    ctx.ok(&["add", "Первая мысль", "--confidence", "гипотеза"]);
    ctx.ok(&["add", "Ссылка [[#1]]", "--tag", "память"]);
    ctx.ok(&["confidence", "1", "наблюдение"]);
    let snapshot = ctx.dir.path().join("backup.json");
    let exported = ctx.ok(&[
        "export",
        "--format",
        "json",
        "--out",
        snapshot.to_str().unwrap(),
    ]);
    assert!(exported.contains("JSON-бэкап: 2 заметки"), "{exported}");
    let original: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&snapshot).unwrap()).unwrap();

    // Меняем базу после бэкапа.
    edit_via_editor(&ctx, "1", "Изменённая мысль");
    ctx.ok(&["rm", "2", "--force"]);
    ctx.ok(&["add", "Лишняя заметка"]);

    let out = ctx
        .command(&["import", "--restore", snapshot.to_str().unwrap()])
        .env("NIT_BACKUP_DIR", &backup_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains("Восстановление JSON: заметок 2"),
        "{stdout}"
    );

    // Восстановились точные номера, uid, ссылки и журнал уверенности.
    let list = ctx.ok(&["list", "--limit", "0"]);
    assert!(list.contains("#1"), "{list}");
    assert!(list.contains("#2"), "{list}");
    assert!(!list.contains("Лишняя заметка"), "{list}");
    let show1 = ctx.ok(&["show", "1"]);
    assert!(show1.contains("Первая мысль"), "{show1}");
    assert!(show1.contains("Уверенность: наблюдение"), "{show1}");
    let links = ctx.ok(&["links", "2"]);
    assert!(links.contains("#1"), "{links}");
    let restored_json = ctx.ok(&["export", "--format", "json"]);
    let restored: serde_json::Value = serde_json::from_str(&restored_json).unwrap();
    assert_eq!(restored["notes"][0]["uid"], original["notes"][0]["uid"]);
    assert_eq!(restored["notes"][1]["uid"], original["notes"][1]["uid"]);
    assert_eq!(
        restored["confidence_history"].as_array().unwrap().len(),
        original["confidence_history"].as_array().unwrap().len()
    );

    // Перед восстановлением снят страховочный снимок с «Лишней заметкой».
    let names = list_dir_names(&backup_dir);
    let safety = names
        .iter()
        .find(|name| name.starts_with("nit-") && name.contains('T') && name.ends_with(".db"))
        .unwrap();
    let safety_list = isolated_command()
        .arg("--db")
        .arg(backup_dir.join(safety))
        .args(["list", "--limit", "0"])
        .output()
        .unwrap();
    assert!(safety_list.status.success());
    assert!(
        String::from_utf8_lossy(&safety_list.stdout).contains("Лишняя заметка"),
        "{}",
        String::from_utf8_lossy(&safety_list.stdout)
    );

    // --restore принимает только JSON-бэкап.
    let (code, stderr) = ctx.fail(&["import", "--restore", ctx.dir.path().to_str().unwrap()]);
    assert_eq!(code, Some(1));
    assert!(stderr.contains("только из JSON-бэкапа"), "{stderr}");
}

#[test]
fn import_v1_json_generates_uids_and_confidence_history() {
    let ctx = Ctx::new();
    let v1 = serde_json::json!({
        "version": 1,
        "exported_at": "2026-12-27T15:00:00Z",
        "threads": [{
            "id": 1,
            "name": "Память",
            "summary": "Линия",
            "created_at": "2026-12-27T09:00:00Z",
            "updated_at": "2026-12-27T09:00:00Z"
        }],
        "notes": [
            {
                "id": 1,
                "body": "Первая мысль",
                "kind": "thought",
                "thread_id": 1,
                "thread": "Память",
                "project": "Nit",
                "tags": ["память"],
                "pinned": false,
                "archived": false,
                "created_at": "2026-12-27T10:00:00Z",
                "updated_at": "2026-12-27T10:00:00Z",
                "visits": 0,
                "last_visited_at": null,
                "confidence": "hypothesis"
            },
            {
                "id": 2,
                "body": "Ссылка [[#1]]",
                "kind": "finding",
                "thread_id": 1,
                "thread": "Память",
                "project": null,
                "tags": [],
                "pinned": false,
                "archived": false,
                "created_at": "2026-12-27T11:00:00Z",
                "updated_at": "2026-12-27T11:00:00Z",
                "visits": 0,
                "last_visited_at": null,
                "confidence": "fact"
            }
        ]
    });
    let path = ctx.dir.path().join("v1.json");
    std::fs::write(&path, serde_json::to_string_pretty(&v1).unwrap()).unwrap();
    let out = ctx.ok(&["import", path.to_str().unwrap()]);
    assert!(
        out.contains("заметок добавлено 2 (пропущено 0), нитей добавлено 1"),
        "{out}"
    );
    let show1 = ctx.ok(&["show", "1"]);
    assert!(show1.contains("Первая мысль"), "{show1}");
    assert!(show1.contains("Уверенность: гипотеза"), "{show1}");
    let links = ctx.ok(&["links", "2"]);
    assert!(links.contains("#1"), "{links}");
    let exported = ctx.ok(&["export", "--format", "json"]);
    let value: serde_json::Value = serde_json::from_str(&exported).unwrap();
    assert_eq!(value["version"], 2);
    assert!(!value["notes"][0]["uid"].as_str().unwrap().is_empty());
    assert!(!value["notes"][1]["uid"].as_str().unwrap().is_empty());
    assert_eq!(value["confidence_history"].as_array().unwrap().len(), 2);
}

#[test]
fn obsidian_export_warns_and_keeps_unimported_vault_edits() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Исходная мысль", "--thread", "Память"]);
    let vault = ctx.dir.path().join("vault");
    let out = ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    assert!(!out.contains("Не перезаписано"), "{out}");
    let note_path = std::fs::read_dir(vault.join("notes"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .next()
        .unwrap();
    let text = std::fs::read_to_string(&note_path).unwrap();
    std::fs::write(&note_path, text.replace("Исходная мысль", "Правка в vault")).unwrap();

    let out = ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    assert!(out.contains("Не перезаписано файлов"), "{out}");
    assert!(out.contains("nit import"), "{out}");
    let kept = std::fs::read_to_string(&note_path).unwrap();
    assert!(kept.contains("Правка в vault"), "{kept}");
    assert!(ctx.ok(&["show", "1"]).contains("Исходная мысль"));

    // После импорта правки экспорт снова проходит без конфликтов.
    ctx.ok(&["import", vault.to_str().unwrap()]);
    let out = ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    assert!(!out.contains("Не перезаписано"), "{out}");
    let exported = std::fs::read_to_string(
        vault.join("notes").join(
            std::fs::read_dir(vault.join("notes"))
                .unwrap()
                .filter_map(|e| e.ok())
                .map(|e| e.file_name())
                .find(|n| n.to_string_lossy().starts_with("0001-"))
                .unwrap(),
        ),
    )
    .unwrap();
    assert!(exported.contains("Правка в vault"), "{exported}");
}

#[test]
fn obsidian_import_reports_conflicts_and_keeps_db_version() {
    let ctx = Ctx::new();
    ctx.ok(&["add", "Исходная мысль", "--thread", "Память"]);
    let vault = ctx.dir.path().join("vault");
    let out = ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    assert!(out.contains("Экспорт Obsidian: 1 заметка"), "{out}");
    // Меняем базу после экспорта, vault оставляем старым.
    edit_via_editor(&ctx, "1", "Правка в базе");
    let out = ctx.ok(&["import", vault.to_str().unwrap()]);
    assert!(
        out.contains("Импорт Obsidian: добавлено заметок 0, обновлено 0, конфликтов 1"),
        "{out}"
    );
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Правка в базе"), "{show}");

    // Свежий экспорт, затем правим только файл в vault — правка применяется.
    ctx.ok(&[
        "export",
        "--format",
        "obsidian",
        "--out",
        vault.to_str().unwrap(),
    ]);
    let note_path = std::fs::read_dir(vault.join("notes"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .next()
        .unwrap();
    let text = std::fs::read_to_string(&note_path).unwrap();
    let edited = text.replace("Правка в базе", "Правка в Obsidian");
    std::fs::write(&note_path, edited).unwrap();
    let out = ctx.ok(&["import", vault.to_str().unwrap()]);
    assert!(
        out.contains("Импорт Obsidian: добавлено заметок 0, обновлено 1"),
        "{out}"
    );
    assert!(!out.contains("конфликтов"), "{out}");
    let show = ctx.ok(&["show", "1"]);
    assert!(show.contains("Правка в Obsidian"), "{show}");
}
