# What Yehor has to do by hand

1. **History / e-mail:** decide about the school e-mail and agent files in git history (see docs/release-check.md); rewrite or publish from a fresh repo.
2. **Push and CI:** create `github.com/Petrov-Yehor/parry`, push, check that CI is green on macOS and Ubuntu (Linux tests have not been run yet; fix any failure).
3. **Make the repository public.**
4. **GIF:** record `docs/demo.gif` (~20 s: agent runs `rm -rf src .env` → warning → `parry undo`), commit it. Until then the README shows a broken image.
5. **Verify `/parry`** in real Claude Code (`~/.claude/commands/parry.md` is not confirmed word for word in the docs; fallback: install as a skill).
6. **crates.io:** `cargo login`, `cargo publish --dry-run`, then `cargo publish`. The name `parry-cli` may be taken; check on crates.io first.
7. **Tag:** `git tag v0.2.0 && git push origin v0.2.0` → release workflow builds archives + sha256.
8. **Homebrew tap:**
   - create a public GitHub repo `Petrov-Yehor/homebrew-tap`;
   - copy `packaging/parry.rb` to `Formula/parry.rb`; fill `sha256` of the source tarball: `curl -sL https://github.com/Petrov-Yehor/parry/archive/refs/tags/v0.2.0.tar.gz | shasum -a 256`;
   - `brew install Petrov-Yehor/tap/parry` and `brew test parry`;
   - after the release, optionally switch to variant B (prebuilt archives; commented at the bottom of the file) with sha256 values from the release assets.
9. **Posts** (r/ClaudeCode, r/ClaudeAI, Show HN): only after steps 2–7; use the measured numbers from the README and mention the limits.
