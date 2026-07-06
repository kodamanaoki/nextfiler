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
| `/start-issue <number>` | Start of task | Fetch Issue and create a work branch |
| `/checkpoint` | At each code milestone | `cargo check` → local commit (no push) |
| `/ci` | Before push / anytime | Run full CI checks locally (fmt/check/clippy/test) |
| `/commit` | Manual commit | Create a local commit (no push) |
| `/send-pr` | Task complete | Full CI (fmt/check/clippy/test) → push → open PR |
| `/merge-pr` | After PR review | Squash-merge the PR and delete the branch |

Branch naming: `claude/<issue-number>-<short-description>` (e.g. `claude/163-progress-fix`)

## Architecture

Nextfiler is a Windows-native file manager written in Rust using Win32 APIs directly (no UI frameworks like Slint or Tauri). It follows Clean Architecture with four layers:

- **`src/domain/`** — Core models and traits: `FileSystem` trait, `FileItem`, `VirtualPath`, `AppError`, `Config`. No external dependencies.
- **`src/application/`** — Use cases: `Navigator` (tab/pane navigation; owns `FileSystemRouter` and `CloudFileSystems`), `JobManager` (two-lane file-operation jobs + Undo/Redo), `AuthService` (OAuth), `HistoryManager`, `ItemModel` / `TreeItemModel` (owner-draw view models). Depends only on domain traits.
- **`src/infrastructure/`** — Concrete implementations: `local_filesystem/` (Win32 file ops), cloud filesystems (`sharepoint` / `onedrive` / `google_drive` / `dropbox` / `box`), `smb_filesystem.rs`, `shell_filesystem.rs`, `search_filesystem.rs` (`search://`), pseudo-root filesystems backing tree sections (`drives_root` / `cloud_root` / `pinned_root` / `onedrive_root` / `sharepoint_root`), `archive_filesystem.rs` + `*_provider.rs` (see below), `directory_watcher.rs` (ReadDirectoryChangesW), `auth/` (DPAPI token storage + OAuth), `config_repository.rs` + `config_migration.rs`, `i18n.rs`.
- **`src/presentation/`** — Win32 UI: `windows/` (main window + dialogs), `components/` (listview, treeview, tabs, address bar), `keyboard/` (key bindings and handlers), `command_handler/` (command dispatch).

Detailed docs: `docs/architecture.md` and `docs/architecture/` (undo_redo, file_operation_jobs, directory_watcher, virtual_path, async_message_flow, error_handling). For adding a cloud storage provider, see `docs/development/cloud_storage_providers.md`.

## Archive File System Architecture

Nextfiler browses inside archive files as if they were directories. The design follows the same Clean Architecture layering:

```text
Domain        ArchiveProvider (trait) ─── ArchiveEntry
              ArchiveFileSystemFactory (trait)
                     │
Infrastructure ┌─────┴──────────────────────────────────────┐
               │  ZipArchiveProvider   (zip_provider.rs)     │
               │  RarArchiveProvider   (rar_provider.rs)     │
               │  SevenZArchiveProvider (sevenz_provider.rs) │
               │  TarArchiveProvider   (tar_provider.rs)     │  ──► ArchiveFileSystem
               │  GzArchiveProvider    (gz_provider.rs)      │
               │  + CAB / ISO / LZH / XZ / LZ4 / ZST         │
               └─────────────────────────────────────────────┘
Application   FileSystemRouter ── holds all providers, selects by file extension
```

**Key points:**

- `ArchiveFileSystem` is read-only — `as_writable()` and `as_compressible()` always return `None`.
- `FileSystemRouter` holds a list of `Arc<dyn ArchiveProvider>` and picks the right one via `provider.supports(path)`.
- Archive-internal paths use `/` as separator; the root is an empty string or `"."`.
- `TarArchiveProvider` overrides `supports()` to handle compound extensions (`.tar.gz`, `.tar.bz2`, etc.).
- `GzArchiveProvider` handles bare `.gz` / `.bz2` files (single-entry archives) and excludes `.tar.gz`.

For adding a new archive format, see `docs/development/archive_providers.md`.

## Key Design Rules

- **Module structure:** Use `module.rs` + `module/` subdirectory pattern. Never use `mod.rs`.
- **Win32 only:** All UI must use the `windows` crate for Win32 API calls directly.
- **Async:** File operations are async via Tokio; the UI thread dispatches work and receives progress via custom window messages (`app_messages.rs`).
- **Path abstraction:** `VirtualPath` unifies local paths and cloud/pseudo URLs (`sharepoint://`, `gdrive://`, `drives://`, `search://`, etc.) — use it instead of `std::path::PathBuf` for cross-filesystem compatibility.
- **Error handling:** Use `AppError` (in `src/domain/error.rs`) with `anyhow`/`thiserror`. Propagate with `?`.
- **i18n:** All user-visible strings must go through the Fluent i18n system (`assets/i18n/en/nextfiler.ftl` and `ja/nextfiler.ftl`).

## Testing

- Domain and application tests are unit tests with `MockFileSystem` from `src/tests/mocks/`.
- Infrastructure tests use `tempfile` for real filesystem operations.
- Integration tests are in `tests/`.
- CI runs on `windows-latest` only — tests requiring Win32 APIs won't run on other platforms.

## CI

CI runs on push/PR to `main`: `cargo fmt --check`, `cargo check`, `cargo clippy -- -D warnings`, `cargo test`. Releases trigger on `v*` tags and publish `target/release/nextfiler.exe`.

## Coding Guidelines

### 1. Think Before Coding

**Don't assume. Don't hide confusion. Surface tradeoffs.**

Before implementing:
- State your assumptions explicitly. If uncertain, ask.
- If multiple interpretations exist, present them - don't pick silently.
- If a simpler approach exists, say so. Push back when warranted.
- If something is unclear, stop. Name what's confusing. Ask.

### 2. Simplicity First

**Minimum code that solves the problem. Nothing speculative.**

- No features beyond what was asked.
- No abstractions for single-use code.
- No "flexibility" or "configurability" that wasn't requested.
- No error handling for impossible scenarios.
- If you write 200 lines and it could be 50, rewrite it.

Ask yourself: "Would a senior engineer say this is overcomplicated?" If yes, simplify.

### 3. Surgical Changes

**Touch only what you must. Clean up only your own mess.**

When editing existing code:
- Don't "improve" adjacent code, comments, or formatting.
- Don't refactor things that aren't broken.
- Match existing style, even if you'd do it differently.
- If you notice unrelated dead code, mention it - don't delete it.

When your changes create orphans:
- Remove imports/variables/functions that YOUR changes made unused.
- Don't remove pre-existing dead code unless asked.

The test: Every changed line should trace directly to the user's request.

### 4. Goal-Driven Execution

**Define success criteria. Loop until verified.**

Transform tasks into verifiable goals:
- "Add validation" → "Write tests for invalid inputs, then make them pass"
- "Fix the bug" → "Write a test that reproduces it, then make it pass"
- "Refactor X" → "Ensure tests pass before and after"

For multi-step tasks, state a brief plan:
```
1. [Step] → verify: [check]
2. [Step] → verify: [check]
3. [Step] → verify: [check]
```

Strong success criteria let you loop independently. Weak criteria ("make it work") require constant clarification.
