# Testing Strategy Guide

## Choosing a test type

### Unit tests (`#[cfg(test)]` inside `src/`)

**Target:** business logic in the domain and application layers

Inject `MockFileSystem` as the dependency and verify only the logic, without any external I/O.

`JobManager::new(notifier)` receives only the sink for completion notifications (`FileOperationNotifier`). Submit a job with `request_*`,
wait for its completion notification with `CapturingFileOperationNotifier::wait_for_completion`, and then verify the `MockFileSystem` call history and the notifications
(an abridged version of `test_request_create_dir` in `src/application/job_manager_test/basic_ops_tests.rs`).

```rust
use crate::tests::mocks::{CallLog, CapturingFileOperationNotifier, MockFileSystem};

#[test]
fn test_request_create_dir() {
    let fs = Arc::new(MockFileSystem::new(vec![]));
    let notifier = Arc::new(CapturingFileOperationNotifier::new());
    let service = JobManager::new(notifier.clone());

    service.request_create_dir(
        PathBuf::from("C:\\test"),
        "new_dir".to_string(),
        fs.clone(),
        None,
    );
    notifier.wait_for_completion(file_op::CREATE_DIR);

    let calls = fs.get_calls();
    assert!(matches!(&calls[0], CallLog::CreateDir(..)));
    let completions = notifier.completions.lock().unwrap();
    assert!(completions[0].1.is_ok());
}
```

**When to write them:** error-handling branches, boundary values, the normal and abnormal paths of a use case

**When not to write them:** checking how a Win32 API behaves, checking file system side effects

---

### Infrastructure tests (using `tempfile`)

**Target:** implementations in the infrastructure layer such as `LocalFileSystem`

Create a temporary directory with `tempfile::tempdir()` and verify the results of Win32 API calls through real file system operations.

**Where to put them:** tests of individual behavior go in `#[cfg(test)]` inside `src/`, next to the code under test
(`src/infrastructure/local_filesystem/tests.rs`, and also `abnormal_name_tests.rs` / `long_path_tests.rs` / `reparse_point_tests.rs` and so on).
What goes in `tests/` is mainly the confirmation that the public API alone can drive things from outside the crate (`tests/local_filesystem_test.rs`, #713), and
the tests that scan the source or the repository to pin conventions (see "Tests that read their own source" below).

```rust
use tempfile::tempdir;
use nextfiler::infrastructure::local_filesystem::LocalFileSystem;

#[test]
fn test_create_dir_creates_directory() {
    let dir = tempdir().unwrap();
    let fs = LocalFileSystem::new();
    fs.create_dir(dir.path(), "new_dir", None).unwrap();
    assert!(dir.path().join("new_dir").is_dir());
}
```

Using `LocalFileSystem` requires COM initialization. Initialization is consolidated in `ComScope`, so
do not write your own guard; put one line at the top of the test:

```rust
let _com = ComScope::new();
```

#### Put the paths you pass to the code under test inside a directory the test owns

Do not create temporary files with `tempfile::NamedTempFile::new()`. `Drop` removes **only that one
file**, and since it sits directly under `%TEMP%`, anything the code under test writes next to it under another name
is owned by nobody and stays behind. In fact the siblings of `ConfigRepository` (`<path>.bak` / `.bak.tmp` /
`.invalid`) had been piling up, six per `cargo test` run (#1708). **The test does not turn red**,
so no number of green runs makes you notice.

Whether the code you pass the path to writes siblings is not visible from the passing side, so write it in the same form even for code that does not create them now:

```rust
use nextfiler::tests::temp_files::{TempConfig, TempFile};

let dict = TempFile::with_contents("migemo-dict.txt", b"\xe3\x81\x8b\tka\n");
let config = TempConfig::new(); // An empty config.toml in a temporary directory + ConfigRepository
```

`tests/temp_file_ownership_test.rs` pins this with a scan (no exclusions). `NamedTempFile::new_in(dir)`,
where the caller decides the destination, is out of scope — production code's atomic writes may use this form.

**When to write them:** checking operations that depend on Win32 APIs (creating, deleting and copying files, changing attributes)

**When not to write them:** verifying branches of business logic (do that with unit tests)

---

### Integration tests (connecting to external services)

**Target:** integration with external services such as SFTP / S3 / WebDAV / Seafile / FTP

Live tests that need a connection to a real server go next to the code under test, in
`src/infrastructure/{sftp,s3,webdav,seafile,ftp}_filesystem/live_server_test.rs`, and are excluded from CI with `#[ignore]`.
How to run them (`cargo test --lib <module>::live_server_test -- --ignored`) and the server each one expects are in the module doc at the top of each file.
`tests/smb_integration_test.rs` is a test that uses `MockFileSystem` and makes no real connection.

**When to write them:** checking connectivity to an external service, end-to-end verification

**When not to write them:** processing that completes locally

---

### Tests that need a second local volume

**Target:** behavior that differs across a volume boundary (for example the ACL of a copy / move
across two local NTFS volumes, #1589)

These tests are enabled by the environment variable `NEXTFILER_TEST_SECOND_VOLUME`, set to a folder
on a second volume. `tools/mount_test_volume.ps1` creates a VHDX, attaches it as `V:` and prints the
value to use (one UAC prompt). The VHDX detaches at reboot. **A permanent environment variable is
deliberately not set**: once the volume is gone, every later run (and CI) would fail.

- Unset: the tests are skipped. Set but unusable (a missing path, or the same volume as the system
  temp folder): the tests fail, so a typo does not turn into a silent skip.
- CI always skips them.
- The same-volume control tests and the validation test
  `second_volume_validation_rejects_the_same_volume_and_a_missing_path` always run, so the suite does
  not go green on skips alone.

```powershell
$env:NEXTFILER_TEST_SECOND_VOLUME = 'V:\nextfiler-test'; cargo test --lib acl_tests
```

When launched from an MSIX-packaged app (such as the Claude desktop app), writes to `%LOCALAPPDATA%`
are redirected to a package-specific location, so the VHDX is placed in `%USERPROFILE%\nextfiler-test`
(the script's default).

---

### Launching the app for verification with a separate user data folder

**Purpose:** a verification launch must not read, refresh or delete the sign-in data of the usual
`%APPDATA%\nextfiler`. Set `NEXTFILER_USER_DATA_DIR` for that launch only (rules:
`docs/dev/specs/auth/credentials.md` §2).

```powershell
$env:NEXTFILER_USER_DATA_DIR = 'C:\tmp\nf-verify-a'
Start-Process <path-to-nextfiler.exe>
Remove-Item Env:NEXTFILER_USER_DATA_DIR
```

Set it in the launching shell and remove it afterwards, so it reaches only the child process.

- The value must be an absolute path. An empty, relative or uncreatable value stops the launch
  (see the log or standard error); it never falls back to the usual folder.
- Confirm the window title is `NextFiler — user data: <path>` and the log shows the folder and its
  identifier. A title without the suffix means the usual folder is in use.
- Launches with different folders run at the same time (the pipe and token mutex names carry the
  folder identifier); launches with the same folder forward to one window. But they must be
  **different executables in different folders** (a worktree's `target\debug` is): the files next
  to the executable (`config.toml`, tags) are shared, so a second launch of the same executable
  folder on another data folder stops with a message box and a log line.
- **Do not copy token files from the usual folder.** A refresh rotates the refresh token, which
  makes the copy left in the usual folder unusable. Sign in again with a test account instead.
- An executable built before this change does not read the variable and is not protected.
- HKCU registrations are not redirected. Do not turn on the startup entry or the Explorer verbs
  from a verification launch. The jump list cannot be avoided: the app refreshes it on its own, and
  its items start the executable **without** the variable, so a launch from the jump list uses the
  usual folder.
- The variable is inherited by every process the launch starts (a terminal opened from it, for
  example), so NextFiler started from there also uses the separate folder.

---

## How to use MockFileSystem

It is defined in `src/tests/mocks/file_system_mock.rs`.

### Basic construction

```rust
// Initialize by declaring the paths that exist
let fs = MockFileSystem::new(vec!["C:\\foo", "C:\\foo\\bar.txt"]);
```

### Verifying the call history

```rust
let calls = fs.get_calls();
assert!(calls.contains(&CallLog::ListDirectory(PathBuf::from("C:\\foo"))));
```

### Injecting errors

```rust
// Make every operation fail
fs.set_should_fail(true);

// Make only operations on a specific path fail
fs.set_error(PathBuf::from("C:\\locked.txt"), "Access denied".to_string());
```

### Setting and getting file contents

```rust
// Set the data to be read
fs.set_read_data(PathBuf::from("C:\\file.txt"), b"hello".to_vec());

// Get the data that was written
let written = fs.get_write_data(&PathBuf::from("C:\\out.txt"));
```

### Customizing directory listings

```rust
let items = vec![FileItem::new("child.txt", ...)];
fs.set_directory_listing(PathBuf::from("C:\\dir"), items);
```

### A read-only file system

`MockReadOnlyFs`, whose `as_writable()` and `as_compressible()` return `None`, lets you test paths that do not support writing:

```rust
let fs = MockReadOnlyFs(MockFileSystem::new(vec!["C:\\foo"]));
```

### Extending MockFileSystem

When you add a method to the `FileSystem` trait, extend the mock with the following steps:

1. Add a new variant to the `CallLog` enum
2. Implement the method in the `impl FileSystem` of `MockFileSystem` and record it in `CallLog`
3. If you added it to `WritableFileSystem` or `CompressibleFileSystem`, add it to the corresponding `impl` block

---

## Test helpers (`src/tests/`)

`nextfiler::tests` is public without any cfg, so it can be used from the lib's unit tests and from the integration tests in `tests/`.

| Module | Purpose |
| --- | --- |
| `mocks` (`mocks/`) | `MockFileSystem` and other mocks for tests |
| `temp_files` | Create the temporary files passed to the code under test in a form that can be reclaimed together with their siblings (`TempFile` / `TempConfig`, #1708) |
| `wait` | The common limit and polling for waiting on asynchronous results (#1689) |
| `i18n` | i18n initialization for tests (`init_i18n`, #2404) |
| `recycle_bin` | Reclaiming items sent to the real Recycle Bin (`temp_dir()`, #1786) |
| `source` (`source_of!`) | Read your own source with line endings normalized to LF (#2039) |
| `abnormal_names` | Build material for abnormal names (trailing periods and spaces, reserved device names) (#1706) |
| `long_paths` | Build material for paths longer than `MAX_PATH` (#1327) |
| `links` | Build material for junctions and symbolic links (#1402 / #1516) |
| `zip_fixtures` | Generate ZIPs without the UTF-8 flag (CP932 entry names) |
| `modal_pump` | Run a modal's "post → dispatch" synchronously without a window (#1942) |
| `crash_report` (`--lib` test binary only) | Name the faulting test and write a minidump when a native fault kills the test binary (#3087, see [Developer Guide §4](guide.md#4-testing-strategy)) |

---

## Waiting for asynchronous results

When you wait for a result that a worker thread returns (a job completion notification, a channel send, a watcher coming up),
**poll at an observation point instead of using a fixed `sleep`** (#1076 / #1143). For the limit on that wait, use the common value in
`nextfiler::tests::wait` (#1689).

```rust
// Wait for the completion notification (a method of the notifier mock)
notifier.wait_for_completion(file_op::HASH_FILES);

// Wait for an arbitrary condition
crate::tests::wait::until(|| !asked.lock().unwrap().is_empty(), "resolution request from a background job");

// The limit for receiving on a channel
rx.recv_timeout(crate::tests::wait::ASYNC_RESULT_TIMEOUT).expect("the result should arrive");
```

**The limit is not a "speed check".** It exists only so that, when something is broken (the notification is never issued, the thread is never woken),
the test does not wait forever, so **it must not be set short**. Measured on a 20-core machine, the time until a completion notification arrived was
at most 92ms with no load, stretched to 2.3s when the CPU was saturated, and under still more load
**exceeded 5 seconds and the test actually failed** (the set of failing tests changed from run to run, and it was always green when run alone).

**A negative check that looks for something "not coming" is different.** A form that expects
`Err(Timeout)` from `recv_timeout(Duration::from_millis(200))` has the wait time itself as the content of the check, so do not lengthen it.

`tests/test_wait_budget_test.rs` ensures with a scan that no literal in seconds is hard-coded as a deadline.

---

## Tests that look at i18n text

The conventions for both the lib's unit tests (inside `src/`) and the integration tests (`tests/`) (#2656). An integration test is a
separate binary with a separate loader, but `nextfiler::tests` is public without any cfg, so the same helper can be called as
`nextfiler::tests::i18n::init_i18n()`.

An uninitialized `fl!` **returns the message key as is**. A test that looks at a registered name, the insertion of a count or the contents of a translated string
calls `crate::tests::i18n::init_i18n()` at the top (#2404). If it does not, the test passes only in the order in which
other tests in the same test binary happened to initialize first — an execution-order dependency — and fails when run alone
(#2401).

- **Do not call `i18n::init` directly.** The language argument and the postconditions vary, so it is consolidated in one place.
  `tests/test_i18n_init_test.rs` pins this with a scan.
- **Initialize before the first `fl!` / `tr`.** If a concurrent test initializes between the expected value and the product's own resolution,
  only one side becomes the translated string (#2652). Call it directly in the body, or call a function in the same file that does the initialization
  (such as `setup()`; any number of wrapping levels is fine). `tests/i18n_test_init_order_test.rs` pins this.
- **Do not switch the locale.** There is one loader per process, and it spills over into other tests running concurrently.
  Read the per-language values directly from the ftl (`ftl_message` in `layout_constants.rs`).
  The exception is an integration test that checks `change_language` itself, which **has exactly one `#[test]` per file**
  so that it has the process to itself (each integration test file is a separate process). The count is
  pinned by `tests/i18n_test_init_order_test.rs`, and this file is excluded from the initialization-order check.
- **Do not hard-code keys in expected values.** Build the expected values with `fl!` / `i18n::tr` / `i18n::resolved_like`
  (`tests/i18n_key_expectation_test.rs`).
- **Tests that fail when run alone can be found with `tools/audit_test_isolation.ps1`.** It is a manual audit that runs the lib tests
  one at a time, each in its own process (not run in CI; when introduced, all of about 9,500 tests at 20 in parallel took just under 2 minutes). The execution-order dependency of #2401 can be
  detected with it.

---

## Tests that read their own source

Tests that pin "how things are written" (cutting out a function body and looking for forbidden words, checking that a definition does not exist outside a macro)
read their own source with `include_str!`. **Do not write `include_str!("<own file>.rs")` directly;
go through `crate::source_of!`** (#2039).

```rust
let source = crate::source_of!("job_list.rs");   // A String. Line endings are normalized to LF
let body = &source[start..];
let end = body.find("\n}\n").expect("end of the body not found");
```

`include_str!` passes the bytes as they are, so on a machine whose working tree is CRLF, a pattern that contains an LF such as `"\n}\n"` matches nothing.
What fails then is the `expect`, not the thing under inspection, which makes a red of the kind
"you can tell something is broken but not why". Moreover, a machine whose checkout is LF stays green,
so **only the machine with a CRLF checkout turns red** (two tests of #2019 got into main in this form, passing the GitHub CI that existed then).
The working tree itself is pinned to LF by `.gitattributes` (→ [Developer Guide 2. Git workflow](guide.md#2-git-workflow)), but
it does not take effect for a checkout made before the declaration or for a new file an editor created with CRLF, so the reading side normalizes as well.

`tests/source_reading_eol_test.rs` ensures with a scan that nothing reads `include_str!("….rs")` directly.
That `source_of!` actually normalizes CRLF is measured by a unit test that reads a fixture kept as CRLF
(`src/tests/fixtures/crlf_sample.txt`, `-text` in `.gitattributes`) —
once the working tree is uniformly LF, without this one test the result stays green forever even if you delete the normalization.

Scans that read the whole repository and pin "how things are written" go in the integration tests in `tests/`
(`rust_files` / `lex` in `tests/common/mod.rs`). `tests/temp_file_ownership_test.rs` (#1708;
"the paths passed to the code under test" above) and `tests/archive_source_open_scan_test.rs` (#2122; checks only non-test lines,
with the targets derived by glob, so that the archive reading path does not go back to a bare `File::open`) are of that kind, and
they have, separately from the scan body, tests that fix **detecting the forbidden form** and **not detecting the allowed form** with constructed inputs
(the scan body asserts only "zero violations", so it would pass green even if the way the marker is built were broken).

---

## Time zone and code page

Tests run on one machine only: the development machine, in JST (UTC+9, no DST) with ANSI code page 932.
A CI runner in UTC with ACP 1252 also ran them until #2992 (though nothing read its result after #1209);
it caught one test that hard-coded a JST wall clock (#1171). **A second environment cannot be had locally**: chrono's `Local` on Windows reads
`GetTimeZoneInformationForYear` and ignores the `TZ` variable, libunrar and the OS property handlers use
Win32 as well, so another zone needs the system-wide `tzutil /s` (it changes the clock of the user and of
every parallel session), and another ACP needs a reboot. What keeps a test independent of the zone and
the code page is therefore how it is written. Use one of these four forms:

| Form | When | Example |
| --- | --- | --- |
| **Round trip through `Local`** | A local wall clock goes in and the display side turns it back into local time | Build the input in local time and compare the wall clock after `DateTime<Local>::from(..)` (`zip_utils::test_zip_datetime_conversion`, the `dos_time` / cab / lzh / zip provider tests) |
| **Assert the absolute instant** | The source is an absolute instant (a fixture, an epoch value, a UTC field) | Compare in UTC, never as a local wall clock (`rar_provider::list_entries_restores_the_stored_instant_from_local_dos_time`) |
| **Inject the time zone** | The code branches on DST (a skipped or repeated hour) | Make the function generic over `Tz: TimeZone`, keep a `Local` entry point for production, and pass a test zone with DST (`dos_time::resolve_in_time_zone`, `timestamp_shift::TimestampShift::apply_at`, `search_query::start_of_day_in` with `midnight_dst_zone`) |
| **Pass the code page** | The result depends on the ANSI code page | Take the code page as an argument and test several values instead of calling `GetACP` (`code_page::encode`, `TextEncoding::from_ansi_codepage`, `zip_utils::password_candidates`) |

Rules that follow from it:

- **Never hard-code a wall clock derived from an absolute instant** (#1171). `1985-01-01 09:00:00` from a
  fixture stored as 00:00 UTC is right only in JST; nothing on this machine would turn it red.
- **JST has no DST, so a DST branch reached through `Local` is never executed.** Code that resolves a wall
  clock (00:00 of a date, a shifted time) needs the injected form, or the branch stays untested (#2994:
  `after:` / `before:` silently dropped on a day whose midnight DST skips). **When the code computes
  where a period starts** (as `start_of_day_in` does), make the test zone's gap open off that hour —
  Windows records Chile's switch at 23:59:59.999, and a gap that starts at exactly 00:00 cannot tell
  "00:00 on the old offset" from the real switch instant. Code that only shifts a nonexistent wall
  clock forward (`dos_time`, `timestamp_shift`) is fine with a gap on the hour.
- **A test that branches on the machine's ACP exercises one branch here** (the 932 one). Keep such a test
  for the end-to-end route, and pin the conversion itself with the code page passed as an argument, so
  every code page is covered regardless of the machine (the rar and zip key tests that read `GetACP` sit
  on top of `code_page::encode` / `zip_utils::password_bytes`, which are tested with explicit code pages).

---

## Windows-only constraint on Win32 API tests

Tests run on Windows only (there is no GitHub CI; they are run locally).

The whole crate is Windows-only and does not even compile on other platforms, so this constraint is intentional.

**Checklist for tests that use the Win32 API:**
- Follow the conventions of "Infrastructure tests" above for where to put them (`#[cfg(test)]` inside `src/` next to the code under test; checks through the public API and scans go in `tests/`)
- **Mark a test that executes a shell verb (`IContextMenu::InvokeCommand`) with `#[ignore]`** (#2683). The Recycle Bin's `undelete` / `delete` show the shell's progress window on the developer's screen, and there is no way to suppress it. `tests/shell_verb_test_ignored_test.rs` forbids a non-`#[ignore]` test that contains a call to a function that reaches a verb
- If you need a `use windows::...` import, check `dev-dependencies` in `Cargo.toml`
- When you use COM, put `let _com = ComScope::new();` at the top of each test function (do not call the initialization API directly)
- Create a temporary **directory** with `tempfile`, and put the paths you pass to the code under test inside it (do not use `NamedTempFile::new()`, #1708)
- **Create material that could be sent to the Recycle Bin under `nextfiler::tests::recycle_bin::temp_dir()`** (#1786 / #1920 / #1929 / #1935). With a plain `tempfile::tempdir()`, both the items you sent and **the items sent inside the code under test** (such as the source deletion of a cross-FS move) stay in the real Recycle Bin. **This leak does not turn the test red**, so you only notice when someone looks into the Recycle Bin. When in doubt, you may choose `recycle_bin::temp_dir()` (the cost is one enumeration proportional to the number of items in the Recycle Bin)
  - Reclamation has three stages (#1935). `Recycled` clears what the test itself sent, and `SweptTempDir` clears what was sent inside the code under test, both on `Drop`. **`Drop` does not reach a run where the whole process went down**, so `temp_dir()` cleans up, once per process, the temporary directories in `%TEMP%` left by "runs that are no longer running", Recycle Bin entries included
  - Reclamation **does not go through the shell's `undelete` verb** (#1922). Instead of returning items to their original location, it directly deletes the `$I` that pairs with the `$R` — because a verb registers with the progress aggregation ("N actions in progress") and there is no way to suppress that. The `IFileOperation` side (copy/move/delete) is suppressed with `FOF_SILENT`, so **when you add a test that hits the real shell, check that it uses a route where the UI can be suppressed**
  - What could not be reclaimed is printed to standard error with `[recycle-bin-residue]` attached. **If this marker appears in the output of `cargo test`, leftovers remain in the Recycle Bin or `%TEMP%`** (the test does not turn red)
  - **A `$I` that could not be deleted is written down and picked up again by the next run** (#1969). When the paired `$I` could not be deleted after the `$R` was deleted (another process has it open without delete sharing), that orphaned `$I` **appears in no enumeration**, so the only way to pick it up is to name it on the spot. The place it is written down is a marked directory in `%TEMP%` (created only by a run that failed), and `reap_orphans` of the next run picks it up as is and deletes it again, and once the record is empty, the place is cleaned up too
  - **Reclamation is needed even when the test restores by itself** (#1964). A restore (the `undelete` verb) deletes only the `$R`, and the paired `$I` stays in the Recycle Bin — Explorer's "Undo" behaves the same, this being Windows behavior. **An orphaned `$I` does not appear in the shell's enumeration**, so it appears neither in the sweep of `SweptTempDir` nor in the user's Recycle Bin, and since `SHQueryRecycleBin` does not count it, neither the automatic deletion at the capacity limit nor "Empty Recycle Bin" is effective. Only `Recycled`, which holds the `$R` path, can find the pair, so **keep restored items as targets of the guard's reclamation too** (even a test that calls `restore_items` itself does not let go of the guard. However, such a test that hits a verb is a manual run with `#[ignore]` under the convention above (#2683))

---

## Flow for deciding whether to write a test

```
You wrote new code
        │
        ├─ Logic in the domain / application layer?
        │         └─ Yes → write a unit test (using MockFileSystem)
        │
        ├─ An infrastructure implementation that calls the Win32 API directly?
        │         └─ Yes → write an infrastructure test (using tempfile)
        │
        ├─ Integration with an external service (SFTP / S3 / WebDAV, etc.)?
        │         └─ Yes → write a live test (normal CI skips it with #[ignore])
        │
        └─ UI (presentation)?
                  ├─ State transitions, command handling, etc. → write a unit test
                  │    (a modal can be run without a window with src/tests/modal_pump.rs)
                  └─ Look and feel in a real window → manual check
```
