# ADR 0008. Модель памяти: жизненный цикл, происхождение, конфликты, решения и схема v7

- **Статус:** принято
- **Дата:** 2026-12-29
- **Контекст:** план реализации Memory API / MCP (этапы 0–2), `docs/design-memory-api-mcp.md`
- **Связанные ADR:** 0003 (IMMEDIATE-транзакции), 0006 (uid/JSON v2/Obsidian), 0007 (страховочные снимки)

## Контекст

Чтобы «Нить» стала доверенной долговременной памятью агента, заметке нужны
жизненный цикл (`draft → active → …`), происхождение (кто и как её создал),
временная область действия, значимость, а также отдельные сущности для конфликтов,
решений и журнала событий. Всё это должно лечь на существующую схему v6, не ломая
старые базы, JSON v1/v2, Obsidian-vault'ы и привычные команды CLI/TUI.

## Решение

### 1. Одна миграция v6 → v7

Схема версионируется через `PRAGMA user_version`. Все изменения этапов 1–2
выполняются одной миграцией в IMMEDIATE-транзакции; перед миграцией существующей
базы (если задан backup-каталог) снимается страховочный снимок (ADR 0007).

Новые колонки `notes`:

```sql
ALTER TABLE notes ADD COLUMN status TEXT NOT NULL DEFAULT 'active'
    CHECK (status IN ('active','contested','superseded','archived','revoked','draft'));
ALTER TABLE notes ADD COLUMN provenance_json TEXT;
ALTER TABLE notes ADD COLUMN superseded_by_uid TEXT;
ALTER TABLE notes ADD COLUMN valid_from TEXT;
ALTER TABLE notes ADD COLUMN valid_until TEXT;
ALTER TABLE notes ADD COLUMN importance REAL NOT NULL DEFAULT 0.5
    CHECK (importance >= 0.0 AND importance <= 1.0);
```

Backfill:

- `status = 'archived'` для `archived = 1`, иначе `'active'`; приложение всегда
  поддерживает `archived = (status == 'archived')`;
- `valid_from = created_at`, `valid_until = NULL`, `importance = 0.5`;
- `provenance_json = NULL` — у старых заметок происхождение неизвестно (не
  приписываем им `human` задним числом);
- существующие `uid`, `confidence_history` и ссылки не меняются.

Новые таблицы:

```sql
CREATE TABLE conflicts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT NOT NULL UNIQUE,
    note_a_uid TEXT NOT NULL,
    note_b_uid TEXT NOT NULL,
    detected_at TEXT NOT NULL,
    reason TEXT NOT NULL CHECK (reason IN
        ('direct_contradiction','semantic_conflict','confidence_clash',
         'temporal_invalidation','scope_overlap')),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open','resolved','deferred')),
    resolution_json TEXT,
    resolved_at TEXT,
    resolved_by TEXT
);
CREATE INDEX idx_conflicts_status ON conflicts(status);
CREATE INDEX idx_conflicts_pair ON conflicts(note_a_uid, note_b_uid, status);

CREATE TABLE decision_records (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT NOT NULL UNIQUE,
    decision_note_uid TEXT NOT NULL,
    context_snapshot TEXT NOT NULL DEFAULT '',
    supporting_uids TEXT NOT NULL DEFAULT '[]',
    opposing_uids TEXT NOT NULL DEFAULT '[]',
    policy_or_reason TEXT NOT NULL DEFAULT '',
    outcome TEXT,
    created_at TEXT NOT NULL,
    agent_id TEXT,
    session_id TEXT
);
CREATE INDEX idx_decision_records_note ON decision_records(decision_note_uid);

CREATE TABLE memory_events (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    ts TEXT NOT NULL,
    event_type TEXT NOT NULL,
    note_uid TEXT,
    payload_json TEXT NOT NULL DEFAULT '{}',
    actor TEXT NOT NULL DEFAULT 'system'
);
CREATE INDEX idx_memory_events_note ON memory_events(note_uid, ts);

CREATE TABLE context_assemblies (
    assembly_id TEXT PRIMARY KEY,
    created_at TEXT NOT NULL,
    request_json TEXT NOT NULL,
    result_json TEXT NOT NULL,
    token_estimate INTEGER NOT NULL
);
CREATE INDEX idx_context_assemblies_created ON context_assemblies(created_at);
```

### 2. Типы (`src/memory.rs`)

- `MemoryStatus`: `Active`, `Contested`, `Superseded`, `Archived`, `Revoked`, `Draft`
  (`snake_case` в JSON/БД). `archived` — совместимый дубликат статуса `Archived`.
- `Provenance` — enum с тегом `source` (`snake_case`):
  - `human`;
  - `agent { agent_id, session_id? }` — `agent_id` обязателен;
  - `import { from }`;
  - `derived { derived_from: [uid], method }` — непустые `derived_from` и `method`,
    uid проверяются на существование при создании/обновлении;
  - `system`.
- `Actor` — строка `human`, `system` или `agent:<id>`; хранится в
  `memory_events.actor` и `conflicts.resolved_by`.
- `ConflictReason` (см. CHECK выше), `ConflictStatus` (`open`, `resolved`,
  `deferred`), `ResolutionAction` (`winner_supersedes_loser`, `keep_both`),
  `Resolution { winner_uid, loser_uid?, action, comment? }`, `ConflictRecord`.
- `DecisionRecord { id, uid, decision_note_uid, context_snapshot, supporting_uids,
  opposing_uids, policy_or_reason, outcome?, created_at, agent_id?, session_id? }`.
- `MemoryEvent { id, ts, event_type, note_uid?, payload: JSON-объект, actor }`.
  Канонические `event_type`: `created`, `updated`, `confidence_changed`,
  `status_changed`, `provenance_changed`, `deleted`, `conflict_detected`,
  `conflict_resolved`, `decision_recorded`, `outcome_attached`, `context_assembled`,
  `imported`. `memory_events` — append-only; события не удаляются при удалении
  заметки (`note_uid` остаётся строкой).

### 3. Жизненный цикл

Создание: `add_note`/`nit remember`/MCP `remember` допускают только `active`
(человек/CLI по умолчанию) или `draft` (агент по умолчанию, либо явно).
`superseded_by_uid` задаётся только операцией `supersede`, `valid_until >= valid_from`,
`importance` — конечное число 0..=1.

Матрица переходов (одна IMMEDIATE-транзакция, заметка + запись `status_changed`
в `memory_events`):

| Из | В | Кто | Условие |
|---|---|---|---|
| Draft | Active | human; agent | агент — только свой draft (provenance `agent` с тем же `agent_id`) |
| Active | Contested | system | детектор конфликтов |
| Active, Draft, Contested | Archived | human, agent | `archived = 1` |
| Archived | Active | human, agent | `archived = 0` (восстановление) |
| Contested | Active | human, system | разрешение конфликта в пользу заметки |
| Active, Contested | Superseded | human, agent, system | обязателен `superseded_by_uid` существующей заметки |
| любое, кроме Revoked | Revoked | human | `archived = 0`, причина в payload |
| любое | та же | любой | идемпотентно, событие не пишется |

- `nit archive`/`restore` продолжают работать: `archive` → `Archived` из
  Active/Draft/Contested; `restore` → `Active` из Archived; для Revoked/Superseded
  попытка архивирования — понятная ошибка.
- `Revoked` — терминальный статус (кроме идемпотентного повтора); из него нельзя
  выйти без восстановления из бэкапа.
- `Scope::Active` в фильтрах/списках/поиске/аналитике исключает `Archived`,
  `Revoked` и `Superseded` (как раньше исключался `archived = 1`); `Contested` и
  `Draft` видны с пометкой статуса. `Scope::All` показывает всё; добавлен явный
  фильтр `status`.

### 4. Provenance, конфигурация и события

- `src/config.rs` читает TOML (зависимость `toml`, MSRV 1.85+):
  `--config FILE` → `./nit.toml` → `$XDG_CONFIG_HOME/nit/config.toml` →
  `~/.config/nit/config.toml` → значения по умолчанию. Неизвестные ключи —
  предупреждение в stderr, ошибка синтаксиса/типа — ошибка запуска.
- Секции: `[memory]` (`default_status`, `auto_confirm_agent`, `max_context_tokens`),
  `[conflict]` (`enabled`, `semantic`, `single_writer`, `cross_agent`),
  `[provenance]` (`require_agent_id`, `require_session_id`),
  `[lifecycle]` (`draft_ttl_days` — зарезервировано, автоматического удаления нет).
  Значения по умолчанию совпадают с дизайном: `single_writer = "newest"`,
  `cross_agent = "keep_both_until_human"`, `semantic = false`, лимит контекста 6000.
- `agent_id` и `derived_from` проверяются ядром; `require_session_id` —
  политикой CLI/MCP перед вызовом Store.
- Все изменения заметки и события пишутся в одной транзакции. В `memory_events`
  пишутся: создание, правка тела, смена уверенности, статуса, provenance,
  удаление, конфликты, решения, outcome и сборка контекста. `confidence_history`
  сохраняется без изменений.

### 5. JSON v3 и совместимость

`JsonExport` версии 3:

```json
{
  "version": 3,
  "exported_at": "…",
  "threads": [],
  "notes": [],
  "confidence_history": [],
  "conflicts": [],
  "decision_records": [],
  "memory_events": [],
  "context_assemblies": []
}
```

- `Note` получает поля `status`, `provenance`, `superseded_by_uid`, `valid_from`,
  `valid_until`, `importance` (serde defaults; у v1/v2 отсутствуют — подставляются
  `active`, `null`, `null`, `created_at`, `null`, `0.5`).
- Импорт принимает версии 1, 2 и 3; `--restore` полностью заменяет и новые
  таблицы; merge импортирует конфликты/решения по uid без дублей, события
  добавляет с дедупликацией по `(ts, event_type, note_uid, payload, actor)`.
- Валидация до изменений: статусы, важность, даты, provenance, разрешения
  конфликтов, ссылочная целостность `decision_note_uid`/`uid`.
- Markdown и Obsidian в 0.22.0 продолжают синхронизировать только базовые поля;
  новые поля жизненного цикла и provenance в frontmatter не пишутся и при импорте
  не затираются. `content_hash`/`sync_hash` не меняются — старые vault'ы остаются
  совместимыми. Для полного бэкапа новых сущностей используется JSON v3.

### 6. CLI

- Глобальный `--config <FILE>`.
- `add`/`remember`: `--status active|draft`, `--provenance <human|system|agent:<id>|import:<from>|derived:<method>>`,
  `--agent-id`, `--session-id`, `--derived-from <UID>` (можно повторять),
  `--valid-from`, `--valid-until` (RFC 3339), `--importance <0..1>`.
- `confirm`, `archive`, `restore`, `revoke [--reason]`,
  `supersede <OLD> <NEW> [--reason]`, `lineage <ID|UID>`, `events [--limit]`.
- `show`/`list`/TUI: статус (если не `active`), важность, происхождение,
  `valid_from`/`valid_until`, `superseded_by_uid`.

## Последствия

- Старые базы v1–v6 мигрируют на v7 одной транзакцией со страховочным снимком;
  новые поля появляются у всех заметок.
- Заметки получают запрет недопустимых переходов статуса и журнал событий;
  существующие команды и форматы вывода не ломаются (добавляются только
  дополнительные строки/флаги).
- JSON-бэкап становится больше (события, конфликты, решения, сборки контекста),
  зато полный `--restore` восстанавливает и их.
- Появилась зависимость `toml`; сеть, LLM и embedding-зависимости не добавляются.
