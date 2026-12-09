# Parry disaster benchmark

- Date: 2026-12-09T13:42:30Z
- Platform: Darwin arm64
- OS: macOS 27.0.1
- Hardware: Mac16,1
- Filesystem: File System Personality:   APFS
- git: git version 2.48.1
- sqlite3: 3.54.0
- parry: parry 0.2.0
- N_FILES: 2000 (src files), 40 dirs

| # | disaster | git checkout -- . : identical / total (extra) | git checkout -- . && git clean -fd: identical / total (extra) | Parry undo: files identical / total (extra) | diff -r clean? | snapshot ms | restore ms | Claude Code /rewind |
|---|---|---|---|---|---|---|---|---|
| 1 | rm -rf src .env | 904 / 2005 (0) | 904 / 2005 (0) | 2005 / 2005 (0) | yes | 11 | 36 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |
| 2 | sed -i s/a/b/g on src | 905 / 2005 (0) | 905 / 2005 (0) | 2005 / 2005 (0) | yes | 11 | 126 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |
| 3 | git clean -fdx | 902 / 2005 (0) | 902 / 2005 (0) | 2005 / 2005 (0) | yes | 12 | 83 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |
| 4 | truncate .env.local | 1904 / 2005 (0) | 904 / 2005 (0) | 2005 / 2005 (0) | yes | 12 | 129 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |
| 5 | sqlite DELETE FROM users | 1904 / 2005 (0) | 904 / 2005 (0) | 2005 / 2005 (0) | yes | 11 | 121 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |
| 6 | git checkout -- . | 1905 / 2005 (0) | 905 / 2005 (0) | 2005 / 2005 (0) | yes | 12 | 127 | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |

## Commands used

Snapshot (same as Claude Code PreToolUse hook):

```sh
printf %s '{"cwd":"<project>","session_id":"bench","tool_name":"Bash","tool_input":{"command":"<disaster>"}}' | parry hook --agent claude-code
```

Git baseline (run inside the damaged copy):

```sh
git checkout -- .            # variant A
git checkout -- . && git clean -fd   # variant B (clean also deletes untracked files)
```

Parry restore (run inside the damaged project):

```sh
parry undo
```

Disasters:

```sh
# rm -rf src .env
rm -rf src .env
# sed -i s/a/b/g on src
find src -type f -exec sed -i '' 's/a/b/g' {} +
# git clean -fdx
git clean -fdx
# truncate .env.local
: > .env.local
# sqlite DELETE FROM users
sqlite3 dev.sqlite 'DELETE FROM users'
# git checkout -- .
git checkout -- .
```

## Test project

- Total files (excluding .git): 2005
- Committed (tracked by git): 1002 (of which 1000 in src/)
- Committed but with uncommitted edits: 100
- Untracked, not ignored (never committed): 1000 (all in src/)
- Ignored via .gitignore: 3 files; .gitignore contains: .env .env.local dev.sqlite 
- Git can only restore committed content; untracked, ignored and uncommitted-edit files are outside its reach, which is why the git columns are well below the total.

## Notes

- "identical" = byte-identical (cmp) to the project state right before the disaster.
- Each scenario runs once on a fresh project; millisecond values are single measurements and vary between runs. Restore time is wall clock of `parry undo` including process start.
- Re-run: `cargo build --release && bench/disasters.sh > bench/RESULTS.md`.
