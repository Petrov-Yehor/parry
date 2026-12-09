# What Yehor has to do by hand

1. **History / e-mail:** decide about the school e-mail and agent files in git history (see docs/release-check.md); rewrite or publish from a fresh repo.
2. **Push and CI:** create `github.com/Petrov-Yehor/parry`, push, check that CI is green on macOS and Ubuntu (Linux tests have not been run yet; fix any failure).
3. **Make the repository public.**
4. **GIF:** record `docs/demo.gif` (~20 s: agent runs `rm -rf src .env` → warning → `parry undo`), commit it. Until then the README shows a broken image.
5. **Verify `/parry`** in real Claude Code (`~/.claude/commands/parry.md` is not confirmed word for word in the docs; fallback: install as a skill).
6. **crates.io:** `cargo login`, `cargo publish --dry-run`, then `cargo publish`. The name `parry-cli` may be taken; check on crates.io first.
7. **Tag:** `git tag v0.2.0 && git push origin v0.2.0` → release workflow builds archives + sha256.
8. **Homebrew tap** (formula uses the prebuilt v0.2.0 release archives; sha256 already filled in and checked against the `.sha256` assets):
   - create a public GitHub repo `Petrov-Yehor/homebrew-tap` (the name must start with `homebrew-`);
   - copy `packaging/parry.rb` to `Formula/parry.rb` in it, commit, push;
   - check: `brew install Petrov-Yehor/tap/parry && parry --version && brew test parry`;
   - optional: `brew audit --strict --online Petrov-Yehor/tap/parry`;
   - on every new release: change `version` and the three URLs, take the sha256 values from the `parry-<ver>-<target>.tar.gz.sha256` release assets.
   - Note: there is no Linux arm64 archive yet; `brew install` on Linux arm64 will fail.
9. **Posts** (r/ClaudeCode, r/ClaudeAI, Show HN): only after steps 2–7; use the measured numbers from the README and mention the limits.
