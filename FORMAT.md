# Parry — формат хранилища (версия 1)

Открытый формат: любой инструмент (GUI, другой CLI) может читать журнал и снимки, не зная ничего о `parry`. Все JSON — UTF-8, ключи как ниже. Время — ISO 8601 UTC с миллисекундами (`2026-12-08T18:30:00.123Z`).

## 1. Расположение `<store>`

Переопределяется переменной окружения `PARRY_STORE`. По умолчанию:

| ОС | Путь |
|---|---|
| macOS | `~/Library/Application Support/Parry` |
| Linux | `~/.local/share/parry` |
| Windows | `%LOCALAPPDATA%\Parry` |

Переопределение: `PARRY_STORE` (запасной вариант `AGENT_UNDO_STORE`). Если старый каталог `AgentUndo` (Linux: `agent-undo`) существует, а нового нет, при первом запуске он переименовывается. Снимки со ссылкой `external_tree_dir` в `.agent-undo.noindex` читаются как есть; на новых томах используется `.parry.noindex`. Лог: `logs/parry.log` (раньше `logs/au.log`).

На macOS при создании `<store>` best-effort выставляется xattr `com.apple.metadata:com_apple_backup_excludeItem` (Time Machine), каталог снимков имеет суффикс `.noindex` (Spotlight).

```
<store>/
  config.json
  logs/parry.log
  projects/<project_id>/
    .lock                      # advisory flock (restore / gc)
    project.json
    journal.jsonl              # append-only
    pending/<tool_use_id>      # служебная связь tool_use_id -> snapshot_id (текст), чистится gc; для Post-хука
    tombstones.jsonl           # v0.3, необязателен: откаты для «негативной памяти» агента (см. §11)
    tombstones.cursor          # v0.3, необязателен: сколько строк tombstones.jsonl уже выдано агенту
    snapshots.noindex/<snapshot_id>/
      meta.json
      tree/                    # копия элементов верхнего уровня (если нет external_tree_dir)
```

- `project_id` — первые 16 hex-символов SHA-256 от канонического пути корня проекта.
- `snapshot_id` — `<unix_epoch_ms>-<6 hex>`; лексикографический порядок по числовому префиксу = хронологический.
- Корень проекта: ближайший предок с `.git` (каталог или файл), иначе канонический `cwd`.

## 2. `config.json` (необязателен)

```json
{ "exclude": ["my-big-dir"], "keep": 200, "max_age_hours": 24, "alert_threshold": 10 }
```
Все поля необязательны; битый или отсутствующий файл = значения по умолчанию. `exclude` дополняет список из раздела 5. `alert_threshold` — сколько удалённых/изменённых файлов вызывают предупреждение после команды (по умолчанию 10).

## 3. `project.json`

```json
{
  "format_version": 1,
  "project_id": "a1b2c3d4e5f60718",
  "root_path": "/Users/egor/code/my-app",
  "created_at": "2026-12-08T18:30:00.123Z"
}
```

## 4. `meta.json` (паспорт снимка)

```json
{
  "format_version": 1,
  "id": "1765218600123-4f9a2c",
  "project_id": "a1b2c3d4e5f60718",
  "created_at": "2026-12-08T18:30:00.123Z",
  "agent": "claude-code",
  "session_id": "sess_abc123",
  "action": "bash",
  "command": "rm -rf src .env",
  "backend": "apfs_clone",
  "external_tree_dir": null,
  "entries": [".env", "Cargo.toml", "src"],
  "skipped": ["UnixSocket: .postgres.sock"],
  "duration_ms": 8
}
```

| Поле | Тип | Смысл |
|---|---|---|
| `format_version` | int | всегда `1` |
| `id`, `project_id` | string | см. выше |
| `agent` | string | `claude-code`, `cursor`, `gemini`, `codex` (v0.4), `wrap:<имя программы>` (v0.4), `manual`, `parry` (страховочный снимок) |
| `session_id`, `command` | string \| null | из события агента |
| `action` | string | `bash`, `manual`, `pre-restore`, `checkpoint` (v0.3) |
| `backend` | string | `apfs_clone` или `reflink` |
| `external_tree_dir` | string \| null | абсолютный путь к `tree/`, если снимок лежит на томе проекта (см. §7) |
| `entries` | string[] | имена элементов верхнего уровня, попавших в снимок (отсортированы) |
| `skipped` | string[] | пропущенные спецфайлы (сокеты, FIFO, устройства), вида `Kind: имя` |
| `duration_ms` | int | время создания снимка |
| `name` | string, **необязательно** (v0.3) | имя чекпоинта (`[a-z0-9._-]`, 1–40 символов) у снимков с `action: "checkpoint"`; у прочих снимков поле отсутствует. Заметка `-m` хранится в `command`. Имя в `meta.json` — авторитетное (журнал — только история). |

`meta.json` пишется атомарно (временный файл + `rename`).

## 5. Что попадает в снимок

Копируются элементы **верхнего уровня** корня проекта, кроме исключённых имён:
`.git`, `.parry.noindex`, `node_modules`, `.venv`, `venv`, `target`, `build`, `dist`, `.next`, `.nuxt`, `.turbo`, `DerivedData`, `Pods`, `.gradle`, `__pycache__`, `.pytest_cache`, `.mypy_cache` (+ `exclude` из `config.json`).
Скрытые файлы (`.env`, `.env.local`, `.gitignore`, …) **включаются**. Симлинки копируются как симлинки. Имена не в UTF-8 в v1 пропускаются. Исключённые каталоги никогда не копируются и никогда не изменяются при `restore`.

## 6. `journal.jsonl`

По одному JSON-объекту на строку, только дозапись:

```json
{"v":1,"ts":"2026-12-08T18:30:00.123Z","project_id":"a1b2c3d4e5f60718","snapshot_id":"1765218600123-4f9a2c","agent":"claude-code","session_id":"sess_abc123","action":"bash","command":"rm -rf src .env"}
```

Необязательное поле `name` (v0.3) дублирует имя чекпоинта; в старых строках его нет.

Необязательное поле `skipped` (v0.5): команда агента выполнена **без снимка** (например `"too large: more than 20000 files"` — проект слишком велик для copy-бэкенда). У такой строки `"snapshot_id": ""`, папки снимка нет. Читатели должны пропускать её при поиске снимков. После `checkpoint --force` или `checkpoint rm` старая строка журнала остаётся, но её снимок удалён.

**Инвариант атомарности:** строка добавляется строго после того, как `tree/` создан и `meta.json` записан. Снимок, которого нет в журнале, считается недоделанным. Обратное не гарантируется: `gc` удаляет каталоги снимков, но не переписывает журнал, поэтому читатель должен проверять наличие `snapshots.noindex/<id>/meta.json` (очищенные снимки скрывать или помечать). Нечитаемые строки журнала читатель должен пропускать.

## 7. Внешние тома (`EXDEV`)

`clonefile(2)` работает только внутри одного тома. Если проект на другом томе, чем `<store>`, то `project.json`, `journal.jsonl` и `meta.json` всё равно лежат в `<store>`, а `tree/` — на томе проекта:

```
<mountpoint>/.parry.noindex/<project_id>/<snapshot_id>/tree/
```
(если корень тома недоступен для записи — `<project_root>/.parry.noindex/...`). Абсолютный путь записывается в `meta.json → external_tree_dir`. Путь к файлам снимка: `external_tree_dir`, если задан, иначе `<snapshot_dir>/tree`. Имя `.parry.noindex` всегда в списке исключений.

## 8. Хранение и очистка

По умолчанию: максимум 200 снимков, не старше 24 ч; минимум 5 последних сохраняются всегда. Снимки с полем `name` (чекпоинты) `gc` не удаляет никогда и не учитывает в этих лимитах; их удаляет только `parry checkpoint rm` (или `--force` с тем же именем). `gc` берёт неблокирующий `flock(LOCK_EX|LOCK_NB)` на `.lock` и тихо выходит, если замок занят.

## 9. Восстановление (семантика)

1. Эксклюзивный `flock` на `.lock`.
2. Страховочный снимок (`action: "pre-restore"`); при неудаче — отказ без каких-либо изменений.
3. Полный откат: элементы верхнего уровня вне `entries` (и не исключённые) удаляются, элементы из `entries` заменяются копиями из `tree/`.
   Точечный откат: относительные пути без `..`, не в исключённых каталогах; путь, которого нет в снимке, но есть на диске, удаляется.
4. Удаление — через системную корзину, при её недоступности — напрямую (данные уже в страховочном снимке).

## 10. Ограничения создателя снимков (не часть формата, но влияют на содержимое)
- Reflink-бэкенд: не более 20 000 файлов / 500 МБ / 2 с на снимок, иначе снимок не создаётся (в `<store>` ничего не остаётся, журнал не пишется).
- Хук не создаёт снимков для слишком широких корней (`$HOME`, `/`, `/tmp`, `/var`, `/Users`, `/Volumes`, `/Volumes/<диск>`).

## 11. `tombstones.jsonl` (v0.3, необязателен)

Одна строка на каждый `undo` / `restore` / `switch`, после успешного отката (только дозапись; файл может отсутствовать):

```json
{"v":1,"ts":"2026-12-09T21:53:43.731Z","undone_to":"1796853223705-31aaf1","commands":["rm -rf src .env"],"reason":"wrong dir","changed":{"deleted":2,"modified":0,"added":0}}
```

| Поле | Тип | Смысл |
|---|---|---|
| `v` | int | `1` |
| `ts` | string | время отката (UTC, ISO 8601) |
| `undone_to` | string | ID снимка, к которому откатили |
| `commands` | string[] | команды агента из журнала от `undone_to` (включительно) до отката, кроме `pre-restore`/`checkpoint`/`manual`; не более 20 последних; каждая обрезана до 200 символов, значения переменных с `KEY`/`TOKEN`/`SECRET`/`PASSWORD` в имени заменены на `***` |
| `reason` | string, необязательно | причина из `-r` (обрезана и замаскирована так же) |
| `changed` | object | `deleted`/`modified`/`added` — `diff` снимка с диском перед откатом (при точечном откате — только по указанным путям) |

Откат, который ничего не изменил и не отменил ни одной команды, не записывается. `tombstones.cursor` — десятичное число уже обработанных строк; хук `UserPromptSubmit` выдаёт записи после курсора не старше 2 ч (не более 3 последних) и сдвигает курсор в конец. Курсор больше числа строк считается равным 0. `parry tombstones clear` удаляет оба файла.
