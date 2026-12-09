# Whole-folder clonefile timing (measurement only, nothing implemented)

Question: how long does one `clonefile(2)` of an entire project folder take, **including** `target/` and `node_modules` (which Parry normally excludes)?

- Date: 2026-12-09. MacBook Pro (Mac16,1, Apple M4), macOS 27.0.1, APFS, source and destination on the same volume.
- Method: a throw-away C program calling `clonefile(src, dst, CLONE_NOFOLLOW)` once on the folder root and printing the elapsed wall time (`clock_gettime(CLOCK_MONOTONIC)`). 5 runs per project, destination deleted between runs, warm file cache. File counts: `find -type f`; size: `du -sk`.

| Project | Files | Size | clonefile of whole folder, 5 runs (ms) |
|---|---|---|---|
| Small project (30 txt files + `.env`) | 31 | < 1 MB | 0.9, 1.0, 0.8, 0.5, 0.3 |
| Next.js app after `npm install` (next, react, react-dom; `node_modules/` included) | 10 884 | 349 MB | 100.4, 115.4, 112.2, 103.2, 107.5 |
| This repository after `cargo build` (debug + release `target/`, `.git`) | 11 973 | 1 371 MB | 142.4, 117.8, 115.4, 116.4, 114.3 |

Reading: time scales with the number of directory entries, not with bytes (APFS clones blocks lazily). Cloning everything costs roughly 0.01 ms per file here, so ~10k files is ~100 ms versus ~12 ms for Parry's top-level snapshot of the 2 005-file benchmark project. Single machine, one Next.js version (`latest` at install time), not a general claim.
