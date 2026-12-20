# Developer Guide

The conventions and policies you need to contribute to and develop NextFiler.

Setup and configuration instructions for users are in the [User Guide](../../user/README.md).

---

## 0. Build and run

You need the Rust toolchain (cargo). The build target is Windows only; the code depends on the Win32
API, so it does not compile on other platforms.

```powershell
cargo run                 # Run in development mode
cargo build --release     # Release build (target\release\nextfiler.exe)
```

Technology stack:

| Item | Details |
| --- | --- |
| Language | Rust (edition 2024, `rust-version = "1.95"`; see `Cargo.toml`) |
| UI framework | Win32 API (the `windows` crate; no external UI framework is used) |
| Architecture | Clean Architecture (4 layers) |
| Concurrency | A dedicated job thread (`JobManager`). Cloud API async code is bridged to synchronous code with Tokio |

### Project layout

| Directory | Contents |
| --- | --- |
| `src/domain` | Models and traits (business logic and the domain model) |
| `src/application` | Use cases (file operations, history management, …) |
| `src/infrastructure` | Concrete implementations of file system access and settings storage |
| `src/presentation` | UI implementation using the Win32 API |
| `assets/i18n` | Translation resources (Fluent) |
| `packaging` | The list of what goes into the release zip, and the packaging scripts (#1513) |
| `docs/user` | Documentation for users |
| `docs/dev` | Documentation for developers (including this document) |

For the responsibilities of each layer and the module inventory, see the [architecture document](../architecture.md).
The actual file layout changes over time, so read the directories to check it.

The settings file (`config.toml`) is placed in the same directory as the executable and is in `.gitignore`. Besides `config.toml`, the application's data files `tags.toml` / `tab_sets.toml` / `folder_sizes.toml` are also placed in that directory (`src/infrastructure/app_paths.rs`).
A [`config.toml.example`](../../../config.toml.example) that contains only placeholders is included.

---

## 1. Coding conventions

### 1.1 Module layout

- **No `mod.rs`**: Do not use the old-style `module/mod.rs`; use a pair of `module.rs` and a `module/` directory.
- **Directory structure**: Under `src/`, follow Clean Architecture and organize by feature.

### 1.2 Language

- **During the migration to English** (#2582): documents, comments, commits and so on move to English step by step. The scope, the order, how past records are treated and how to translate are in the [English Migration Policy](english_policy.md); the translations of terms follow the [glossary](../glossary.md). **Write any new Markdown file in English** (`tests/english_docs_test.rs`). Comments and log, panic and assertion messages are written in English (`tests/english_comments_test.rs`; every file has been moved since #2872). **Write commit messages, PRs and Issues in English** (for the format, see [2. Git workflow](#2-git-workflow); this applies from the merge of #2597, and earlier records are not rewritten).
- **Consistent spelling**: Japanese terms whose spelling tends to diverge are kept in the `JA_TERMS` table in `src/infrastructure/i18n.rs` (currently the long-vowel spellings of *folder*, *filter*, *viewer*, *browser* and *editor*; the one for *editor* is from #1490), and CI checks the ja catalog (`assets/i18n/ja/nextfiler.ftl`) against it. When you change a spelling, fix the table together with it (if a term disappears from the catalog the check becomes vacuous, so that fails too). The rule is that **katakana words get the long-vowel mark according to the current spelling standard**, and the correct form is not decided by majority (#1632 / #1636 / #1637). Until #2858 the same table, and a second one (`JA_DOC_TERMS`) for terms that never appear on screen, were also checked against every Markdown file; the English migration left no Japanese prose to check, so that half was dropped (`english_policy.md` §2).
- **Spelling of the product name**: there are only three correct forms, and their uses do not overlap — `NextFiler` (the product name itself, and the prefix of window class names and clipboard format names) / `nextfiler` (the crate name, `nextfiler.exe`, `%APPDATA%\nextfiler\`, and GitHub URLs) / `NEXTFILER` (the prefix of environment variable names). The single source is `presentation::constants::APP_NAME`, and `tests/product_name_test.rs` scans every text file in the repository and pins it (#1662). **There is not a single spelling that was left alone because it was an identifier** — leaving one makes the wrong form stay as a legitimate use, and the check ends up with an allowlist of individual exceptions (an item put on the allowlist can then be broken silently, #1666). The scan is not narrowed by extension; it excludes only files that cannot be read as text, and reconciles the counts with "files scanned + files excluded == total".
- **Do not put raw control characters in text**: do not put C0 control characters other than TAB, LF and CRLF in text, and in principle do not put TAB either (indent with spaces). When writing through Bash or JSON, `\a` `\b` `\f` `\r` `\t` in a raw string are interpreted as escapes and turn into a single byte that stays invisible in a terminal (20 places in PR#2387). `tests/control_char_test.rs` scans all text and pins this (#2388). For a file where a raw TAB is legitimate (TSV and the like), add it with its reason to `TAB_ALLOWED` in the same test. Only a `\n` that has turned into a character cannot be told from LF and is not caught.

### 1.3 Technology stack constraints

- **UI framework**: Do not use an external UI framework (Tauri, Iced, etc.).
- **Win32 API**: Use the `windows` crate and implement by calling the Win32 API directly.

### 1.4 Layers and dependency direction

`src/` consists of four layers — `domain` / `application` / `infrastructure` / `presentation` — and keeps the dependency direction one-way.

- **`domain`**: Holds models and traits. It **depends on no other layer** and does not touch the `windows` crate (the Win32 API) either. External crates that are platform independent (`serde` / `thiserror` / `chrono`, etc.) may be used.
- **`application`**: **In principle** works through domain traits, and receives a concrete `FileSystem` implementation as `Arc<dyn FileSystem>`. However, modules that create and wire file systems or that execute OS features themselves have an **intended dependency** on infrastructure.
- **`infrastructure`**: Implements the domain traits.
- **`presentation`**: Uses application and infrastructure together.

The canonical statement of the dependency principle, and the list of the intended application → infrastructure dependencies, are in "Dependency Rules" in the [architecture document](../architecture.md) (they are not duplicated here). For the responsibilities of each layer and the module inventory, also see that document. The responsibilities of the layers are stable, but the file layout inside them changes, so read the actual directories to check it.

### 1.5 Path abstraction

For paths that cross file systems, **use `VirtualPath`**, not `std::path::PathBuf`. It exists to handle physical paths, paths inside archives, cloud/remote URLs, search results and pseudo file systems with one type; using `PathBuf` directly breaks on file systems other than the local one.

For joining paths at an FS boundary, use the `fs_boundary_path` convention.

### 1.6 Error handling

Use the unified error type `AppError` (`src/domain/error.rs`) and propagate it with the `?` operator.

**Do not use `anyhow::Error` or `Box<dyn Error>` in the function signatures of domain / application / infrastructure.** `anyhow` may appear only in the return values of the presentation functions that create Win32 controls and dialogs, and failures that should be expressed as `AppError` (file operations, authentication, paths) must not be brought into it. For the detailed usage rules and conversion patterns, see [Error handling](../architecture/error_handling.md).

### 1.7 Internationalization (i18n)

Every string the user can see goes through Fluent i18n. Add a key to **every catalog** (`assets/i18n/*/nextfiler.ftl`), **with the same variables**, in the same PR ([Localization Policy](localization_policy.md) §3.4). If one is left out, the unit tests in `src/infrastructure/i18n.rs` detect the drift and fail.

**The payload of an `AppError` also appears on screen.** The string a variant carries is inserted as is into the catalog's `{$message}` and the like, so if you hard-code message text there, it appears in that language regardless of the locale. Put the detail text under an `error-detail-*` key and pass it **unresolved** with `ErrorDetail::key` (#1652; resolution happens at display time in `ErrorPresenter::localize`; `tests/error_message_i18n_test.rs` and `tests/error_locale_deferral_test.rs` bind this). For details, see [Error handling](../architecture/error_handling.md#do-not-write-message-text-into-a-payload-1652).

**Strings that go outside the application's window also appear on screen.** The completion page returned to the user's browser at the end of the OAuth callback is one: it goes through neither `AppError` nor Win32 drawing, so none of the existing checks reached it (#1658; when the Issue was filed, the HTML had Japanese hard-coded, and a Japanese page appeared even with the en locale). Assembling the page is confined to [oauth_callback_page.rs](../../../src/infrastructure/auth/oauth_callback_page.rs), and the boundary is kept: wording lives in the catalog, markup lives on the Rust side. It is bound by `tests/browser_page_i18n_test.rs` (the literals that go to the browser contain no Japanese; it **decides by content, not by location**, so it also works the next time a page is written somewhere else) and `tests/auth_callback_page_locale_test.rs` (looks at the page actually rendered, per locale).

**And a route outside the window breaks easily in the form "nothing is shown when it fails".** The same callback returned a page only on success, and when the user denied consent, the browser's error screen appeared (#1659) — the application side shows an `AppError`, so it is not that nobody can notice, but it creates the asymmetry that **a tidy screen appears only on success**. The fix is "remove the routes that return no answer, using a type": the interpretation of the request is a total `CallbackOutcome` rather than a `Result`, and an exhaustive `match` maps every outcome to a page. For details, see the [OAuth 2.0 authentication specification](../specs/auth/oauth.md#the-callback-page).

**The access key of a menu text (`menu-*`) goes at the end as `(&X)` in every locale.** The inline form (`&Network`) only makes the `&` disappear, and whether the underline appears is left to chance — the menu bar does not show underlines until Alt is pressed, and the owner-drawn popup (fixed to `DT_HIDEPREFIX`) **does not show them even when Alt is pressed**. With `(&N)`, the `&` disappears and `(N)` remains as text, so it is always visible (#1666; when the Issue was filed, 24 en entries used the inline form, and in the English popups there was no on-screen cue for access keys at all). Keep the letter the same across locales (the same operation has the same keystroke after switching languages), and do not duplicate it among the items in the same menu. It is bound by three catalog checks in `src/infrastructure/i18n.rs` and the duplicate check in `components::menu`; having no access key is correct **only for items that cannot be selected** (the allowlist is only `menu-tags-empty`). The labels outside menus follow the same letter rule and are bound by `labels_keep_their_access_key_across_locales`: the same letter as English, a trailing `(&X)` in translations (a following `:` or `...` is allowed), and no bare `&` (write `&&` for a literal one).

**To add a language**, create `assets/i18n/<tag>/nextfiler.ftl` with the canonical tag as the directory name and a one-line `language-self-name`; the Language panel lists the catalogs by it and no other list is edited. For the rest (translation, term list, matching of Windows languages), see [Localization Policy](localization_policy.md) §4.1.

**Strings that are "placed" into a control are responsible for being recreated on a language switch.** A language change takes effect without a restart (`i18n::change_language`), but only the loader is swapped, and **strings already written into controls remain as they are**. An owner-draw control that looks up `fl!` again on every paint follows on the next repaint if left alone, but things that are placed once — `set_text` / `SetWindowTextW` / menu items — must be added to [`LocaleController::reapply`](../../../src/presentation/windows/window_state/locale_controller.rs) (#1667; when the Issue was filed, the status bar was left stale, and right after switching languages only, the menus were in English while the item counts were in Japanese). **This kind of stale paint is fixed the moment the user happens to perform an operation that rewrites that display**, so you cannot notice it by checking while typing in the real application.

### 1.8 Asynchronous processing

- **Do not run file operations on the UI thread.** Submit them to `JobManager` as jobs and run them on a dedicated thread (`JobLane::Exclusive` is handled by the dispatcher in submission order and is serial by default; `JobLane::Concurrent` starts one thread per job).
- **Funnel notifications to the UI into a single custom window message.** Completion and progress are wrapped in `AppMessage` and sent to the main window with `WM_APP_DISPATCH`.
- **Do not use Tokio as an executor.** Use it only to bridge asynchronous APIs (cloud FS HTTP, SFTP, etc.) to the synchronous `FileSystem` contract. The entry point is `block_on_async` in `src/infrastructure/async_utils.rs`, but there are other places that build their own runtime (as of 2026-10; check by grepping for `Builder::new_current_thread` / `new_multi_thread`): `cloud_primitives.rs`, `auth/oauth_token_provider.rs`, the upload/transfer code of each cloud FS (`box_filesystem/writer.rs`, `dropbox_filesystem/writer.rs`, `google_drive_filesystem/writer.rs`, `graph_filesystem.rs`, `s3_filesystem/transfer.rs`, `seafile_filesystem/transfer.rs`, `webdav_filesystem/transfer.rs`), and `sftp_filesystem/` (a dedicated `SftpRuntime`).
- **Write `unsafe impl Send` / `unsafe impl Sync` only when the bound it asserts actually exists.** If all the fields are `Send + Sync`, the automatic derivation is enough, so do not write it (if you do, only the check goes quiet, and no diagnostic appears even if you later add an `Rc` or the like; #2036 / #2044). **Converting a Win32 handle to an integer as `isize` / `AtomicIsize` is not a workaround** — it only makes the automatic derivation pass, it does not make the handle's thread affinity or lifetime safe, and it produces the same state of "silencing only the check" without an `unsafe impl`. You may hold it as an integer only when you have **individually confirmed that the operation performed on that handle from another thread is thread-safe** (`SetEvent` in `DirectoryWatcher`, `PostMessage` in `FileOperationWindowsNotifier`), and you write what is allowed and the lifetime in the type's doc. Do not pass a handle with thread affinity (window ownership, thread-specific DCs, hooks, etc.) either by integer conversion or by `unsafe impl`. When an `unsafe impl` is unavoidable, write the **rationale and the party that requires it** (a bound such as `PreviewBitmap: Send`, or a move into `thread::spawn`) in the `// SAFETY:` comment directly above it, and add one line to the allowlist in `tests/unsafe_send_sync_test.rs`. The same test fails for anything outside the allowlist. The one standing exception to the handle rule is a COM object written with `#[implement]`: windows-rs 0.101 requires every such type to be `Send + Sync` (#3354), so one that holds an `HWND` or a `RefCell` gets an `unsafe impl` whose `SAFETY:` comment names the thread COM calls it on — the impl moves nothing to another thread by itself. Do not assume that thread from the creating apartment alone: the `#[implement]` default is agile (it aggregates the free-threaded marshaler, which hands out the raw pointer within the process and defers to standard marshaling across processes), and where the calls then land depends on the route. #3361 measured one route where it went wrong: the MSAA objects, created on the UI thread's STA and handed out through `LresultFromObject`, were called by out-of-process clients on an RPC worker thread in the neutral apartment, and `Agile = false` moved those calls to the UI thread. **A COM object that touches UI-thread state gets `#[implement(..., Agile = false)]`** unless the calling thread on its actual routes has been measured and written in its `SAFETY:` comment (as for the drop target and the progress sink). The drop source of a drag (`FileDropSource`) holds no UI-thread state and is only called by the drag loop on the UI thread (measured in #3365). The opposite case exists too: the virtual-file data object and its `IStream` (`virtual_data_object.rs`) are agile **on purpose**, because an Explorer drop or paste calls them on an RPC worker thread so that the body download and the wait for the file list stay off the UI thread; their state is all thread-safe, and a test pins that they stay agile (#3365).

For the details of the flow, see the [architecture document](../architecture.md) and [Async message flow](../architecture/async_message_flow.md).

### 1.9 COM initialization

**Initialize COM only with `ComScope` (`src/infrastructure/com_scope.rs`).** On a thread that calls shell APIs, put `let _com = ComScope::new();` at the top, and do not call the initialization API directly. The UI thread has already run `OleInitialize` at startup, so the same single line is enough for a dialog opened from there.

If you write your own guard, you will always get the release condition wrong (in #1592 it had split into four forms, with two kinds of bugs: one that released unconditionally and took away someone else's initialization count, and one that did not release on `S_FALSE`). Initialization follows the convention that a success must be matched by a release, and **even the `S_FALSE` of "already initialized" increments the count**, whereas with `RPC_E_CHANGED_MODE`, where the apartment models conflict, **it was not initialized at all**. `ComScope` is the only implementation that carries this distinction, and `tests/com_initialization_test.rs` forbids direct calls from anywhere else.

`OleInitialize` / `OleUninitialize` are a different pair of APIs and are also a prerequisite for `RegisterDragDrop` (drag and drop), so they cannot be expressed with `ComScope`. The main window handles them symmetrically.

### 1.10 Lifetime of Win32 handles

**When you entrust the lifetime of a `HANDLE` returned by `CreateFileW` to a type, use `windows::core::Owned<HANDLE>`. Do not write your own RAII wrapper.** `Owned::new` is `unsafe` (the caller guarantees that it owns the handle), `Drop` calls `CloseHandle`, and `Deref` lets you pass `*handle` to an API as is. #2182 consolidated the private wrappers of the same shape that were duplicated in `authenticode.rs` and `zone_identifier.rs`. `OwnedHandle` (`HANDLE`) and `DeviceInfoSet` (`HDEVINFO`), which remained in `device_eject.rs`, were also moved to `Owned` in #2711.

Resources other than `HANDLE` (such as the context of `CryptCATAdminAcquireContext2`) have a separate release API, and if a `Free` implementation exists they can also be expressed with `Owned<T>`. If there is none, they stay as the wrapper inside that module (`CatAdminHandle`, etc.). Existing manual `CloseHandle` calls are left alone because their behavior does not change, and are moved to `Owned` when you touch them. Examples of the places that remain (confirm the complete list by grepping for `CloseHandle`): `local_filesystem/crud.rs` / `link.rs`, `directory_watcher.rs`, `process_launch.rs`, `process_exit_wait.rs`, `everything_search/coverage.rs`.

---

## 2. Git workflow

- **Operations**: Use the standard `git` command.
- **Branches**: Do not commit directly to `main`; create a working branch and merge through a PR.
- **Commits**: Accumulate local commits at each break in the work.
- **Syncing**: Do not `push` per commit; push everything at once when the implementation reaches a good stopping point and you open the PR.
- **Quality assurance**: Run `cargo check` after every change, and run the CI set before opening a PR (→ [3. CI workflow](#3-ci-workflow)).
- **Line endings**: The working tree is **pinned to LF** by [`.gitattributes`](../../../.gitattributes) (`* text=auto eol=lf`, #2039). On a machine with `core.autocrlf=true`, without this declaration the working tree is expanded with CRLF on every line, and the scanning tests that read our own sources no longer match patterns that assume LF — the form where **only the machine with a CRLF checkout turns red** while a machine with an LF checkout stays green. A new worktree has LF from checkout time, but **a checkout made before the declaration is not rewritten**, so run the following once on a clean tree to re-expand it (`git checkout -- .` considers the contents identical and does not rewrite them).

  ```powershell
  git rm -r --cached -q . ; git checkout HEAD -- .
  ```

### 2.1 Language of records

Write commit messages, PRs (titles, bodies, review comments and replies) and Issues (titles, bodies, comments) **in English** (#2597; for the scope and background, see [English Migration Policy](english_policy.md) §1 and §3.4).

- Terms follow the [glossary](../glossary.md), and on-screen wording is quoted as the English catalog shows it (*View > Layout > Folder Bar*; policy §4.4). Japanese may be written as is only when the Japanese itself is the subject — values of the ja catalog, Japanese test data, quotations from logs.
- Japanese commits, PRs and Issues from before #2597 are not rewritten (policy §3.2). Referencing them as `#1234` is fine, but write what was decided or what happened in English in the body so that the reader does not need to open the referenced item.

### 2.2 Commit messages

```text
<type>(#<issue>): <summary>

<body: why the change is needed and what it decides, wrapped at 72 columns>

Co-Authored-By: ...
```

- **Subject**: `<type>(#<issue>): <summary>`. Only a change that has no Issue uses `<type>: <summary>`. `<summary>` is in the imperative mood, starts with a lowercase letter, and has no trailing period (example: `fix(#1164): reject a copy to a cloud root picked in the tree before queuing`).
- **`<type>`** is exactly one of the following.

  | type | Use when |
  | --- | --- |
  | `feat` | Adding a feature or extending an existing one |
  | `fix` | Fixing a defect |
  | `docs` | Changing documents only |
  | `perf` | Improving performance without changing behavior |
  | `refactor` | Changing structure without changing behavior or performance |
  | `test` | Changing tests only |
  | `build` | Build, dependencies, packaging, CI |
  | `chore` | Maintenance that fits none of the above |

- **Body**: what changed can be read from the diff, so write **why** you did it and what you decided. You may omit it if the subject is enough.
- Put trailers (`Co-Authored-By:` and the like) after the body, separated by a blank line.

### 2.3 Pull requests

- **Title**: Write it in the same format as the subject in [2.2](#22-commit-messages). It enters `main` by squash merge. By the repository settings (`squash_merge_commit_title = COMMIT_OR_PR_TITLE` and `squash_merge_commit_message = COMMIT_MESSAGES`), the subject of the commit left on `main` is the PR title — **for a PR with only one commit, the subject of that commit** — and the body is not the PR body but **the messages of the individual commits concatenated** (in both cases GitHub appends ` (#<PR number>)` to the end of the subject). Fixing only the PR title does not fix the record on `main`, so write the commits on the branch according to 2.2 as well.
- **Body**: Follow the sections of [`.github/pull_request_template.md`](../../../.github/pull_request_template.md) (Summary / Related issue / Tests / Checklist). Write `Closes #<issue>` for an Issue the PR resolves, and `Refs #<issue>` for an Issue that is merely related (including a parent Issue).
- **Review**: Both comments and replies are in English.

### 2.4 Issues

- **Title**: What will change, in one line. For a defect, write the symptom you can see, not a guess at the cause.
- **Body**: Write the background, the work and the completion criteria. When filing from the web, use the templates in [`.github/ISSUE_TEMPLATE/`](../../../.github/ISSUE_TEMPLATE/). `gh issue create --body` does not go through the templates, but write in English there too.
- **Labels**: Attach exactly one applicable `type:*` (`feature` / `bug` / `test` / `refactor` / `research`), and add `feature:*` if there is a related feature. Attach `documentation` to an Issue that is only about documents.

---

## 3. CI workflow

Quality is checked in two stages.

- **On every change**: Run `cargo check` and confirm that compilation is not broken.
- **Before opening a PR**: Run the following in order, and make all of them pass.

```powershell
cargo fmt           # Format
cargo check         # Check compilation
cargo clippy --all-targets -- -D warnings  # Lint (including test code, treating warnings as errors)
cargo test          # Run tests
cargo test --test publishing_test -- --include-ignored  # Maintainer only: search for personal values
```

The last step needs a file outside the repository and fails without it; `cargo test` shows the search as `ignored`. A contributor without the file skips this step (→ [Personal values](publishing.md#personal-values)). It reads the working tree, so before a push run it with every change committed and `git status --porcelain` empty.

`cargo test` needs much more memory than the other steps. When the library is built, the integration test crates start compiling and linking together, as many at a time as the job limit allows (the core count by default), and each one reserves memory (commit charge) for the library and its dependencies. If the machine runs out of commit charge — more likely when several builds run at the same time — rustc cannot map the files and the build stops with errors that look like broken files. The sure sign is `error[E0786]: found invalid metadata files` with `failed to mmap` and `os error 1455` (the paging file is too small), or the commit charge measured near its limit (Task Manager, Performance, Memory: "Committed") while the step runs. With that sign, the files are not broken and the code is not at fault: rerun the step when fewer builds are running, or with fewer jobs than the default (for example `cargo test -j 8` on a 20-core machine). ``crate `X` required to be available in rlib format, but was not found`` and an internal compiler error came with the shortage too, but on their own they are only a clue: rustc prints the same rlib message when the file cannot be read for any reason, so if it comes back on a rerun with few builds running, look at the file itself (`cargo clean -p X`, access rights, antivirus). The `test` profile in `Cargo.toml` keeps line tables only for the same reason (#3421).

There is no CI workflow on GitHub (#2992): nothing runs these steps on push or on a PR, so running them locally before you push is the only quality gate. GitHub Actions is not used for releases either: they are built and uploaded by hand with scripts (→ [Release procedure](release.md)).

---

## 4. Testing strategy

| Layer          | Test type      | Notes                                             |
| -------------- | -------------- | ------------------------------------------------- |
| Domain         | Unit tests | Run with `cargo test`; no mocks needed                   |
| Application    | Unit tests | Use `MockFileSystem`                           |
| Infrastructure | Integration tests | Tests with real file operations using the `tempfile` crate |
| Presentation   | Unit tests plus manual checks | State transitions, command handling, drawing calculations and the like are bound with `#[test]`. The look and feel in a real window is checked manually |

### Test-related files

| File                                       | Contents                                      |
| ---------------------------------------------- | ----------------------------------------- |
| `src/tests/mocks.rs` (`src/tests/mocks/`)      | Mock definitions for tests (`MockFileSystem`, `MockArchiveProvider`, etc.) |
| `src/application/job_manager_test.rs`          | Unit tests for `JobManager`             |
| `src/presentation/command_handler/tests.rs`    | Tests for the command handler                  |
| `src/infrastructure/local_filesystem/tests.rs` | Integration tests for the local FS                  |
| `tests/window_state_test.rs`                   | Tests for window state                    |
| `src/tests/modal_pump.rs`                      | A helper that runs the post → dispatch of a modal dialog without a window (#1942) |
| `src/tests/crash_report.rs`                    | Crash capture for the `--lib` test binary (#3087), see below |

**When `cargo test --lib` dies with an exception code** (for example `0xc0000005, STATUS_ACCESS_VIOLATION`) and prints no `FAILED` line, look for the line that starts with `*** unhandled exception` in its output. That line gives the exception code, the raw address and the thread id. The `*** in` line after it gives the fault address as `module+offset` and the name of the faulting thread. An address in a module that has been unloaded since reads `unloaded module.dll+offset (unverified)`: code that COM unloaded while a shell call was still in it looks like this (#3176). The name comes from the loader's unload trace. The trace is read without the loader's lock, so a slot caught mid-update can name the wrong DLL. Treat the name as a candidate, and check it against the dump's unloaded-module list when there is a dump. A fault on a test thread names the test. A fault on a thread that a test or a library started gives that thread's name, or `?`. In that case, read the thread stacks in the dump. A minidump is written to `crash-dumps\` next to the test binary; the next line gives its path. A second copy of the test binary writes it from outside the crashing process, because a process that dumps itself can wait forever on a lock held by a thread the dump suspended (#3136). That copy starts with every run of the binary, before any test, and ends with it: starting it after the fault needs the process heap, and can need the loader lock, and it hung when another thread held the one it needed (#3413). An idle second `nextfiler-<hash>.exe` next to a running test binary is this copy. The faulting thread's context in the dump is the one at the fault, but the other threads keep running until that copy starts to write it, so their stacks are from slightly later. If the copy could not be started, has ended, or does not finish within 60 seconds, the line reads `*** minidump failed` with the reason, and the process still exits. If the process has not ended 90 seconds after the crash, the copy ends it with the exception code. If every test finishes while the dump is being written, the dump line is missing, but a `*** exiting with` line follows and the run still exits with the exception code. The dump contains the thread list, the faulting thread's context and the unloaded-module list, and can be opened in WinDbg or Visual Studio. This capture is compiled into the library test binary only. A crash in an integration-test binary still leaves only the Windows Error Reporting entry: event 1000 in the Application log, which records the faulting module and offset.

**A run that dies with no `*** minidump` line** is one of these (#3413): the tests finished first (the `*** exiting with` line is there); only first-chance lines are there, so the fault was caught inside a shell or COM call that ended the process itself (next paragraph); there is a `*** unhandled exception` line but neither a dump line nor an exiting line, so the report itself got stuck and the copy ended the process after 90 seconds (look in `crash-dumps\` anyway, the dump may be complete); or there is no `***` line at all, so the process ended in a way no handler sees, such as a fail-fast (`0xc0000409`, which a Rust `abort` also gives) or a kill from outside. For the last one, look at event 1000 in the Application log. Heap corruption that Windows detects (`0xc0000374`) does leave all three lines, but its address is where `ntdll.dll` noticed the damage, not where it was done. When two threads fault at once, each prints its `*** unhandled exception` and `*** in` lines, and one dump covers both. `*** the crash report itself faulted` means the reporting thread faulted again; the dump is still written, and the `*** in` line may be missing.

An access violation is also reported **first-chance**, before any frame handles it: a `*** first-chance exception` line with the same fields, then the same `*** in` line. A fault inside a shell or COM call can be caught by that call, which then ends the process with the same code without the unhandled-exception filter running. Such a run leaves only these two lines, with no `*** unhandled exception` line and no dump (#3176). A first-chance line can also come from a fault that is handled and harmless, so a run that passes may print one. A normal full run prints none. At most four are printed per run, handled ones included, so four harmless ones early in a run would hide the line of a later crash.

**A test thread has no COM apartment of its own.** While some other thread keeps the process MTA alive, a COM call on such a thread runs in that MTA, and it crashes inside `combase.dll` when the MTA goes away in the middle of the call. `ItemListView` raises UI Automation events from the moment its window is created, so in the test build each view holds a `ComScope` for as long as it exists (#3408); a test that creates one needs nothing extra. The product is not affected: it creates views only on the UI thread, which `ui_thread::init` makes an STA. Do not work around a crash like this by keeping the process MTA alive for the whole run, because that hides a missing `ComScope` (#3135).

Tests run **on Windows only**. Tests that depend on the Win32 API do not even compile on other platforms, so this constraint is intentional. For how to choose a test type, how to use `MockFileSystem` and the details of the Windows-only constraint, see the [Testing Strategy Guide](testing_strategy.md).

---

## 5. Related documents

| Document | Contents |
| --- | --- |
| [Architecture](../architecture.md) | Responsibilities of the four layers, the module inventory, and the flow of asynchronous file operations (the `JobManager` lanes and `WM_APP_DISPATCH`) |
| [Async message flow](../architecture/async_message_flow.md) | The conventions for carrying `AppMessage` |
| [Error handling](../architecture/error_handling.md) | The definition of `AppError` and the propagation patterns |
| [Testing Strategy Guide](testing_strategy.md) | How to choose among test types, and the Windows-only constraint |
| [Archive providers](archive_providers.md) | The list of supported formats and how to add a new one (`ArchiveProvider` / `ArchiveSchemeProvider`) |
| [File system requirements](filesystem_requirements.md) | How to choose the foundation and the minimum requirements when adding a new file system |
| [Settings schema migration](config_migration.md) | Versioning and migration of `config.toml` |
| [Key bindings implementation guide](keybindings_guide.md) | The binding table `BINDINGS` and how to add a key |
