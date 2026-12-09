# Известные некритичные баги и идеи

- APFS `clonefile` на каталоге со вложенным сокетом клонирует сам узел сокета (инертный файл типа socket), `skipped` остаётся пустым; в `skipped` попадают только сокеты/FIFO верхнего уровня и всё найденное ReflinkBackend. Следствие: `diff` (хеширование) и `restore` не должны открывать файлы как обычные — проверять тип через `symlink_metadata`, сокеты/FIFO не читать (иначе FIFO зависнет на open).
- Имена верхнего уровня не в UTF-8 пропускаются при снимке (не попадают в `entries`). ВАЖНО для `restore`/`diff`: такие элементы нельзя считать «мусором агента» и удалять — при полном откате пропускать любые имена, которые не удаётся привести к UTF-8.
- Быстрая проверка тревоги (Post) считает файл изменённым только по размеру; перезапись того же размера с другим содержимым не детектируется (хеши не считаем ради 300 мс).
- `/parry`: `~/.claude/commands/parry.md` дословно в документации не подтверждён (там project-level `.claude/commands/` и рекомендуемые skills `~/.claude/skills/<name>/SKILL.md`). Нужна ручная проверка в Claude Code; запасной вариант — ставить skill.

- **PostToolUse warning is in Russian** (`src/core/alert.rs:136`: "последняя команда … Откат: parry undo") while README/docs are English and say `⚠️ Parry: … Undo: parry undo`. Found while preparing the demo (2026-12-09). Not changed (out of scope of the launch-prep task); decide before publishing: switch to English (tests in `tests/e2e.rs` may match the text) or document.

- **Подстановка команд в своих командах** (v0.5): `X=$(rm -rf src) parry list` или `parry list $(rm -rf src)` — хук считает команду своей и снимок не делает, хотя `$(…)` выполнит rm. Так было и до v0.5 для `parry … $(…)`. Агенты так не пишут; при желании — не считать своими команды с `$(`/`` ` `` вне простых присваиваний.
