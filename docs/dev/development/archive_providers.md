# Archive Providers — Architecture and Guide to Adding One

## Architecture overview

NextFiler can navigate an archive file just like a directory.
This is achieved with a provider pattern centered on the `ArchiveProvider` trait.

### Layer structure

```text
Domain
  ArchiveProvider (trait)          src/domain/archive_provider.rs
  ArchiveEntry (struct)
  ArchiveFileSystemFactory (trait)
  ArchiveEditor (trait)            The entry point for editing inside an archive (#1477; currently only ZIP has one)
  ArchiveEditPlan (struct)         The edits made in one rewrite (delete, rename, duplicate, change timestamps, add)
  ArchiveAddition (struct)         One entry to add
  ArchiveAddSource (enum)          The contents of an entry to add (temporary file, empty, folder)

Infrastructure
  ArchiveFileSystem                src/infrastructure/archive_filesystem.rs
    └── Delegates processing to ArchiveProvider. Exposed as the FileSystem trait.
  The write side of ArchiveFileSystem   src/infrastructure/archive_filesystem/writable.rs
    └── The implementation of `WritableFileSystem` (#1477). Accumulates a write batch into a plan and applies it with the editor.
  zip_edit (module)                src/infrastructure/zip_edit.rs (pub(crate))
    └── The ZIP edit synthesizer (#1477). `ZipArchiveProvider` implements `ArchiveEditor`.
  archive_wiring                   src/infrastructure/archive_wiring.rs
    └── Builds the list of providers for all supported formats and the archive FS factory from the same
        holders of encoding and keys (#1972).
  ZipArchiveProvider               src/infrastructure/zip_provider.rs
  RarArchiveProvider               src/infrastructure/rar_provider.rs
  SevenZArchiveProvider            src/infrastructure/sevenz_provider.rs
  TarArchiveProvider               src/infrastructure/tar_provider.rs
  GzArchiveProvider                src/infrastructure/gz_provider.rs
  XzArchiveProvider                src/infrastructure/xz_provider.rs
  ZstArchiveProvider               src/infrastructure/zst_provider.rs
  Lz4ArchiveProvider               src/infrastructure/lz4_provider.rs
  CabArchiveProvider               src/infrastructure/cab_provider.rs
  IsoArchiveProvider               src/infrastructure/iso_provider.rs
  LzhArchiveProvider               src/infrastructure/lzh_provider.rs
  ArchiveSource                    src/infrastructure/local_filesystem/archive_source.rs
    └── The reader of archive files (Read + Seek). Shared by all providers (for rar, only for truncation
        detection; unrar opens the file from the path for the entry scan) and by the create and extract side (local_filesystem/archive.rs).
        See "Reading archive files" below.

Application
  FileSystemRouter                 src/application/navigator/filesystem_router.rs
    └── Delegates scheme → FS resolution to the SchemeProvider registry (#691).
    └── The provider list is built by `archive_wiring()` in src/infrastructure/archive_wiring.rs.
        src/main.rs only calls it, the result is passed to `SharedServices::new`,
        and from there to ArchiveSchemeProvider via build_scheme_providers.
  ArchiveSchemeProvider            src/application/navigator/scheme_provider.rs
    └── Holds a list of Arc<dyn ArchiveProvider> and an ArchiveFileSystemFactory,
        and is responsible for VirtualPath::Archive. Selects the provider by extension (find_archive_provider).
```

### Data flow

When the user opens an archive file:

1. `FileSystemRouter::resolve` evaluates the `SchemeProvider`s by first match, and `ArchiveSchemeProvider`
   takes `VirtualPath::Archive`.
2. `ArchiveSchemeProvider::find_archive_provider` selects an `ArchiveProvider` from the extension of the archive file name
   (`supports()`).
3. `ArchiveFileSystemFactory::create` creates an `ArchiveFileSystem`.
4. `Navigator` lists and displays the entries through `ArchiveFileSystem`.
5. Moving around inside the archive also calls `ArchiveFileSystem::list_directory` (delegated to the provider).
   Moving within the same archive does not recreate the FS and reuses the current FS held by `ctx.current`.

> [!IMPORTANT]
> This reuse **presupposes that "there is a current location"**, and if `ResolveContext::current` is `None`
> (at the time `Navigator` is created = not yet anywhere), it must always open again. If you pass the start path itself
> as the "current location" in the resolution at creation time, the reuse condition, which looks only at the path, holds, and
> `local_fs`, which is not yet the FS of that archive, becomes `current_fs` as is. From then on that tab looks inside the archive with the local FS, and always gets
> "The path does not exist in the archive" (#1199). Use `FileSystemRouter::resolve_initial()` for the resolution at creation time.
>
> A tab whose **start path is an archive** is created through the normal entry points in every case: argv / IPC (#1199), the
> `archive://` item of the jump list (#799), and session restore.

`SchemeProvider` has one more method, `is_archive_file()`. When decomposing a path from argv / IPC
([`from_physical_resolving_archives`](../specs/filesystem/path_handling.md#33-resolving-archive-components-from-a-physical-path--from_physical_resolving_archives-issue-1199) (§3.3, #1199)), it is the predicate that checks **against the real thing**
whether "it is fine to enter beyond this component as an archive": for a physical path it uses
`local_fs`, and for an entry inside an archive it opens the parent archive and looks up the kind with `get_item()`. The order of decision is unified into
`is_enterable_archive_item()` (directory check → extension), which is the same as the order in which `list_directory`
decides `FileType`. **If you look at the extension first, a directory such as `assets.zip/` inside a ZIP
is treated as a nested archive that does not exist.**

For an archive inside an archive (nesting, #526), the `FileSystem` of the parent archive is opened recursively,
the bytes of the inner archive are read out and written to a temporary directory **under the original file name**, and then
the provider is selected (because tar / gz families choose their decoder by extension). The temporary directory is held by the destination `FileSystem` as the `temp_guards` of
`ArchiveFileSystemFactory::create`.
`create` also receives **the identity of that archive** (the `identity` argument; it differs from the physical path only for nesting)
— in order to tie the per-archive key to that temporary path; for details, see "Encrypted archives" below.

This read-out **has a size limit** (`MAX_NESTED_ARCHIVE_BYTES` = 256 MiB, #1094). It applies independently at each level of
nesting, and anything that exceeds it is not entered and results in an error. The read-out is done not with `open_read()` but with
`open_read_bounded(limit + 1)`, and if the returned length exceeds the limit it is judged to be over (if it does not, the returned length is
the whole thing as is, so there is no rereading). With `open_read()`, `read_entry()` expands
the whole entry into a `Vec<u8>` before returning, so truncating on the caller's side is too late.
The writing side (`spill_to_temp`) also applies the same limit independently, which keeps temporary disk consumption down.

### Reading archive files (ArchiveSource)

**Open an archive file not with `std::fs::File` but with `ArchiveSource::open(archive_path, cancel)`**
(`src/infrastructure/local_filesystem/archive_source.rs`; #2074 / #2082 / #2088). It implements `Read + Seek`,
so it can be passed to `zip::ZipArchive::new` and to each stream decoder just like a `File`.
The providers on the browsing side, the compression sources on the create side (zip / 7z in #2082, tar families in #2089), the archives on the extract side,
the reading of the settings set that lies outside `ArchiveProvider` (`settings_archive`, #2121), and editing inside an archive
(the archive and the addition sources of `zip_edit.rs`, #2710) all ride on this one reader, and **for the formats that can ride on it, there is no place left that reads an archive with a bare
`File::open`**. Do the same for a new format. A caller that does not have an `AppError` uses `archive_source::failure_or`
(the body of `failure_or_io`, which does not fix the return type) to put the same classification rule on its own error type.

The exception is only **the rar entry scan** (`unrar::Archive::new` / `with_password`).

Editing inside an archive (`src/infrastructure/zip_edit.rs`) was counted as an exception until #2710. Editing
rereads the whole archive and rewrites it to a temporary file, so when a large archive on a NAS was edited, a momentary disconnection partway through made the whole operation fail
(the archive stays unchanged). Now the EOCD check, `ZipArchive::new` and the copying of byte ranges all
read `ArchiveSource`, and a momentary disconnection is resumed. A zip failure is classified with `zip_failure_or_io`, the same as on the browsing side.
A momentary disconnection during the write (writing to the temporary file and `ReplaceFileW`) is not resumed.

The rar entry scan is not on it because it exposes only an API that **opens directly from a path**
(the entry scan does not use `cancel`; see the comment just before the provider's `impl`). A momentary disconnection of the NAS during unrar's scan is not resumed. On the other hand, the reading of rar's truncation detection
`ensure_not_truncated` (#2150) rides on `ArchiveSource`, so a momentary disconnection is resumed, and `cancel` takes effect to
abort the wait for that resumption (`ArchiveSource::recover`; #2122. It is not an entry point for stopping the scan itself partway).
lzh was also counted as the same exception until #2149, but `delharc::parse_file` is only a convenience function of
`File::open` → `LhaDecodeReader::new(Read)`, and `LhaDecodeReader::new` itself accepts
any `Read` (it does not need `Seek`), so we put it on `ArchiveSource` with `open_lzh_with` and made it
the same shape as tar (what opens it is `begin_new`, which reads the same way as `new`; see the #2161 item).
**When a new format seems to have "only a convenience function that opens from a path", first read whether its contents are
just a thin wrapper around a constructor that accepts `Read`.** For rar, because
libunrar folds OS error codes into `ERAR_EOPEN` / `ERAR_EREAD` and discards them,
`RarArchiveProvider::classify` sorts by `UnrarError::code` the file-side codes (`EOpen` / `EClose` /
`EWrite` / `ECreate`) into `Io` (kind `Other`, with `raw_os_error()` being `None`), and the rest
(`BadArchive` / `BadData` / `UnknownFormat` …) into `ArchiveError` (#2141.
**`ERead` goes to the `ArchiveError` side** — libunrar folds `RARX_READ`, a read failure, and `RARX_FATAL`, which is also raised by an anomaly on the archive side
(the next volume of a split set is not RAR, an unknown encryption version), into the same `ERAR_EREAD`,
so they cannot be told apart. A momentary disconnection during the scan keeps looking like "the archive is corrupt" with rar.
If you read `GetLastError` right after the return, the value often remains,
but libunrar calls `CreateFile` again with a `\\?\` prefix before returning, so it is not a contract, and we do not adopt it).
If the crate of a new format also has no entry point that accepts `Read` (plus `Seek` if needed), it becomes the same exception, but in that case
leave a comment to that effect in the provider and add it to the exceptions in this paragraph.

That a bare `File::open` and the like do not return to the non-test lines of a provider is pinned by a scan in `tests/archive_source_open_scan_test.rs`
(#2122. The targets are derived by glob: `*_provider.rs` / `iso_provider/` / `local_filesystem/archive.rs` /
the `*_edit.rs` directly under it and the files under `*_edit/` (excluding `tests.rs`; #2710)).

There are three reasons.

1. **Reopen and resume after a transient network error.** When reading an archive on a NAS (SMB), a `read` partway through
   sometimes returns `ERROR_UNEXP_NET_ERR` (os error 59) (measured on the development machine's Buffalo NAS.
   With `reopen` + `seek` on the same NAS everything could be read, so it is a momentary disconnection, not a disconnect). A `File` has to keep using the failed
   handle, but for a code that matches `is_transient_network_error`, `ArchiveSource` reopens, `seek`s to the logical position,
   and redoes the same operation. The user-facing rule for the number of attempts and the interval is written in
   [the "Extract" section of commands.md](../specs/operations/commands.md#extract) (it is not duplicated here). **Whether the file that was reopened is the same file is checked not by path but by identity** (#2102. It is compared with the `SourceFileId` of the first handle,
   and if they differ it stops treating the failure as transient and aborts. On a FS where identity cannot be obtained it does not compare).
2. **Record where a failure came from.** std folds os error 59 into `ErrorKind::Uncategorized`, so
   the kind alone cannot tell "the archive is corrupt" from "a failure on the environment side". The reader records its own failures in
   `SourceFailure` (a cloned handle of `Rc<RefCell<Option<io::Error>>>`) so that the caller can classify by
   **origin** (see below).
3. **It becomes the entry point for the cancel token.** When `cancel` is passed, the wait before resumption can be checked at each tick and stopped
   (#2090. For details, see the paragraph on `cancel` in "Steps to add a new compression format"). A reader that was stopped does not
   reopen and returns **the original I/O failure** (`Io(59)` etc.) — there is no `io::Error` that corresponds to `OperationCancelled`
   (`Interrupted` cannot be used, because it is a kind that `with_retry` / `io::copy` / `write_entry` retry).
   Presenting that failure as a "cancel" is **the job of the boundary**: on the browsing side `ArchiveFileSystem::list_directory` / `open_read_bounded`
   (#2090 / #2108), and on the job side `archive::compress_items` / `extract_items` (#2126), which, after checking the token, fold the `Err` from the provider or format side into
   `OperationCancelled`. There is no need to copy this rule into the `map_err(AppError::Io)` in between or into the decoder's
   classification (`failure_or_io`). What `write_entry` in the extraction body, `extract_entry` for I/O on the extraction destination side, and `drain_for_verification` in verification
   look at on their own is for stopping early and for suppressing the re-asking of the key.

**For a decoder failure, look at `SourceFailure` first and then classify.** When the reader has used up its resumptions, the
decoder on top of it (`zip` / `sevenz-rust2` / `cab` / `hadris-iso` / each stream decoder) wraps that I/O failure in its own
error type and returns it. If you flatten that to a string and drop it into `AppError::ArchiveError`, a failure on the environment side turns into
"the archive is corrupt" or "the password is wrong". There are two types, and the merge point is the single
`archive_source::failure_or_io` (`zip_failure_or_io` / `sevenz_failure_or_io` delegate to it
and are entry points that just pass in the format-specific `classify`):

```rust
let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
let failure = source.failure();          // Take the cloned handle before passing the reader to the decoder
let archive = SomeCrate::open(source)    // Ownership of the reader moves to the crate
    .map_err(|e| failure_or_io(&failure, e, |e| AppError::ArchiveError(e.to_string().into())))?;
// For a result that is already an AppError (such as read_prefix), apply io_or_recorded
io_or_recorded(&failure, read_prefix(reader, limit))
```

- `failure_or_io(&failure, e, classify)` — `AppError::Io(the record)` if there is a record, otherwise `classify(e)`.
- `io_or_recorded(&failure, result)` — applies the same rule to a `Result<T, AppError>`.

**The record is needed even after opening** (PR#2085 review P2). ZIP's `by_index_raw` / `by_index`, 7z's
`for_each_entries`, and cab's `read_file` `seek` / `read` the reader for each entry, so a failure that used up
its resumptions there also arrives as the decoder's error type. If you route only the place that opens and let the rest pass through, enumeration turns into
"silently skip the entry in question" and extraction into "entry not found" or "corrupt".

**A place that "skips one corrupt item" must not skip only the reader's failure.** The listing does not make the whole archive unshowable because of one corrupt entry,
but before skipping it looks at `SourceFailure`, and if there is a record it exits with `Err(Io)`
(`skip_or_io` in `zip_provider` / `iso_provider`). If it skipped, a momentary disconnection of the NAS would turn into an "incomplete listing"
or "does not exist". Count **not only the entry point of the listing but also the route that descends to the parent (`open_dir_at`) and
reference resolution (`as_dir_ref` of Rock Ridge CL)** for this place — grepping for the places that squash an `AppError` into an `Option` with `.ok()`
reveals the omissions (the #2088 self-review picked up two places).

**If you try an API that owns the reader twice, put it on one open with a shared handle.** When you try an API that takes the reader by value, such as `IsoImage::open` /
`UdfVolume::open`, in the order UDF → ISO 9660, naively swapping it
reopens at every miss. If you pass a clone of `Rc<RefCell<dyn Read + Seek>>`, one open and one
`SourceFailure` cover both attempts (`SharedSource` in `iso_provider`. That nobody borrows it at the same time
is guaranteed by the call structure).

**The compression sources on the create side also use the same reader, and tar families take the header and the body from the same handle** (#2089). The tar
header (size / mtime / mode) is taken from `ArchiveSource::metadata()` (the metadata of the open handle itself)
(for 7z, `ArchiveEntry::from_path` takes metadata from the path, and zip has no per-entry
metadata). If you split it into two operations, `fs::metadata(path)` → `open(path)`, then when the target is atomically replaced between them
(by sync software or a temp+rename save), a header with the size of the old file is combined with the body of the new file, and
`tar::Builder::append_data` does not check this, so a corrupt archive is produced as `Ok` (PR#2101 review P2). **Writing to the extraction destination is done by `ExtractOutput` (`extract_output.rs`)**,
which, only when the destination is a network path, does synchronous writes with `FILE_FLAG_NO_BUFFERING` and takes the success of `write` as evidence of reaching the server, and rewrites
from the position that has succeeded after a transient network error (#2081.
For a cached write to a local destination, success does not mean arrival, so it does not resume). A provider never
writes the extraction itself (the merge point for writing is the single `extract_entry` in `archive.rs`).

**Tests swap the reader to inject failures.** Pass the bytes of an archive to `archive_source::testing::Script` (`pub(crate)`),
schedule a failure with `schedule_read_failure(at_or_after, code)`, and then make it a reader with
`ArchiveSource::with_opener(script, Duration::ZERO, None)`. For this reason a provider keeps
**the opening (the side that calls `ArchiveSource::open`) separate from the processing that receives the reader and scans and decodes**
(`zip_provider::open_archive_with` / `zst_provider::decode_prefix<O: SourceOpener>` /
`tar_provider::open_tar_with`, and the `*_in` that receives the archive they return). There are two standard tests to place, and the last two tests of `gz_provider.rs` are the model:

| Test | Condition under which it fails |
| --- | --- |
| If it cannot be resumed to the end, it returns `Io` (schedule more failures than `MAX_RETRIES`, and the `raw_os_error` of `AppError::Io` is the scheduled code) | The decoder's error is flattened into a string and dropped into `ArchiveError` |
| A single transient failure is resumed and decoding succeeds (the decoded result matches, and the `script.opens.clone()` taken before passing to `with_opener` is 2) | It exits at the first failure without resuming |

### Encrypted archives (#1397)

For a password-protected ZIP / 7z / rar, `ArchivePassword`
(`src/application/archive_password.rs`) holds the key for each archive. The structure is exactly the same as `ArchiveEncoding` (#1502;
see the `ZipArchiveProvider` item), and **the same `Arc` is handed to the provider on the browsing side and to the extraction side
(`ExtractJob`)** (`infrastructure::archive_wiring`). Because of this shape, a key entered once for extraction
can be used as is for the listing and the preview too. The key is not written to the settings file
(session only). rar is a browse-only format, so it is handed only to the browsing side (#2151).

> [!IMPORTANT]
> **A prompt appears on only the four routes that the user started explicitly.**
>
> - The extract command (`ExtractJob` → `JobUiDelegate::ask_archive_password`)
> - Copying / moving out of an archive (`CopyJob` / `MoveJob` → `cross_fs_copy_items` →
>   `FileSystem::open_read_with_password`, #2187). Only `ArchiveFileSystem` asks for the key at this entry point
>   (`open_read` / `open_read_bounded` fail silently as before). The job bundles
>   `JobContext::archive_password` (held by `JobManager`, the same `Arc` as on the browsing side) and `ctx.ui` into
>   `JobArchivePassword` and passes it — the same source of supply as extraction. The provider accepts a key only from the store, so it
>   **temporarily deposits the entered value and reopens**, and calls `accept` if it passes and discards it if not.
>   It asks **at most twice per entry** (the first time + one re-ask. A 7z with plaintext headers and RAR4 cannot distinguish a wrong key from
>   corruption, and the provider route has no "is this a re-asked key?" flag like the extraction side. ZIP / rar5 are also cut off at the same
>   limit, and to continue you just copy again). **On the first round, the key that another entry point had deposited is already used**
>   (unlike the extraction side, which tries the first round without a key), so if the key was used in that round and
>   it was rejected, it re-asks from the start (`retry = true`. Make the source of supply discard rather than return the remembered value)
>   — asking with `retry = false` lets a useless round with the same key eat into the re-ask quota. **An `ArchiveError` in a round where the key was used
>   counts the same as a rejection** — RAR4's `-p` cannot reject a wrong key by a check value, and it only ever becomes `BadData` →
>   `ArchiveError` (#2151), so if it exited immediately, a typo would
>   end as "the archive is corrupt" with no chance to re-ask. An `ArchiveError` in a round where no key was used is a real failure and is not asked about. A cancel
>   ends the job with `ArchivePasswordRequired`. For a nested archive, the temporary path that the provider receives is converted to an identity with
>   `ArchivePassword::identity_for` and deposited (the alias of #1972). Delegating wrappers
>   (`SearchFileSystem` / `TagAggregateFileSystem`) forward it just like `open_read_bounded`.
>   Moving is unreachable today because the UI rejects moving out of an archive (`sources_writable_or_warn`), but
>   it is kept in line because it is the same line as copy, its counterpart. Folder synchronization is `None` (does not ask).
> - A navigation that tried to open `archive://` and failed with "a key is required"
>   (the merge point of `DirectoryListingController::handle_list_dir_complete`)
> - The explicit command "Enter Archive Password" (`IDM_ARCHIVE_PASSWORD` →
>   `ArchivePasswordController::open_entry`, #2177). From the View > Archive menu / command palette / the right-click menu inside an archive, it deposits a key for **the archive you are in now**
>   (for multi-level nesting, the innermost shell; the identity of `identity_of`) or for **the one selected archive** in a physical
>   folder. It is for the forms that neither extraction nor navigation reaches — an `-p` rar where only the contents
>   are encrypted, so the listing passes and it does not fall on the failure side of the merge point that opens `archive://`, and there is no extraction job either —
>   and it is the entry point for depositing a key without starting a copy (until #2187 this was the only one), and for ZIP / 7z
>   with only the contents encrypted, you can read the preview without extracting. Whether a format accepts a key is asked of the provider's
>   `accepts_password` (the extension is not copied into the UI. The test in `archive_wiring` pins that it matches the three of zip / 7z /
>   rar exactly). It deposits without checking that the key passes (the same discipline as the listing side),
>   so if it is wrong the preview shows "The stored password for <name> is incorrect", and the same command overwrites it. After depositing, the listing is not redrawn (the names do not change), and if you are inside that archive
>   the preview's identity check (`preview_shown`) is dropped and it is redrawn. The cleanup after the settlement goes through the same
>   ledger as the listing side (`ArchivePromptState` below).
>
> **The provider (`read_entry` / `list_entries`) does not ask.** If there is a stored key it uses it, and
> if there is none it only returns `AppError::ArchivePasswordRequired`. If it asked there, a modal would pop up from a **scan the user did not start**, such as the preview,
> content search, and entering a nested archive.
> All of them pull `read_entry` from a worker thread, so regardless of "which folder is being looked at now", any number of them can appear
> without notice.
>
> On the navigation side, it can ask **only while the failed tab is the active one of that pane**.
> What `NavigationController::navigate_to_path`, used to reopen, drives is the active tab, and
> there is no entry point to re-throw by specifying the failed `tab_idx`, so if it asks after switching,
> **a different tab jumps to the original tab's destination** (PR#1649 review P2).
>
> **It asks only once about the same archive** (#1961). Failures arrive independently per pane, and
> the pinned folder at startup opens the same place on both sides (#1472), so pointing at an encrypted archive in dual pane
> queues two requests for the same archive. Moreover the two are **simultaneous**: the modal loop of the first dialog
> dispatches the second on the spot with `DispatchMessageW`, so just looking at the store is too late
> (the first has not deposited the key yet). `ArchivePromptState`
> (`DirectoryListingController`) notes the archive it began asking about, and requests for the same archive that arrive while it is open
> are **queued as followers** and handled together after the answer comes — reopen if a key was entered, show the failure if it was canceled. **Only the one that asked notifies (message box / toast)**, and the followers
> only set up the placeholder of the listing.
>
> A failure for the same archive that arrives after the prompt has been settled also does not raise the same question again. **The enumeration that was running at the moment of settlement** (`ArchivePromptState::mark_settled` notes that job) has merely
> run to the end with the key from before the settlement, and was simply too late for the answer. **Note it not only for the round where a key was entered but also for the round that was
> canceled** — if you forget to note it on a cancel, the late arrival raises the same question again, and the error
> notification also comes twice. The handling splits by outcome:
>
> - A key was entered → **reopen** with the current store
> - Canceled → **do not re-ask, only display** (the user has already answered "not needed", and the notification is
>   that single time when it was canceled)
>
> It does not loop forever because of job identity: reopening submits a new job, which is not
> in the note, and if that comes back with "a key is required" again, this time it asks.
>
> **You must not use the value in the store for the decision.** Which key an enumeration actually ran with is not visible from the UI, so
> if you read the store after the answer, you misread it as "failed with the key just deposited", discard that correct key, and
> ask again (PR#1971 review P1).
>
> For the same reason, **the discarding of a key that did not pass happens just before asking** (`open_archive_password`),
> not at the moment the failure is seen (the post of `begin_password_prompt`). If it were discarded at the time of the post, in a round where the re-enumerations of left and right
> came in a shifted order, the failure of the side that returned late would **take down along with it even the correct key that had been answered first**.

> [!IMPORTANT]
> **`exists()` distinguishes "certainly not there" from "could not be read" (`Result<bool, AppError>`, #2127).**
> `ArchiveSchemeProvider::resolve` makes it `AppError::PathNotFound` only when `try_exists(internal_path)` is `Ok(false)`, and
> raises an `Err` (an `Io` where the reader used up its resumptions, `ArchivePasswordRequired`) together with its reason.
> The provider's `exists` also returns `OperationCancelled`, but only when it is given a `cancel`,
> and `ArchiveFileSystem::try_exists` passes no token (`None`), so it does not appear via `resolve`. If the provider folds a failure into `Ok(false)`, a momentary disconnection of the NAS turns into
> "path not found", and for a child path of a header-encrypted 7z **it never reaches the enumeration, and the route that asks
> vanishes with it** (this actually happened when it was a `bool`).
>
> **The root answers `Ok(true)` before opening the archive** (gz / xz / zst / lz4 / cab / iso already had that
> order, and zip / 7z / tar were brought into line in #1397). Whether the root exists is a matter of the archive file itself, and
> **whether it can be read is the job of the enumeration**.
>
> This hole is not visible to a test that pokes `list_entries` directly (that side correctly returned
> `ArchivePasswordRequired`). The boundary is at `exists`.

Where you find out that a key is required **differs by format**. This is what the Issue means by "the range of encryption differs by format", and how things look when browsing follows it.

| Format | Names and sizes | Contents | When opened without a key |
| --- | --- | --- | --- |
| ZIP | Always plaintext (central directory) | Encrypted | **The listing appears.** Only reading the contents fails |
| 7z (header-encrypted) | Encrypted | Encrypted | Cannot be opened. No listing either |
| 7z (contents only encrypted) | Plaintext | Encrypted | The listing appears. Only reading the contents fails |
| rar (header-encrypted `-hp`) | Encrypted | Encrypted | Cannot be opened. No listing either (#2151) |
| rar (contents only encrypted `-p`) | Plaintext | Encrypted | The listing appears. Only reading the contents fails. The key is deposited with the explicit command (below) |

rar is outside extraction (a browse-only format), so among the routes that ask for a key, the extraction job does not go through it. A header-encrypted rar
gets a prompt at the merge point that opens `archive://`, and `RarArchiveProvider` passes it with
`Archive::with_password` (`RARSetPassword`). A rar with only the contents encrypted passes the listing and does not reach
that merge point, so there are two entry points for entering a key: the explicit command "Enter Archive Password" (#2177) and
copying out of the archive (#2187; it is also the only way to take the contents out of a `-p` rar) — for a ZIP, a key entered at
extraction takes effect on the preview, but rar has no extraction entry point.

How things look when the contents are read without a key differs by entry point (measured in #2177):

- **Preview**: `PreviewJob` drops a failure into the meta display (`MetaReason`), but only when `root_cause()` is
  `ArchivePasswordRequired` / `ArchivePasswordIncorrect` does it carry the reason
  (`MetaReason::ArchivePasswordRequired` / `ArchivePasswordIncorrect`) and point to the explicit command.
  Any other failure is `DecodeFailed` as before ("Couldn't generate a preview"). **The failure of passing a wrong key to a RAR4
  with only the contents encrypted is an `ArchiveError`** (see the `RarArchiveProvider` item below), so
  even if the stored key is wrong, the preview shows the generic failure text — in this case too it can be overwritten with the explicit command.
- **Copying out of an archive** (`ctx.src_fs.open_read_with_password`): the key is asked from inside the job
  (the second of the four routes above, #2187). If canceled, the job fails with "This archive is password protected"; if the re-ask also fails to pass, ZIP / 7z / rar5 give "Incorrect password", and RAR4's `-p` gives
  the provider's failure as is (`ArchiveError`; it cannot reject a wrong key by a check value). Until #2187 it did not ask
  and ended with a "protected" failure.
- **Entering a nested archive**: `resolve` fails and it becomes the navigation message box
  (the same boundary as the "form where the outer one requires a key" of #1972).
- **Content search and thumbnails**: silently skipped (the convention of not asking). Grid thumbnails (#1445) have been read with
  `FileSystem::read_many_bounded` since #2636 (the archive FS delegates to `ArchiveProvider::read_entries_bounded`), so
  without a key they receive `ArchivePasswordRequired` and stay as icons (if a key has been deposited, they read with it).

ZIP metadata is read with `by_index_raw` (the entry point that never tries decryption). `by_index` returns "a key is required" for an entry with the encryption flag
set **before touching the contents**, so using it
**makes the listing of a password-protected ZIP impossible to show at all**, even though the names and sizes are
stored in plaintext.

Errors carry only the key problem in separate types (`AppError::ArchivePasswordRequired` /
`ArchivePasswordIncorrect`). If they were mixed into the generic `ArchiveError`, the caller could not tell "the key is missing" from
"the archive is corrupt" and could not put it on the re-ask route.

#### Key encoding (#2178)

A key is the user's input (a UTF-8 `&str`), but the encoding of the **byte string** passed to the format's entry point differs by format.

| Format | Form passed to the entry point | Basis |
| --- | --- | --- |
| 7z | `sevenz_rust2::Password::new(&str)` (UTF-16LE) | The specification defines UTF-16LE |
| rar | A byte string in the ANSI code page (`code_page::encode(GetACP())`; `Incorrect` if it cannot be represented) | libunrar reads `RARSetPassword(char*)` in `CP_ACP` (#2151; see the rar item below) |
| ZIP | **Try candidates in order** (browse and extract) / the ANSI code page (create) | The specification does not define the encoding, and it **depends on the tool on the creating side** (below) |

ZIP encryption (ZipCrypto / AES) treats the key as a byte string, and the specification does not define a character encoding.
What gets passed for a non-ASCII key depends on the tool on the creating side; measured with the key `U+79D8 U+5BC6` (the two kanji for "secret") (Japanese Windows,
ACP = OEMCP = 932):

| Tool | Reads | Creates |
| --- | --- | --- |
| 7-Zip 26.01 (CLI and GUI) | ACP (`ZipHandler.cpp`: `UnicodeStringToMultiByte2(…, CP_ACP)`. The branch that reads a Unix-origin archive as UTF-8 is `#if 0`) | Rejects non-ASCII (`ZipHandlerOut.cpp`: `if (!IsSimpleAsciiString(password)) return E_INVALIDARG;`. "The parameter is incorrect") |
| Explorer (zipfldr, ZipCrypto only) | ACP | Not possible |
| Windows-bundled `tar.exe` (bsdtar 3.8.8) | ACP | ACP |
| Info-ZIP unzip 6.00 (bundled with Git, UTF-8 locale) | UTF-8 (the bytes of the locale) | — |

On Windows, every implementation we measured uses the ANSI code page, and the ones that use UTF-8 are tools in a Unix locale
(WinRAR / Bandizip were not measured). Therefore:

- **Browsing and extraction** try the candidates of `zip_utils::password_candidates` in order. The order is **the archive's code page
  (`ArchiveEncoding::code_page_for`, the same value as for entry names without the UTF-8 flag) → this machine's ANSI
  code page → UTF-8**, dropping those that produce the same byte string and those containing characters that cannot be represented. The two things that ZIP does not define the encoding of — names without the flag and the key — are
  encoded the same way by the creating tool in the same environment, so they are read with the same value, and if you override the code page for names in an archive from another country, the key is tried with it too. If the setting is the
  default (`GetACP` at first launch), the first two collapse and there are two candidates, ACP → UTF-8.
- **Creation** (`write_zip`) uses `zip_utils::password_bytes` = the ANSI code page (the side that 7-Zip /
  Explorer / bsdtar on the same machine can open). A key containing characters that cannot be represented (emoji, etc.) is encrypted in UTF-8
  — unlike rar, it is not a `char*` entry point, so it is not refused. NextFiler itself (the UTF-8 candidate) and Unix
  tools can open it. We never fall back to a similar-looking character by best-fit in either direction (it would silently become a different key).

> [!IMPORTANT]
> **The side that tries candidates in order must not make a wrong candidate that happened to pass the check value the final answer.** What `by_index_decrypt`
> looks at at construction is only the password check value of 2 bytes for AES and 1 byte for ZipCrypto, and it accepts a wrong candidate
> with probability 1/65536 and 1/256 respectively, which fails only at the end (CRC / authentication code). If you then finish with the #1397
> "the key is authenticated, so it is corruption", you turn an archive that the next candidate could have opened into "corrupt". There are three rules:
> **if there are still candidates after one that failed at the end, try them too** / "Incorrect password" only when every candidate failed at the check value / corruption
> only when the candidate that passed the check value fails at the end and there are no others
> (`read_entry_with_candidates` on the browsing side, `resolve_zip_key` on the extraction side).
>
> Extraction **notes the candidate that passed for each encrypted entry and uses it for the main extraction**. The main extraction must not
> choose the candidate again — if it grabs a different candidate that slipped past the check value there, the partial output that the pre-check had blocked comes right back.
> **Nor may it be fixed to a single one for the whole archive** (PR#2179 review P2): a ZIP key is per entry, and if you append
> to an existing archive with another tool in another environment, you can get a legitimate archive in which, even with the same spelling of the key, the existing entries are CP932 and the appended ones are UTF-8.
> If you fix it to the first candidate that passed, only that candidate is tried for the rest, and even if you re-enter the correct key
> "Incorrect password" repeats deterministically. If decided per entry, a 0-byte entry
> (in ZipCrypto the CRC is 0 and the check value is `0x00`, so the check at the end cannot reject a wrong candidate) is also not a problem —
> a 0-byte result decrypted with a candidate that passed the check value is the correct content itself. The candidate that passed on the previous entry is
> tried first for the next entry too (within the same archive the same encoding normally continues).
>
> `read_entry_bounded` (preview) on the browsing side reads only part way, so the garbled
> contents of a wrong candidate that slipped through can be returned (regardless of the compression method, it cannot be detected unless it reads to the end). The only way to prevent it is to read to the end
> (= the limit loses its meaning), and given the probability and the fact that "only a non-ASCII key has two or more candidates", we do not pay for it.
>
> A ZipCrypto archive cannot be created with the `zip` crate (the writing is `pub(crate)`), so the material for a test that produces this slip-through
> deterministically is `tests::zip_fixtures::build_zipcrypto_zip` (raw binary) and
> `zipcrypto_prefix_slipping_through` / `zipcrypto_prefix_rejecting`, which look for an encryption header for which the check value passes / fails with a wrong key.

**A nested archive can also have its own key** (#1972). The inner one is written out to a temporary file and then opened, so the physical path the
provider receives is a temporary path that changes every run, and a key deposited there does not
work for the next reopen. So the lookup key is the **identity of the archive** (`domain::archive_identity::ArchiveIdentity`,
which holds the physical root and the sequence of components walked inside it **separately**), and the temporary path is registered as its **alias** in
`ArchivePassword::alias` to tie them.

**The comparison rule differs between the root and the inside.** The root is a Windows path, so it folds case, but names inside an archive
are **distinguished** — a ZIP entry name is a string inside the archive, and the provider enumerates and
searches by exact match, so `secret.zip` and `SECRET.ZIP` can both exist in the same `outer.zip` and be opened separately.

The provider-side contract does not change — **it can simply look up by the physical path it receives**. The one who registers the alias is
the one who wrote it out (`ArchiveFileSystemFactoryImpl::create` receives the `identity` argument), and the lifetime of the registration is
the same as that of the `FileSystem` that reads the archive. There is nothing to be aware of when adding a new format, but
you do need to **hand the same `ArchivePassword` to the provider and the factory** (`infrastructure::archive_wiring`
is the assembly point common to production and tests).

Encoding (`ArchiveEncoding`) **remains outside nesting**. The unit of override is
a physical archive that the user can point at, and it changes, including the inner names, as a result of decoding the root.

Creating (**making** a password-protected archive) is P2 of #1397 and is not covered by this section.

### Writing (#1477)

`ArchiveFileSystem` returns `Some` from `as_writable()` **only for a physical archive whose provider
returns an `ArchiveEditor` from `ArchiveProvider::editor()`**. Currently only ZIP (`ZipArchiveProvider`) has an editor,
and nested archives (those opened from a temporary copy; rewriting does not go back to the original archive) and
7z / RAR / tar families / single-file compression / CAB / ISO / LZH are read-only (`None`) as before. `as_compressible()`
always returns `None`. `test_read_only_operations_return_none` guards "formats without an editor stay read-only".

Write commands (delete, rename, new folder, paste, and so on) are blocked **before they run** when this `as_writable()` is
`None` (the menu is grayed out, and running one from a key binding gives a warning toast).
The rule and the list of target commands are in
[the "Read-Only Locations" section of commands.md](../specs/operations/commands.md#read-only-locations).
The decision looks only at the capability (`as_writable()`) and does not branch on "is it an archive?", so when ZIP became
writable, the write commands went through without any change on the UI side.

#### `ArchiveEditor` and `ArchiveEditPlan`

`ArchiveEditor` in `src/domain/archive_provider.rs` is the entry point for rewriting. The caller (the FS side,
`archive_filesystem/writable.rs`) bundles additions, deletions, renames and timestamp changes into an `ArchiveEditPlan` and
passes it, and the editor (`zip_edit.rs`) rewrites the whole archive to a temporary file in the same folder and replaces it
atomically with `ReplaceFileW` (ACLs, attributes and creation time are preserved). `writable.rs` has no call to `ReplaceFileW`.
If another program has the archive open, the replacement fails and the archive stays unchanged.
Access denied (a folder where a temporary file cannot be created, an archive with the read-only attribute) is reported with the same dedicated wording
as the writes of other direct APIs ([elevation.md §6](../specs/operations/elevation.md#6-operations-that-do-not-go-through-the-shell); #2710).

The archive FS also has the following capabilities related to writing.

- `name_equivalence()` is `Exact` (matching inside an archive is case-sensitive, because the provider's matching is exact).
- `backing_file()` is `Some` only for a physical archive (`None` for a nested archive).
- The write batch is held **per thread** (`writable.rs`), because the `Arc` of the same `ArchiveFileSystem` is shared by
  the write-back of an edit on the Concurrent lane and a copy on the Exclusive lane.
- The native transfers of copy / move inside an archive (`copy_items` / `move_items`) and `set_attributes` are
  `Unsupported` (transfers are handled by `cross_fs_copy_items`).

Copy and move transfers and bulk timestamp changes are **combined into a single rewrite**. Renames (including batch rename), duplicates, deletions and new creations rewrite the archive once per operation (once per item for batch rename and duplicate), so it takes time for a large archive. A transfer job is bracketed by the destination FS's
`WritableFileSystem::begin_write_batch` / `commit_write_batch` (`cross_fs_copy_items`,
`UpdateTimestampsJob`), and the archive holds the additions in between provisionally and finalizes them together at commit. If the commit fails,
items that had been treated as successful revert to failures, and the source of a move is not removed. Writes outside a batch (write-back of an edit, split,
checksum, character encoding conversion) are finalized one at a time with `flush`.

#### ZIP implementation policy (`src/infrastructure/zip_edit.rs`)

**Entries that are not touched are copied to the new archive as their original byte ranges.** The zip crate's `raw_copy_file` rebuilds entry names such as CP932 names without the UTF-8
flag, which changes existing names. So the central directory,
local headers and compressed data are copied as the original bytes, and only newly added or renamed entries are written with
UTF-8 names (with the flag). Neither the existing names nor the compressed data change by a single byte.

The following archives are refused **at the start of the operation** with an error message (do not write partway and then fail):

- One that contains encrypted entries
- ZIP64 (over 4 GiB, 65535 entries or more)
- One with leading data such as a self-extracting archive, or a split archive
- One that looks corrupt (block ranges overlap, or the number of entries read does not match the EOCD record = for example,
  when raw names are duplicated with the same name and `ZipArchive` folded them, or two names differ only in `.`
  segments such as `./a.txt` and `a.txt`, which would both be the target of every edit of `a.txt` — #3193)

#### When adding to other formats

If you add an implementation whose `ArchiveProvider::editor()` returns `Some`, it becomes writable without changing the FS, UI or job side.
However, pay attention to the nature of the format. tar families have **no random access**, so every change means rereading all the entries and
rewriting them (for compressed tar, while decompressing). You cannot "copy the untouched parts as byte ranges" as with ZIP,
so check per format whether metadata is preserved before and after the rewrite. Archives that cannot be rewritten safely — encrypted, split,
or with leading data — are refused at the start of the operation, just as with ZIP.

### Relationship to the create side (compress and extract)

What this page covers is **browsing and editing inside an archive (ZIP)**. **Creating and extracting** archives is a separate line, handled by
the `CompressibleFileSystem` implementation of `LocalFileSystem` (`src/infrastructure/local_filesystem/archive.rs`).
Identification of the format is also separate: whereas the read side expresses a format only by "which provider returned `supports()`",
the create side has an enum `ArchiveFormat` (`src/domain/archive_format.rs`) (#866). They are not unified because their purposes differ — browsable `.rar` / `.iso` / `.lzh` and the like
have no means of writing and are not in `ArchiveFormat`.

The formats that can be created and extracted are the seven ZIP / 7z / TAR / TAR+gzip / TAR+bzip2 / TAR+xz / TAR+zstd, and
for the list see [the "Compress" section of commands.md](../specs/operations/commands.md#compress). When adding a format, add one line to the macro invocation of `ArchiveFormat` and fill in the
`match` of `compress_items` and `extract_items` (`ALL` and the UI choices are generated from it). **Do not add a format to the create side alone when the read side has no provider**
— the round-trip test in `archive.rs` loops over `ArchiveFormat::ALL` and verifies that what was written can be read back with the corresponding provider, so
it would no longer compile. The alias extensions you add with `| "alias"` in the macro must also be **only spellings that the browsing side accepts**
(`every_format_extension_is_also_accepted_by_the_browsing_provider` matches the two sides against each other).

**Extraction (`extract_items`) does not delegate to the provider** (#1275). The provider's `read_entry`
reopens the archive for each entry and searches linearly, so although that is reasonable for taking out one item while browsing, using it to extract everything
costs the square of the number of entries (for `.tar.gz` or a 7z solid archive it decodes the whole stream again each time).
The extraction side uses each format's crate directly and writes **opening the archive once and going from the start in order**. As a result,
`.rar` / `.iso` / `.lzh` / `.cab` and single-file compression, which can only be browsed, are outside the extract command
(`AppError::UnsupportedArchiveFormat`) and are handled as before by the route of opening them as `archive://` and copying the contents out.
If you want to extract these too, the right approach is to add to `ArchiveProvider` an entry point that **streams all entries
in order from the start**; looping `read_entry` is not enough.

The lines are separate, but **they share the one reader of archive files** — the archive on the extraction side and the source file on the compression side
are opened with the same `ArchiveSource` as the browsing side, and the extraction of zip / 7z goes through the same `failure_or_io` for classifying failures
(the extraction and compression-source reads of tar families do not go through `failure_or_io` and drop directly into `AppError::Io`, but
they have no classification that needs the distinction of origin, so the result is the same. See "Reading archive files" above).

---

## Overview of each provider

### ZipArchiveProvider

- **Supported extensions**: `.zip`
- **Dependency crate**: `zip`
- **Notes**: Automatically excludes macOS metadata (`__MACOSX/`).
  It is one of the providers that take constructor arguments: pass an `Arc<ArchiveEncoding>` (`src/application/archive_encoding.rs`) to `ZipArchiveProvider::new(encoding)`
  (the ones that take an encoding are
  ZIP and LZH. The ones that take the key `ArchivePassword` are ZIP's `.with_password(..)`, 7z's
  `SevenZArchiveProvider::new(password)`, and rar's `RarArchiveProvider::new(password)`). The reason it **holds a resolver rather than a single code
  page** is the per-archive override (#1502) — the value used for decoding is decided by "which archive is open", so it is looked up
  using the archive path received in each call of `list_*` / `exists` / `read_entry`, **once per call** (not per entry).
  The default when there is no override is the setting `zip_filename_encoding` (`GetACP()` is saved at first launch;
  [configuration.md 1.3](../specs/operations/configuration.md#13-initial-determination-of-zip_filename_encoding)),
  which `main.rs` supplies. `ZipArchiveProvider::with_code_page(cp)` is a shortcut for tests that builds one with a fixed value, and
  the `Default` implementation is for tests and backward compatibility that assume `CP_UTF8` (65001).
  The same `ArchiveEncoding` is **also used by the extract command** (`LocalFileSystem::with_zip_encoding`; #1283).
  Extraction does not go through the provider and uses the `zip` crate directly, but it shares `zip_utils::decode_entry_name` for decoding names only,
  and takes the code page from the same single place, so the names in the listing and in the
  extraction result match.
  Because it is a format that does not carry the file-name character encoding inside the archive,
  it overrides `ArchiveProvider::uses_filename_code_page()` to `true` (the other one is
  `LzhArchiveProvider`; the UI for the specification decides whether to show itself by looking at this declaration. The extension is not copied into the UI).
  `filename_code_page_default()` is left at the default `None` = the setting value is used as the default as is. ZIP is made by tools all over the world, so
  the viewer's own ACP is the most likely to be right.

### RarArchiveProvider

- **Supported extensions**: `.rar`
- **Dependency crate**: `unrar`
- **Notes**: The `unrar` crate is a wrapper around libunrar. There is no dependence on the `unrar` binary.
  **It is the only format that cannot return "the first N bytes" from `read_entry_bounded`** (`unrar` returns the extraction result only all at once as a `Vec<u8>`,
  and does not expose a way to abort from the data callback). It decides in advance by the extracted size declared in the header,
  and makes an entry that exceeds the limit an error. The decision is sound because libunrar clamps the
  output to the declared value (`DestUnpSize`). As a result, the preview of a RAR entry over the limit
  goes to the meta display, and a `.lnk` / `.url` inside it falls back to the conventional route.
- **Use of libunrar is serialized within the process (#2451)**: libunrar's error state is one per process
  (`ErrHandler` in vendor's `global.hpp`), and when `RAROpenArchiveEx` judges that something is not a rar, it decides `OpenResult` from
  the global value at that moment (`dll.cpp`). Failures of concurrent scans (such as `RARX_BADPWD` from a wrong key) got mixed in, and a plain `.rar` was returned as `ArchivePasswordIncorrect` or `Io`.
  The two entry points that open an archive (`open_for_listing` / `open_for_processing`) take `static UNRAR` and
  hold it until the archive is closed (released before `ensure_not_truncated`). **When you add code that calls libunrar,
  always go through these two.** The cost is that all rar operations line up in a single queue even across different archives — this includes copying out of an archive
  (`open_read` calls `read_entry` for each entry), folder size, and taking out of a nested archive, and
  while reading a rar on a NAS is stalled, the listing and preview of a local rar also wait.
  **Waiting for the lock does not look at `cancel`** (cancel takes effect only after the lock is acquired).
- **Failures are classified by `UnrarError::code` (#2141)**: unrar's reader (the entry scan) does not ride on
  `ArchiveSource`, so there is no `SourceFailure` record, and `classify` maps the file-side codes
  (`EOpen` / `EClose` / `EWrite` / `ECreate`) to
  `Io`, the key codes (`MissingPassword` / `BadPassword`) to `ArchivePasswordRequired` /
  `ArchivePasswordIncorrect` (#2151), and everything else to `ArchiveError`. `ERead` is the confluence of `RARX_READ` and
  `RARX_FATAL` (which is also raised by an anomaly on the archive side), so it goes to the `ArchiveError` side. libunrar discards the OS error code,
  so even for `Io`, `raw_os_error()` is `None` (the paragraph "the exception is rar" above).
- **The key of an encrypted archive is passed from `ArchivePassword` with `Archive::with_password` (#2151)**: there are only two entry points that
  open an archive, `open_for_listing` / `open_for_processing`, and both look up the stored key and then
  open. The point at which it becomes clear that a key is required changes with `when` — for a header-encrypted archive, `RAROpenArchiveEx` stops just before HEAD_CRYPT
  (with no callback set = `SilentOpen`) and **succeeds**, and the first
  `RARReadHeaderEx` gives `MissingPassword@Read` (a wrong key gives `BadPassword@Read`); for an archive with only the contents encrypted,
  it is raised at `@Process`, which reads the body. The classification looks only at `code`. **The failure of passing a wrong key to the contents-only encryption of RAR4 is `BadData`**, and it is not blamed on the key — RAR4 has no password check value, and
  it can only show up as a CRC mismatch of the decrypted result, so it cannot be told apart from a corrupt archive (the rule of #1397: "if you turn a corrupt archive with the correct key into
  'Incorrect password', it never ends as long as you keep entering the same key"). RAR5 has a check value
  and returns `BadPassword`. It is a browse-only format, so there is no wiring on the extraction side, and the key for a rar with only the contents encrypted is
  deposited with the explicit command "Enter Archive Password" (#2177; "Encrypted archives" above).
  **Pass the key after turning it into ACP bytes** (`code_page::encode(GetACP())`). The `unrar` crate's
  `with_password` turns a `&[u8]` into a `CString` and passes it to `RARSetPassword(char*)`, and libunrar reads
  it with `CharToWide` = `MultiByteToWideChar(CP_ACP, …)` (the crate does not expose the wide-character entry point
  `UCM_NEEDPASSWORDW`). If you pass UTF-8 as is, a non-ASCII key is
  reinterpreted and becomes a different key, and "Incorrect password" repeats even with the correct key. 7z needs no conversion because the crate makes it UTF-16LE
  as the specification says, and for zip the encoding depends on the creating tool, so candidates are tried in order
  ("Key encoding" above). A key containing characters that cannot be represented in ACP (emoji, etc.) cannot be passed through the
  `char*` entry point, and falling back to a similar-looking character by best-fit would silently become a different key, so it is not converted and
  **it is returned as `ArchivePasswordIncorrect`** (PR#2176 review P2). The navigation side
  deposits the input value before verification, and only for `ArchivePasswordIncorrect` discards the stored key just before re-asking
  (`open_archive_password`). If it were an `ArchiveError`, it would not ride that discard route, and a value mistyped once with emoji for an archive whose correct key is ASCII
  would stick to that archive for the session, making it impossible to re-enter the correct key. An archive whose key really contains characters not in ACP cannot be opened from this entry point (the wording is "The password
  is wrong" and gives no reason; the reason goes to the `warn` log).
- **An archive cut off partway through a body is detected by our own block scan (#2150)**: when the file ends partway through an entry body, libunrar only raises `RARX_WARNING` with `UnexpEndArcMsg`, `RARReadHeaderEx` returns
  `ERAR_END_ARCHIVE`, and the `unrar` crate folds that into a normal end (`None`). Left as is,
  `list_entries` would return a partial listing up to the truncation point as `Ok`, and `exists` would return everything after the truncation as `Ok(false)` ("certainly
  absent" = the basis for tag cleanup / Undo). The warning is not exposed in the public API, so `ensure_not_truncated` reproduces
  libunrar's same rule (`NextBlockPos > ArcSize`) using only the RAR4 / RAR5 header sizes and body sizes
  (RAR4 `HEAD_SIZE` + `PACK_SIZE` (including the upper 32 bits of `LHD_LARGE`), RAR5 `vint HeadSize` +
  `vint DataSize`), and is called **just before the completion of a listing, the `Ok(false)` of `exists`, and the
  "not found" of `read_entry`** (it does not open for the `Ok(true)` of the found side). If it is cut off, it gives
  `ArchiveError`, and if the archive cannot be read, `Io`. **This reader is `ArchiveSource`** (#2122), so unlike
  unrar's entry scan, a momentary disconnection of the NAS is resumed here. The cost is proportional to the number of entries (one more pass of a
  seek per header + a small read. Unavoidable because the crate does not expose block positions). It is called only after libunrar's
  scan ends normally, so the header CRC check is left to libunrar (an archive cut off partway through a header in RAR4 is stopped earlier by `BadData`. In RAR5, `ReadHeader50` turns it into
  `ERAR_END_ARCHIVE` with `UnexpEndArcMsg` before the CRC, so a cut partway through a header is also observable only here).
  **Limits that cannot be detected**: (1) An archive cut exactly at a block boundary (the form where only ENDARC is missing) cannot be told from a RAR 1.5 archive without ENDARC, just like libunrar.
  (2) **A split volume looks at only the volume that was passed**
  — the `unrar` crate continues the scan into the next volume with `UCM_CHANGEVOLUMEW`, so if the second and later volumes are
  cut partway through a body, it is a partial listing `Ok` / `Ok(false)` as before (resolving the next volume's name is needed, so this is unsupported).
  (3) Encrypted headers (RAR4 `MHD_PASSWORD`, RAR5's encrypted header) and files with no signature at the start
  (including with an SFX prefix) are not judged. The RAR5 fixture `tests/fixtures/rar5_single.rar` is
  a copy of `data/solid.rar` bundled with the `unrar` 0.5.8 crate (1 entry, solid).
- **The bulk read `read_entries_bounded` scans the archive in one pass (#2640)**: needed entries are `read`,
  and the rest are `skip`ped. libunrar handles `RAR_SKIP` of a solid archive by extracting with no output (vendor's
  `dll.cpp` `ProcessFile`; for non-solid it is only a seek), so the default implementation (one at a time) would extract again from the start on every read and become O(N²). **The limit is the same as for the single read** — an entry whose declared extracted size exceeds `limit` is
  not `read`; `ArchiveEntryTooLarge` is delivered and it is `skip`ped (for a solid archive `skip` extracts but does not accumulate the output).
  The failure rule is aligned with 7z: a failure to open, a header, a key, I/O, cancellation, or `skip` goes to all indexes not yet delivered.
  **Only the corruption of a single entry's body (`ArchiveError`) is confined to that request, and it reopens the archive and continues with the rest**
  — the crate's `read` consumes the cursor along with it when it fails, so the same scan cannot continue. Each reopening settles
  at least one item, so the number of times is bounded by the number of requested items, and for a solid archive, entries after the corrupt one fail at the reopened
  scan's `skip` because of that corruption, and the failure reaches all of them. Requests left after the scan ends are passed through `ensure_not_truncated`
  before being made "not found". The lock (`UNRAR`) is held for the whole single pass, and **`on_entry` is also
  called inside the lock** — re-entering a rar operation from the callback would deadlock, so the delivered value is only noted.

### SevenZArchiveProvider

- **Supported extensions**: `.7z`
- **Dependency crate**: `sevenz-rust2`
- **Reads of only the beginning (`read_entry_bounded` / `read_entries_bounded`) decode only the blocks that are needed** (#2636).
  It does not use `ArchiveReader::for_each_entries`, which decodes every block in order; it performs `Archive::read` just once,
  looks up the block of the needed entry with `stream_map.file_block_index`, and decodes it one block at a time with `BlockDecoder`.
  The entry is looked up by identity within `archive.files` (`ptr::eq`) from the `&ArchiveEntry` that the callback passes.
  **Up to sevenz-rust2 0.24, `BlockDecoder::for_each_entries` did not discard the unread remainder** (0.25 drains it itself; the explicit drain is kept so the position does not depend on the crate's version), so if there is still a needed entry
  later in the same block, it reads and discards the over-limit part and the unneeded entries into `io::sink()` before moving on (if it did not discard them, the following
  entries would not error but would be returned as a shifted byte string). Once the last needed entry has been read, it cuts that block short.

### TarArchiveProvider

- **Supported extensions**: `.tar`, `.tar.gz`, `.tgz`, `.tar.bz2`, `.tbz2`, `.tar.xz`, `.txz`, `.tar.zst`, `.tar.lz4`, `.tlz4`
- **Dependency crates**: `tar`, `flate2`, `bzip2`, `liblzma`, `zstd`, `lz4_flex`
- **Notes**: It overrides `supports()` to handle compound extensions (`.tar.gz`, etc.).
  Instead of the default implementation's `path.extension()` (only the simple trailing extension), it tries `ends_with` of each extension against the whole file name
  (`path.file_name()`).
- **Cancellation is checked at entry boundaries (#2109)**: it is a sequential format, so the listing, `exists` and `read_entry` all skip over bodies
  up to the target entry (for a listing, up to the end). The scan loops (`list_entries_in` /
  `list_directory_in` / `exists_in` / `read_entry_in`) call `check_cancellation` at the start of each entry and
  **once more after leaving the loop** (a token set while skipping the final body is invisible to the loop body, because the next
  `next()` returns `None`. PR#2110 review P2; `exists_in` is #2141).
  The opening (`open_tar`) is kept separate so that tests that swap the reader can call the scan.
- **Failures are classified by looking at the reader's record first (#2120)**: `open_tar_with` returns
  `(tar::Archive, SourceFailure)`, and all the `map_err`s of the scan loops go through `tar_failure_or_io` (a delegation to `failure_or_io`).
  The body read (`read_prefix`) of `read_entry_in` uses `io_or_recorded`. `exists_in` also returns
  `Result<bool, AppError>` under the same rule (#2127; when it was a `bool`, a failure was folded into `false`).
  `tar` and the decoders return the reader's `io::Error` without wrapping it, but if it is flattened into an `ArchiveError` with `to_string()`,
  `raw_os_error` is lost and a momentary disconnection of the NAS turns into "the archive is corrupt".

### GzArchiveProvider

- **Supported extensions**: `.gz`, `.bz2` (except `.tar.gz` / `.tar.bz2`)
- **Dependency crates**: `flate2`, `bzip2`
- **Notes**: A single `.gz` / `.bz2` file is treated as a "single-entry archive" with exactly one entry inside.
  `.tar.gz` is excluded because `TarArchiveProvider` handles it.

### XzArchiveProvider

- **Supported extensions**: `.xz` (except `.tar.xz`)
- **Dependency crate**: `liblzma`
- **Notes**: A single `.xz` file is treated as a single-entry archive. `.tar.xz` is handled by `TarArchiveProvider`.

### ZstArchiveProvider

- **Supported extensions**: `.zst` (except `.tar.zst`)
- **Dependency crate**: `zstd`
- **Notes**: A single `.zst` file is treated as a "single-entry archive" with exactly one entry inside.
  `.tar.zst` is excluded because `TarArchiveProvider` handles it. Same specification as `GzArchiveProvider`.

### Lz4ArchiveProvider

- **Supported extensions**: `.lz4` (except `.tar.lz4`)
- **Dependency crate**: `lz4_flex`
- **Notes**: A single `.lz4` file is treated as a "single-entry archive" with exactly one entry inside.
  `.tar.lz4` is excluded because `TarArchiveProvider` handles it. Same specification as `ZstArchiveProvider`.
  The size after decompression is obtained by parsing the LZ4 frame header directly (check the 4-byte magic → check the C.Size flag (bit 3) of the FLG byte → if set, read the following 8 bytes as an LE integer). The lz4 CLI does not write content_size to the header by default, so if it is not written, `0` is returned.

### CabArchiveProvider

- **Supported extensions**: `.cab`
- **Dependency crate**: `cab`
- **Notes**: The Microsoft Cabinet format. It can contain multiple entries.

### IsoArchiveProvider

- **Supported extensions**: `.iso`
- **Dependency crates**: `hadris-iso` / `hadris-udf`
- **Notes**: Lists an optical disc image as a directory tree.
  An ISO can hold the same contents in **multiple namespaces**, so `IsoView::open` decides which one to look at
  in one place and hands it to all the routes of listing, existence check and reading (if each route chose separately, a mismatch would appear in which a name shown in the listing
  cannot be opened). The priority order is
  **UDF → Rock Ridge → Joliet → the raw ISO 9660 names**.

  **UDF comes first because Windows behaves that way** (#1856). For an ISO that has UDF, whatever is written on the ISO 9660 side,
  Windows shows the UDF names (measured by making three kinds, `Fs=4/5/7`, with IMAPI2FS and comparing against the enumeration of `Mount-DiskImage`).
  UDF names are also not subject to Joliet's 64-character limit.
  **An ISO that has only UDF cannot even be opened without reading UDF** — `IsoImage::open` requires `CD001` at
  LBA 16, whereas the UDF volume recognition sequence puts `BEA01` there, so it fails with `InvalidData`. `IsoView::open` falls back silently to ISO 9660 if it cannot open as UDF
  (most ISOs have no UDF, and a failure there is simply the answer "there is none".
  `parse_vrs` scans only 16 sectors from LBA 16, so a miss is cheap).

  Rock Ridge ranks above Joliet because `NM` is normally present in every entry and
  is not subject to Joliet's 64-character limit either. These three have the same ranking as `RootDirs::best_choice()` of `hadris-iso`, but here **the conditions are written out**. Its ranking is decided by a table of coefficients that is not public
  (`EntryType::usefulness`), so if we left it to `Ord`, it would silently move to a
  different namespace when upstream changes the coefficients. For the same reason we do not ride on `hadris-optical`'s `OpenPolicy::PreferUdf` either.

  **Joliet detection works around an upstream defect on our own** (#1842). `hadris-iso` compares the SVD's
  escape sequence field wholesale with `JolietLevel::escape_sequence()` — which returns 32 bytes **padded with spaces** —
  but real ISOs write the same field **padded with NUL** (measured `25 2f 45 00 00 …` in one made by Windows' IMAPI2FS).
  So it does not match, Joliet is always overlooked, names turned into 8.3, and **non-ASCII names became unrecoverable, like `______~1.TXT`**. `find_joliet_root` picks the SVD from
  `read_volume_descriptors()` itself and decides with `JolietLevel::from_escape_sequence()`, which looks at only the first 3 bytes. If upstream is fixed, the `best_choice()` side
  will hit first, so this workaround naturally stops being used.

  Even when it is detected, the names are **UCS-2BE**, so they cannot be read with `String::from_utf8_lossy`
  (they become `\0L\0o\0n\0g…`). They are decoded with `decode_joliet_name`. There are two ways it breaks because of
  these two layers, and the tests check that **two ISOs differing only in how the escape field is padded** end up looking the same.

  **We leave `hadris-udf` only "up to opening the volume"** (#1856). Resolving the VRS →
  Anchor Volume Descriptor Pointer → volume descriptor sequence → File Set Descriptor, and the validation of descriptor types and tags and the cutting out of FIDs
  are its job, and **directory scanning and the reading of ICBs are done by `iso_provider/udf.rs`**. There are three reasons not to ride on the crate's listing (`UdfDir` / `read_file`),
  and all of them are solved at the same time if we read the ICB once ourselves.

  1. `UdfDirEntry` **has no modification time**. The ISO 9660 side provides timestamps, so if we rode on it as is,
     the date column would disappear for an `ISO 9660 + UDF` ISO.
  2. **There is no entry point that reads only the beginning** (`read_file` reads everything). It cannot satisfy the contract of `read_entry_bounded`
     — "do not extract beyond the limit" (#1091).
  3. `dir::decode_filename` applies `char::from_u32` one code unit at a time to CS0 compression ID 16 (UTF-16BE), so **surrogate pairs are silently dropped**
     (we measured `emoji-😀.txt` becoming `emoji-.txt`). The raw bytes do not remain in `UdfDirEntry`, so
     as long as we ride on the crate's listing, it cannot be fixed from outside.

  The crate's listing rereads the child's ICB only to fill in the kind and size (the "one extra seek per file" in Known
  Limitations), so scanning ourselves removes that duplication too.
  **The only exception is directly under the root** — the root's ICB is in the File Set Descriptor but
  `UdfVolume` does not expose it, so `IsoView::open` relies on the ECMA-167 4/14.4.3 convention that "the parent FID of the root
  points at the root itself" and goes through the crate's `root_dir()` exactly once. As a result, directly under the root is
  read twice (measured 1.0 to 1.3 ms for 500 items in the root, and 11 to 15 µs for a normal root). Avoiding it would mean
  owning the scan of the volume descriptor sequence and the resolution of the partition map ourselves.

  **Only the UDF fixtures are placed in the repository as the real thing** (`tests/fixtures/udf_only.iso` /
  `udf_iso9660.iso`, made with IMAPI2FS, with `FileSystemsToCreate` set to `4` and `5`). We do not write them on the spot as we do for Joliet because
  **writing them with code from the same line as the reading side would be self-consistent**.
  Each is 1.1 MB but mostly zeros, so git objects for the two together come to under 8 KB
  (measured 5,217 + 2,083 bytes). The check of the priority order
  **first confirms that the two namespaces return different answers** — if they return the same answer,
  a mutation that swaps the order passes through.

### LzhArchiveProvider

- **Supported extensions**: `.lzh`, `.lha`
- **Dependency crate**: `delharc` (with the `lhx` feature enabled)
- **Notes**: The LZH / LHA format. It can contain multiple entries.
  Along with ZIP, it is a **provider that takes an encoding**, and the same `Arc<ArchiveEncoding>` as ZIP is passed to `LzhArchiveProvider::new(encoding)` (#1633).
  The LZH header has nothing equivalent to ZIP's UTF-8 flag, and the character encoding of entry names can only be given from outside, so
  `uses_filename_code_page()` is `true`.
  **The default is CP932 (`LZH_DEFAULT_CODE_PAGE`), not the setting `zip_filename_encoding`**, and
  `filename_code_page_default()` declares it. Almost all LZH archives in existence are made by tools in the Japanese-speaking world, and CP932 is right even if the viewer's ACP is 1252. The priority order is
  **per-archive override → the format's default → the setting** (`ArchiveEncoding::code_page_for_format`).
  The decoding itself and the **lead-byte ranges** share `infrastructure/code_page.rs`. Because path separators are searched for on the byte string
  before decoding, which bytes are lead bytes of a two-byte character is taken from
  `GetCPInfo` so that it follows the code page (CP932 is `0x81–0x9F` / `0xE0–0xFC`, and
  GBK / UHC / Big5 are `0x81–0xFE`). If this were fixed, a name containing a character whose second byte is `0x5C` / `0x2F` would have its path split wrongly.
  Extraction and creation are unsupported (it is not in `ArchiveFormat`), so the specification takes effect only on the display of the listing.
- **The reader is `ArchiveSource` (#2149)**: instead of `delharc::parse_file`, `open_lzh_with` opens with
  `LhaDecodeReader::default()` + `begin_new(source)` (the same `LhaHeader::read` as `new` + building the
  decoder. The reason it is not `new` is in the next item). Failures are classified by looking at the reader's record first (`lzh_failure_or_io`, a delegation to
  `failure_or_io` the same as `tar_failure_or_io`). **It does not sort by the variant `LhaError::Io`**
  — when an archive is cut off partway, `delharc` synthesizes EOF itself into `LhaError::Io(UnexpectedEof)` (`stub_io::read_exact` / `bitstream`), so
  an `Io` without a reader record is on the archive side (`ArchiveError`).
  The body read (`read_prefix`) also has `std::io::Read for LhaDecodeReader` fold `LhaError` into an `io::Error` and
  return it, so an `AppError::Io` is turned back into `ArchiveError` depending on the presence of a record (`lzh_read_failure_or_io`).
  A file that is not lzh or an archive cut off partway is an `ArchiveError`, and an archive that cannot be opened is an `Io` with `raw_os_error`.
- **An empty archive is opened as "0 entries" (#2161)**: an lzh consisting of only the terminator byte `0x00` really exists
  — `lha a` of LHA for UNIX (`cmd_add` in `lhadd.c`) writes `write_archive_tail` (`putc(0x00)`) and creates an archive even if it could not read a single input
  (`cmd_delete` treats `new_archive_size <= 1` as "empty" and deletes the archive, so 0 bytes and 1 byte are the same "empty"). `LhaHeader::read` returns `Ok(None)` whether the first
  byte is `0x00` or EOF, and `LhaDecodeReader::new` turns that into
  `HeaderParse("a header is missing")`, but `begin_new`, which reads the same way, returns `Ok(false)`.
  `open_lzh_with` keeps this `bool` in `OpenedLzh::has_header`, and the scan loops (`entries_in` /
  `exists_in` / `read_entry_in`) never run because of `while has_header` and pass only through `end_of_walk` (the cancellation check), so
  `list_entries` gives `Ok(vec![])`, `exists(child)` gives `Ok(false)`, and `read_entry` gives
  "not found" (the same as an empty zip archive). **It does not decide by matching the error string** — the meaning of `Ok(false)` is
  the public API's specification, but the wording of a message can change between versions. **A 0-byte lzh is also an empty archive** (the same reading as `end_of_walk`
  accepting EOF without a terminator byte as a normal end. They could be split by whether the reader's cumulative
  `consumed` is 0 or 1, but there is no basis for splitting them). Garbage whose first byte is other than `0x00` is an `ArchiveError` as before
  (`a_non_lzh_file_is_an_archive_error`).
  **"Empty" can be said only when nothing follows the terminator marker (or EOF)** — `begin_new` returns `Ok(false)` if the first
  byte is `0x00` no matter how many bytes follow, so answering "empty" as is would make a zero-padded `.lzh` in the middle of being copied (`CopyFile` first reserves the length of the destination, and the unwritten area
  reads as 0) "certainly empty", i.e. the `Ok(false)` of `exists(child)` (the basis of "certainly absent" for tag cleanup / Undo)
  (the same shape as "fall to absent when it cannot be told" that #2139 / #2162 squashed). Only when there was no header does `open_lzh_with`
  probe the reader by 1 byte (`ensure_nothing_follows`; `into_inner` after `Ok(false)` returns the reader from `UnsupportedDecoder(take(0))`, so it does not panic), and if anything is returned, it is an
  `ArchiveError` (`a_zero_filled_lzh_is_not_an_empty_archive`). The empty archive that `lha a` creates is exactly 1 byte
  and 0 bytes is EOF, so the two canonical forms pass through this gate. **Garbage after a terminator byte in the middle of a body is not detected**
  (delharc reads a `0x00` during the scan as a normal end, and `end_of_walk` looks only at "cumulative >= end of body") — for a zero-padded file in the middle of being copied, only the first few already-written entries are visible, and the rest
  become "certainly absent". It is a hole from before #2161, and it could be closed by adding to `end_of_walk` a comparison of `ArchiveSource::metadata().len()` (the length of the open handle
  itself) with "terminator byte position + 1" (not yet filed).
- **Cancellation is checked at entry boundaries**: `next_file` is a sequential format that skips the body of the previous entry and then reads the next
  header, so as with tar, `check_cancellation` is called at the start of each entry in the scan loops (`entries_in` / `exists_in` /
  `read_entry_in`), and **after leaving the loop** it is checked by `end_of_walk` (which calls
  `check_cancellation` internally; next item) (a token set while skipping the final body is invisible to the loop body, because
  `next_file` returns `Ok(false)`. The same hole as #2109).
- **An archive cut off partway through a body is detected by the reader's consumed byte count (#2159)**: `delharc`'s `next_file` only reads the
  previous body to EOF with `discard_to_end` without looking at the remainder of the `Take`, and the following `LhaHeader::read` reads
  EOF as `Ok(None)` = a normal end. Left as is, `list_entries` would return a partial listing up to the truncation point as
  `Ok`, and `exists` would return everything after the truncation as `Ok(false)` ("certainly absent" = the basis for tag cleanup / Undo)
  (the same shape as rar #2150). The reader is wrapped in `Counted`, which counts the bytes that `read` returned
  (`open_lzh_with`; the four items the scan needs are in `OpenedLzh` = the decoder, the failure record, the cumulative byte count, and whether there is a first header),
  the cumulative count right after reading each header + `header.compressed_size` is noted as "the end of the body"
  (`body_end_of`), and in `end_of_walk` right after `next_file` returns `Ok(false)`, if the cumulative count has not
  reached it, it is an `ArchiveError`. Unlike rar, **there is no extra I/O** (`LhaHeader::read` does `read_exact` of exactly the requested amount, and the decoder's `new` does not read ahead, so the equality holds for every level and compression method.
  For level 1, `delharc` passes the `compressed_size` after subtracting the extension headers to `Take`, so it is the same).
  `end_of_walk` is the **single merge point for the end of a scan**, which also serves as the cancellation check, and is placed only just before an answer on the negative side (completion of a listing,
  the `Ok(false)` of `exists`, the "not found" of `read_entry`). It is not passed on the found side
  (the `Ok(true)` of `exists_in`, the body read of `read_entry_in`) — being able to read the matching header
  is the evidence that the previous body was all there, and in a cut-off archive, the `exists` of an entry before the cut is
  `Ok(true)` (even if the matching entry's own body is cut, it "exists"; `ArchiveError` appears only when `read_entry` reads that same entry).
  **Limits that cannot be detected**: an archive cut exactly at the end of a body (only the terminator byte `0x00` missing) cannot be told from a normal archive that does not write a
  terminator marker (`delharc` also reads EOF as a terminator). The form cut partway through a header becomes an `ArchiveError` first through `delharc`'s synthesized `UnexpectedEof` (#2149 above).
- **`exists` stops reading at the point of a match (#2160)**: `exists_in`, the same shape as tar's `exists_in`, returns `Ok(true)` on a file match or
  a directory prefix match (an implicit directory is decided during the scan with `starts_with("subdir/")`), and reads neither the matching entry's body nor the next header
  (`exists_stops_reading_at_the_first_match` pins it with an equality of consumed byte counts). Until #2159 it
  scanned to the end with `list_all_entries` and then searched with `any`, so even a match on the first entry read the whole archive, and for a large lzh on a NAS the existence checks of tab restore, tag cleanup and Undo
  cost the same as a listing.
  `list_directory` needs all the entries, so it still uses `list_all_entries`.

---

## Steps to add a new compression format

As an example, we show adding the `.xar` format.

### 1. Create the provider file

Create `src/infrastructure/xar_provider.rs`.

```rust
use crate::domain::archive_provider::{ArchiveEntry, ArchiveProvider, read_prefix};
use crate::domain::error::AppError;
use crate::infrastructure::local_filesystem::archive_source::{
    ArchiveSource, SourceFailure, SourceOpener, failure_or_io, io_or_recorded,
};
use std::path::Path;
use std::sync::atomic::AtomicBool;

pub struct XarArchiveProvider;

/// Drops a `xar` failure into `ArchiveError` (the `classify` of `failure_or_io`).
fn archive_error(e: xar::Error) -> AppError {
    AppError::ArchiveError(e.to_string().into())
}

/// Opens the archive. The reader is `ArchiveSource`, and the failure record (`SourceFailure`) is also returned to the caller.
fn open_archive<'a>(
    archive_path: &Path,
    cancel: Option<&'a AtomicBool>,
) -> Result<(xar::Archive<ArchiveSource<'a>>, SourceFailure), AppError> {
    let source = ArchiveSource::open(archive_path, cancel).map_err(AppError::Io)?;
    open_archive_with(source)
}

/// The side that receives a reader. A test passes a reader with an injected failure (`testing::Script`) here.
fn open_archive_with<'a, O: SourceOpener>(
    source: ArchiveSource<'a, O>,
) -> Result<(xar::Archive<ArchiveSource<'a, O>>, SourceFailure), AppError> {
    let failure = source.failure();
    let archive = xar::Archive::new(source).map_err(|e| failure_or_io(&failure, e, archive_error))?;
    Ok((archive, failure))
}

impl ArchiveProvider for XarArchiveProvider {
    fn supported_extensions(&self) -> &[&str] {
        &["xar"]
    }

    fn list_entries(
        &self,
        archive_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        let (archive, failure) = open_archive(archive_path, cancel)?;
        // TODO: scan the archive and build ArchiveEntry values. A failure to read each entry also goes through
        //       `failure_or_io(&failure, e, archive_error)` (the record is needed even after opening).
        todo!()
    }

    fn list_directory(
        &self,
        archive_path: &Path,
        internal_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<ArchiveEntry>, AppError> {
        // TODO: return only the entries directly under internal_path
        todo!()
    }

    fn exists(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<bool, AppError> {
        // TODO: check that the entry exists. The root returns Ok(true) without opening; if it could not be read, return Err (do not fold it into Ok(false))
        todo!()
    }

    fn read_entry(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        // TODO: read the entry contents (used for the viewer display and for extracting a nested archive)
        todo!()
    }

    fn read_entry_bounded(
        &self,
        archive_path: &Path,
        entry_path: &Path,
        limit: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<u8>, AppError> {
        let (mut archive, failure) = open_archive(archive_path, cancel)?;
        // TODO: get the Read for entry_path (the xar crate's entry type) from archive.
        //       If you can get it, just pass it to `read_prefix(reader, limit)`; the result is already
        //       an AppError, so look at the reader's record first with `io_or_recorded`:
        //       io_or_recorded(&failure, read_prefix(reader, limit))
        todo!()
    }
}
```

**Open the archive with `ArchiveSource::open`, and classify failures by looking at `SourceFailure` first.** `open_archive` / `open_archive_with` / `archive_error` in the example above are that pattern. The reason you must not pass `std::fs::File` directly to the crate, and how to handle reading entries after opening and the places that "skip one corrupt item", are in the
[Reading archive files](#reading-archive-files-archivesource) section above.

**Pass `cancel` to the reader as is (#2090).** Passing it to `ArchiveSource::open(archive_path, cancel)`
lets it stop the wait for resumption after a transient NAS error. What arrives as `Some` is the listing
(`ArchiveFileSystem::list_directory`), those callers that hold a token among the `read_entry_bounded` calls via `FileSystem::open_read_bounded`
— content search (`SearchFileSystem::walk`) and the leading hash of duplicate search
(`DuplicateScanJob::hash_file`) — and the bulk read of thumbnails (`FileSystem::read_many_bounded` →
`ArchiveProvider::read_entries_bounded`, #2636) (#2108). `exists` / `get_item` / `read_entry` (the unbounded
`open_read`) arrive as `None`, because the `FileSystem` side has no slot for a token, and the preview, entering a nested archive (UI thread), and
link resolution have no token at the origin even if there were a slot.
For formats that can be read by position (zip's central directory, the headers of 7z / cab, iso's directory records, and
the header and footer of single-file compression), the provider does not need to look at the token and abort on its own.

**Only the sequential formats that read the stream to the end also look for themselves at entry boundaries (#2109).** tar families
skip over the body of the previous entry (= pass it through the outer decoder) to advance to the next entry, so even a listing alone
decodes everything. The reader's token only takes effect on the wait for resumption after a transient error, and unless the reader fails
a cancel never arrives, so the scan loops of `TarArchiveProvider` (`*_in`) call
`transfer_utils::check_cancellation(cancel)?` at the start of each entry and leave with `AppError::OperationCancelled`
(`exists` likewise gives `Err(OperationCancelled)`, #2127). lzh is the same sequential format (`next_file` skips over the previous body), so `LzhArchiveProvider`'s `entries_in` / `exists_in` / `read_entry_in` look in the same way (#2149 / #2160). The granularity is one entry, and it does not stop while skipping over the body of one huge
entry. The merge point `ArchiveFileSystem::list_directory` folds the provider's `Err` into `OperationCancelled` after checking the token, so even if a provider returns this type directly it rides along the same.

**Always implement `read_entry_bounded` (#1091 / #1094).** The preview, link file resolution and
content search take "only the first N bytes" from this entry point, and entering a nested archive takes "everything up to the limit". `read_entry`, on the other hand, has no limit and
lets an entry with a high compression ratio consume a large amount of memory. A pre-guard by the size declared in the header does not hold (zip reads to the end without looking at the declaration,
and the enumerated size of single-file compression is `0` or modulo 2^32), so you must limit **the amount of decompression itself**.
The trait's default implementation only returns an error and does not fall back to `read_entry` (so that a provider that forgot to implement bounded does not silently disable
the defense), so if you do not implement it, those features cannot be used with this format.

There are three types of implementation:

| Format | Implementation |
| --- | --- |
| A `Read` for the entry can be obtained (zip / gz families / tar / lzh / cab / single-file compression) | Pass it to `read_prefix(reader, limit)` |
| It can read only the first `limit` bytes of the entry by itself (iso) | For ISO 9660, `read_entry_prefix` follows the extent and allocates and reads only `min(declared size, limit)`, and UDF (`iso_provider/udf.rs`, #1856) also returns up to `limit`. It does not return `ArchiveEntryTooLarge` |
| Entries are received sequentially through a callback (7z's `BlockDecoder::for_each_entries`) | Cut off by `take(limit)` from the target `Read`. For a solid archive, preceding entries are discarded into `io::sink()` to align the position. Decode only the needed blocks ([SevenZArchiveProvider](#sevenzarchiveprovider)) |
| It can only be read all at once (rar) | Decide in advance by the declared size. **However, confirm that the declaration is enforced on the library side** (libunrar clamps the output to the declared value). If it cannot return only the beginning, return `AppError::ArchiveEntryTooLarge` (#1094. If mixed into the generic `ArchiveError`, the caller cannot distinguish "over the limit" from corruption and the like, and cannot convert it to wording per use) |

**Bulk reading of multiple entries, `read_entries_bounded` (#2636).** The default implementation is a repetition of `read_entry_bounded`,
which is enough for non-solid formats. **For solid formats, override it and read the archive in one pass** — decoding again from the start for each item
becomes O(N²) for N items (measured in #1445: 93 seconds for 34 visible items). The contract is to deliver to each index exactly once. A failure of the whole archive (cannot open, a failure of the reader, cancellation) is delivered to all indexes not yet delivered with the same classification,
while the corruption of one block is delivered only to the requests of that block and it moves on to the next block (non-solid has one block per entry,
so one corrupt item does not take down the others). The ones that override it are 7z and rar (#2640). The helper `fail_undelivered`, which
distributes a failure to the undelivered indexes, is in `domain::archive_provider`, shared by both.

**The implementation pattern of `list_directory` (common to the other providers):**

1. Get all the entries with `list_entries`.
2. Narrow them down to the direct children that match `internal_path`.
3. Deduplicate with a `HashSet` (implicit directories).
4. Sort with directories first and then by name, and return.

See the implementations of `ZipArchiveProvider` and `TarArchiveProvider`.

### 2. Register the module

Add it to `src/infrastructure.rs`:

```rust
pub mod xar_provider;
```

### 3. Register the provider

The provider list is built by `archive_wiring()` in `src/infrastructure/archive_wiring.rs`
(#1972; production and tests go through the same function). `src/main.rs` only calls it, and the returned list is passed to
`SharedServices::new` and reaches `ArchiveSchemeProvider` via `build_scheme_providers`.
Add to the `vec!` of `archive_wiring()`:

```rust
// src/infrastructure/archive_wiring.rs (inside archive_wiring())
use crate::infrastructure::xar_provider::XarArchiveProvider;

let providers: Vec<Arc<dyn ArchiveProvider>> = vec![
    Arc::new(ZipArchiveProvider::new(encoding.clone()).with_password(password.clone())),
    Arc::new(SevenZArchiveProvider::new(password.clone())),
    Arc::new(TarArchiveProvider),
    Arc::new(RarArchiveProvider::new(password.clone())),
    Arc::new(GzArchiveProvider),
    Arc::new(XzArchiveProvider),
    Arc::new(ZstArchiveProvider),
    Arc::new(Lz4ArchiveProvider),
    Arc::new(CabArchiveProvider),
    Arc::new(IsoArchiveProvider),
    Arc::new(LzhArchiveProvider::new(encoding)),
    Arc::new(XarArchiveProvider), // added
];
```

The **first** provider whose `supports()` returns true is selected. When a provider that handles
compound extensions, such as `TarArchiveProvider`, conflicts with one that handles simple extensions, such as `GzArchiveProvider`,
write an exclusion condition on the `supports()` side to make them mutually exclusive (so it does not depend on the current order).

### 4. Add the extension to file type detection (required)

**If you skip this step, pressing the Enter key does not recognize it as an archive, and the OS file association dialog opens.**

Add the extension to the `is_archive_extension()` function in `src/domain/archive_provider.rs` (both the physical file system and the entries inside archives share this function to decide `FileType::Archive`):

```rust
pub fn is_archive_extension(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.ends_with(".zip")
        // ... existing extensions ...
        || lower.ends_with(".xar")  // added
}
```

This function only returns a `bool` for "is it an archive extension or not", and **does not distinguish which extension matched**.
It is a chain of `||`, so **the order of writing does not affect the result** (in fact, in the existing implementation `.tar` comes before `.tar.gz`).

A compound extension (such as `.tar.xar`) needs no addition if its latter half is enumerated on its own (`.xar` in this example), and
only if the simple one is unsupported is it enumerated explicitly. Which provider is responsible is decided not by this function but by
each provider's `supports()` override
(`TarArchiveProvider` picks up compound extensions, and `GzArchiveProvider` and the like exclude `.tar.*`).

### 5. Add the dependency crate to Cargo.toml

```toml
[dependencies]
xar = "x.y.z"  # match the actual xar crate name and version
```

### 6. Write tests

#### Unit tests (inside the provider file)

Add to the `#[cfg(test)]` block of `src/infrastructure/xar_provider.rs`:

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn fixture_path(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests")
            .join("fixtures")
            .join(name)
    }

    #[test]
    fn test_xar_provider_integration() {
        // Use a test fixture
        let provider = XarArchiveProvider;
        let entries = provider.list_entries(&fixture_path("test.xar"), None).unwrap();
        assert!(!entries.is_empty());
    }
}
```

Build the fixture path from `env!("CARGO_MANIFEST_DIR")`, not a relative path
(so it does not depend on the current directory). See the tests of `RarArchiveProvider`.

**Place two tests that swap the reader** ("if it cannot be resumed to the end, it returns `Io`" and "a single transient failure is resumed and
the read succeeds"). Pass the bytes of the archive to `archive_source::testing::Script`, schedule a failure with
`schedule_read_failure`, then make it a reader with `ArchiveSource::with_opener(script, Duration::ZERO, None)`
and pass it to `open_archive_with`. The model and the conditions under which they fail are in the table in
[Reading archive files](#reading-archive-files-archivesource) above.

#### Preparing test fixtures

For formats that the dependency crate can write (ZIP / 7z / tar families / gz / xz / zst / lz4), we adopt the approach of generating the archive in
`tempfile::tempdir()` inside the test. This avoids putting binaries in the repository,
and the expected values can be read from the test. Prefer this for new formats too.

Only for formats that cannot be generated (or are cumbersome to generate), place real files in `tests/fixtures/`.
The formats that currently have fixtures are the following three (`.iso` includes the two for UDF):

```
tests/fixtures/test.rar            # A basic file and directory layout (RAR4)
tests/fixtures/implicit_dirs.rar   # A layout containing implicit directories (RAR4)
tests/fixtures/rar5_single.rar     # RAR5, 1 entry (a copy of data/solid.rar bundled with the unrar crate, #2150)
tests/fixtures/rar5_encrypted_headers.rar  # RAR5, header-encrypted, key password (a copy of data/comment-hpw-password.rar in the same, #2151)
tests/fixtures/rar4_encrypted_files.rar    # RAR4, contents only encrypted, key unrar (a copy of data/crypted.rar in the same, #2151)
tests/fixtures/rar5_solid_multi.rar  # RAR5, solid, 4 entries (uudecoded from libarchive's test_read_format_rar5_multiple_files_solid.rar.uu, BSD-2-Clause, #2640)
tests/fixtures/rar4_solid.rar        # RAR4, solid, 2 entries (rarfile's test/files/rar3-solid.rar, ISC, #2640)
tests/fixtures/test.lzh
tests/fixtures/test.iso
tests/fixtures/udf_only.iso        # UDF only (#1856)
tests/fixtures/udf_iso9660.iso     # Both UDF and ISO 9660 (#1856)
```

For the existing generation helpers, see `make_test_7z` in `src/infrastructure/sevenz_provider.rs` and
`make_test_zip` / `make_inner_tar_gz` in `tests/archive_filesystem_test.rs`.
`.iso` has real files in the list above, but only the Joliet verification is
made on the spot by `build_iso` in `src/infrastructure/iso_provider.rs` using `hadris-iso`'s writer
— for the contrast that **the difference between the two ISOs is only one byte string, the padding of the escape sequence field**,
generating them and rewriting one place is easier to read than placing two real files.

#### Integration tests (optional)

You can add tests of the combination with `ArchiveFileSystem` to `tests/archive_filesystem_test.rs`.

### 7. Verify

```bash
cargo check
cargo test xar       # Run only the new tests
cargo clippy --all-targets -- -D warnings
```

---

## Path normalization rules

The path rules that every provider must follow:

| Rule | Details |
|------|------|
| Separator | Paths inside an archive always use `/` (convert `\` to `/`) |
| Trailing slash | Strip the trailing `/` from the path passed to `list_directory` before comparing |
| Root | An empty string or `"."` represents the root |
| `.` segments | Drop `.` segments from entry names (`./a` → `a`, a bare `./` is the root itself); `..` and names that merely start with `.` stay. `tar -cf x.tar -C dir .` writes every entry with a `./` prefix. Windows' `tar.exe -a` writes the prefix into 7z and zip as well. The tar, 7z, rar and lzh providers share `archive_entry_name::normalize_entry_path` (#3050, #3078); lzh's `decode_path_bytes` already drops `.` and `..` while decoding. zip goes through `zip_utils::normalize_path`, the same rule with a directory's trailing `/` kept, on both the browsing side (`zip_provider`) and the editing side (`zip_edit`), so a rename or delete finds the entry the listing shows (#3193). If a 7z, rar or zip stores both `./a` and `a`, the entry spelled exactly like the request wins over the dot spelling (`spells_dot_segments`), the first of each kind otherwise; `zip_edit` refuses to edit such a zip, since every edit of `a` would hit both |
| `..` and `C:` segments | Keep them: the listing shows what the archive says, and a provider does not decide where a name may land. The consumers check every name before it becomes a local path — extraction with `safe_out_path`, a copy / move out of the archive with `fs_boundary_path::check_transfer_child_name` in `copy_one_item` (and, for the subfolders of a narrowed copy, in `expand_masked` / `expand_excluded` and `ensure_dest_subdir`), and a drag out with `is_plain_child_name` in `collect_entries` (#3211). A new consumer that turns an entry name into a path must check it the same way |
| Implicit directories | Infer parent directories from file paths and return them as entries with `is_dir: true` |
| Deduplication | Use a `HashSet<String>` so that entries with the same name are not duplicated |

## Timestamp rules

`ArchiveEntry::last_modified` is a `SystemTime` (a point in time based on UTC). Choose the conversion method according to the
reference of the timestamps the storage format has:

| Source data | Examples | Conversion |
|------|------|------|
| **MS-DOS format** (local time with no time zone information) | ZIP / RAR / CAB / LZH (level 0/1) | Use the helpers in `infrastructure::dos_time` and interpret it **as local time** |
| UTC-based | 7z (Windows FILETIME) / tar and gz (Unix epoch seconds) / LZH (level 2/3) / UDF | Through the checked conversions in `infrastructure::filetime_utils` (`unix_to_system_time`, `datetime_to_system_time`, `ticks_since_1601_to_system_time`); a date they refuse is no date. tar takes the pax `mtime` record before the ustar field |
| With an offset | ISO 9660 (GMT offset field) | Apply the offset and then convert with `datetime_to_system_time`. A Rock Ridge date it refuses is no date; one that is not a date at all (month 0) gives way to the date of the directory record |
| No timestamp | xz / zst / lz4 / bz2 | Get it from `std::fs::metadata` |

If you treat the MS-DOS format as UTC, the display side (`item_model`) reconverts it to `DateTime<Local>`, so it looks advanced by
the time zone offset (#1154). The DST fold convention is also consolidated in `dos_time`, so do not write the same conversion afresh in a new provider.

Never build the `SystemTime` with `UNIX_EPOCH + Duration` or a `From` conversion (chrono's, or sevenz-rust2's for
`NtTime`) unless the format itself bounds the year **at both ends**. On Windows a `SystemTime` runs from 1601 to the
year 30828, those panic outside, and one such entry used to fail the whole listing (#3415). The Windows `tar.exe`
reaches the upper end from an ordinary file dated 2242 or later: it writes the right date into a pax record and a
base-256 value into the ustar field that decodes to a far later date. A four-digit year keeps a date below the upper
end only: the long form of a Rock Ridge date can be before 1601 (#3448).

Given that tests run only in the time zone of the machine running them, write regression tests to verify not "what time it is in UTC" but
**"the wall clock of the input == the wall clock after converting back to `DateTime<Local>`"**.
RAR is the exception: libunrar hands back a bit string already converted to the local time of the running machine, so
its test asserts the stored absolute instant in UTC instead (#1171).
The other forms (asserting an absolute instant, injecting a time zone with DST, passing the code page) and why a
second time zone cannot be tested locally are in [Testing strategy: Time zone and code page](testing_strategy.md#time-zone-and-code-page).

## Testing strategy

- **Unit tests**: the `#[cfg(test)]` block in each provider file. Use archives generated in `tempfile::tempdir()` or the real files in `tests/fixtures/` (see "Preparing test fixtures" above).
- **Integration tests**: `tests/archive_filesystem_test.rs`. They verify the combination of `ArchiveFileSystem` + providers, and nested archives.
- **Mocks**: `MockArchiveProvider` / `MockFactory` in `src/tests/mocks/archive_mock.rs` are used in domain and application layer tests (such as the scheme resolution tests in `filesystem_router.rs`).

Tests of pure archive operations do not depend on the Win32 API, but the crate is Windows-only, so they too run on Windows only.
