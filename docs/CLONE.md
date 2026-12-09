# `parry try`: clone time

`parry try` clones the **whole** project (including `.git`, `target/`, `node_modules/`) with one `clonefile(2)` call per copy. It makes two copies: `base` (the untouched starting point) and `tree` (where the command runs). The time below covers **both** copies (`clone_ms` in `try.json`).

Measured on 2026-12-09: Apple M4, macOS 27.0.1, APFS internal SSD, release build of commit after A3 (v0.5 development).

Command (run 5 times in the project root, then all sandboxes discarded):

```sh
PARRY_STORE=<scratch store> target/release/parry try -- true 2>&1 | grep -o "cloned in [0-9]* ms"
```

| Project | Files | Of them in `target/` | Size (`du -sh`) | 5 runs, ms |
|---|---|---|---|---|
| this repo (with its `target/`) | 42 302 | 41 834 | 3.1 GB | 853, 714, 703, 751, 699 |
| `cargo new` + `serde_json`, `clap` built (`target/` debug) | 319 | 310 | 74 MB | 5, 5, 4, 4, 4 |

Notes:
- Clone time grows with the **number of files**, not with their size: APFS clones metadata, data blocks are shared.
- Not measured: Linux / other filesystems (`parry try` is macOS APFS only in v0.5), projects on external volumes (`EXDEV`: refused with a message).
- `apply` copies only changed files outside `.git` and excluded top-level folders (`target`, `node_modules`, …); changes inside them stay in the sandbox.
