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
| `/send-pr` | Task complete | Full CI (fmt/check/clippy/test) → push → open PR |

Branch naming: `claude/<issue-number>-<short-description>` (e.g. `claude/163-progress-fix`)

## Architecture

Nextfiler is a Windows-native file manager written in Rust using Win32 APIs directly (no UI frameworks like Slint or Tauri). It follows Clean Architecture with four layers:

- **`src/domain/`** — Core models and traits: `FileSystem` trait, `FileItem`, `VirtualPath`, `AppError`, `Config`. No external dependencies.
- **`src/application/`** — Use cases: `FileService` (async file ops), `AuthService` (OAuth), `Navigator`, `HistoryManager`. Depends only on domain traits.
- **`src/infrastructure/`** — Concrete implementations: `local_filesystem/` (Win32 file ops), `sharepoint_filesystem.rs` (SharePoint client), `archive_filesystem.rs` (ZIP), `auth/` (DPAPI token storage + OAuth), `config_repository.rs`, `i18n.rs`.
- **`src/presentation/`** — Win32 UI: `windows/` (main window + dialogs), `components/` (listview, treeview, tabs, address bar), `keyboard/` (key bindings and handlers), `command_handler/` (command dispatch).

## Key Design Rules

- **Module structure:** Use `module.rs` + `module/` subdirectory pattern. Never use `mod.rs`.
- **Win32 only:** All UI must use the `windows` crate for Win32 API calls directly.
- **Async:** File operations are async via Tokio; the UI thread dispatches work and receives progress via custom window messages (`app_messages.rs`).
- **Path abstraction:** `VirtualPath` unifies local paths and SharePoint URLs — use it instead of `std::path::PathBuf` for cross-filesystem compatibility.
- **Error handling:** Use `AppError` (in `src/domain/error.rs`) with `anyhow`/`thiserror`. Propagate with `?`.
- **i18n:** All user-visible strings must go through the Fluent i18n system (`assets/i18n/en/nextfiler.ftl` and `ja/nextfiler.ftl`).

## Testing

- Domain and application tests are unit tests with `MockFileSystem` from `src/tests/mocks/`.
- Infrastructure tests use `tempfile` for real filesystem operations.
- Integration tests are in `tests/`.
- CI runs on `windows-latest` only — tests requiring Win32 APIs won't run on other platforms.

## CI

CI runs on push/PR to `main`: `cargo fmt --check`, `cargo check`, `cargo clippy -- -D warnings`, `cargo test`. Releases trigger on `v*` tags and publish `target/release/nextfiler.exe`.
