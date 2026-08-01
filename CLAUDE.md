# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Development Workflow

All work must be Issue-based. **Direct commits or pushes to `main` are prohibited.**

| Skill | When | What it does |
| --- | --- | --- |
| `/start-issue <number>` | Start of task | Fetch Issue and `EnterWorktree` into a work worktree — this session continues there |
| `/checkpoint` | At each code milestone | `cargo check` → local commit (no push) |
| `/self-review` | Auto-run — implementation done & inside `/send-pr` | Full CI first, then a single-pass review of the diff vs `origin/main` by the main session (no subagents) → fix high/medium findings only; low findings are reported, not fixed |
| `/send-pr` | Task complete | Full CI (fmt/check/clippy/test) → self-review → push → open PR |
| `/merge-pr` | After review | Squash-merge → `ExitWorktree` (remove) → update `main` — all in the same session |
| `/worktrees` | Housekeeping | Clean up stale/leftover worktrees only |

### Self review (automatic — no manual invocation needed)

When the implementation for an issue is complete — before reporting completion to the user —
read `.claude/commands/self-review.md` and execute its procedure **without waiting for user
input**. The procedure, the high/medium/low classification, and the no-re-review-loop policy all
live in that file. Nobody types `/self-review` by hand; it exists only as an optional manual
re-run.

### Parallel work (worktrees)

- One issue = one worktree = one session. `/start-issue` runs `EnterWorktree` and this same
  session works inside the worktree; `/merge-pr` runs `ExitWorktree` to leave and remove it.
- Start each new session in `nextfiler/` (on `main`); it stays on `main` and never holds feature
  work directly. To run issues in parallel, open a separate session per issue.
- Each worktree has its **own `target/`**, so builds/tests run in parallel with
  no cargo lock contention (do **not** set `CARGO_TARGET_DIR`). The cost is disk
  and a cold first compile per worktree.

## Architecture

Nextfiler is a Windows-native file manager written in Rust using Win32 APIs directly (no UI frameworks like Slint or Tauri). It follows Clean Architecture with four layers under `src/` — `domain`, `application`, `infrastructure`, `presentation` — with a strict dependency direction:

- **`domain`** holds models and traits and has **no external dependencies**.
- **`application`** orchestrates domain traits and depends **only** on them — never on concrete implementations.
- **`infrastructure`** and **`presentation`** are the implementation side (concrete filesystems/storage, and the Win32 UI respectively).

The layer responsibilities are stable; the specific files within each are not — read the actual directory to see what exists.

## Archive File System Architecture

Nextfiler browses inside archive files as if they were directories, following the same Clean Architecture layering. Each supported format has an `ArchiveProvider` implementation; `FileSystemRouter` delegates archive paths to `ArchiveSchemeProvider` (in the `SchemeProvider` registry), which holds them all and selects one by file extension. The resulting `ArchiveFileSystem` is read-only.

For the full list of supported formats and how to add a new one, see `docs/development/archive_providers.md`.

## Key Design Rules

- **Module structure:** Use `module.rs` + `module/` subdirectory pattern. Never use `mod.rs`.
- **Win32 only:** All UI must use the `windows` crate for Win32 API calls directly.
- **Async:** File operations run on `JobManager`'s own threads (a serial `Exclusive` worker plus per-job `Concurrent` threads), not on a Tokio executor — Tokio only bridges the cloud filesystems' async HTTP into the synchronous `FileSystem` trait (`async_utils::block_on_async`). The UI thread dispatches work and receives progress via one custom window message, `WM_APP_DISPATCH` carrying an `AppMessage` (`app_message.rs`).
- **Path abstraction:** `VirtualPath` unifies local paths and remote/virtual locations (cloud services, archives, search, pseudo-filesystems) — use it instead of `std::path::PathBuf` for cross-filesystem compatibility.
- **Error handling:** Use `AppError` (in `src/domain/error.rs`) with `anyhow`/`thiserror`. Propagate with `?`.
- **i18n:** All user-visible strings must go through the Fluent i18n system (`assets/i18n/en/nextfiler.ftl` and `ja/nextfiler.ftl`). Add every key to **both** catalogs with the same variables — the unit tests in `src/infrastructure/i18n.rs` fail on any drift.
- **Verify after every change:** run `cargo check`.

## Testing

- Domain and application tests are unit tests with `MockFileSystem` from `src/tests/mocks/`.
- Infrastructure tests use `tempfile` for real filesystem operations.
- Integration tests are in `tests/`.
- CI runs on `windows-latest` only — tests requiring Win32 APIs won't run on other platforms.
