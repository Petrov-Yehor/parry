# Release check (v0.2.0), 2026-12-09

## Secrets and personal data in tracked files (`git ls-files`)
- Scanned all tracked files for keys/tokens (`sk-…`, `AIza…`, `ghp_…`, private-key headers, `api_key`, `password`, `secret`), e-mail addresses and absolute user paths.
- **No secrets found.** No `.env*` files are tracked (`.gitignore` covers `.env*`, `.aider*`, `target/`, `.DS_Store`).
- Absolute paths: only generic examples `/Users/egor/code/...` / `/Users/someone/code` in FORMAT.md, SPEC.md and test fixtures (not a real path on the author's machine). Left as is.
- The word "secret" appears only as a test file name (`secret.txt`).
- Agent workflow files (CLAUDE.md, `.claude/`, `scripts/ask-*.sh`, `README-START.md`, `TASK.md`, `docs/{TASK,research,plan,plan-v0.1,claude_review}.md`) were untracked with `git rm --cached` and added to `.gitignore`; the files remain on disk.

## Git history (not rewritten, needs your decision)
- All 14 commits are authored as `Petrov-Yehor <y.petrov@students.htl-leonding.ac.at>`: a **school e-mail will become public** when the repository is pushed. If you do not want that, set a GitHub noreply address and rewrite history before the push (e.g. `git filter-repo --mailmap`), or publish from a fresh repository with a single squashed commit.
- History still contains the agent workflow files listed above (no secrets found in them by pattern search, but they include internal notes). Same remedy: fresh repo / squash.
- Pattern search over the full history (`git log --all -p`) found no key-like strings.

## Checks run
- `cargo build --release`, `cargo test` (100 unit + 18 e2e), `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`: pass on macOS (Apple M4).
- `cargo check` and `cargo clippy -D warnings --target x86_64-unknown-linux-gnu --all-targets`: pass (compile only; Linux tests were **not run**, CI will do it after push).
- Workflow YAML parsed with Ruby's YAML loader (valid). `actionlint` is not installed and was not installed (network install was declined), so GitHub-Actions-specific linting was not done.
- `cargo package --list`: packaged files are sources, docs, licenses only.
- Formula `packaging/parry.rb`: `ruby -c` syntax OK; not run through `brew`.
