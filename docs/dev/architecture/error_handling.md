# Error Handling Policy

NextFiler's error handling is unified in a type-safe design centered on `AppError`.
Domain-typed errors are defined with `thiserror`, and propagation with the `?` operator and `map_err` keeps the responsibilities of the layers clearly separated.

Implementation: [`src/domain/error.rs`](../../../src/domain/error.rs)

---

## Using `anyhow` and `thiserror` appropriately

| Crate | Purpose | Applicable layer |
|---------|------|-------|
| `thiserror` | Defining `AppError` (type-safe, pattern-matchable) | Domain layer only |
| `anyhow` | **Prohibited in domain / application / infrastructure**. Allowed only as the return value of the presentation functions that create Win32 controls and dialogs | Presentation only |

**Rule:** Do not use `anyhow::Error` or `Box<dyn Error>` in the function signatures of domain / application / infrastructure.
Every `Result` is a `Result<T, AppError>`, so that all variants can be handled by pattern matching.

**Actual state (as of 2026-10):** `anyhow` appears only in presentation and in the test mocks that implement it (`src/tests/mocks/`), and
there is not a single occurrence in domain / application / infrastructure. The use in presentation is centered on the functions that create Win32 controls / dialogs and
return an `HWND` (`ViewFactory`, `DialogService` and the `show_*` of each dialog, `control_builder`, `DialogHelper`),
adding context with `anyhow!` to the failure of window creation. Do not bring failures that should be expressed as an `AppError` (file operations, authentication, paths)
in here.

---

## `AppError` variants

The main ones are listed (the definition of `AppError` is authoritative for the full set).

| Variant | Fields | Where it is used |
|-----------|----------|---------|
| `Io(io::Error)` | automatic conversion by `#[from]`, or an `ErrorDetail` carried inside through `into_io` | I/O operations of `std::fs` and the Win32 API |
| `PermissionDenied(String)` | Path information | No read / write permission |
| `PathNotFound(String)` | Path information | The file or directory does not exist |
| `AlreadyExists(String)` | Path information | A file or directory with the same name exists |
| `ServerRenamed { requested, actual }` | The two names | The name was taken concurrently and the server gave the item another name, under which it remains (#2975) |
| `AuthenticationError(ErrorDetail)` | Detail text (key or raw string) | OAuth flow failure, token acquisition failure |
| `AuthenticationCancelled` | — | The user denied or canceled on the OAuth consent screen (`error=access_denied` in the callback). The only place that creates it is `oauth_token_provider::outcome_into_result`. It is separate from `AuthenticationError` because the surface differs—this one is a `Notice` (an informational toast), so that no modal is shown for a "deny" the user pressed themselves (#1659) |
| `CredentialsNotConfigured(String)` | Service name | The client_id / client_secret etc. of a cloud service (OAuth) are not registered. For connection file systems, see `ConnectionNotRegistered` below |
| `ConnectionNotRegistered(String)` | Endpoint (`scheme://host:port`) | The connection profile or credentials of a connection file system (SFTP/FTP/WebDAV/S3/Seafile) have not been saved (#2720). Navigation sees this resolution failure and guides the user to the connect dialog |
| `ConnectionAmbiguous { endpoint, count }` | Endpoint, count | Multiple connections are saved for the same endpoint and cannot be chosen from the address (S3 / Seafile. #2720) |
| `Unauthorized` | — | The token is invalid or expired (re-authentication needed). It has its own key `error-unauthorized` (before #1652, the fixed text `"Unauthorized"` was inserted into `error-authentication`) |
| `AuthorizationScopeInsufficient(String)` | Service name | The scope of the access token is insufficient (a forced re-consent is needed. Example: Google Drive 403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`) |
| `GoogleDriveNotDownloadable(Option<String>)` | Item name (`None` if it cannot be looked up) | Download of an item that exists only on Drive and **does not support export either** (#1868. 403 `fileNotDownloadable`). It is the same 403 as insufficient scope, so it is separated by type. **The key is split by whether a name is present** (PR#1876 review P2)—inserting an empty string would produce a broken sentence like "'' is …" (an empty quoted name). In #1874 Google Docs / Sheets / Slides and the like became exportable through `export`, so **the text does not name those** (what remains are Forms, Sites, etc.) |
| `GoogleDriveExportTooLarge(Option<String>)` | Item name (`None` if it cannot be looked up) | The 10 MB limit of an export (`files/{id}/export`) was exceeded (#1874. 403 `exportSizeLimitExceeded`). It is the **same 403 as the two above but the user's next move differs** (not signing in again or giving up, but "download it from the browser"), so without separating it the raw JSON would be shown |
| `InvalidPath(ErrorDetail)` | Detail text (key or raw string) | A path that cannot be parsed or is malformed |
| `InvalidFileName(ErrorDetail)` | Detail text (key with the name, or the raw name) | A file name the OS does not accept |
| `OperationCancelled` | — | The user canceled the progress dialog |
| `ArchiveError(ErrorDetail)` | Detail text (key or raw string) | ZIP read / write failure |
| `ConfigError(ErrorDetail)` | Detail text (key or raw string) | Failure to read or parse the settings file |
| `Unknown(ErrorDetail)` | Detail text (key or raw string) | Unknown cause (use minimally) |
| `InternalError(ErrorDetail)` | Detail text (key or raw string) | An unexpected internal state such as Mutex poisoning |
| `SharePointError(ErrorDetail)` | Detail text (key or raw string) | SharePoint Graph API error |
| `OneDriveError(ErrorDetail)` | Detail text (key or raw string) | OneDrive Graph API error |
| `GoogleDriveError(ErrorDetail)` | Detail text (key or raw string) | Google Drive REST API error |
| `DropboxError(ErrorDetail)` | Detail text (key or raw string) | Dropbox REST API error |
| `BoxError(ErrorDetail)` | Detail text (key or raw string) | Box REST API error |
| `Unsupported` | — | An operation not implemented on this file system |
| `ShellEnumUnsupported(String)` | Display name | An item of the shell namespace does not support enumeration (its parsing name can be resolved but it cannot be bound to the enumeration handler. #1572) |
| `RecycleBinItemNotOpenable` | — | An attempt to open an item in the Recycle Bin (#1672). It takes no argument because what arrives is the `$R…` internal representation and there is no name that can be shown |
| `ExternalOpenFailed(String)` | URI scheme | Failure to launch an external app / browser (Office not installed, etc., #857) |
| `ExternalOpenUnavailable` | — | The URL of the external open destination cannot be prepared in the first place (a URL resolution failure or a row whose source FS cannot be resolved, #858; since #2880 an FS without a Web URL fetches the file and opens a read-only copy instead) |
| `SmbConnectionError` | `message: ErrorDetail, win32_code: Option<u32>` | SMB connection failure (with a Win32 error code) |
| `SmbAuthError` | `server: String` | SMB authentication failure |
| `SmbTimeout` | `server: String` | SMB connection timeout |
| `Unresolved(Arc<AppError>)` | The reason the resolution failed | The `FileSystem` of that location has not been resolved yet (#1802). It appears when cloud / connection tabs that were open at the previous exit are restored before sign-in or connection. **The only creator is `UnresolvedFileSystem`** |
| `FileSystemRetired(String)` | Endpoint | An operation on an FS that has been invalidated by disconnection / deletion (#1593). Unlike `ConnectionNotRegistered`, it does not guide to the connect dialog (it appears when a running job that is still holding the FS just released touches it). `Recoverable` |
| `UnsupportedScheme(String)` / `UnsupportedUrl(String)` | The scheme part (`dropbox://`) / the whole URL | A `scheme://` that matches no scheme, and an `http(s)://` that cannot be interpreted as a supported cloud (#1302). Correcting the spelling does not fix it, so it is separated from `InvalidPath` |
| `SharingLinkHasNoChildren(String)` / `SharingLinkNotInAccount(String)` | The spelling of the child / the sharing link URL | A child under a sharing link was pointed to by name (#1808) / the item the sharing link points to is not in one's own account (#1806) |
| `FileTooLargeForFileSystem { name, file_system }` | Item name / `FAT` or `FAT32` | A file over 4 GiB - 1 byte to a FAT family destination, refused before the first byte (#3375; measured: otherwise OS error 112 after about 4 GB and a half file is left). `Blocking`: an extraction stops at the entry and shows a modal with the name; a transfer shows it in the result list |
| `SearchUnsupported(ErrorDetail)` / `OverwriteUnsupported(String)` | A localized reason text / item name | A search that cannot be run with the combination of base and condition (#652 / #1301), and an overwrite to a destination that does not support overwriting (#1102 / #1124). Both are `Recoverable` |
| `UntrashableName(String)` | Name | An attempt to delete, as a send to the Recycle Bin, a name that cannot be sent to the Recycle Bin (a trailing period, etc.) (#1706), or a path of `MAX_PATH` (260) or more on a location with a Recycle Bin, which the shell would delete permanently and silently (#3048). It does not silently fall to permanent deletion |
| `ItemsNotDeleted(String)` / `ItemsNotDeletedAccessDenied(String)` / `ItemsNotDeletedInUse { names, apps }` | Names of the items that did not disappear (+ holders) | Items that remained without being deleted (#1706 / #1450 / #1348). The shell's delete returns success if even one item is loaded, so the remainder is carried by type. When the holder could be named with the Restart Manager, `InUse` |
| `FileInUse { name, apps }` | Name + holders | The creation / rename / deletion of a single item that does not go through the shell failed with a sharing violation, and the holders could be named (#1348) |
| `WriteAccessDenied(String)` | Path | Access denied in a local write that does not go through the shell (#2343). Created by `local_filesystem::write_denied` only at the place of the write (not used for a denied read) |
| `ItemsNotTransferred(String)` / `UnaddressableDestination(String)` / `AclNotAdjusted(String)` | Item name / destination folder name / item name | Items that were not transferred (#1720), a name of an ancestor of the destination that the shell cannot point to (#1720), the transfer finished but only the adjustment of access rights failed (#1583) |
| `AttributesNotChanged` / `TimestampsNotChanged` / `TextNotConverted` | `{ names, cause, mixed }` | A partial failure of an attribute change (#2668), a timestamp change (#2672) and a text conversion (#1369). The list of names does not fit in a toast, so it is modal |
| `ItemsNotSynced` | `{ names, cause, mixed }` | A folder sync left out items whose source name cannot be placed at the destination (#3234 / #3211). `names` are relative to the sync roots. Unlike the variants above, `cause` is a `Box<ErrorDetail>` already lowered from the transfer row's `FailureDetail` (the row holds no `AppError`). Modal for the same reason |
| `TextUndecodable` / `TextUnmappable` / `TextFileTooLarge` | Encoding name, character, limit | Individual failures of a text conversion (#1369) |
| `DecryptKeyUnavailable` | — | Decrypting EFS encryption failed with access denied (#2668). The guidance to elevate would mislead, so it is separated from `WriteAccessDenied` |
| `ArchiveEntryTooLarge(String)` / `UnsupportedArchiveFormat(String)` | Path in the archive / archive name | A bounded read exceeded its limit (#1094), a format that cannot be extracted (view-only formats, #1275) |
| `ArchivePasswordRequired(String)` / `ArchivePasswordIncorrect(String)` / `ArchiveIntegrityFailed(String)` / `ArchivePasswordUnsupportedFormat(String)` | Archive name / format label | The key of an encrypted archive (#1397). "A key is needed", "the key is wrong" and "the integrity check after decryption failed" are separated because whether to prompt again and whether to discard the stored key differ. A creation request for a format that cannot be keyed, such as the tar family (#1650) |
| `SplitTooManyParts(String)` / `SplitPartsMissing(String)` / `SplitPartsAmbiguous(String)` | Size notation / part name | In splitting / joining files (#868): too many parts, a gap in the sequence numbers, multiple parts with the same name. All are `Recoverable` |
| `RestoreFailed(usize)` / `RecycleBinDeleteFailed(usize)` | Count | The number of items that could not be restored from the Recycle Bin (#563 / #1326), and the number not found in a permanent deletion (#1600) |
| `ElevationFailed(String)` / `ElevationUntrusted` / `EditActionUnavailable` / `ShortcutTargetNotFound(String)` | The Win32 failure reason / — / — / the target | Failure to launch as administrator or no trustworthy executable (#1360), the absence of an app that answers the `edit` verb (#1886), a broken link (#1054) |
| Link family: `LinkPrivilegeRequired` / `HardLinkAcrossVolumes` / `LinkReplacesSource(String)` / `LinkReplaceKeptAside { .. }` / `LinkUndoIncomplete { .. }` | Item names, etc. | Link creation (#1342): insufficient privilege, across volumes, overwriting the link target itself (#2095); the existing item that was set aside because overwriting failed could not be restored (#2359); a link left without being deleted by Undo (#2369). The last two are modal because the name of the user's item has changed |
| `NetworkUnreachable { server }` | Server name | The reachability probe before enumeration found no response (#1376). It may be fixed by a retry, so `Recoverable` |
| `NoMediaInDrive(String)` | Drive root (`D:\`) | A local listing got `ERROR_NOT_READY` on a removable or optical drive: an empty DVD drive or card reader slot (#3000). The same code from a disconnected mapped network drive stays `Io`. Inserting a disk fixes it, so `Recoverable` (a toast, so passing the drive in the tree does not stop the cursor) |

The behavior of each variant is determined by the three methods of `error.rs` as the **sole mapping source**. The notification side
(`ErrorPresenter`) does not enumerate them again.

- `message_key()` — the mapping to a Fluent i18n key
- `message_args()` — the named arguments inserted into the message (`{$message}` / `{$name}` / `{$names}` / `{$service}` / `{$server}` / `{$scheme}`, etc. `message_args()` is authoritative for the full list of argument names). The values are `ErrorDetail`s, and **resolution is at display time**
- `severity()` — the severity (`Notice` / `Recoverable` / `Blocking`). The criterion for choosing the notification route (toast / dialog)

### Unwrap wrappers before dispatching (#1802)

`Unresolved` is a wrapper that only carries the **provenance** "it was grabbed without going through resolution", and the
behavior seen by the user is the same as the inside—all three methods above delegate to the inside. If the wording differed from when the same location is
typed directly into the address bar, it would newly create #1802 itself: "only when opened from a tab does it say something different".

**A decision that dispatches on the variant must go through `AppError::root_cause()`.** If it is passed through as it is, the same
failure goes to a different branch only when it comes via a tab (`presence_from_app_error` is a live example: left wrapped,
"definitely absent" turns into "undecidable" and the fallback to an ancestor stops working).

---

## Do not write message text into a payload (#1652)

**The payload that a variant carries is inserted as it is into `{$message}` etc. of the catalog and shown on the
screen as it is.** In `error-search-unsupported = {$message}`, the entire body is the payload.
Therefore, if message text in Japanese (or English) is hard-coded into a payload, **it is shown in that language
in every locale**—`AppError::AuthenticationError("<a Japanese message: the browser failed to launch>")` becomes
`Authentication error: <a Japanese message: the browser failed to launch>` in the en locale.

Message text that a developer writes must always go through the catalog. Put the detail text under an `error-detail-*` key and carry it **as a key and arguments**
in an `ErrorDetail`.

```rust
// Fixed message text
Err(AppError::AuthenticationError(ErrorDetail::key(
    "error-detail-browser-launch-failed",
)))

// When attaching a message from the OS / an external source. Pass the variable part as an argument
Err(AppError::ArchiveError(ErrorDetail::key_with(
    "error-detail-temp-dir-create-failed",
    vec![("message", e.to_string())],
)))

// Strings that are not to be translated (from the OS / an external API, paths, item names) are Raw. There are `From<String>` /
// `From<&str>`, so `.into()` is enough.
Err(AppError::AuthenticationError(e.to_string().into()))

// A failure the user cannot act on beyond reporting it: a translated sentence plus one technical token in `{$detail}`
Err(AppError::ArchiveError(ErrorDetail::with_diagnostic(
    "error-detail-archive-damaged",
    "udf icb: descriptor CRC mismatch",
)))

// A failure that has to travel as an `io::Error` (`Write`, or code that dispatches on `kind()`)
Err(AppError::Io(
    ErrorDetail::key("error-detail-fs-no-write").into_io(io::ErrorKind::Unsupported),
))
```

`ErrorDetail::with_diagnostic` is the only way English prose written in this repository may stay in a payload, so searching for that name lists all of it. Reserve it for failures where the words carry nothing the user can use; anything with a next step gets a full sentence in the catalog.

`into_io` wraps the detail in [`IoDetail`](../../../src/domain/error.rs), which keeps `kind()` and hands the key to `{$message}` at the one place that reads `Io`. Do not rebuild such an `io::Error` with `io::Error::new(e.kind(), e.to_string())`: `Display` prints the key, so the raw key reaches the screen. Use `duplicate_io_error`, and wrap an `AppError` with `io::Error::other(error)` rather than `io::Error::other(error.to_string())`.

### Do not resolve at creation time

`ErrorDetail::Localized` carries **only the key and arguments**, and resolution is done at display time (`ErrorPresenter::localize`).
It must not be resolved with `fl!` at creation time—a language change takes effect immediately without a restart
(`i18n::change_language`), and jobs run on worker threads, so **the language at the time the error was created and the language
at the time it is shown on the screen can differ**. If it is fixed at creation time, only the outer message is resolved in the new language,
and languages get mixed within a single sentence.

Two consequences follow from this convention.

- **`domain` cannot call i18n** (`guide.md` 1.4). Therefore the `Display` generated by `thiserror`
  does not resolve, and `ErrorDetail::Localized` **outputs the key as it is**.
- Hence **`e.to_string()` must never be shown to the user**. A raw key would appear on the screen. Text for the user
  must always go through `ErrorPresenter::localize` (or `localize_parts`). `Display` is for logs only.

The **arguments** of `ErrorDetail::Localized` are also `ErrorDetail`s and can be nested (#2363). The variants that
wrap a partial failure (`AttributesNotChanged` / `TimestampsNotChanged` / `TextNotConverted` /
`ImageNotRotated` / `LinkReplaceKeptAside`) insert the causing error into `{$cause}` as a key and arguments through `AppError::as_detail()`,
and `ErrorPresenter::localize_detail` resolves even the inside in the same
locale. `ItemsNotSynced` (#3234) carries its cause already as that detail (taken from the transfer's
`FailureDetail`), and inserts it as is. Do not flatten the cause with `to_string()` and insert it (a raw key would appear).
The arguments of `ErrorDetail::key_with` are strings that are not translated, so they are carried as `Raw`.

Also do not create a consumer that **holds** an already-resolved string. `ViewPlaceholder::Error` holds the key and arguments and
resolves them with `ErrorPresenter::localize_parts` at every draw (if it held a string, it would stay stuck in the old language
even after the language is switched). The reasons kept per item for a later row or toast (`FileHashEntry`, `FolderSizeEntry`, the
checksum verdicts, `CreateDirsOutcome::failed`) are `ErrorDetail`s for the same reason: take them with `AppError::as_detail()`,
not `to_string()`.

### What binds this

| Test | What makes it fail |
| --- | --- |
| [`tests/error_message_i18n_test.rs`](../../../tests/error_message_i18n_test.rs) | A string literal containing Japanese inside the parentheses that follow `AppError::<variant>` / `ErrorDetail::<…>` |
| [`tests/error_message_i18n_test.rs`](../../../tests/error_message_i18n_test.rs) (English, #2972) | English prose in production code inside `AppError::…` / `ErrorDetail::…` / `io::Error::…` / `P::make_error`, other than `with_diagnostic`. |
| [`tests/error_locale_deferral_test.rs`](../../../tests/error_locale_deferral_test.rs) | When the language is switched after creation, the outer text and the detail text (including the cause nested in `{$cause}` of a wrapper type, #2363) do not follow together |
| `error_detail_messages_are_translated_in_the_reference_locale` (`i18n.rs`) | Japanese remaining in an `error-detail-*` of the en catalog |
| [`tests/error_message_key_catalog_test.rs`](../../../tests/error_message_key_catalog_test.rs) | A key returned by `message_key()` (#1868) or an `error-detail-*` key written in `src/` (#2972) that is missing from a catalog. **A misspelling still passes the type check and breaks only when that error actually occurs**—`all_locales_have_identical_message_keys` looks only at the agreement between ja and en, so a key missing from both slips through |
| `every_error_detail_construction_passes_the_arguments_its_text_uses` (`tests/error_message_key_catalog_test.rs`, #2974) | An `ErrorDetail::key` / `key_with` / `with_diagnostic` in `src/` whose arguments differ from the variables its catalog text uses, which would show `{$detail}` on screen. A call inside another macro, or a `key_with` whose arguments are not a `vec![…]` at the call, is not seen |
| [`tests/cloud_error_locale_test.rs`](../../../tests/cloud_error_locale_test.rs) (#2974) | A cloud error that does not read in Japanese through `ErrorPresenter::localize`: a raw key, an unfilled argument, or an untranslated nested cause |

The check for Japanese literals does not distinguish by variant (it is uniform). The `{$name}` / `{$path}` family of payloads is
data, so Japanese would in principle be fine, but holding that distinction mechanically would lean toward silently passing when the table drifts,
so the side that fails noisily was chosen. When you want to put Japanese data in a test, bind it to a variable and
pass that.

---

## Error propagation patterns

### 1. Automatic propagation with the `?` operator (basic)

Between functions that return the same `AppError`, propagate with `?`.

```rust
// application/auth_service.rs
pub fn start_login(&self, parent: Option<isize>) -> Result<AuthToken, AppError> {
    let token = self.provider.login(&self.config, parent)?;
    self.storage.save(&token)?;
    Ok(token)
}
```

### 2. Type conversion with `map_err` (infrastructure layer)

Convert the error of an external crate into an `AppError`.

```rust
// infrastructure/local_filesystem/crud.rs
std::fs::create_dir_all(parent).map_err(AppError::Io)?;

// infrastructure/auth/oauth_token_provider.rs
client.post(&url).send().await
    .map_err(|e| AppError::AuthenticationError(e.to_string().into()))?;
```

`io::Error` has the `#[from]` attribute, so it can be passed directly to `AppError::Io`.
Other external crate types are converted by taking the message out with `.to_string()`.

### 3. Conversion with a custom message via `ok_or_else`

Add context when converting an `Option` into a `Result`.

```rust
// infrastructure/local_filesystem/crud.rs
path.parent()
    .ok_or_else(|| AppError::InvalidPath(ErrorDetail::key("error-detail-path-no-parent")))?;
```

### 4. Conditional branching with `match` (retry, fallback)

Use it when handling branches by the kind of error. The automatic retry of `Unauthorized` is the typical example.

```rust
// infrastructure/graph_filesystem.rs (GraphFileSystem::list_directory)
// Only SharePoint retries (P::should_refresh_on_unauthorized())
let items = if P::should_refresh_on_unauthorized()
    && matches!(result, Err(AppError::Unauthorized))
{
    self.auth_service.force_refresh()?;
    block_on_async(self.list_directory_async(path))??
} else {
    result?
};
```

---

## Responsibilities per layer

```
Infrastructure layer
  std::io::Error ──map_err──> AppError::Io
  reqwest::Error ──map_err──> AppError::AuthenticationError
  zip::Error     ──map_err──> AppError::ArchiveError
        ↓ the ? operator

Application layer
  Propagates Result<T, AppError> to the caller with ?
  Where a state change across layers is needed, as with Unauthorized, handles it with match
        ↓ the ? operator

Presentation layer
  Catches Err(e) → posts with ErrorPresenter::post_notify, and the delivery destination
                   automatically chooses a toast / dialog according to severity and shows it
```

The Infrastructure layer **creates and converts** errors. The Application layer basically only **propagates**, and
the Presentation layer is the only one that **consumes** errors (displays them to the user).

---

## Error display policy in the UI

### The standard entry point `ErrorPresenter::post_notify`

User notification of an `AppError` is, in principle, unified into
`ErrorPresenter::post_notify` in [`src/presentation/error_notification.rs`](../../../src/presentation/error_notification.rs).
The caller only passes the `AppError`, and whether it is shown as a toast or a
modal dialog is **decided automatically** from `AppError::severity()`
(the criterion is concentrated in `severity()`, and callers do not judge which to use).

```rust
ErrorPresenter::post_notify(window, &crate::fl!("error-title-default"), &e);
```

**The point is that it is "post", not "show"** (#1957). A notification can become a modal dialog, and
`MessageBoxW` also delivers already-posted `AppMessage`s to the `wnd_proc` of the same thread inside the OS, so
showing one while holding a `&mut WindowState` makes exclusive references overlap (`tests/modal_dialog_borrow_test.rs`).
`post_notify` resolves the text and the severity and then posts [`AppMessage::NotifyUser`], and
does not touch `WindowState` at all—at the price that **the notification appears one message later**, the caller does not
have to think about borrows.

A notification without an `AppError` (text only) uses `ErrorPresenter::post_message`. It has no severity,
so it is always modal.

The delivery destination (`app_messages::notify_user`) splits the borrow into the two sections "before showing / during the modal", and the choice of
route itself is in one place, `ErrorPresenter::notify_parts`. `title` is used only on the dialog route, and
when `toast_manager` is not set (right after startup, etc.), even a severity that is a toast target falls back to a dialog instead of
dropping the notification.

> When showing from inside a dialog (a context that does not borrow `WindowState`), you may call
> `notify_parts` directly without the post in between. There is no overlapping borrow there even if it is re-entered.

[`AppMessage::NotifyUser`]: ../../../src/presentation/windows/main_window/app_message.rs

### Correspondence of severity and display route (`AppError::severity()`)

Errors are classified into three levels by recoverability and tied to a route. **This table is the only policy for choosing**, and
it matches the values that `error.rs::severity()` returns.

| severity | Target variants | Display route | Reason |
|----------|--------------|---------|------|
| `Notice` | `OperationCancelled`, `AuthenticationCancelled` | Informational toast | A cancellation caused by the user. It is not a failure and does not block the operation |
| `Recoverable` | `AlreadyExists`, `ServerRenamed`, `Unsupported`, `SearchUnsupported`, `OverwriteUnsupported`, `ShellEnumUnsupported`, `RecycleBinItemNotOpenable`, `ExternalOpenFailed`, `ElevationFailed`, `ElevationUntrusted`, `ExternalOpenUnavailable`, `EditActionUnavailable`, `ShortcutTargetNotFound`, `SymlinkTargetNotFound`, `SymlinkTargetUnreadable`, `LinkPrivilegeRequired`, `HardLinkAcrossVolumes`, `LinkReplacesSource`, `SplitTooManyParts`, `SplitPartsMissing`, `SplitPartsAmbiguous`, `FileSystemRetired`, `NetworkUnreachable`, `DeviceNotConnected`, `NoMediaInDrive`, `DeviceUnresponsive`, `DeviceBusy`, `DeviceStorageUnavailable` | Error toast | A notice of a retry under another name or of non-support, an FS the user released themselves, a state that passes on retry once fixed. It does not block the operation |
| `Blocking` | Everything other than the above (`Io` / `PermissionDenied` / `PathNotFound` / the authentication family / cloud and SMB / `ItemsNotDeleted*` `ItemsNotTransferred` `AttributesNotChanged` etc., which make partial failures readable with names) | Modal dialog | The operation cannot continue and needs the user's confirmation or action |

`Unresolved` has no severity of its own and **inherits the severity of the inner error as it is** (the same as `message_key()` / `message_args()`. If the wrapper were uniformly `Blocking`, a reason caused by a cancellation would become a modal only when it comes via a tab).
The list of `Recoverable` in the table must match the `match` of `error.rs::severity()` (27 as of 2026-11. Fix this too when the number changes).

For the implementation of the toast itself, see
[`src/presentation/components/toast_notification.rs`](../../../src/presentation/components/toast_notification.rs).
For result notifications of background processing that does not go through `notify` (success toasts, etc.), use `toast_manager.show(ToastOptions::...)` directly,
as before.

### Intentional exceptions that do not go through `notify`

The following handle an `AppError` but show it directly with `DialogHelper::show_error_message` instead of `notify`.
All of them are intentional exceptions due to circumstances such as "wrapping with an operation-specific message", "having no `WindowState` in a custom wndproc", and
"a toast being unsuitable inside a modal sub-dialog", and the code side also states
so explicitly. Do not add new hard-coded displays of the same kind.

- SMB connection ([`command_handler/network.rs`](../../../src/presentation/command_handler/network.rs))
  — wraps the AppError in "Failed to connect: {…}" and, on an authentication failure, shows the input dialog again.
  **The content to be wrapped goes through `ErrorPresenter::localize`** (#1652)—`e.to_string()` is `Display`, and
  its prefix is fixed in English, and for `ErrorDetail::Localized` the raw key would be shown
- Connect / reconnect / delete in the SMB connection management dialog
  ([`dialogs/smb_connections_dialog.rs`](../../../src/presentation/dialogs/smb_connections_dialog.rs))
  — has no `WindowState` in its own wndproc, and shows inside the modal wrapped with an operation-specific message
- The connection establishment flow of connection file systems (SFTP / FTP / WebDAV / S3 / Seafile)
  ([`dialogs/connect_flow.rs`](../../../src/presentation/dialogs/connect_flow.rs))
  — called from inside the connect dialog without a `WindowState`, and shows the failures of connecting, pre-verification and persisting wrapped with an operation-specific message
- The connection management dialog ([`dialogs/connections_dialog.rs`](../../../src/presentation/dialogs/connections_dialog.rs))
  — the failure of cleaning up an old entry left by a replacement (`forget_replaced`) and the failure of deleting a connection (`forget`). Since it has no
  `WindowState` inside the modal, it presents them on the spot

---

## Checklist for adding a new error variant

Because `error.rs` is the sole mapping source, no change to the notification side (`error_notification.rs`) is needed.

1. Add a variant with `#[error("...")]` to `src/domain/error.rs`
2. Add the corresponding i18n key to `message_key()`
3. Add the named arguments inserted into the message to `message_args()` (an empty `Vec` if there are none)
4. Check the classification in `severity()` (`Notice` / `Recoverable` / `Blocking`. The default is `Blocking`)
5. Add the message to every catalog (`assets/i18n/*/nextfiler.ftl`)
6. If you put message text in the payload, add that too as an `error-detail-*` key to every catalog, and
   pass it **without resolving** via `ErrorDetail::key` / `key_with` ([Do not write message text into a payload](#do-not-write-message-text-into-a-payload-1652))
7. If falling back to `Unknown` or `InternalError` is enough, no new variant is needed
