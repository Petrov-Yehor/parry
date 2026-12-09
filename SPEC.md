# Parry — спецификация (v2.1: единый Rust-крейт с модулями)

> «Машина времени для действий ИИ-агентов»: перед каждой shell-командой агента — мгновенный локальный снимок проекта и запись в журнал; откат проекта или отдельных файлов в одну команду. Работает на обычном компьютере, без песочниц и сложной настройки. Первый выпуск: macOS + Claude Code, но архитектура и формат сразу рассчитаны на Linux/Windows и любые CLI-агенты.

## 1. Проблема (проверено 08.12.2026)
- Claude Code `/rewind` откатывает только правки своих внутренних инструментов `Edit`/`Write`. Официальная документация: файлы, изменённые или удалённые через **Bash**, не отслеживаются (code.claude.com/docs/en/checkpointing).
- `git` не спасает `.env*`, файлы из `.gitignore`, локальные SQLite/БД и незакоммиченную работу между шагами агента.
- Агенты регулярно делают `rm -rf` не той папки, ломают файлы через `sed -i` или скрипты Python/Node. Совет `alias rm=trash` не работает — агент запускает неинтерактивный `bash` и вызывает `/bin/rm` напрямую.

## 2. Позиционирование
| Подход | Кто | Наша разница |
|---|---|---|
| Песочницы (контейнер/VM для агента) | Dagger Container Use, E2B, Daytona, Docker, `/sandbox` Claude Code | Работает без контейнеров и настройки прямо в обычной рабочей папке |
| Mac-приложения со снимками | Rollcage ($10 без триала, снимок раз в 15 мин), Mulligan ($9.99, вручную) | Снимок **перед каждой** командой агента; бесплатное open-source ядро; кроссплатформенный CLI |
| Простые CLI-утилиты | bashward, doover, claude-oops, unwreck, ai-undo, Airbag | Строгие инварианты без хрупкого парсинга команд, спасение `.env`, работа с внешними SSD (`EXDEV`), открытый формат `FORMAT.md`, готовность под нативный SwiftUI Menu Bar |

## 3. Архитектура и структура кода
```
агент (Claude Code; позже Gemini/Antigravity, Codex, Grok Build/Cursor, aider…)
   │  PreToolUse хук / CLI-обёртка
   ▼
[adapter]  — переводит событие агента в общее Event {cwd, agent, session_id, action, command}
   ▼
[core]     — корень проекта, снимки, журнал (journal.jsonl), diff, restore, gc
   ▼
[backend]  — как делать быструю копию на текущей ФС:
             ApfsClone (macOS: системный вызов clonefile(2) на элементы верхнего уровня)
             Reflink   (Linux btrfs/XFS, Windows ReFS/Dev Drive и fallback: reflink-copy + walkdir)
```

- **Язык и упаковка (v0.1):** Rust, **один пакет Cargo (`parry-cli`)** с библиотекой `src/lib.rs` (для интеграционных тестов) и бинарником `src/main.rs` (`[[bin]] name = "parry"`). Никакого дробления на 5 отдельных workspace-крейтов в v0.1 — вся модульность обеспечивается строгими границами модулей:
  - `src/core/` — `model.rs`, `config.rs`, `store.rs`, `journal.rs`, `diff.rs`, `restore.rs`, `gc.rs`.
  - `src/backend/` — `mod.rs` (трейт `Backend` + автовыбор бэкенда), `apfs.rs` (`#[cfg(target_os = "macos")]`, FFI `clonefile(2)` с `CLONE_NOFOLLOW`), `reflink.rs` (`walkdir` + `reflink_or_copy`).
  - `src/adapter/` — `mod.rs` (трейт `Adapter`), `claude.rs` (разбор stdin JSON Claude Code + идемпотентный `install`/`uninstall` в `settings.json`).
  - `src/cli.rs` и `src/main.rs` — парсинг аргументов `clap` и вывод команд.
- **Зависимости (ориентир):** `clap` (derive), `serde` + `serde_json`, `anyhow` + `thiserror`, `walkdir`, `reflink-copy`, `dirs`, `trash`, `sha2`, `chrono` (или `time`), `libc` (для `clonefile`, `flock`, `statfs`), `rand` (или генерация hex из времени/PID), `tempfile` (dev-dependencies).

### 3.1. Жёсткие системные инварианты (нарушать запрещено)
1. **Хук никогда не ломает агента:** `parry hook` **всегда завершается с кодом `0`** — при битом JSON, нехватке места, неизвестной ФС или панике (`catch_unwind` / перехват ошибок на верхнем уровне). Все ошибки пишутся только в `<store>/logs/parry.log`. Код `2` (блокировка в Claude Code) не возвращается никогда.
2. **Неприкосновенность `.git` и исключений:** Папка `.git` и другие исключённые каталоги верхнего уровня никогда не копируются в снимок и **никогда не удаляются и не перезаписываются** при `parry restore`.
3. **Атомарность журнала:** Строка в `journal.jsonl` дописывается **строго после** успешного создания `tree/` и записи `meta.json`. Недоделанный снимок не должен попадать в журнал.
4. **Безопасность `restore` («Undo для Undo»):** Перед любым удалением или перезаписью файлов в рабочей папке `parry restore` обязан сначала успешно создать страховочный снимок текущего состояния (`action: "pre-restore"`). Если страховочный снимок не удался — `restore` немедленно прерывается без изменений в проекте.
5. **Нулевое угадывание «безопасности» команды:** Мы никогда не парсим строку shell-команды регулярками, чтобы решить, делать ли снимок (конструкции `ls && rm -rf src` или `cat a > .env` обманывают наивные списки чтения).

## 4. Открытый формат хранилища (версия `1`, описать в `FORMAT.md`)

По умолчанию корень `<store>` (переопределяется переменной окружения `PARRY_STORE` для тестов и кастомных путей):
- macOS: `~/Library/Application Support/Parry`
- Linux: `~/.local/share/parry` (через `dirs::data_local_dir()`)
- Windows: `%LOCALAPPDATA%\Parry`

На macOS при создании `<store>` утилита (best-effort, ошибка не фатальна) выставляет xattr `com.apple.metadata:com_apple_backup_excludeItem`, чтобы Time Machine не бэкапила временные снимки, а папка со снимками имеет суффикс `.noindex` для исключения из Spotlight.

```
<store>/
  config.json                              # глобальные настройки (исключения, лимиты gc)
  logs/
    parry.log                                 # лог ошибок фоновых хуков и gc
  projects/
    <project_id>/                          # project_id = первые 16 hex-символов sha256(canonical_root_path)
      .lock                                # advisory-блокировка (flock) для синхронизации restore и gc
      project.json                         # метаданные проекта
      journal.jsonl                        # append-only журнал событий (UTF-8, по 1 JSON-объекту на строку)
      snapshots.noindex/
        <snapshot_id>/                     # snapshot_id = "<unix_epoch_ms>-<6_hex_random>"
          meta.json                        # паспорт снимка
          tree/                            # копия элементов проекта (если снимок на основном томе)
```

### Обработка внешних дисков (`EXDEV` без рассинхрона «Split-Brain»)
`clonefile(2)` на APFS работает только в пределах одного тома и возвращает `EXDEV` (`errno = 18`), если проект лежит на внешнем SSD (`/Volumes/DevSSD/app`), а `<store>` — на системном диске.
- Чтобы `parry list`, `parry diff`, `parry restore` и `parry gc` всегда видели единую историю проекта:
  - `project.json`, `journal.jsonl` и `snapshots.noindex/<snapshot_id>/meta.json` **всегда хранятся в центральном `<store>`**.
  - Сами клонированные файлы (`tree/`) при `EXDEV` сохраняются на том же томе, где лежит проект: `<mountpoint>/.parry.noindex/<project_id>/<snapshot_id>/tree/` (точка монтирования определяется через `statfs` `f_mntonname` на macOS; если корень тома недоступен для записи, создаётся `<project_root>/.parry.noindex/` — и имя `.parry.noindex` всегда входит в список системных исключений).
  - В `meta.json` заполняется поле `"external_tree_dir": "/Volumes/DevSSD/.parry.noindex/..."`. При `diff`, `restore` и `gc` путь к файлам снимка берётся из `external_tree_dir` (если задан), иначе из локальной подпапки `tree/`.

### Точные JSON-схемы (версия 1)

**`project.json`:**
```json
{
  "format_version": 1,
  "project_id": "a1b2c3d4e5f60718",
  "root_path": "/Users/egor/code/my-app",
  "created_at": "2026-12-08T18:30:00.123Z"
}
```

**`meta.json`:**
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
  "skipped": [" UnixSocket: .postgres.sock "],
  "duration_ms": 8
}
```

**Строка `journal.jsonl`:**
```json
{"v":1,"ts":"2026-12-08T18:30:00.123Z","project_id":"a1b2c3d4e5f60718","snapshot_id":"1765218600123-4f9a2c","agent":"claude-code","session_id":"sess_abc123","action":"bash","command":"rm -rf src .env"}
```

## 5. Алгоритм создания снимка (цель: < 50 мс на типичном проекте на APFS)
1. **Поиск корня проекта:** Взять `cwd` события → канонизировать (`fs::canonicalize`) → подняться вверх в поисках директории (или файла worktree) `.git`. Если найден — это `root_path`; иначе сам канонический `cwd`.
2. **Фильтрация верхнего уровня:** Прочитать `fs::read_dir(root_path)`. Исключить стандартный набор тяжёлых/служебных имён (плюс пользовательские из `config.json`):
   `.git`, `.parry.noindex`, `node_modules`, `.venv`, `venv`, `target`, `build`, `dist`, `.next`, `.nuxt`, `.turbo`, `DerivedData`, `Pods`, `.gradle`, `__pycache__`, `.pytest_cache`, `.mypy_cache`.
   **Важно:** Скрытые файлы конфигурации и секретов (`.env`, `.env.local`, `.dev.vars`, `.gitignore` и т.д.) **обязательно включаются**.
3. **Специальные файлы ОС:** Сокеты (`S_IFSOCK`), именованные каналы (`S_IFIFO`) и блочные/символьные устройства не копируются, а записываются в массив `skipped` в `meta.json` (чтобы живой `.sock` файл БД или сервера никогда не ронял снимок). Символические ссылки копируются как симлинки без разыменования (`CLONE_NOFOLLOW` / `symlink_metadata`).
4. **Клонирование через `Backend`:**
   - `ApfsClone` (macOS по умолчанию): для каждого неотфильтрованного элемента верхнего уровня вызывается `clonefile(src_cstr, dst_cstr, CLONE_NOFOLLOW)`. Каталоги клонируются ядром APFS рекурсивно за один системный вызов. При `EXDEV` автоматически переключает целевую папку `tree` на тот же том; при `ENOTSUP` (например, том exFAT или сетевой диск) прозрачно передаёт работу `ReflinkBackend`.
   - `ReflinkBackend` (Linux/Windows и не-APFS тома): обходит дерево элемента через `walkdir` (`follow_links(false)`), пропускает сокеты/FIFO, воссоздаёт каталоги/симлинки и копирует файлы через `reflink_copy::reflink_or_copy`.
5. **Фиксация:** Записать `meta.json` (через временный файл + `rename` для атомарности), затем дописать строку в `journal.jsonl`.

## 6. Просмотр различий (`diff`) и восстановление (`restore`)

### `parry diff <snapshot_id>`
Рекурсивно сравнивает дерево снимка (`tree/`) с текущим состоянием `root_path` (игнорируя список исключений из п. 5.2):
- `Deleted` — файл/симлинк был в снимке, но сейчас отсутствует на диске.
- `Added` — файл появился в рабочей папке после снимка (отсутствует в `tree/`).
- `Modified` — файл есть и там, и там, но отличается тип, размер или содержимое (если размер одинаковый и `mtime` совпадает — считаем неизменённым; если `mtime` отличается при равном размере — сравниваем SHA-256 побайтно, чтобы не шуметь ложными срабатываниями).

### `parry restore <snapshot_id> [paths...]`
1. Взять эксклюзивную блокировку `projects/<project_id>/.lock`.
2. **Сделать страховочный снимок текущего состояния** (`action: "pre-restore"`, `command: "parry restore <snapshot_id>"`). Если он вернул ошибку — отменить операцию.
3. Безопасное удаление старой версии файла/папки перед заменой (`safe_remove`):
   - Попытаться переместить в системную корзину (`trash::delete`).
   - Если `trash::delete` недоступен (headless SSH, CI, песочница терминала) — записать предупреждение в stderr/лог и удалить через `fs::remove_file` / `fs::remove_dir_all` (данные всё равно уже сохранены в страховочном снимке на шаге 2!).
4. **Два режима восстановления:**
   - **Полный откат (`paths` не переданы):**
     - Любые неисключённые элементы верхнего уровня в `root_path`, которых **не было** в `meta.entries` (мусорные файлы и папки, созданные агентом после снимка), удаляются через `safe_remove`.
     - Все элементы из `meta.entries` в `root_path` заменяются копиями из `tree/` через текущий `Backend`. Итог: рабочая папка (кроме `.git` и исключений) побайтно совпадает со снимком.
   - **Точечный откат (переданы относительные пути, например `parry restore <id> .env src/main.rs`):**
     - Проверить каждый путь: запретить выход за пределы проекта (`..`, абсолютные пути вне `root_path`) и запретить путь `.git` / исключённые корни.
     - Если целевой путь есть в снимке — заменить его на диске версией из `tree/` (создав родительские папки при необходимости). Если его не было в снимке, но он есть на диске — удалить через `safe_remove`.

## 7. Адаптер Claude Code (сверено с docs 08.12.2026)
Формат записи в `~/.claude/settings.json`:
```json
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": "Bash",
        "hooks": [
          {
            "type": "command",
            "command": "/полный/путь/к/parry hook --agent claude-code"
          }
        ]
      }
    ]
  }
}
```
- `parry install claude-code [--settings PATH] [--bin PATH]`:
  - Определяет путь к бинарнику через `--bin` или `std::env::current_exe()?` (никакого хардкода `/opt/homebrew/bin/parry`).
  - Если `settings.json` уже существует — создаёт резервную копию `settings.json.parry.bak`, парсит JSON как `serde_json::Value`, аккуратно находит или создаёт `hooks.PreToolUse` с `"matcher": "Bash"`, не трогая никакие чужие ключи и чужие хуки.
  - Идемпотентность: если команда с `parry hook --agent claude-code` уже прописана, дубль не добавляется (при смене пути бинарника — обновляется на месте).
- `parry uninstall claude-code [--settings PATH]`:
  - Удаляет только наш хук `parry hook --agent claude-code`, сохраняя все остальные хуки и настройки пользователя.
- Обработка `stdin` в `parry hook --agent claude-code`:
  - Ожидает JSON с полями `cwd` (обязательно для снимка), опционально `session_id`, `tool_name`, `tool_input.command`. Если JSON битый или пустой — пишет строку в `logs/parry.log` и возвращает `exit 0`.

## 8. Команды CLI v0.1
- `parry hook --agent claude-code` — вызывается агентом (читает JSON из `stdin`, тихий `stdout`, всегда `exit 0`).
- `parry list [--project <PATH>] [--limit <N>]` — таблица последних снимков проекта (ID, время, агент, команда, длительность).
- `parry diff <SNAPSHOT_ID> [--project <PATH>]` — список `Added` / `Modified` / `Deleted` файлов относительно текущего состояния диска.
- `parry restore <SNAPSHOT_ID> [PATHS...] [--project <PATH>]` — полный или выборочный откат со страховочным снимком.
- `parry snapshot [-m <MESSAGE>] [--project <PATH>]` — ручной снимок из терминала (полезно перед запуском Aider/скриптов и для тестов).
- `parry install claude-code [--settings <PATH>] [--bin <PATH>]` — установка хука.
- `parry uninstall claude-code [--settings <PATH>]` — удаление хука.
- `parry gc [--keep <N>] [--max-age <HOURS>] [--project <PATH>]` — очистка старых снимков.
- `parry doctor [--project <PATH>]` — диагностика: путь `<store>`, права на запись, тип ФС проекта, выбранный бэкенд (`apfs_clone` / `reflink`), статус установки хука в Claude Code.

## 9. Хранение, блокировки и очистка (`gc`)
- По умолчанию храним последние **200 снимков** на проект и удаляем снимки старше **24 часов** (при этом минимум последние **5 снимков** проекта сохраняются всегда, даже если они старше 24 ч, чтобы вчерашнюю сессию всегда можно было откатить!).
- `gc` берёт неблокирующую эксклюзивную блокировку `LOCK_EX | LOCK_NB` на `projects/<project_id>/.lock`. Если файл занят (идёт `restore` или другой `gc`) — тихо выходит.
- Удаляются папки `snapshots.noindex/<id>/` (и `external_tree_dir`, если он был на внешнем томе). `journal.jsonl` остаётся append-only; `parry list` проверяет наличие `meta.json` и помечает или скрывает очищенные снимки.
- После каждого 20-го снимка `parry hook` запускает отвязанный фоновый процесс `parry gc` (`Command::new(current_exe).arg("gc").stdin(null).stdout(null).stderr(null).spawn()`), не дожидаясь его завершения.

## 10. Известные границы v0.1 (честно в README)
1. Монорепозитории с вложенными `packages/*/node_modules`: в v0.1 исключения фильтруются на верхнем уровне (на APFS вложенный `node_modules` склонируется мгновенно без копирования блоков, на `Reflink` может замедлить обход — спуск на 1 уровень запланирован на v0.2).
2. Не перехватывает изменения за пределами корня проекта (`rm -rf ~/Desktop`) и сетевые побочные эффекты (`DROP TABLE` в облачной БД, `git push --force`).

## 11. Дорожная карта
- **v0.1 (неделя 1–2):** ядро на Rust (`parry`), `ApfsClone` + `Reflink`, адаптер Claude Code, CLI, автотесты, замер скорости. Ежедневное использование на себе.
- **v0.2 (неделя 3):** `README.md` с 20-секундной GIF-демонстрацией, GitHub Releases, собственный Homebrew Formula/Tap (`brew install .../tap/parry` без блокировки Gatekeeper), `cargo install`, публикации на `r/ClaudeCode`, `r/ClaudeAI`, `Show HN`.
- **v0.3:** адаптеры для Gemini/Antigravity CLI (`BeforeTool`), Grok Build/Cursor, Codex и универсальная обёртка `parry wrap -- <команда>`.
- **v0.4 (монетизация Pro $14.99 разово):** нативное macOS Menu Bar приложение на SwiftUI (< 10 МБ) поверх `parry` с визуальным построчным diff, уведомлениями и автообновлениями Sparkle 2 (подпись Developer ID + Polar.sh через родителя при достижении 100+ звёзд / 200+ установок).

## 12. Решения, принятые при реализации v0.1 (подтверждены 09.12.2026)
- **Защита корня:** хук не делает снимок, если корень проекта — `$HOME`, `/`, `/tmp`, `/var`, `/Users`, `/Volumes` или голый том `/Volumes/<диск>` (и их `/private/...`-формы); подпапки разрешены. Отказ пишется в `parry.log`, хук возвращает 0.
- **Лимиты Reflink-бэкенда:** 20 000 файлов / 500 МБ / 2 с на снимок; при превышении частичный снимок удаляется, `meta.json` и журнал не пишутся. APFS `clonefile` лимитов не имеет.
- **`PARRY_NO_TRASH=1`** отключает системную корзину в `restore` (тесты, headless).
- **Сокеты внутри каталога** на APFS клонируются как инертные узлы; `skipped` — только верхний уровень и Reflink; `diff` спецфайлы игнорирует.
- **MSRV:** `rust-version = "1.86"` (v0.4: поднят до **1.88** — ratatui 0.30.1+ требует 1.88), зависимости зафиксированы `Cargo.lock` (trash 5.2.9, sha2 0.11.0).


## 13. Parry v0.2 (переименование и удобство)
- Продукт переименован в **Parry**: пакет `parry-cli`, бинарник `parry`, store `Parry`, `PARRY_STORE`/`PARRY_NO_TRASH` (старые `AGENT_UNDO_STORE`/`AU_NO_TRASH` принимаются), папка на томе `.parry.noindex` (старое `.agent-undo.noindex` тоже в исключениях). Формат хранилища остаётся версии `1`. `parry install` заменяет старую запись `au hook …` на `parry hook …`.
- **`parry undo [~N | пути…]`:** полный откат к N-му снимку назад (по умолчанию `~1`; снимки `pre-restore` не считаются), либо точечный откат путей из последнего снимка. Везде, где принимается ID, допустим уникальный префикс (≥ 4 символов), `latest` или `~N`.
- **Единственное исключение из инварианта 3.1.5:** хук не делает снимок, если ПЕРВАЯ программа команды — бинарник parry (имя файла `parry`, путь на `/parry` или `current_exe`). v0.5: перед ней пропускаются присваивания `NAME=value` (в т.ч. `$(…)`), `env [-i|-u NAME|--] …`; `sh|bash|zsh -c '<cmd>'` проверяется рекурсивно (глубина ≤ 3); `cargo [+tc] run|r` — свой при `--bin parry`/`-p parry-cli`, без них — только если `Cargo.toml` в cwd имеет `name = "parry-cli"`. Цепочки (`ls && parry undo`, `cargo build && ./target/release/parry`) под исключение не попадают — снимок делается. Причина: `parry undo`, запущенный агентом через Bash, иначе снял бы снимок уже сломанного состояния.
- **Post-хук (`parry hook --agent claude-code --event post`):** Pre-хук после снимка пишет `<project>/pending/<tool_use_id>` = `snapshot_id` (id допускает только `[A-Za-z0-9_-]`, ≤128; gc удаляет старые). Post читает `tool_use_id` из stdin, находит снимок, за ≤300 мс (`PARRY_ALERT_BUDGET_MS` — только для тестов) сравнивает его с диском по существованию, размеру и mtime (v0.2.1; Reflink-бэкенд явно копирует mtime, `clonefile` сохраняет сам) и при тревоге печатает `{"systemMessage":"⚠️ Parry: …"}`. Тревога: удалён, обнулён или перезаписан `.env*`/`*.db`/`*.sqlite*`/`*.pem`/`*.key`, либо удалено+изменено ≥ `alert_threshold` (10) файлов. Нет связи, превышен лимит, ошибка — пустой stdout; всегда exit 0. Источники формата — `docs/research.md`.
- `parry install claude-code` ставит три хука (matcher `Bash`: PreToolUse, PostToolUse и PostToolUseFailure; два последних вызывают `--event post`) идемпотентно; `uninstall` убирает все (и старые формы `au hook …`).
- **`/parry`:** `parry install` пишет `<каталог settings.json>/commands/parry.md` (по умолчанию `~/.claude/commands/parry.md`) с маркером `parry-managed`; чужой файл бэкапится в `parry.md.parry.bak`, `uninstall` удаляет только свой. Команда выводит `parry list --limit 5` и требует подтверждения пользователя перед `parry undo`.

## 14. Parry v0.3
### 14.1. Чекпоинты (`checkpoint` / `switch`)
- `parry checkpoint <имя> [-m заметка] [--force]` — снимок `agent: "manual"`, `action: "checkpoint"`, необязательное поле `name` в `meta.json` и строке журнала (формат остаётся `1`), заметка — в `command`. Имя `[a-z0-9._-]{1,40}`, кроме `list`/`rm`/`help`; уникально в проекте (авторитетно — `meta.json`). `--force`: сначала создаётся новый снимок, потом удаляется старый с тем же именем.
- `parry checkpoint list`, `parry checkpoint rm <имя>` (удаляет снимок под lock).
- `parry switch <имя>`: если диск не совпадает (пустой `diff`) ни с одним чекпоинтом — сначала чекпоинт `auto-YYYYMMDD-HHMMSS` (локальное время, при коллизии `-2`…), затем обычный полный `restore` (pre-restore, lock, `.git` и исключения не трогаются). Lock не держится между этими шагами (flock в одном процессе дал бы deadlock).
- `gc` никогда не удаляет снимки с `name` и не считает их в `keep`/минимум 5.
- **Решение:** `parry undo` и `~N` чекпоинты **не** пропускают — это обычная точка истории; пропускаются только `pre-restore`.
- Имя чекпоинта принимается везде, где принимается ID (порядок: `latest`, `~N`, точный ID, имя чекпоинта, префикс ID).

### 14.2. Негативная память (tombstones)
- После каждого успешного `undo`/`restore`/`switch` в `<store>/projects/<id>/tombstones.jsonl` дописывается `{v, ts, undone_to, commands, reason?, changed{deleted,modified,added}}` (формат — FORMAT.md §11). `commands` и `changed` вычисляются **до** отката; ошибка записи не ломает откат (предупреждение в stderr). Пустой откат (нет команд и изменений) не пишется.
- Маскировка (`core/redact.rs`): `\n`/`\r`/`\t` → пробел; значение после `=` у имени `[A-Za-z0-9_-]+`, содержащего KEY/TOKEN/SECRET/PASSWORD (без учёта регистра), → `***` (значение: до парной кавычки или до пробела/`;&|)`); затем обрезка до 200 символов.
- Хук Claude Code `UserPromptSubmit` (без matcher; сверено с docs 09.12.2026, docs/research.md): `parry hook --agent claude-code --event prompt`. Если `tombstones.jsonl` нет — пустой stdout и проект не создаётся. Иначе записи после курсора `tombstones.cursor`, не старше 2 ч, максимум 3 последних, каждая один раз; вывод `{"hookSpecificOutput":{"hookEventName":"UserPromptSubmit","additionalContext":"…"}}`, по-английски, ≤ 600 символов (каждой строке — равная доля, инструкция «Do not repeat…» в конце строки сохраняется всегда). Всегда exit 0 (exit 2 заблокировал бы промпт).
- `parry install claude-code` ставит 4 хука (Pre/Post/PostFailure с matcher `Bash` + UserPromptSubmit без matcher), идемпотентно; `uninstall` убирает все, чужие хуки в тех же группах не трогает.
- `parry tombstones`, `parry tombstones clear`; `-r/--reason` у `undo`, `restore`, `switch`.

### 14.3. `parry brief`
- `parry brief [--since ~N | --minutes M] [--json]`, по умолчанию 30 минут. Начало периода: время N-го снимка назад (он же база для diff) или «сейчас − M минут» (база — самый ранний снимок периода; нет снимков — файлы не сравниваются).
- Содержимое: проект (только имя папки), команды агента периода (без pre-restore/checkpoint/manual; последние 10, каждая ≤ 120 символов, маскировка как в 14.2), откаты из tombstones периода (последние 5) **перед** списком файлов (чтобы не потеряться при обрезке), затем `diff` базы с диском: D/M/A до 20 путей каждого вида + «… and N more». Текст ≤ 1 500 символов (обрезка с `…(truncated)`), детерминированно, без LLM. `--json` — те же данные структурой `Brief`.

## 15. Parry v0.4
### 15.1. Адаптеры других агентов (сверено с docs 09.12.2026, источники в docs/research.md)
- Трейт `Adapter { name, parse_event, pre_hook_stdout }`: `pre_hook_stdout` — что pre-хук печатает **всегда** (и при ошибке), для агентов, требующих JSON-ответ.
- **Cursor** (`src/adapter/cursor.rs`): `~/.cursor/hooks.json` `{"version":1,"hooks":{"beforeShellExecution":[{"command":"<bin> hook --agent cursor"}]}}`. Вход: `command`, `cwd` (иначе первый `workspace_roots`), `conversation_id` → session_id. Невалидный JSON у Cursor блокирует команду → печатаем `{"permission":"allow"}` всегда.
- **Gemini CLI** (`gemini.rs`): `~/.gemini/settings.json`, `hooks.BeforeTool` группа `matcher: "run_shell_command"`, запись `{"name":"parry","type":"command","command":…,"timeout":10000}`. Вход: `cwd`, `session_id`, `tool_input.command`. Печатаем `{}` всегда (stdout парсится как JSON; пустой не описан).
- **Codex CLI** (`codex.rs`): `$CODEX_HOME/hooks.json` (по умолчанию `~/.codex/hooks.json`), `hooks.PreToolUse` группа `matcher: "Bash"`. Вход как у Claude (`tool_input.command`). Пустой stdout. Пользовательские хуки Codex требуют доверия через `/hooks`.
- install/uninstall для всех: идемпотентно, бэкап `*.parry.bak`, чужие ключи и хуки не трогаются; маркер `hook --agent <имя>`.
- Пост-тревога и негативная память — пока только Claude Code.
### 15.2. `parry wrap -- <команда…>`
- Снимок (`agent: "wrap:<basename программы>"`, `action: "bash"`, `command`: аргументы через пробел) → запуск с унаследованными stdin/stdout/stderr в текущем каталоге → `alert::quick_check` + `warning` в stderr. Ошибка снимка не мешает запуску (сообщение в stderr). Код выхода — код команды (128+сигнал).

### 15.3. `parry ui`
- ratatui 0.30 (crossterm 0.29 через реэкспорт `ratatui::crossterm`, отдельной зависимости нет), `similar` 3 для построчного diff. MSRV 1.88.
- `src/tui/app.rs` — чистая логика (состояние, клавиши → `Effect`, строки, `line_diff`), покрыта тестами без терминала; `src/tui/view.rs` — отрисовка и цикл событий; эффекты выполняются через core (`restore_and_remember` с записью tombstone, `checkpoint::create`).
- Без интерактивного терминала `parry ui` завершается с ошибкой (CI не затронут).
- Построчный diff только для текстовых UTF-8 файлов ≤ 1 МБ без NUL, до 2 000 строк.

## 16. Parry v0.5
### 16.1. `parry doctor` (A1)
- Без сети и без побочных эффектов в проекте/store (проект в store не создаётся). Строки: версия; store и его права (ожидаем `0700`, иначе WARNING + `chmod 700`); store writable; корень проекта; ФС; **метод снимка по реальной пробе** (`backend::probe_clone`: временный файл в корне проекта клонируется в store через `clonefile`/`reflink`, при `EXDEV` — на том же томе; оба файла удаляются) → `clonefile`/`reflink` или `COPY — … slower …`; для 4 агентов — установлен ли хук и на какой бинарник он указывает (тот же / другой / не найден); первый `parry` на PATH; есть ли `~/.cargo/bin` на PATH; число снимков; `/parry`.
- `store::make_private`: store создаётся/приводится к `0700` (в снимках `.env`) при каждом `Project::open_in` и в doctor.
### 16.2. Слишком большой проект для copy (A2)
- Если снимок прерван лимитом Reflink/copy (20 000 файлов / 500 МБ / 2 с; `skip::is_too_large`), хук: дописывает в журнал строку с `"snapshot_id": ""` и новым необязательным полем `"skipped": "too large: <деталь>"` (формат 1; это не снимок, инвариант 3.1.3 не затронут), печатает одно предупреждение на сессию (маркер `<project>/skip.warned` = session_id; без session — раз в час): Claude Code — `{"systemMessage":"⚠️ Parry: … NOT protected …"}`, другие агенты — stderr. Exit 0.
- `parry list` показывает такие строки как `NO SNAPSHOT`. `parry undo` без `~N`, если после последнего настоящего снимка есть пропуски, отказывается (код 1) и говорит, что снимка нет, какой снимок новейший и как откатиться к нему (`parry undo ~1`); явный `~N` выполняется с предупреждением.
- Переопределения для тестов/отладки в хуке: `PARRY_BACKEND=copy`, `PARRY_MAX_FILES=N`.
### 16.3. Журнал не растёт без предела (A3)
- Каждый `gc` (в т.ч. фоновый) сжимает `journal.jsonl`: удаляет строки старше 30 дней (`JOURNAL_DAYS_DEFAULT`), **у которых снимка уже нет** (пустой `snapshot_id` или нет `meta.json`). Строки существующих снимков (и чекпоинтов) и нераспознанные строки остаются. Перезапись атомарная (`write_atomic`); строки, дописанные хуком во время сжатия, переносятся (повторное чтение хвоста перед rename; окно гонки — микросекунды, хук пишет без lock).
- `parry gc --older-than <N>d|h|m`: этот возраст применяется и к снимкам (вместо `--max-age`; чекпоинты и минимум 5 последних не удаляются), и к строкам журнала. Неверный формат — ошибка.
### 16.4. `parry try` (B1, только macOS APFS)
- `parry try [--project P] -- <cmd…>`: `<store>/tries/<id>/` (`id` как у снимка; допустимы только `[0-9a-f-]`): `base/` и `tree/` — два `clonefile(2)` всего корня проекта (с `.git`, `target`, `node_modules`), `try.json` {id, project_root, created_at, command, cwd_rel, clone_ms, exit_code}. Команда запускается в `tree/<cwd_rel>` с унаследованным stdio; отчёт parry — в stderr (A/M/D до 50 путей); код выхода — код команды (128+сигнал, 127 если не запустилась). Отказ: опасный корень (`unsafe_root_reason`), `EXDEV`, `ENOTSUP`, не macOS.
- `parry try apply <id> [--force]`: изменения = `diff_dirs(base, tree)` (исключённые корни и `.git` не рассматриваются). Конфликт — путь в проекте отличается от `base` → отказ без `--force`. Пути только из `Normal`-компонентов, родитель-симлинк в проекте → отказ. Под lock: снимок `action: "pre-apply"` (обязан пройти), затем копирование только изменённых узлов / удаление удалённых. `parry undo` откатывает apply (pre-apply — обычный снимок для `~N`).
- `parry try discard <id>`, `parry try list`. Песочницы не удаляются автоматически (gc их не трогает).
### 16.5. Меню-бар ParryBar (C1, каркас)
- `macos/ParryBar/` — Swift Package (AppKit, `swift build`), без подписи. Пишет/читает store только через CLI: `parry list --json --limit 5 --project P`, `parry undo --project P -r "menu bar"`, `parry ui` в Terminal через `osascript`.
- `parry list --json`: `{"project": "...", "snapshots": [{id|null, ts, agent, action, command|null, name|null, entries, duration_ms|null, skipped|null}]}`, новые первыми, как таблица (существующие снимки + строки NO SNAPSHOT).
