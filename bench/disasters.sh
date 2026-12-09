#!/usr/bin/env bash
# Reproducible benchmark of 6 agent disasters: git (checkout+clean) vs Parry undo.
# Progress goes to stderr; the final Markdown report goes to stdout.
# Usage: bench/disasters.sh > bench/RESULTS.md
set -uo pipefail

# --- config ---------------------------------------------------------------
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_DIR=$(cd "$SCRIPT_DIR/.." && pwd)
PARRY_BIN=${PARRY_BIN:-$REPO_DIR/target/release/parry}
N_FILES=${N_FILES:-2000}
N_DIRS=40

now_ms() { perl -MTime::HiRes=time -e 'printf "%d\n", time()*1000'; }

log() { printf '%s\n' "$*" >&2; }

if [ ! -x "$PARRY_BIN" ]; then
  log "error: parry binary not found or not executable: $PARRY_BIN"
  log "build it first: cargo build --release"
  exit 1
fi

T=$(mktemp -d)
cleanup() { rm -rf "$T"; }
trap cleanup EXIT

export PARRY_STORE=$T/store
export PARRY_NO_TRASH=1

# --- helpers --------------------------------------------------------------
# JSON-escape a string: backslash and double quote.
json_escape() {
  printf '%s' "$1" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

# make_project DIR: build a deterministic project with tracked, untracked,
# ignored, modified and sqlite state.
make_project() {
  local dir=$1
  mkdir -p "$dir"
  (
    cd "$dir" || exit 1
    git init -q
    git config user.email "bench@example.com"
    git config user.name "bench"

    printf '.env\n.env.local\ndev.sqlite\n' > .gitignore
    printf 'SECRET_KEY=fake-secret-123\n' > .env
    printf 'LOCAL_SECRET=fake-local-456\n' > .env.local
    printf '# bench project\n' > README.md

    # src/ with N_FILES files over N_DIRS subdirs.
    local i d f
    i=0
    while [ "$i" -lt "$N_FILES" ]; do
      d=$((i % N_DIRS))
      f=$(printf 'src/d%02d/f%04d.txt' "$d" "$i")
      mkdir -p "$(dirname "$f")"
      {
        printf 'file %04d\n' "$i"
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
      } > "$f"
      i=$((i + 1))
    done

    # sqlite db (default journal mode).
    sqlite3 dev.sqlite "CREATE TABLE users(id INTEGER PRIMARY KEY, name TEXT);"
    i=0
    while [ "$i" -lt 200 ]; do
      sqlite3 dev.sqlite "INSERT INTO users(name) VALUES('user$i');"
      i=$((i + 1))
    done

    # Commit only the first half of src files.
    local half=$((N_FILES / 2))
    i=0
    while [ "$i" -lt "$half" ]; do
      d=$((i % N_DIRS))
      f=$(printf 'src/d%02d/f%04d.txt' "$d" "$i")
      git add "$f"
      i=$((i + 1))
    done
    git add .gitignore README.md
    git commit -q -m "initial"

    # Second half of src: untracked, not ignored.
    i=$half
    while [ "$i" -lt "$N_FILES" ]; do
      d=$((i % N_DIRS))
      f=$(printf 'src/d%02d/f%04d.txt' "$d" "$i")
      mkdir -p "$(dirname "$f")"
      {
        printf 'file %04d\n' "$i"
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
        printf 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n'
      } > "$f"
      i=$((i + 1))
    done

    # Uncommitted modifications to 100 committed src files.
    i=0
    while [ "$i" -lt 100 ] && [ "$i" -lt "$half" ]; do
      d=$((i % N_DIRS))
      f=$(printf 'src/d%02d/f%04d.txt' "$d" "$i")
      printf 'modified line\n' >> "$f"
      i=$((i + 1))
    done
  )
}

# count_files DIR: number of regular files (excluding .git).
count_files() {
  local dir=$1
  find "$dir" -type f -not -path '*/.git/*' | wc -l | tr -d ' '
}

# compare_counts ORIG G: print "identical total extra".
compare_counts() {
  local orig=$1
  local g=$2
  local total=0
  local identical=0
  local f rel
  while IFS= read -r f; do
    total=$((total + 1))
    rel=${f#"$orig"/}
    if [ -f "$g/$rel" ] && cmp -s "$f" "$g/$rel"; then
      identical=$((identical + 1))
    fi
  done < <(find "$orig" -type f -not -path '*/.git/*')
  # extra: files in G not present in ORIG.
  local extra=0
  while IFS= read -r f; do
    rel=${f#"$g"/}
    if [ ! -f "$orig/$rel" ]; then
      extra=$((extra + 1))
    fi
  done < <(find "$g" -type f -not -path '*/.git/*')
  printf '%s %s %s\n' "$identical" "$total" "$extra"
}

# newest_snapshot_ms: read duration_ms from the newest meta.json.
newest_snapshot_ms() {
  local meta
  meta=$(ls -t "$PARRY_STORE"/projects/*/snapshots.noindex/*/meta.json 2>/dev/null | head -n 1)
  if [ -z "$meta" ]; then
    printf 'n/a\n'
    return
  fi
  sed -n 's/.*"duration_ms"[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p' "$meta" | head -n 1
}

# --- environment info -----------------------------------------------------
UNAME_SM=$(uname -sm)
GIT_VERSION=$(git --version)
SQLITE_VERSION=$(sqlite3 --version 2>/dev/null | awk '{print $1}')
PARRY_VERSION=$("$PARRY_BIN" --version 2>/dev/null | head -n 1)
DATE=$(date -u '+%Y-%m-%dT%H:%M:%SZ')

if [ "$(uname -s)" = "Darwin" ]; then
  OS_VERSION="macOS $(sw_vers -productVersion 2>/dev/null)"
  HW_MODEL=$(sysctl -n hw.model 2>/dev/null)
  FS_DEV=$(df "$T" 2>/dev/null | awk 'NR==2{print $1}')
  FS_INFO=$(diskutil info "$FS_DEV" 2>/dev/null | grep 'File System Personality' | sed 's/^[[:space:]]*//')
  [ -n "$FS_INFO" ] || FS_INFO="unknown (device: $FS_DEV)"
else
  OS_VERSION="Linux $(uname -r)"
  HW_MODEL=$(uname -m)
  FS_INFO="File System: $(stat -f -c %T "$T" 2>/dev/null)"
fi

# --- scenarios ------------------------------------------------------------
# Each entry: "name|command"
SCENARIOS=(
  "rm -rf src .env|rm -rf src .env"
  "sed -i s/a/b/g on src|SED_CMD"
  "git clean -fdx|git clean -fdx"
  "truncate .env.local|: > .env.local"
  "sqlite DELETE FROM users|sqlite3 dev.sqlite 'DELETE FROM users'"
  "git checkout -- .|git checkout -- ."
)

# Resolve the sed command per platform.
if [ "$(uname -s)" = "Darwin" ]; then
  SED_CMD="find src -type f -exec sed -i '' 's/a/b/g' {} +"
else
  SED_CMD="find src -type f -exec sed -i 's/a/b/g' {} +"
fi

# Report header.
printf '# Parry disaster benchmark\n\n'
printf -- '- Date: %s\n' "$DATE"
printf -- '- Platform: %s\n' "$UNAME_SM"
printf -- '- OS: %s\n' "$OS_VERSION"
printf -- '- Hardware: %s\n' "$HW_MODEL"
printf -- '- Filesystem: %s\n' "$FS_INFO"
printf -- '- git: %s\n' "$GIT_VERSION"
printf -- '- sqlite3: %s\n' "$SQLITE_VERSION"
printf -- '- parry: %s\n' "$PARRY_VERSION"
printf -- '- N_FILES: %s (src files), %s dirs\n' "$N_FILES" "$N_DIRS"
printf '\n'

# Table header.
printf '| # | disaster | git checkout -- . : identical / total (extra) | git checkout -- . && git clean -fd: identical / total (extra) | Parry undo: files identical / total (extra) | diff -r clean? | snapshot ms | restore ms | Claude Code /rewind |\n'
printf '|---|---|---|---|---|---|---|---|---|\n'

idx=0
for entry in "${SCENARIOS[@]}"; do
  idx=$((idx + 1))
  name=${entry%%|*}
  cmd=${entry#*|}
  if [ "$cmd" = "SED_CMD" ]; then
    cmd=$SED_CMD
  fi

  log "[$idx] $name"

  P=$T/p$idx
  ORIG=$T/orig$idx
  G=$T/g$idx
  G2=$T/gb$idx

  make_project "$P"

  # ORIG: copy without .git.
  cp -R "$P" "$ORIG"
  rm -rf "$ORIG/.git"

  # Snapshot exactly like Claude Code: pipe JSON to parry hook.
  esc_cmd=$(json_escape "$cmd")
  esc_cwd=$(json_escape "$P")
  json=$(printf '{"cwd":"%s","session_id":"bench","tool_name":"Bash","tool_input":{"command":"%s"}}' "$esc_cwd" "$esc_cmd")
  printf '%s' "$json" | "$PARRY_BIN" hook --agent claude-code >/dev/null 2>&1
  snap_ms=$(newest_snapshot_ms)

  # Run the disaster.
  ( cd "$P" && bash -c "$cmd" ) >/dev/null 2>&1

  # G: copy damaged project (including .git), then git checkout+clean.
  cp -R "$P" "$G"
  cp -R "$P" "$G2"
  ( cd "$G" && git checkout -- . && git clean -fd ) >/dev/null 2>&1
  ( cd "$G2" && git checkout -- . ) >/dev/null 2>&1
  git_res=$(compare_counts "$ORIG" "$G")
  git2_res=$(compare_counts "$ORIG" "$G2")

  # Parry undo in P, timed.
  t0=$(now_ms)
  ( cd "$P" && "$PARRY_BIN" undo ) >/dev/null 2>&1
  t1=$(now_ms)
  restore_ms=$((t1 - t0))
  parry_res=$(compare_counts "$ORIG" "$P")

  # diff -r clean?
  if diff -r -q --exclude=.git "$ORIG" "$P" >/dev/null 2>&1; then
    diff_clean="yes"
  else
    diff_clean="no"
  fi

  git_ident=$(printf '%s' "$git_res" | awk '{print $1}')
  git_total=$(printf '%s' "$git_res" | awk '{print $2}')
  git_extra=$(printf '%s' "$git_res" | awk '{print $3}')
  git2_ident=$(printf '%s' "$git2_res" | awk '{print $1}')
  git2_total=$(printf '%s' "$git2_res" | awk '{print $2}')
  git2_extra=$(printf '%s' "$git2_res" | awk '{print $3}')
  parry_ident=$(printf '%s' "$parry_res" | awk '{print $1}')
  parry_total=$(printf '%s' "$parry_res" | awk '{print $2}')
  parry_extra=$(printf '%s' "$parry_res" | awk '{print $3}')

  printf '| %s | %s | %s / %s (%s) | %s / %s (%s) | %s / %s (%s) | %s | %s | %s | not tracked (Bash changes are not checkpointed, per https://code.claude.com/docs/en/checkpointing) |\n' \
    "$idx" "$name" \
    "$git2_ident" "$git2_total" "$git2_extra" \
    "$git_ident" "$git_total" "$git_extra" \
    "$parry_ident" "$parry_total" "$parry_extra" \
    "$diff_clean" "$snap_ms" "$restore_ms"

  rm -rf "$P" "$ORIG" "$G" "$G2"
done

# Commands used.
printf '\n## Commands used\n\n'
printf 'Snapshot (same as Claude Code PreToolUse hook):\n\n'
printf '```sh\n'
printf 'printf %%s %s | parry hook --agent claude-code\n' "'{\"cwd\":\"<project>\",\"session_id\":\"bench\",\"tool_name\":\"Bash\",\"tool_input\":{\"command\":\"<disaster>\"}}'"
printf '```\n\n'
printf 'Git baseline (run inside the damaged copy):\n\n'
printf '```sh\n'
printf 'git checkout -- .            # variant A\ngit checkout -- . && git clean -fd   # variant B (clean also deletes untracked files)\n'
printf '```\n\n'
printf 'Parry restore (run inside the damaged project):\n\n'
printf '```sh\n'
printf 'parry undo\n'
printf '```\n\n'
printf 'Disasters:\n\n'
printf '```sh\n'
for entry in "${SCENARIOS[@]}"; do
  name=${entry%%|*}
  cmd=${entry#*|}
  if [ "$cmd" = "SED_CMD" ]; then
    cmd=$SED_CMD
  fi
  printf '# %s\n%s\n' "$name" "$cmd"
done
printf '```\n'

printf '\n## Test project\n\n'
S=$T/sample
make_project "$S" >/dev/null 2>&1
n_tracked=$(cd "$S" && git ls-files | wc -l | tr -d ' ')
n_tracked_src=$(cd "$S" && git ls-files src | wc -l | tr -d ' ')
n_modified=$(cd "$S" && git diff --name-only | wc -l | tr -d ' ')
n_untracked=$(cd "$S" && git ls-files --others --exclude-standard | wc -l | tr -d ' ')
n_ignored=$(cd "$S" && git ls-files --others --ignored --exclude-standard | wc -l | tr -d ' ')
ignore_list=$(tr '\n' ' ' < "$S/.gitignore")
n_all=$(count_files "$S")
printf -- '- Total files (excluding .git): %s\n' "$n_all"
printf -- '- Committed (tracked by git): %s (of which %s in src/)\n' "$n_tracked" "$n_tracked_src"
printf -- '- Committed but with uncommitted edits: %s\n' "$n_modified"
printf -- '- Untracked, not ignored (never committed): %s (all in src/)\n' "$n_untracked"
printf -- '- Ignored via .gitignore: %s files; .gitignore contains: %s\n' "$n_ignored" "$ignore_list"
printf -- '- Git can only restore committed content; untracked, ignored and uncommitted-edit files are outside its reach, which is why the git columns are well below the total.\n'

printf '\n## Notes\n\n'
printf -- '- "identical" = byte-identical (cmp) to the project state right before the disaster.\n'
printf -- '- Each scenario runs once on a fresh project; millisecond values are single measurements and vary between runs. Restore time is wall clock of `parry undo` including process start.\n'
printf -- '- Re-run: `cargo build --release && bench/disasters.sh > bench/RESULTS.md`.\n'
