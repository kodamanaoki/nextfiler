# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
cargo run                  # Run in development mode
cargo build --release      # Build release binary
cargo check                # Verify compilation (run after every change)
cargo fmt                  # Format code
cargo clippy -- -D warnings  # Lint (CI treats warnings as errors)
cargo test --verbose       # Run all tests
cargo test <test_name>     # Run a specific test
```

## Development Workflow

All work must be Issue-based. **Direct commits or pushes to `main` are prohibited.**

| Skill | When | What it does |
| --- | --- | --- |
| `/start-issue <number>` | Start of task | Fetch Issue and create a work **worktree** (+ branch) |
| `/checkpoint` | At each code milestone | `cargo check` → local commit (no push) |
| `/send-pr` | Task complete | Full CI (fmt/check/clippy/test) → push → open PR |
| `/merge-pr` | After review | Squash-merge → update `main` (worktree removal is delegated — see below) |
| `/worktrees` | After `/merge-pr`, and for housekeeping | Remove the finished worktree / clean up stale ones |

Branch naming: `claude/<issue-number>-<short-description>` (e.g. `claude/163-progress-fix`)

### Finishing a task

A worktree session cannot delete its own worktree: on Windows a directory that is a process's
current directory cannot be removed, and the VSCode window holding the worktree open (extension
host + the Claude Code process it spawned) keeps that lock no matter how the shell `cd`s away.
`git worktree remove` therefore deletes the contents and then fails on the root directory,
leaving an empty stub behind.

So finishing a task takes three steps:

1. `/merge-pr` in the worktree session — squash-merges the PR and updates `main`.
2. Close that VSCode window.
3. `/worktrees clean` in the main `nextfiler/` window — removes the worktree and its local branch.

### Parallel work (git worktrees)

Multiple issues run concurrently, each in its own git worktree so separate
Claude Code sessions never disturb each other's tree or build.

```text
C:/home/workspace/project/
├── nextfiler/                 # main worktree — stays on `main` (hub for /worktrees & review)
└── nextfiler-wt/              # work worktrees, one per issue
    ├── 664-section-spec/      # branch claude/664-section-spec
    └── 670-ui-modernization/  # branch claude/670-ui-modernization
```

- One issue = one worktree = one session. Open a new session in the worktree
  path reported by `/start-issue` and work there.
- Never touch the main `nextfiler/` tree for feature work; keep it on `main`.
- Each worktree has its **own `target/`**, so builds/tests run in parallel with
  no cargo lock contention (do **not** set `CARGO_TARGET_DIR`). The cost is disk
  and a cold first compile per worktree.
- `main`-commit/push is blocked by a `PreToolUse` hook defined in the user-level
  `~/.claude/settings.json`. It is cwd-relative, so it applies in every worktree
  (and every repo) based on the current branch.

## Architecture

Nextfiler is a Windows-native file manager written in Rust using Win32 APIs directly (no UI frameworks like Slint or Tauri). It follows Clean Architecture with four layers:

- **`src/domain/`** — Core models and traits (`FileSystem`, `FileItem`, `VirtualPath`, `AppError`, `Config`). No external dependencies.
- **`src/application/`** — Use cases orchestrating domain traits (file services, auth, navigation, history, job management). Depends only on domain traits.
- **`src/infrastructure/`** — Concrete implementations: local Win32 file ops, cloud filesystems, archive providers, pseudo-filesystems, auth/token storage, config, i18n.
- **`src/presentation/`** — Win32 UI: windows/dialogs, components, item views (listview/treeview), keyboard handling, command dispatch.

The layer responsibilities are stable; the specific files within each are not. Don't rely on any enumeration here — read the actual directory to see what exists.

## Archive File System Architecture

Nextfiler browses inside archive files as if they were directories, following the same Clean Architecture layering. Each supported format has an `ArchiveProvider` implementation; `FileSystemRouter` holds them all and selects one by file extension. The resulting `ArchiveFileSystem` is read-only.

For the full list of supported formats and how to add a new one, see `docs/development/archive_providers.md`.

## Key Design Rules

- **Module structure:** Use `module.rs` + `module/` subdirectory pattern. Never use `mod.rs`.
- **Win32 only:** All UI must use the `windows` crate for Win32 API calls directly.
- **Async:** File operations are async via Tokio; the UI thread dispatches work and receives progress via custom window messages (`app_messages.rs`).
- **Path abstraction:** `VirtualPath` unifies local paths and remote/virtual locations (cloud services, archives, search, pseudo-filesystems) — use it instead of `std::path::PathBuf` for cross-filesystem compatibility.
- **Error handling:** Use `AppError` (in `src/domain/error.rs`) with `anyhow`/`thiserror`. Propagate with `?`.
- **i18n:** All user-visible strings must go through the Fluent i18n system (`assets/i18n/en/nextfiler.ftl` and `ja/nextfiler.ftl`).

## Testing

- Domain and application tests are unit tests with `MockFileSystem` from `src/tests/mocks/`.
- Infrastructure tests use `tempfile` for real filesystem operations.
- Integration tests are in `tests/`.
- CI runs on `windows-latest` only — tests requiring Win32 APIs won't run on other platforms.

## CI

CI runs on push/PR to `main`: `cargo fmt --check`, `cargo check`, `cargo clippy -- -D warnings`, `cargo test`. Releases trigger on `v*` tags and publish `target/release/nextfiler.exe`.
