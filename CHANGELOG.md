# Changelog

Все значимые изменения проекта «Нить» (`nit`). Формат — по мотивам [Keep a Changelog](https://keepachangelog.com/ru/1.1.0/),
версии — [SemVer](https://semver.org/lang/ru/).

## [0.2.0] — 2026-12-27 «Живая лента»

### Добавлено

- TUI `nit tui` на ratatui: панели «Нити» / «Заметки» / «Предпросмотр», фильтры «Все заметки»,
  «Без нити», «Закреплённые», «Перечитать», «Архив» и нити со счётчиками.
- Живой поиск (`/`), быстрый захват заметки (`n`), создание нити (`N`), полноэкранное чтение
  с отметкой визита (`Enter`), закрепление (`p`), архив (`a`), удаление с подтверждением (`d`),
  редактирование во внешнем `$EDITOR` (`e`), справка (`?`).
- Тесты TUI-логики без терминала и проверка отрисовки через `TestBackend`.

## [0.1.0] — 2026-12-27 «Первая нить»

### Добавлено

- Ядро на Rust: SQLite (`rusqlite`, bundled) со схемой v1 (`threads`, `notes`, `tags`, `note_tags`,
  `notes_fts` на FTS5 trigram + триггеры), `PRAGMA user_version`.
- Модель: заметки четырёх видов (мысль, решение, вопрос, находка), нити, теги, проекты,
  закрепление, архив, визиты.
- CLI `nit`: `add`, `list`, `show`, `search`, `edit`, `tag`, `pin`/`unpin`,
  `archive`/`restore`, `rm`, `move`, `threads`, `thread new/show`, `tags`, `revisit`, `stats`,
  `export`, `tui`.
- Полнотекстовый поиск: FTS5 trigram + `bm25` + сниппеты; fallback в Rust для коротких токенов
  (1–2 символа) и Unicode-нормализация имён.
- Очередь «Перечитать»: сортировка по `COALESCE(last_visited_at, '')`, ротация визитами.
- Экспорт: Markdown по нитям (`README.md` + `NN-<slug>.md` + `00-без-нити.md`) и полный
  JSON-бэкап.
- Редактирование во внешнем редакторе (`$VISUAL`/`$EDITOR`, fallback `vi`).
- Модульные и интеграционные тесты.

[0.2.0]: https://github.com/code-warlord-dev/nit/releases/tag/v0.2.0
[0.1.0]: https://github.com/code-warlord-dev/nit/releases/tag/v0.1.0
