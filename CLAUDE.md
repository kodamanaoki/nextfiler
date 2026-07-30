# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

## Commands

```bash
cargo run                  # Run in development mode
cargo build --release      # Build release binary
cargo check                # Verify compilation (run after every change)
cargo fmt                  # Format code
cargo clippy --all-targets -- -D warnings  # Lint incl. test code (CI treats warnings as errors)
cargo test --verbose       # Run all tests
cargo test <test_name>     # Run a specific test
```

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

Worktree naming: pass `<issue-number>-<short-description>` as the `EnterWorktree` name (e.g. `163-progress-fix`); the harness creates it under `.claude/worktrees/` on branch `worktree-<issue-number>-<short-description>` (e.g. `worktree-163-progress-fix`), branched from the latest `origin/main`.

### Self review (automatic — no manual invocation needed)

When the implementation for an issue is complete — before reporting completion to the user —
read `.claude/commands/self-review.md` and execute its procedure **without waiting for user
input**: run the full CI first, then review the diff in a single pass in the main session (no
subagents), classify each verified finding as high / medium / low, fix only high and medium
(re-running CI after fixes), and list unfixed low findings in the report. There is no re-review
loop. `/send-pr` runs the same procedure again after its full CI step if the code changed since
the last review. Nobody types `/self-review` by hand; it exists only as an optional manual
re-run.

### Finishing a task

The whole task runs in one session. `/merge-pr` squash-merges the PR, then `ExitWorktree`
returns this session to the original directory (`nextfiler/`, on `main`) and removes the worktree
and its branch. The harness restores the working directory *before* deleting, so removal succeeds
even on Windows — there is no VSCode-style lock on the current directory. `/merge-pr` then
fast-forwards `main`.

No separate window and no follow-up `/worktrees clean` are needed. `/worktrees` only cleans up
worktrees left behind by a crashed session or a `keep`-exit.

### Parallel work (worktrees)

Multiple issues run concurrently, each in its own session and its own harness-managed worktree, so
separate Claude Code sessions never disturb each other's tree or build.

```text
nextfiler/                          # main worktree — stays on `main`; launch point for new sessions
└── .claude/worktrees/              # work worktrees, one per issue (git-excluded, harness-managed)
    ├── 664-section-spec/           # branch worktree-664-section-spec
    └── 670-ui-modernization/       # branch worktree-670-ui-modernization
```

- One issue = one worktree = one session. `/start-issue` runs `EnterWorktree` and this same
  session works inside the worktree; `/merge-pr` runs `ExitWorktree` to leave and remove it.
- Start each new session in `nextfiler/` (on `main`); it stays on `main` and never holds feature
  work directly. To run issues in parallel, open a separate session per issue.
- Each worktree has its **own `target/`**, so builds/tests run in parallel with
  no cargo lock contention (do **not** set `CARGO_TARGET_DIR`). The cost is disk
  and a cold first compile per worktree.
- `.claude/worktrees/` is git-excluded (via `.git/info/exclude`), so worktrees never appear in
  `main`'s `git status`.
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

Nextfiler browses inside archive files as if they were directories, following the same Clean Architecture layering. Each supported format has an `ArchiveProvider` implementation; `FileSystemRouter` delegates archive paths to `ArchiveSchemeProvider` (in the `SchemeProvider` registry), which holds them all and selects one by file extension. The resulting `ArchiveFileSystem` is read-only.

For the full list of supported formats and how to add a new one, see `docs/development/archive_providers.md`.

## Key Design Rules

- **Module structure:** Use `module.rs` + `module/` subdirectory pattern. Never use `mod.rs`.
- **Win32 only:** All UI must use the `windows` crate for Win32 API calls directly.
- **Async:** File operations run on `JobManager`'s own threads (a serial `Exclusive` worker plus per-job `Concurrent` threads), not on a Tokio executor — Tokio only bridges the cloud filesystems' async HTTP into the synchronous `FileSystem` trait (`async_utils::block_on_async`). The UI thread dispatches work and receives progress via one custom window message, `WM_APP_DISPATCH` carrying an `AppMessage` (`app_message.rs`).
- **Path abstraction:** `VirtualPath` unifies local paths and remote/virtual locations (cloud services, archives, search, pseudo-filesystems) — use it instead of `std::path::PathBuf` for cross-filesystem compatibility.
- **Error handling:** Use `AppError` (in `src/domain/error.rs`) with `anyhow`/`thiserror`. Propagate with `?`.
- **i18n:** All user-visible strings must go through the Fluent i18n system (`assets/i18n/en/nextfiler.ftl` and `ja/nextfiler.ftl`).

## Testing

- Domain and application tests are unit tests with `MockFileSystem` from `src/tests/mocks/`.
- Infrastructure tests use `tempfile` for real filesystem operations.
- Integration tests are in `tests/`.
- CI runs on `windows-latest` only — tests requiring Win32 APIs won't run on other platforms.

## CI

CI runs on push/PR to `main`: `cargo fmt --check`, `cargo check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`. Releases trigger on `v*` tags and publish `target/release/nextfiler.exe`.
