# ADR 0009. Context Assembly и MCP-сервер поверх stdio без внешних зависимостей

- **Статус:** принято
- **Дата:** 2026-12-29
- **Контекст:** план реализации Memory API / MCP (этапы 0, 3–6), `docs/design-memory-api-mcp.md`
- **Связанные ADR:** 0001 (Rust + SQLite/FTS5), 0008 (модель памяти и схема v7)

## Контекст

Агенту нужны две вещи: (1) по запросу получать ограниченный по объёму,
релевантный и конфликто-осознанный срез памяти (`Context Assembly`); (2) вызывать
память по протоколу MCP локально, без сети и без утяжеления единственного
синхронного бинарника `nit`.

Нужно было выбрать MCP-стек и зафиксировать алгоритм сборки контекста до
реализации, чтобы этапы 3–6 не меняли контракты задним числом.

## Решение

### 1. Spike MCP-стека: минимальный свой JSON-RPC 2.0

Проверено `rmcp 3.17.1` (актуальная версия на 2026-12-29): MSRV 1.88 совместим с
`rust-version = "1.89"`, но даже минимальный серверный набор тянет `tokio`,
`tokio-util`, `schemars`, `pastey`, `uuid`, `futures`, `indexmap`, `jiff` и др.,
требует async-рантайм и макросы, а также сетевые/HTTP-фичи для полного набора.
Для `nit` это неоправданно: проект синхронный, с одним бинарником и принципом
минимума зависимостей.

**Решение:** подкоманда `nit mcp` (тот же бинарник, `libnit` напрямую), только
транспорт stdio, собственный минимальный слой JSON-RPC 2.0 поверх `serde_json`
(уже есть). Новых зависимостей для MCP нет.

- Транспорт: по одному JSON-объекту в строке stdin/stdout (newline-delimited
  JSON-RPC 2.0, как в MCP stdio). `stdout` — только протокол; логи и ошибки —
  в `stderr`. Сеть не используется.
- Поддерживаемые методы: `initialize`, `notifications/initialized`, `ping`,
  `tools/list`, `tools/call`, `resources/list`, `resources/read`,
  `prompts/list`, `prompts/get`; неизвестные методы — JSON-RPC ошибка `-32601`.
  Ошибки разбора/валидации — `-32700`/`-32600`/`-32602`, внутренние — `-32603`.
- `initialize` возвращает `protocolVersion` (эхо поддерживаемой версии клиента
  или `2025-06-18`), `capabilities` (`tools`, `resources`, `prompts`),
  `serverInfo {name: "nit", version}`. Уведомления (`notifications/*`, без `id`)
  не получают ответа; `ping` возвращает пустой объект.
- Результат tool-вызова: `content: [{type: "text", text}]`, ошибка выполнения
  инструмента — `isError: true` (JSON-RPC-ошибка только для протокольных сбоев).
- Сервер долгоживущий: одно соединение SQLite с WAL/busy_timeout (как CLI),
  каждая запись — через те же IMMEDIATE-транзакции, события и снимки, что и CLI.
  При обрыве stdin сервер завершается штатно.

### 2. Актор, политика записи и безопасность

- `nit mcp [--agent-id <ID>] [--session-id <S>]`: сервер действует от имени
  `agent:<agent_id>` (по умолчанию `mcp`); если `session_id` не задан, на старте
  генерируется `mcp-<unix-время>-<pid>`.
- `remember` по умолчанию создаёт `draft` (provenance `agent`), явный `active`
  допустим; `confirm` агенту разрешён только для **своего** draft (совпадение
  `agent_id`), `revoke` через MCP запрещён (только человек, `human`), жёсткого
  удаления (`rm`) в MCP нет.
- `supersede`/`resolve_conflict` для cross-agent конфликтов следуют политике
  `[conflict] cross_agent = "keep_both_until_human"` по умолчанию: разрешение
  возможно только человеком (для MCP — ошибка политики); при иной настройке
  применяются её правила. Single-agent конфликты разрешаются по `single_writer`.
- В протокол не попадают пути к БД, содержимое чужих файлов, секреты; сервер
  работает только с выбранной базой (`--db`/`NIT_DB`).

### 3. Context Assembly

Вход `ContextRequest`: `query?`, `project?`, `threads: Vec<String>` (имя или
`#ID`), `max_tokens` (по умолчанию из `[memory] max_context_tokens = 6000`),
`include_contested` (true), `include_archived` (false), `prefer_kinds: Vec<Kind>`,
`min_confidence?`, `include_drafts` (false).

Кандидаты (без N+1 по тегам/связям — пакетная загрузка):

1. при `query` — результаты FTS5 (не более 200 кандидатов);
2. закреплённые (`pinned`) и важные (`importance >= 0.7`);
3. свежие решения (`kind = decision`, за 90 дней);
4. вопросы без поддерживающих входящих ссылок;
5. прямые ссылки (глубина 1) от уже набранных кандидатов.

Исключаются `Revoked` и `Superseded`; `Archived` — если `include_archived`;
`Contested` — если `include_contested`; `Draft` — если `include_drafts`.
Фильтры `project`/`threads`/`prefer_kinds`/`min_confidence` применяются до скоринга.

Скоринг (`now` фиксируется на вызов; все компоненты нормализованы в 0..1):

```
score = 0.35*relevance + 0.15*importance + 0.10*recency + 0.15*centrality
      + 0.10*confidence + 0.10*provenance_trust + 0.05*(pinned ? 1 : 0)
      - 0.20*(status == contested ? 1 : 0)
```

- `relevance` — нормированный BM25 из FTS5 (0 без query);
- `importance` — `notes.importance`;
- `recency` — `exp(-age_days / 180)`;
- `centrality` — PageRank по активному графу ссылок, делённый на максимум;
- `confidence` — fact 1.0, observation 0.75, hypothesis 0.5;
- `provenance_trust` — human 1.0, system 0.8, import 0.7, agent 0.7,
  derived 0.5, отсутствует (legacy) 0.6;
- `score` при отрицательном значении клампится в 0; порядок — по убыванию score,
  при равенстве — по возрастанию `id` (детерминизм).

Оценка токенов без внешнего токенизатора: для текста заметки
`ceil(ascii_chars / 4 + non_ascii_chars / 2.5) + 8` (заголовок/метаданные).
Упаковка жадная: кандидаты по убыванию score добавляются, если целиком
помещаются в `max_tokens`; не помещающиеся пропускаются (текст заметки не
режется). `token_estimate` — сумма оценок включённых заметок (<= лимита).

Выход `AssembledContext`: `assembly_id` (32 hex), `generated_at`, `notes`
(каждая: `note`, `score`, `reasons: Vec<String>` — `fts`, `pinned`, `important`,
`recent_decision`, `unanswered_question`, `link:#ID`, `status_marker`:
`CONTESTED`/`ARCHIVED`), `contested: Vec<ConflictSummary>` (открытые конфликты
среди выбранных/затронутых заметок), `decisions: Vec<DecisionSummary>`,
`token_estimate`. Markdown-представление — компактные секции с `#ID`, `uid`,
статусом и причиной; JSON (`--json`) — полная структура.

Сборки сохраняются в `context_assemblies` (для `nit://context/{assembly_id}` и
`DecisionRecord`): `assembly_id`, `created_at`, `request_json`, `result_json`,
`token_estimate`. Хранятся последние 500 сборок; более старые удаляются при
очередной записи. Сборка также пишет событие `context_assembled` с `assembly_id`.

### 4. MCP tools, resources, prompts

Tools (имена стабильные; аргументы — JSON-объект, лишние поля игнорируются):

- read-only: `recall` (query/фильтры/limit), `assemble_context` (поля
  `ContextRequest` + `format` = markdown|json), `get_note` (`id` или `uid`),
  `links` (`id`/`uid`), `related` (`id`/`uid`, `limit`), `insights` (`limit`),
  `stats`, `list_conflicts` (`status?`), `get_decision` (`uid` или uid заметки),
  `lineage` (`id`/`uid`), `list_events` (`uid?`, `limit?`);
- write: `remember` (body, kind?, thread?, project?, tags?, confidence?, context?,
  why?, about?, importance?, provenance?, status? draft|active),
  `confirm` (id/uid), `archive` (id/uid), `supersede` (old, new, reason?),
  `detect_conflicts` (), `resolve_conflict` (uid, winner_uid, action?, comment?),
  `record_decision` (note, reason, supporting_uids?, opposing_uids?,
  context_assembly_id?), `attach_outcome` (decision_uid, outcome);
  `revoke` присутствует в списке, но для агента возвращает ошибку политики.
- `recall` — обычный поиск/список с фильтрами и лимитом (без скоринга контекста).

Resources (чтение): `nit://note/{uid}`, `nit://thread/{name}`,
`nit://context/{assembly_id}`, `nit://conflicts/open`. Имена в URI
percent-кодируются/декодируются UTF-8; ответ — `text/markdown` или
`application/json` для контекста/конфликтов.

Prompts: `nit_remember_decision` (шаблон записи решения с обоснованием),
`nit_revisit` (что стоит перечитать).

CLI-эквиваленты: `nit context`, `nit conflicts list|scan|show|resolve`,
`nit decision show|outcome`, `nit mcp`.

## Последствия

- Нет новых зависимостей и async-рантайма; MCP-сервер — тонкий адаптер над теми
  же методами `Store`/модулей, что CLI и TUI.
- Реализуем поддерживаемое подмножество MCP (stdio, tools/resources/prompts);
  SSE/HTTP и аутентификация сознательно вне рамок (локальный инструмент, без сети).
- Формула скоринга и оценка токенов детерминированы и тестируемы без сети/LLM;
  semantic-конфликты остаются feature-flag-заглушкой (по умолчанию выключены).
- Контекст не режется по частям: заметка либо входит целиком, либо пропускается;
  при маленьком лимите возможен недоиспользованный бюджет — это осознанный
  компромисс ради целостности текста.
