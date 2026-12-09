# Parry

Parry takes an instant snapshot of your project before every shell command an AI agent runs, and rolls back in one command.

Status: **v0.5.0**, macOS (APFS) and Linux; Claude Code, plus Cursor, Gemini CLI and Codex (untested in the real tools). Early software; see [Limits](#limits-read-this-first).

## Quick start

```sh
cargo install parry-cli --locked        # once published to crates.io; until then build from source, see Install
brew install petrov-yehor/tap/parry     # after the Homebrew tap is created (not yet)

parry install claude-code               # one command: hooks + /parry
parry doctor                            # check: snapshot method, hooks, store permissions
```

The agent deleted your `.env` (a real session, output shortened):

```console
$ parry undo
Undoing to snapshot 1796817152160-75268e
Pre-restore snapshot: 1796817152195-3ea785
  restored .env
  restored src
```

`parry undo` itself took a snapshot first, so the undo can be undone too.

## The problem

- Claude Code's `/rewind` only tracks edits made through its own `Edit`/`Write` tools. Per the [checkpointing docs](https://code.claude.com/docs/en/checkpointing), files changed or deleted through **Bash** (`rm -rf`, `sed -i`, scripts) are not tracked.
- `git` does not hold your `.env*` files, anything in `.gitignore`, local SQLite databases, or work you have not committed yet.

Parry covers that gap: a snapshot is taken *before* each Bash command, so whatever the command does to the project folder can be undone.

## What it looks like

<!-- TODO: record docs/demo.gif (20 s: agent runs `rm -rf src .env`, warning appears, `/parry` or `parry undo`) and embed it here -->
![demo](docs/demo.gif)

*Simulated agent command (`bench/agent-sim.sh` feeds the hook the same JSON Claude Code does); real Claude Code session in the video below.*

A real session (an agent ran `rm -rf src .env`; outputs shortened to what Parry printed):

```console
$ parry list
ID                    TIME                      AGENT        ACTION  MS  ENTRIES  COMMAND
1796817152160-75268e  2026-12-09T11:52:32.161Z  claude-code  bash    <1        3  rm -rf src .env

$ parry diff latest
D .env
D src/app.js
0 added, 0 modified, 2 deleted

$ parry undo
Undoing to snapshot 1796817152160-75268e
Pre-restore snapshot: 1796817152195-3ea785
Restored: 3 entries
  restored .env
  restored README.md
  restored src
```

When a command deletes, empties or overwrites `.env*`, `*.db`, `*.sqlite*`, `*.pem`, `*.key`, or deletes/changes 10 or more files, Claude Code shows a warning right after it:
`⚠️ Parry: … Undo: parry undo`.

After an undo, the agent is told once, in its next turn, what was rolled back, so it does not simply run the same command again (a `UserPromptSubmit` hook):
`Parry: the user rolled back your earlier command(s) "rm -rf src .env" (deleted 2, modified 0). Reason: "wrong dir". Do not repeat them without asking.`
The reason is optional: `parry undo -r "wrong dir"`.

## Install

From source (needs Rust 1.88+):

```sh
git clone https://github.com/Petrov-Yehor/parry
cd parry
cargo install --path . --locked
```

Once published to crates.io: `cargo install parry-cli --locked`.

Then connect it to Claude Code and check:

```sh
parry install claude-code    # hooks (PreToolUse, PostToolUse, PostToolUseFailure, UserPromptSubmit) + /parry command
parry doctor                 # version, backend, hook status
```

Other agents (pre-command snapshot only; no warning, no negative memory yet):

```sh
parry install cursor    # ~/.cursor/hooks.json, beforeShellExecution (always answers {"permission":"allow"})
parry install gemini    # ~/.gemini/settings.json, BeforeTool on run_shell_command
parry install codex     # ~/.codex/hooks.json, PreToolUse on Bash; then trust it with /hooks in Codex
parry wrap -- aider     # anything else: snapshot, run the command, warn on stderr afterwards
```

`install` edits `~/.claude/settings.json` (a backup is saved as `settings.json.parry.bak`, other settings and hooks are left alone; running it twice does not duplicate anything). After upgrading Parry, run it again to add new hooks.

## Commands

| Command | What it does |
|---|---|
| `parry list [--limit N]` | recent snapshots of the current project, newest first |
| `parry undo` | restore the state from before the last agent command |
| `parry undo ~N` | go N snapshots back (`pre-restore` snapshots are not counted) |
| `parry undo -r "reason"` | same, and tell the agent why (works for `restore` and `switch` too) |
| `parry undo <path>…` | restore only these paths from the last snapshot |
| `parry diff <id>` | added / modified / deleted files compared to a snapshot |
| `parry restore <id> [paths…]` | same as undo, for a specific snapshot |
| `parry snapshot -m "note"` | manual snapshot (before running a script, aider, …) |
| `parry checkpoint <name> [-m "note"] [--force]` | named snapshot that `gc` never deletes; names use `a-z 0-9 . _ -`, up to 40 characters |
| `parry checkpoint list` / `parry checkpoint rm <name>` | list / delete checkpoints |
| `parry switch <name>` | restore the whole project to a checkpoint; if the current state is not in any checkpoint, it is first saved as `auto-<time>` |
| `parry brief [--minutes M \| --since ~N] [--json]` | short hand-over text for another model (default: last 30 minutes): agent commands, changed files, rollbacks; at most 1,500 characters, secrets masked as above, no LLM involved |
| `parry tombstones` / `parry tombstones clear` | rollbacks remembered for the agent / forget them |
| `parry ui` | terminal UI: snapshots on the left (checkpoint / pre-restore marked), changed files and a line diff on the right; `↑/↓`, `Enter` files, `u` undo to the selected snapshot, `r` restore the selected file (both ask y/n), `c` new checkpoint, `q` quit |
| `parry wrap -- <command…>` | snapshot, run the command with the same stdin/stdout and exit code, then print the warning to stderr if it did damage |
| `parry install cursor\|gemini\|codex` / `uninstall …` | hooks for other agents (see Install) |
| `parry gc` | remove old snapshots (keeps the 200 newest per project; deletes those older than 24 h, but always keeps the last 5); journal lines of deleted snapshots older than 30 days are dropped |
| `parry gc --older-than 30d` | remove snapshots and journal lines older than the given age (`d`, `h`, `m`); checkpoints and the last 5 snapshots are kept |
| `parry try -- <command…>` | macOS APFS only: run the command in a copy-on-write clone of the whole project (including `target/`, `node_modules/`); prints what changed and returns the command's exit code |
| `parry try apply <id> [--force]` / `try discard <id>` / `try list` | copy only the changed files into the project (a `pre-apply` snapshot first, so `parry undo` reverts it; refuses if you changed the same files meanwhile, unless `--force`) / delete the sandbox / list sandboxes |
| `parry list --json` | the same list for scripts and the menu-bar app |
| `parry doctor` | version, store path and permissions (expects `0700`), snapshot method found by a real trial clone (`clonefile` / `reflink` / copy), which binary each agent's hook calls, `parry` on `PATH`; no network |
| `parry uninstall claude-code` | remove only Parry's hooks and `/parry` command |

An `<id>` can be a unique prefix (4+ characters), `latest`, `~N`, or a checkpoint name. Checkpoints count as ordinary history for `undo` / `~N`. Every restore first takes a `pre-restore` snapshot of the current state, so an undo can itself be undone; if that snapshot fails, nothing is changed.

## How it works

- A Claude Code `PreToolUse` hook runs `parry hook` before each Bash call. It snapshots the top-level entries of the project (root = nearest directory with `.git`, else the working directory).
- On macOS/APFS the snapshot uses `clonefile(2)`: copy-on-write, so it costs almost no time or disk. On other filesystems it falls back to reflink or a plain copy, limited to 20,000 files / 500 MB / 2 s per snapshot. Over the limit no snapshot is taken, but not silently: the agent session gets one warning, `parry list` shows `NO SNAPSHOT` lines, and `parry undo` says there is no snapshot instead of rolling back further than you expect.
- Excluded from snapshots (top level only): `.git`, `node_modules`, `target`, `build`, `dist`, `.venv` and similar. `.env*` files **are** included. `.git` is never touched by a restore.
- The hook always exits 0 and never blocks or inspects the command; errors go to `<store>/logs/parry.log`. The only exception: it skips commands whose first program is `parry` itself (also after `VAR=…` / `env …` prefixes, inside `sh -c '…'`, and `cargo run --bin parry`). Chains such as `cargo build && parry list` are still snapshotted.
- Storage: `~/Library/Application Support/Parry` on macOS, `~/.local/share/parry` on Linux (override with `PARRY_STORE`). Format: [FORMAT.md](FORMAT.md). Architecture and invariants: [SPEC.md](SPEC.md).

### Measured speed

Apple M4, macOS 27.0.1 (APFS), release build, 2026-12-09. Test project: 2,001 files in 8 top-level folders + `.env` + an excluded `node_modules` with 3,000 files.

| Measurement | Result |
|---|---|
| Snapshot time (`duration_ms` in `meta.json`, 7 runs) | 9–11 ms |
| Whole `parry hook` process, wall clock including process start, measured from a shell/Python script (7 runs) | 47–62 ms |

One machine, one project shape, not a benchmark. Results on other filesystems and larger projects will differ.

## Limits (read this first)

- Only the **project folder** is covered. `rm -rf ~/Desktop`, changes outside the project root, and anything in a parent directory are not protected.
- Side effects outside the disk are not undone: `git push --force`, `DROP TABLE` on a remote database, API calls.
- Exclusions apply at the top level only, so nested `packages/*/node_modules` in a monorepo are snapshotted (fast on APFS, may be slow or hit the limits on other filesystems).
- Cursor, Gemini CLI and Codex hooks follow their official docs (checked 2026-12-09) but have **not been tested in the real tools** yet; please report problems. Codex runs a new user hook only after you trust it with `/hooks`. Gemini CLI was replaced by Antigravity CLI for unpaid users in June 2026. For these agents Parry takes snapshots but does not show the post-command warning or tell the agent about rollbacks. `parry wrap` does not change directory: run it from the project.
- The `/parry` slash command is for Claude Code only. The slash command `/parry` was written from the docs and has not been confirmed in every Claude Code version; if it does not appear, the CLI works the same.
- SQLite: on macOS/APFS, a snapshot taken while a single process was writing to a WAL-mode database (`dev.sqlite` + `-wal` + `-shm`) restored to a database that passed `PRAGMA integrity_check` in 50 of 50 runs (`tests/sqlite_wal.rs`). Not tested: Linux/reflink copies, multiple writers. Stop the app that holds the database before restoring it.
- Snapshots are stored **locally and include your `.env` files**. Do not sync or back up the store folder to the cloud, and do not share it.
- The post-command warning compares existence, size and mtime only (no hashing, to stay under 300 ms). A file rewritten with identical bytes still counts as changed; a change that restores the old mtime is not seen. The snapshot itself is still there.
- Checkpoints are not git branches: `.git` and excluded folders (`node_modules`, `target`, `.venv`, …) are **not** switched by `parry switch`. After switching you may need to reinstall dependencies or rebuild.
- `parry try` works only on macOS APFS and only when the project is on the same volume as the store. Sandboxes stay until `parry try discard`. Clone time grows with the number of files: measured 0.7–0.85 s for a 42,000-file repo with its `target/`, 4–5 ms for a 319-file project ([docs/CLONE.md](docs/CLONE.md)).
- The rollback note for the agent (`UserPromptSubmit` hook) is checked by tests and by running the hook by hand; it has **not yet been confirmed in a live Claude Code session**.
- Rollback notes for the agent are delivered once, only within 2 hours, at most 3 at a time, and only to Claude Code. Recorded commands are cut to 200 characters and values of variables named `*KEY*`, `*TOKEN*`, `*SECRET*`, `*PASSWORD*` are masked; other secrets in a command (for example a bearer token in a header) are not recognised.
- A project root of `$HOME`, `/`, `/tmp`, `/var`, `/Users`, `/Volumes` or a bare volume is refused (no snapshot).

## Alternatives

Different tools solve overlapping problems; this is not a ranking.

- **Built into agents:** Claude Code `/rewind` (does not track Bash changes, see above); GitHub Copilot CLI has `/undo` (alias `/rewind`) with snapshots at the start of each prompt ([docs](https://docs.github.com/en/copilot/how-tos/copilot-cli/use-copilot-cli/roll-back-changes)). I did not test how it treats shell-command changes.
- **Sandboxes:** run the agent in a container or VM (for example Dagger Container Use, E2B, Docker). Stronger isolation; requires working inside that environment.
- **Other open-source utilities** for snapshots/undo around agents exist; if you know a good one, open an issue and it will be listed here.

## Roadmap (plans, not promises)

Warnings and rollback notes for Cursor/Gemini/Codex, an MCP server.

## Changelog

### 0.5.0
- `parry doctor`: real trial clone instead of guessing by filesystem name, store permissions, which binary each agent hook calls (catches a stale hook after an upgrade), `parry` on `PATH`.
- The store is now created with `0700` permissions (snapshots contain `.env` files); existing stores are fixed on the next run.
- Projects too large for a copy snapshot: one warning per session, `NO SNAPSHOT` lines in `parry list`, honest `parry undo` (journal lines get an optional `skipped` field; format is still version 1).
- `parry gc --older-than 30d`; every `gc` also drops journal lines of long-deleted snapshots, so the journal does not grow forever.
- `parry try -- <command>` / `try apply` / `try discard` / `try list`: copy-on-write sandbox (macOS APFS).
- `parry list --json`; `macos/ParryBar`: an experimental menu-bar skeleton (unsigned, build with `swift build`).
- Parry's own commands are no longer snapshotted when run as `VAR=… parry …`, `env … parry …`, `sh -c 'parry …'` or `cargo run --bin parry`.

### 0.4.0
- `parry install cursor | gemini | codex` (pre-command snapshots; formats from the official docs, not yet tested in the real tools).
- `parry wrap -- <command…>` for any other tool (aider, scripts).
- `parry ui`: terminal UI (ratatui). Minimum Rust version is now 1.88.

### 0.3.0
- `parry checkpoint <name>` / `checkpoint list` / `checkpoint rm` and `parry switch <name>`: named snapshots that `gc` never deletes.
- Negative memory: after `undo` / `restore` / `switch` the agent is told once, in its next turn, what was rolled back (`UserPromptSubmit` hook); `-r "reason"`; `parry tombstones`.
- `parry brief`: deterministic hand-over summary for another model.
- `parry install claude-code` now adds a fourth hook (`UserPromptSubmit`); run it again after upgrading.
- Storage format is still version 1; new fields and files are optional.

### 0.2.1
- The post-command warning compares size **and** mtime, so a same-size overwrite of `.env` is flagged; reflink/copy snapshots keep the original mtime.
- Homebrew formula uses the prebuilt release archives; the crate package no longer ships docs/bench files.

## Development

```sh
cargo test && cargo clippy --all-targets -- -D warnings && cargo fmt --check
```

Tests use a temporary store via `PARRY_STORE`; `PARRY_NO_TRASH=1` disables the system trash on restore (tests, headless environments).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
