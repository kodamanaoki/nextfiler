# Source Security Review

A manual, threat-driven review of the source before the repository is made public (#3201, part of
#3205). NextFiler stores credentials, talks to many remote services, unpacks archives from
untrusted sources and runs external programs, so the review is organised by **threat area**
rather than by module. The dependencies and the vendored C code are covered separately in
[Supply-Chain Audit](supply_chain.md). The mitigations of the release binary and the
distributed files are covered in [Release Binary Hardening](release_hardening.md).

Each area lists the entry points that were actually read, the verdict, the findings that were
filed (one Issue per finding), what was looked at and accepted with its reason, and the hardening
that is already in place and must not be lost.

## 1. Summary (2026-11-23)

| # | Area | Verdict | Filed |
| --- | --- | --- | --- |
| 1 | Credentials | No exploitable issue; one defensive gap | #3225 |
| 2 | Transport identity (TLS, SSH host keys) | No bypass or downgrade; two presentation issues — the default of the changed-key warning fixed by #3222 (and by #3277 while the records cannot be read) | #3222, #3223, #3277 |
| 3 | OAuth flows | Issues in the loopback callback — the listener on one loopback family fixed by #3218, the missing `state` of the code flow by #3220 | #3218, #3219, #3220 |
| 4 | Untrusted names | **Path traversal on copy-out (high; fixed in #3211)** | #3211, #3212 |
| 5 | Process launch | **Code execution from a browsed folder (high)**; terminal argument injection | #3214, #3215 |
| 6 | IPC and argv | Multi-account squatting / blocking | #3221 |
| 7 | DLL loading | No search-path hardening — fixed by #3216 | #3216 |
| 8 | Mark of the Web | Not propagated on extraction, copy-out or download — fixed by #3213; the hand-off to other applications lost it (measured in #3236) — the first entry, when it is a file, fixed by #3259, and the rest for Explorer by #3260 | #3213, #3236, #3259, #3260 |
| 9 | `unsafe` and FFI | One unchecked length, one null pointer to `from_raw_parts` | #3224, #3226 |
| 10 | Config parsing | Robust against malformed files; settings import could install commands silently — fixed by #3217 | #3217 |

Severity as judged at review time: **high** — #3211, #3214; **medium** — #3213, #3215, #3216,
#3217; **medium to low** — #3212, #3218, #3221, #3223; **low** — #3219, #3220, #3222, #3224,
#3225, #3226.

### How it was done

- Each area was read by an independent read-only reviewer with a written brief; every candidate
  was then re-read at the cited lines before anything was filed.
- Reachability was measured where it could be done without touching user state: #3211 with a
  temporary test that copied a crafted zip into a temporary folder (the file landed outside the
  destination), #3218 with a socket test (`[::1]:P` and `127.0.0.1:P` bind independently, and
  `localhost` resolves to `::1` first). The other findings are confirmed by reading, and each
  Issue says what is still to be measured.
- The attacker model: a hostile archive, a hostile remote server or shared cloud folder, a network
  attacker between NextFiler and a server, and **another account** on the same machine. A process
  running as the same user is not counted as an attacker, because it can already read the DPAPI
  store and replace the executable.

## 2. Credentials

Entry points read:

- `src/infrastructure/dpapi_crypto.rs`: `encrypt`, `decrypt`
- `src/infrastructure/auth/dpapi_secret_store.rs`: `save`, `load`, `clear`, `resolve_or_migrate`;
  `src/infrastructure/auth/dpapi_token_storage.rs`: `DpapiTokenStorage`, `SignOutMarker`,
  `StorageLock`
- `src/infrastructure/credential/dpapi_credential_store.rs`, `json_connection_profile_store.rs`
- `Debug` of `Credential` (`src/domain/credential.rs`), `AuthToken` / `AuthConfig`
  (`src/domain/auth.rs`), `GoogleDriveConfig` / `BoxConfig` (`src/domain/config.rs`)
- The secret migration in `src/main.rs`, the settings panels for Google Drive and Box,
  `src/infrastructure/settings_archive.rs` (`ARCHIVED_FILES`)
- `src/logging.rs` (`init`, `install_panic_hook`), `src/infrastructure/app_paths.rs`
- URLs that carry secrets: `mega_filesystem/client.rs` (`sid` in the query) and
  `mega_filesystem/error.rs:map_reqwest_error`; `google_drive_filesystem/reader.rs`
  (`may_carry_token`)
- `src/infrastructure/s3_filesystem/sigv4.rs`
- The clipboard: every text and image write goes through `itemviews/clipboard.rs`
  (`set_clipboard_text`, `set_clipboard_image`; the only two `SetClipboardData` calls). The six
  text callers put paths and names (`handle_copy_path_text` → `path_text::build_text`, whose
  `VirtualPath` text carries no credentials), a folder tree (`finish_copy_dir_tree`), checksums
  (`checksum_verify_dialog.rs`, `file_verify_dialog.rs`) and the text the user selected in the
  preview (`preview_host.rs:copy_text_selection`). File copies place paths or a virtual data
  object, never connection settings. The clipboard history (`clipboard/history.rs`) records only
  NextFiler's own file placements and lives for the session. Secret fields are `ES_PASSWORD`, which
  Windows does not let the user copy from. Result: no route puts a token, password or key on the
  clipboard. A shared-link location keeps its link token in the path by design (#1795), so copying
  that path copies the link the user opened
- Repository-wide: `log::*!` with token / secret / password / URL, `format!` of secret variables,
  `ES_PASSWORD` on every secret field, and `git log -G` for key formats

Filed: **#3225** — `SigningCredentials` and `SignedRequest` derive `Debug` with the S3 secret and
the signature. Not formatted anywhere today.

Accepted:

- A plain `client_secret` stays in `config.toml` (and so in a settings export) only while the
  DPAPI migration has not succeeded (#3107 keeps it so the user does not lose it). It is the user's
  own OAuth client secret, not an account token.
- DPAPI is `CurrentUser` with no extra entropy: entropy would not stop a same-user process, and
  another account cannot decrypt.
- The sign-in log line records the account's e-mail address in the local log (personal data, not
  a secret).
- `StorageLock` waits without a timeout on a `Local\` mutex. The namespace is per logon session,
  not per user, so another account running in the same session (`runas`) could hold it — a stall
  of token saving and clearing, with no access to the tokens. Accepted as a denial of service by
  an account the user started in their own session.

Hardening in place:

- Every secret-holding type except the S3 signing types (#3225) has a hand-written redacting
  `Debug` with a test, and `Credential` is
  destructured without `..` so a new field does not compile until it is decided.
- Tokens and secrets live in `%APPDATA%\nextfiler\*.dat` under DPAPI, outside the portable folder,
  and are excluded from settings export. The folder can be replaced for one launch only through the
  environment variable `NEXTFILER_USER_DATA_DIR`, not a `config.toml` key (an imported settings
  file must not move where secrets are kept); an empty, relative or uncreatable value stops the
  launch instead of falling back to the usual folder, and the single-instance pipe and token mutex
  names carry a folder identifier (see `specs/auth/credentials.md` §2). Connection profiles hold no
  secrets. The sign-out marker stores a SHA-256, not the token.
- The HTTP errors of the clouds, Seafile and MEGA drop the URL of the request, because the upload
  sessions, the signed download links and the MEGA `sid` in it need no sign-in, and an error text
  reaches the screen and the operation log. All but MEGA (`without_url()`) go through
  `http_client::error_text`, which names the cause instead; `tests/http_error_url_test.rs` finds a
  conversion that does not (#3486). S3 and WebDAV, whose URLs carry no permission, still name it
  outside their downloads.
- The Google Drive bearer is attached only for Google hosts.
- Only public client identifiers are embedded (the Microsoft public client with PKCE, the pCloud
  token-flow client id).
- The debug-only token-refresh override is loopback-only, without proxy or redirects, and sends a
  dummy token.

## 3. Transport identity

| Client | TLS stack | Validation | Opt-out |
| --- | --- | --- | --- |
| REST clouds, OAuth token endpoints | reqwest + rustls (aws-lc-rs), `rustls-platform-verifier` | Windows chain and host name | none |
| S3, Seafile | same | same | plain `http` when the user clears "HTTPS" (warning label) |
| MEGA | same | same; transfer URLs requested with `ssl: 2` | none |
| WebDAV `davs://` | reqwest with its own rustls `ClientConfig` | TOFU on the leaf SHA-256 per host:port | plain `webdav://` (warning label) |
| FTPS (explicit `AUTH TLS`) | suppaftp `RustlsFtpStream` with the same config | TOFU; the data channel is checked against the same pin (`PROT P`) | plain `ftp://` (warning label) |
| SFTP | russh 0.66 (aws-lc-rs; the defaults also offer hybrid post-quantum key exchange `mlkem768x25519-sha256` and ML-DSA host keys) | host-key TOFU on the SHA-256 fingerprint per host:port | none |

Entry points read: `src/infrastructure/http_client.rs` (`builder`, the three cloud builders);
the update check (`github_release_source.rs`, the same builder against `api.github.com`);
the client constructors of S3, Seafile and MEGA; `src/infrastructure/cert_tofu.rs`
(`TofuCertVerifier`, `build_tofu_tls_config`, `TrustedCertsStore`) and
`cert_tofu/platform_trust.rs`; `fingerprint_store.rs`; `webdav_filesystem/client.rs` and
`connections.rs`; `ftp_filesystem/session.rs` and `provider.rs` with suppaftp's `into_secure` and
data-stream setup; `sftp_filesystem/session.rs` (`check_server_key`, `probe_host_key`,
`establish`), `host_key.rs`, `provider.rs` with russh's negotiation defaults;
`src/presentation/dialogs/connect_flow.rs` (`connect_sftp`, `connect_ftp`, `connect_webdav`) and
`dialog_helper.rs:confirm_yes_no`. `danger_accept_invalid_certs`, `add_root_certificate` and any
setting that disables validation: zero hits.

Filed:

- **#3222** — the "key / certificate changed" warning is a Yes/No box whose default is Yes; one
  Enter replaces the pin and the next step sends the password. Fixed by making No the default of
  that warning (SFTP, FTPS and WebDAV); the first-use prompt still defaults to Yes. #3277 then made
  No the default of a first-use prompt shown while the trust records could not be read (file set
  aside, or writing refused): a changed key is indistinguishable from a new one there.
- **#3223** — for `davs://` and `ftps://` the TOFU pin replaces CA and host-name validation, and
  the prompt looks the same for a certificate Windows validates and for an unknown self-signed one;
  pinning the leaf makes every renewal warn. Fixed by accepting a certificate that Windows verifies
  for the host name without a prompt, whatever the record says, and recording its fingerprint from
  the connect dialog unless it already matched; FTPS now passes the same chain verifier as WebDAV;
  the prompt that remains (a certificate Windows cannot verify) shows the subject and the issuer
  (`self-signed` only when the names are equal and the signature verifies with the certificate's
  own key). A fingerprint recorded without a prompt carries a `WIN:` mark, so once Windows stops
  verifying the certificate (expiry, revocation) the record alone does not let `Strict` through and
  the user is asked, defaulting to No. The public key is not pinned: `certbot` creates a new key at each
  renewal by default, so a key pin would silence almost no public-certificate renewal and would
  need a migration of the stored format. A self-signed device that renews with the same key still
  gets the changed-certificate warning.

Accepted: the revocation check reads the cache only and treats an unknown status as valid, and AIA
is not fetched, so a revoked public certificate absent from the cache is accepted without a prompt
(the level of a browser that does not go online for revocation); a server that omits its
intermediate certificates cannot be verified and still prompts. A certificate issued by a root
Windows trusts (a mis-issued one, or the root of a TLS-inspecting proxy) impersonates the host
without a prompt even when a self-signed fingerprint was recorded for it, and the connect dialog
then overwrites that record.

Also accepted: russh 0.66 still offers `ssh-rsa` (SHA-1) after the `rsa-sha2-*` variants (only the ML-DSA host keys come later); with a pinned key an attacker would have to
forge a signature in real time. `endpoint_key` does not normalise host spelling, which can only
cause a spurious "new host" prompt.

Hardening in place: credentials are sent only after the TOFU decision (SFTP rejects in key
exchange, FTPS runs `AUTH TLS` before `USER`, probes carry no credentials); no fallback from
`AUTH TLS` to plaintext; saved, lazy and transfer connections are strict and fail closed; WebDAV,
S3, Seafile and MEGA follow no redirects (the REST clouds and the update check keep reqwest's
default policy, which follows up to ten redirects across hosts and drops `Authorization` when the
host changes — accepted, downloads are redirected to CDNs); rustls safe defaults (TLS 1.2 / 1.3), russh strict kex; SSH host
certificates are refused rather than accepted unchecked.

## 4. OAuth flows

Entry points read: `src/infrastructure/auth/oauth_token_provider.rs` (`generate_code_verifier`,
`generate_code_challenge`, `interpret_callback`, `await_authorization_code`,
`serve_code_connection`, `classify_implicit_request`,
`serve_implicit_connection`, `await_implicit_token`, `login_pcloud`, `exchange_code_for_token`,
`refresh_token_async`, `open_browser`, `login`); `src/infrastructure/auth/oauth_callback_page.rs`
(`response_for`, `relay_response`, `escape_html`); the call chain from
`auth_orchestrator.rs:run_login` through `auth_service.rs:start_login`.

Filed:

- **#3218** — the redirect URI says `localhost` but the listener binds `127.0.0.1` only; another
  account can listen on `[::1]` on the same port and receive the pCloud token. The code flow also
  accepts a single connection and has no per-connection read timeout (only the overall 120 s).
  Fixed by #3218: both addresses are bound (sign-in fails before the browser opens when either is
  taken), and the code flow now has a per-connection read deadline and keeps accepting until the
  authorization response.
- **#3219** — the pCloud relay page navigates to `/cb?access_token=…`, which stays in the browser
  history. Fixed by posting the fragment to `POST /cb` from the relay page instead of navigating;
  the redirect URL `http://localhost:48486/#access_token=…` still stays in the history, as a limit
  of the token flow (a page cannot delete history).
- **#3220** — the code flow sends no `state`; Box has no PKCE, so a login CSRF is possible.
  Fixed by #3220: every code flow sends a random `state`, and a code whose `state` is missing or
  differs fails the sign-in.

Hardening in place: the PKCE verifier is 32 bytes from the OS-seeded RNG with `S256`; the pCloud
`state` is checked on every token-bearing response, and that of the code flow on every code-bearing
one; listeners bind loopback only (both
`127.0.0.1` and `[::1]`) with a 120 s overall limit, a 5 s read deadline per connection and a
4 KiB read; the callback pages put no server-provided detail into the HTML and escape
catalogue text; token endpoints are fixed `https://` URLs; the authorization URL is opened with a
fixed scheme and host.

## 5. Untrusted names

| Consumer (name → local path) | Check | Result |
| --- | --- | --- |
| Extraction `local_filesystem/archive.rs:extract_items` → `extract_entry` → `safe_out_path` | lexical check plus real-path containment | Safe; tar links are skipped, zip / 7z links are written as files |
| Copy / move / folder sync out of an archive or a remote FS, `job_manager.rs:copy_one_item` | `fs_boundary_path::check_transfer_child_name` on every placed name (#3211) | Safe; a rejected item is not carried and a move keeps its source. Copy and move list it as failed; folder sync carries the rest and ends as a partial failure naming it (`AppError::ItemsNotSynced`, #3234) |
| Subfolders of a narrowed copy (held filter, conditional copy, exclusion), `flatten_descend.rs:expand_masked` / `expand_excluded` → `jobs.rs:ensure_dest_subdir` | the destination's `TransferNameRule` on every folder name put into `rel_dir`, and `check_transfer_child_name` again on each segment joined (#3211) | Safe; a rejected folder is listed as failed and not descended |
| Nested-archive spill, `scheme_provider.rs:spill_to_temp` | `file_name()` only | **Escapes on a `C:` leaf → #3212** |
| Open / edit / diff temporary copies, `diff_temp::sanitize_file_name` | leaf only, reserved characters and device names neutralised | Safe |
| Preview and shortcut spill, `temp_spill` | fixed names | Safe |
| Incoming virtual drag-and-drop, `clipboard/file_group.rs:sanitize_rel_path` | rejects empty, `.`, `..`, `:` | Safe |
| Outgoing virtual drag-and-drop / clipboard copy, `virtual_data_object/collect.rs:collect_entries` | `is_plain_child_name` on every name on both routes; the files-only selection now goes through `collect_entries` too (`EntrySet::collect_now`, #3235; it had skipped the check before) (#3211) | Safe; a rejected item is left out, its top-level item keeps its source on a move, and the user is told once with the count and the first name (#3235) |

Providers read: tar, 7z, rar (`normalize_entry_path`), zip (`zip_utils::normalize_path`), cab,
lzh (`decode_path_bytes` drops `.` and `..`), iso / udf, SFTP and FTP listings, Google Drive
`to_file_item`. Archive providers keep `..` and `C:` in names on purpose (the listing shows what
the archive says); the consumers are where names must be checked.

Accepted: a recursive SFTP copy follows server-side symlinks (a loop ends with the server's
error; nothing is written outside the destination).

Hardening in place: two-stage containment on extraction, including dangling links; single-root
stripping before the check; the local FS refuses a `create_dir` / `create_file` name that is not
a plain child and an `open_write` path with a `..` segment or a drive-relative prefix (#3211);
`suspicious_name::display_safe` for RTLO and similar characters.
`domain::file_name::is_reserved_device_name` is the single reserved-device-name rule (`CONIN$`,
`CONOUT$` and superscript `COM` / `LPT` digits included); `diff_temp` uses it too, and
`win32_path`'s shell-addressability check applies it to names without an extension (#3252).

## 6. Process launch

| Launch site | API | Program resolution | Untrusted data |
| --- | --- | --- | --- |
| `process_launch.rs:create_process` (common path) | `CreateProcessW`, no handle inheritance | caller's | — |
| `terminal_launch.rs:launch` / `launch_elevated` | `CreateProcessW` / `ShellExecuteExW runas` | `resolve_program` (System32, Windows, absolute `PATH` entries; never the current directory) plus `elevation_trust` for runas | folder path in `-d` → **#3215** |
| `explorer_launch.rs:open_in_explorer` | `CreateProcessW` | `resolve_program` | folder path, quoted |
| `external_app_launch.rs`, `diff_tool.rs`, `user_command_launch.rs` | `CreateProcessW` | the user's own setting | file paths, each `push_quoted` |
| `overlay/git_status.rs:run_git_with` | `Command` (`CREATE_NO_WINDOW`) | `resolve_program` (was a bare name until #3214) | the browsed folder and its repository config; repository-controlled commands overridden (#3214) |
| `local_filesystem/shell_action.rs`, `shell_filesystem.rs` | `ShellExecuteExW` (default verb, `edit`, `properties`) | absolute path | the file itself |
| `external_open.rs:open_uri` | `ShellExecuteW` | URI | cloud web URLs, http/https-only `.url`, the release page of the update toast |
| `oauth_token_provider.rs:open_browser` | `ShellExecuteW open` | fixed endpoint | URL-encoded parameters |

Launches inside `#[cfg(test)]` modules and the license generator are out of scope.

Filed:

- **#3214** — the git overlay (on by default) runs `git status` in every listed local folder, so a
  hostile `.git/config` (`core.fsmonitor`, clean filters) runs a command when the folder is
  opened; `git` is also resolved from the executable's folder. **Fixed:** `git` is resolved by
  `resolve_program` (2.45 or newer only), and every call overrides `core.fsmonitor`,
  `core.hooksPath`, `protocol.allow` (and each named transport) and the filter drivers (with
  `required`) of the repository's own scopes, turns off the lazy fetch of partial clones, and
  keeps `status` out of submodules. What remains is listed in the module documentation of
  `overlay/git_status.rs`.
- **#3215** — `wt -d "<dir>"` does not escape `;`, which Windows Terminal uses to split
  subcommands (to be measured). **Fixed:** each `;` is sent as `\;` (`escape_wt_delimiters`).
- **#3243** — the same split through an external app, the diff tool or a user command registered as
  `wt` / `wt.exe`. **Fixed:** `;` in the inserted values is escaped the same way when
  `launches_windows_terminal` recognizes the executable by its file name.

Accepted:

- A user command or open rule that the user points at `cmd /c` or a `.bat` with a file-name macro
  lets `&` in a file name reach `cmd`. Neither the defaults nor the documented examples do this.
  The same goes for `;` when `wt` is launched indirectly (`cmd /c wt …`, #3243), and for another
  executable name of Windows Terminal (`WindowsTerminal.exe`, `wtd.exe`; not measured).
- Opening a `.lnk` from an archive or a remote folder resolves and runs its target with no
  arguments; a UNC target makes Windows contact that server, as Explorer does.
- `open_uri` has no scheme allowlist. Its URLs come from fixed builders, from first-party APIs
  over validated TLS (Google Drive `webViewLink`, OneDrive `webUrl`) and from the update check:
  the toast opens `html_url` of the latest release as returned by the GitHub API
  (`github_release_source.rs` → `app_messages.rs` `with_click_uri`). Changing any of them requires
  control of the API response, which TLS rules out short of a compromised service. Add an allowlist
  (http/https, and the repository's release prefix for the update toast) when a caller passes URLs
  from a less trusted source.

Hardening in place: one quoting routine (`push_quoted`) with `CommandLineToArgvW` round-trip
tests; fixed programs resolved without the current directory; elevation only of binaries whose
owner and DACL chain admit only administrators; no `SEE_MASK_NOZONECHECKS`; NextFiler never
changes its own current directory.

## 7. IPC and argv

Entry points read: `src/infrastructure/single_instance/pipe.rs` (`pipe_name`, `acquire`,
`settle`, `accept_one`, `serve`, `read_message`, `PipeClient::connect`), `single_instance/protocol.rs`,
`single_instance.rs` (`split_switches`, `command_from_args`), `src/main.rs` (forwarding),
`explorer_verb.rs` (registered verbs). The receiving instance can only show folders or items,
open properties, open a new window, activate, and record unreachable hosts — no command and no
URL. There is no URL protocol or file association that feeds arguments from outside.

Filed: **#3221** — the pipe name was predictable, the pipe had the default security descriptor and
accepted remote clients, and a read blocked until EOF with no size limit, so another account could
squat the name (the victim's launches sent their paths there and exited) or hold the pipe open.
**Fixed by #3221** (see "Hardening in place"), except what is accepted below.

Accepted: the name is still predictable, so another account can still take it. It receives nothing;
the cost is that the victim's launches start standalone (after 10 s when the squatter keeps its pipe
busy) and no longer share one process. A busy pipe looks the same when the user's own first instance
is still starting and one launch (or the confirmation of a `--tray` launch) is already waiting in it,
so a start-up longer than 10 s can also end in a second process.

Accepted: a process of the same user that is not elevated can reach the pipe of an elevated
NextFiler, since both have the same SID. The messages can only do what is listed above. Likewise a
process of the same user, at any integrity level, can take the name and receive the paths.

Hardening in place: `FILE_FLAG_FIRST_PIPE_INSTANCE`; typed JSON messages, unknown ones dropped; an
undecided state starts standalone. Since #3221: the name carries the user SID and the session id;
the pipe is owned by the user, its DACL grants only the user, and remote clients are rejected; the
client opens it with `SECURITY_IDENTIFICATION` and compares the owner of the opened pipe with the
user before writing; the server drops a message over 1 MiB or not finished within 5 s.

## 8. DLL loading

Checked: `build.rs`, `.cargo/config.toml`, `Cargo.toml`, `nextfiler.exe.manifest`, `packaging/`,
`src/main.rs`; the import table and load configuration of a release build (`llvm-readobj`); the
machine's KnownDLLs; `LoadLibrary*` in our code and in dependency sources.

Filed: **#3216** — no `SetDefaultDllDirectories` and `DependentLoadFlags` is 0, so fifteen static
imports that are not KnownDLLs (`uxtheme`, `dwmapi`, `propsys`, `crypt32`, …) are searched in the
executable's folder first; `dark_mode.rs` loads `uxtheme.dll` by relative name; `windows-core`'s
factory fallback uses `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS`. **Fixed by #3216** (see "Hardening in
place"), except the `windows-core` fallback below.

Accepted: `windows-core`'s factory fallback (`factory_cache.rs`) passes
`LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` explicitly, which overrides the process default and includes the
executable's folder. It runs only when `RoGetActivationFactory` returns `REGDB_E_CLASSNOTREG`; the
only class we activate is `Windows.UI.ViewManagement.UISettings` (`color_tokens.rs`), which is
registered on every supported Windows, so the fallback is not reached.

Accepted: `SetDefaultDllDirectories` is process-wide, so a third-party DLL in the process (a shell
extension, a thumbnail provider, an IME text service) that loads a helper by bare name and relies
on `PATH` or the current directory no longer finds it inside NextFiler.

Out of our control (recorded only): COM in-process servers and shell extensions the shell loads
into the process by registered absolute paths.

Hardening in place: `/DEPENDENTLOADFLAG:0x800` (`LOAD_LIBRARY_SEARCH_SYSTEM32`) in `build.rs`, so
the exe's own static imports are resolved from System32 only; `/DELAYLOAD` for every import whose
dependency tree leaves the KnownDLLs (`DELAY_LOADED_DLLS` in `build.rs`) — the flag above does not
reach a System32 DLL's own imports, its DllMain's delay loads or the export forwarders it points
at, and with the flag alone ncrypt, DPAPI, CRYPTBASE (through the forwarder
`advapi32!SystemFunction036`, imported by `getrandom` 0.2), SSPICLI, UMPDC and NTASN1 were measured
coming from the executable's folder before `main`; `SetDefaultDllDirectories(
LOAD_LIBRARY_SEARCH_SYSTEM32)` as the first statement of `main` (`infrastructure/dll_search.rs`),
so loads by bare name — and the delay loads with their trees — skip the executable's folder, the
current directory and `PATH`; no `LoadLibraryW` / `LoadLibraryA` by bare name in our code (all
pinned by `tests/dll_search_order_test.rs`: the load config value, an allowlist of the static
imports, their export forwarders, that every listed delay load is still imported (#3358), the
call's effect and its position in `main`); measured on
2026-11-23 by planting next to the exe a copy of every System32 DLL that is not a KnownDLL and
that the app loads at startup or after a context menu, thumbnails and the settings dialog (115
DLLs, the list grown until a further run added none): the build before #3216 took 23 of them from
the executable's folder, the fixed build none; the distribution documentation tells
users to extract the zip into a folder of its own; static CRT (no `VCRUNTIME140.dll`); Common
Controls v6 through the manifest; `dark_mode.rs` and `synced_folders_filesystem.rs` load
`uxtheme.dll` / `winsqlite3.dll` with `LOAD_LIBRARY_SEARCH_SYSTEM32`; `unrar_sys` loads system
libraries by absolute path.

## 9. Mark of the Web

| Route | Mark written? |
| --- | --- |
| Open of a remote or archived file (`diff_fetch.rs`, `FetchPurpose::Open`) | Yes — Internet for remote files; for archives the root physical archive's zone (none when that archive has no mark, Internet when it cannot be read); a failure to write it fails the open |
| Edit of a remote or archived file (`FetchPurpose::Edit`) | No, on purpose (Protected View would block editing). Kept after #3213: the copy lives in NextFiler's temporary folder and is written back to its origin on save, so it does not spread further |
| Diff (`FetchPurpose::Diff`) | No; the copy is read-only and not run |
| Extraction (`extract_items`) | Yes (#3213) — the archive's own zone on every extracted file (none when the archive has no mark, Internet when it cannot be read); folders are not marked |
| Copy / move / drag-and-drop out of an archive (`copy_one_item`) | Yes (#3213) — the root physical archive's zone, as for Open |
| Copy from SFTP, FTP, WebDAV, S3, portable devices (WPD) and the clouds to a local folder (`copy_one_item`) | Yes (#3213) — Internet (`FileSystem::fetched_copy_zone`'s default). Unlike Explorer for portable devices, on purpose: the same zone the Open route has put on a device's files since #2896, and a device's files can come from anywhere; it costs only Protected View and an Unblock checkbox on non-programs |
| Local-to-local copy (`IFileOperation`) | Kept by the OS; the streaming route (e.g. out of search results or a tag view) carries the file's own mark |
| Drag-and-drop or paste out of an archive / remote / tag view to another application (`virtual_data_object`) | The first entry, when it is a file (#3259) — `CFSTR_ZONEIDENTIFIER` with the zone `fetched_copy_zone` answers for the first entry (`GetData` refuses it when there is none); the receiver writes the mark. The other files, for Explorer only (#3260) — `<file>:Zone.Identifier` descriptors with each file's own zone. Other receivers get no mark for them, except NextFiler itself, which puts the first entry's zone on every file (#3263) |
| Paste of another application's virtual files (`clipboard/file_group.rs`, `FileGroupDescriptorW` + `FileContents`) | Yes (#3263) — the zone the sender offers in `CFSTR_ZONEIDENTIFIER`, on every materialized file (folders are not marked), which the transfer then carries; none when the format is refused or `0`; Internet when it is offered but cannot be read. When it is not offered at all, the zone of the archive behind the shell items the sender offers (`Shell IDList Array`, the nearest ancestor of their parent that has a path, when it is a file), as an Explorer zip folder offers them (#3294); no mark when there are none or that ancestor is a folder. A failure to write it is only logged |

Extraction and copy write the mark **best effort**: a destination without alternate data streams
(FAT) cannot hold it, so a failure is logged and the file is kept, as in Explorer. The copy writes
it before restoring the source's modification time, because writing a named stream updates the
file's `LastWriteTime`. When the source has no mark and an existing file is replaced, the replaced
file's old mark is removed (a truncating overwrite leaves named streams alone). Extraction marks
the name the body actually got (the normal namespace strips a trailing `.` / space).

Hand-off to other applications, as measured in #3236 before #3259 (Windows 11 26300, NTFS): a file dragged with
the mouse (synthesized input) from a marked zip in the running app to an Explorer window arrives
without a mark. The rest is from a probe around the real `VirtualFileDataObject`, on a marked zip
and a WebDAV view: neither a drop on the shell folder's `IDropTarget` (called in the probe's own
process) nor a Paste in an Explorer window leaves a mark.
In both of these, the shell asks for `CFSTR_ZONEIDENTIFIER` once per transfer (`lindex = -1`), which the
data object did not offer. With a probe that answered `3`, on both routes only the first
descriptor was marked, and only when it was a file; the later files, the files inside a folder, and
everything when a folder came first stayed unmarked (answering `0` left every file unmarked).
`IZoneIdentifier` on the `IStream` handed out was never called.

With #3259, measured in the running app (same environment), a single file both dragged with the
mouse (synthesized input) and pasted into an Explorer window: from a marked zip and from a WebDAV
view it has `ZoneId=3`; from an unmarked zip it arrives without a mark. The shell asks on an RPC worker,
right before the body. The format is always offered, and `GetData`
refuses it when there is no zone. The zone is resolved on a background thread for each `GetData`,
which waits for it; on the UI thread for at most a second, after which it answers Internet. Not measured: other sources than these two (the
other remotes, and a tag view, whose local rows go through the same data object and carry the
file's own mark), zones other than 3, and receivers other than the shell, such as a mail client.

With #3260, the files the shell does not mark get a descriptor named `<file>:Zone.Identifier`, whose
body the shell writes to that stream (`mark_streams`). This is measured behavior, not a documented
contract. Measured in the running app (Windows 11 26300, NTFS) from a marked zip with a folder first,
files inside it, and files after it: every file has `ZoneId=3`, both dragged with the mouse
(synthesized input) and pasted into an Explorer window; from an unmarked zip none has a mark. Design:

- The streams are offered only when the RPC caller of `GetData` is `explorer.exe` of the Windows
  directory (`receiver`): another receiver would show each as a file. `GetData` came on a worker with
  that caller on both routes.
- They come after all the entries, so a body's index never depends on the caller.
- A stream whose body was not taken is refused with `ERROR_CANCELLED`, which the shell skips silently:
  when the user keeps the existing file on a conflict it asks for the stream all the same, and the
  file that was kept would be marked. Measured for "Don't copy", with and without applying it to the
  remaining conflicts, and for "Copy and replace". The conflict dialog counts the streams among the
  remaining conflicts; it offers no "keep both" for virtual files.

Limits of #3260: a transfer cancelled or broken off before the streams leaves what already arrived
unmarked (except a first file); transfers of one clipboard copy that overlap cannot be told apart, so
from the overlap on their files are not marked (except a first file); a file whose relative name leaves no room for the suffix in
`cFileName` (over 243 characters) is not marked; receivers other than Explorer are unchanged. Not
measured: destinations without alternate data streams (FAT), a zip folder as the destination, mail
clients, a body whose read fails, several entries from sources other than a zip, and an elevated copy.

Pasting another application's virtual files into NextFiler, measured in #3263 before the fix
(Windows 11 26300, NTFS; the sender's formats read through `OleGetClipboard`, the paste posted to a
running app):

| Sender | `CF_HDROP` | `ZoneIdentifier` | Paste into NextFiler before #3263 | Paste into Explorer |
| --- | --- | --- | --- | --- |
| A probe offering one virtual file and zone `3` | no | `3` | through `file_group`, no mark (the format was never asked for) | `ZoneId=3` |
| The same probe with no zone | no | not offered | no mark | no mark |
| NextFiler itself: a file in a marked zip copied in one window, pasted in another (`--new-window`) | no | `3` | through `file_group` (the record of our own virtual copy is per window), no mark | `ZoneId=3` (#3259) |
| Explorer: a file in a marked zip folder | no | not offered (`DV_E_FORMATETC`; the `FileContents` stream has no `IZoneIdentifier`) | through `file_group`, no mark (marked with the zip's zone since #3294) | `ZoneId=3` and `ReferrerUrl=<zip>`, apparently written by the zip folder itself from the `Shell IDList Array` it also offers |

So a real sender reaches the route and offers a zone. With #3263 the zone is asked for once
(`lindex = -1`, as the shell asks) after the bodies, and written to every file of the group, not
only to the first as the shell does: the format carries one zone for the transfer, and a missing
mark loses the protection while an extra one costs a prompt. Only the first four bytes of the block are read (bounded by its
`GlobalSize`, whose spare bytes may be uninitialized). NextFiler's own refusal over an unmarked zip reaches the other window, and another
process, as `CLIPBRD_E_BAD_DATA` rather than `DV_E_FORMATETC` (the OLE clipboard renders the format
through `WM_RENDERFORMAT`), so both count as "no zone"; the first build read it as unreadable and
marked the file Internet. Measured in the running app after the fix: zone `3` from the probe, from
a marked zip in another window, and on every file of a folder-first group from a marked zip (the
folders unmarked); no mark from the probe with no zone or zone `0`, nor from an unmarked zip. A limit: NextFiler's own sender answers the zone of its first entry, so a group of
mixed origins copied in one window (a tag view) and pasted in another gets the first entry's zone
on every file — no mark when the first is unmarked, and a weaker zone than a later file's own when
the first is, say, Trusted. The per-file descriptors of #3260 go to Explorer only. Not measured: mail clients (Outlook's attachments), browsers and Remote Desktop as
senders, and zones other than `3` from a real sender.

The Explorer zip folder, measured in #3294 (Windows 11 26300): the parent of the `Shell IDList
Array` it offers resolves (`SHGetPathFromIDListEx`) to the zip itself for an item at the zip's
root, and fails for an item in a folder inside the zip, whose next ancestor is the zip. The shell's
own copy out of it writes `ZoneId=3` and `ReferrerUrl=<zip>`. So a sender that offers no zone at
all has the parent walked up to its nearest ancestor with a path: a file is the archive, read as
the origin of a fetched copy (unreadable is Internet, `0` is no mark), and a folder means no mark
(a namespace with no path, such as a phone, reaches the desktop, a folder). A sender that offers
the zone and refuses it keeps no mark; the walk is only for one that does not offer it. Only
`ZoneId` is written, as in extraction (no `ReferrerUrl`). The handing of the shell items to
`IFileOperation`, which would also mark the result, was not taken: it would bypass the transfer job
(cloud destinations, the history, the progress). Not measured: archive folders other than zip
(the 7z / rar folders of recent Windows), and a zip on a network share.

No `IAttachmentExecute` call; the routes rely on the mark they write so SmartScreen and the
attachment warnings apply.

## 10. `unsafe` and FFI

Scope (agreed for #3201): not every `unsafe` block — 5,115 occurrences in 376 files — but every
place where a length, offset or pointer comes from **external data**. Counts are matching lines
of `rg` over `src/` including comments and tests, so they move by a few between counts (the
self-review counted 5,109 words for `unsafe`); compare file counts first when re-running.

| Search | Hits | Read |
| --- | --- | --- |
| `from_raw_parts(_mut)`, `slice_from_raw_parts`, `set_len`, `copy_nonoverlapping`, `ptr::read`, `read_unaligned`, `transmute`, `from_utf16_unchecked`, `from_utf8_unchecked`, `CStr::from_ptr` | 77 in 40 files | every one that touches external data |
| `GlobalLock(` | 19 | the 12 that read another process's HGLOBAL |
| `DragQueryFileW`, `WM_COPYDATA` / `COPYDATASTRUCT`, `DeviceIoControl`, `REPARSE_DATA_BUFFER`, `GetFileInformationByHandleEx`, `NtQuery*`, `WNet*`, `STRRET`, `SHGetDataFromIDList`, `ILNext` / `mkid` / `abID`, `FindFirstStreamW` | about 90 | the external-data ones |
| `unsafe impl Send` / `Sync` | 7 | `PipeServer`, `WicDib` |
| direct calls into `-sys` crates / `extern "C"` | 0 | — (all through safe wrappers) |

Read: clipboard and drag-and-drop (`clipboard.rs`, `clipboard/file_group.rs`, `shell_binding.rs`,
`drop_description.rs`, `drag_source.rs`, `virtual_data_object.rs`, `smart_paste.rs:dib_to_rgba`);
IPC (`everything_search/ipc.rs`, `everything_search/coverage.rs`, `single_instance/pipe.rs`);
OS-filled buffers (`directory_watcher.rs`, `server_share_filesystem.rs`, `wpd_filesystem/com.rs`
enumeration and names, `local_filesystem/query.rs`, `device_eject.rs`, `shell_filesystem.rs`,
`synced_folders_filesystem.rs`, `cert_tofu/platform_trust.rs`, the `WM_SETTINGCHANGE` handler);
images and archives (`wic_image.rs`, `preview_host.rs`, `extract_output.rs`, `iso_provider/udf.rs`,
`iso_provider.rs`, `cab_provider.rs`, `rar_provider.rs`); shortcuts (`shortcut.rs`).

Not read, deliberately: GDI / DIB drawing on buffers we allocate with fixed sizes; function-pointer
`transmute`s of OS exports; file-dialog `PWSTR`s; tests; unsafe code inside third-party crates
(dependency audit); the remaining WPD calls.

Filed: **#3224** — `parse_raw_events` does not bound `FileNameLength` to the bytes returned, and
network shares are watched too.

Also found by the self-review of #3201: the Everything reply handler
(`everything_search/ipc.rs`, `reply_wnd_proc`) calls `from_raw_parts(lpData, cbData)` without
checking `lpData`, so an empty `WM_COPYDATA` with a null pointer from a process on the same desktop
is undefined behaviour (an abort in a debug build) → **#3226**.

Accepted (noted for whoever touches the code next): four places read a `u32` from another
process's HGLOBAL without checking `tymed` / `GlobalSize` (`drag_source.rs`, `drop_description.rs`,
`virtual_data_object.rs` ×2; `GlobalAlloc` granularity keeps the read in bounds, and the clipboard
reader shows the checked form to copy); a same-desktop process can impersonate the Everything
window or put NextFiler's PID into its own data object.

Hardening in place: the clipboard and file-group readers are bounded by `GlobalSize` (the four
`u32` reads above are not); `parse_group_descriptor` checks
`count × size` against the real size; WIC decoding caps pixels and uses checked arithmetic; UDF
rejects out-of-range descriptors and allocation-extent loops; the Everything reply parser bounds
every read; remote `.lnk` / `.url` reads are capped; `unsafe impl Send` is held to an allowlist by
`tests/unsafe_send_sync_test.rs`.

## 11. Config parsing

Entry points read: `src/infrastructure/app_paths.rs`; `config_repository.rs` (`load`, `save`,
`load_outcome`, `preserve_if_unreadable`); the fields of `src/domain/config.rs` that launch
programs or touch paths; `settings_archive.rs` (`export`, `inspect`, `import`,
`read_validated_from`, `ensure_readable`, `back_up_before_replace`, `write_atomically`) and
`settings_transfer.rs:run_import`; the repositories for tags, tab sets, folder sizes and the
operation log; `domain/virtual_trash.rs`; `dpapi_secret_store.rs:load`; `migemo_dict_loader.rs`
and `migemo_state.rs`; `i18n.rs`; `internet_shortcut.rs`. `desktop.ini` is not parsed by us.

Filed: **#3217** — settings import replaces `config.toml` wholesale and the confirmation shows
only file names and two free-text fields from the archive, not the commands, programs and
automatically contacted paths (open rules, user commands, viewer / editor / diff, the Migemo
dictionary, UNC tabs) it will install. The Migemo dictionary is read with no size limit.
**Fixed by #3217** (the measures are listed under "Hardening in place" below). Left out by
decision: a mapped network drive letter (`Z:\`) is not recognized as a network location (it needs
I/O, and the mapping is not part of the settings); connection-scheme locations (`sftp://` …) are
not listed because they resolve only hosts registered outside the archive. The cloud client
identifiers in `config.toml` were not listed either; **#3246 lists them** (the `[onedrive]`
`tenant_id` is not shown because it is unused, nor is a `client_secret`, which is a secret and
loses to the DPAPI copy).

Accepted: the configuration files live next to the executable; whoever can write them can replace
the executable too, so they are not a separate trust boundary. Running the portable folder from a
location other accounts can write to is unsafe for that reason (said in the distribution
documentation, `docs/user/installation.md`, by #3216).

Not read: the contents of `config_migration.rs`; the `%APPDATA%` JSON stores (`known_hosts.json`,
`*_trusted_certs.json`, `connections/*.json`); name validation when a virtual-trash manifest is
restored (only the same user can write it).

Hardening in place: an unreadable `config.toml` falls back to defaults and is copied to
`.invalid` before the first save; saving is blocked for the session only if that copy fails — no
crash loop at startup; the other
stores fall back or skip broken lines; numeric settings are clamped; window placement is clamped to
the work area; the settings archive accepts only exact entry names, judges sizes by bytes actually
read, matches the manifest against the entries, refuses a newer `format_version`, validates with
the real repository before replacing, backs up to `.preimport` and writes atomically; the import
confirmation lists the commands, programs, the Migemo dictionary and the locations off the local
drives (any non-drive path spelling, archives and searches on them, user-command working
directories) that the archive adds or changes, and the cloud sign-in app identifiers it changes
(except the embedded defaults and values equal to the current ones), with the default button "No"
(`domain/config/runnable.rs`, #3217; `domain/config/sign_in_apps.rs`, #3246); the manifest's free
text is shown with control and bidirectional characters removed and cut to 64 characters; the confirmed contents are written
without reading the archive again; the Migemo dictionary read is capped at 64 MiB by bytes actually
read; i18n catalogues are embedded at build time.

## 12. Re-running the review

1. Re-run the searches in each section and compare the entry-point lists; a new launch site, a
   new network client, a new consumer of remote names or a new parser is a new entry point.
2. For each one, ask the area's questions: who controls the input, where it becomes a path, a
   command line, a URL or a length, and what check stands in between.
3. Measure reachability before filing, and record here what was read and what was not.
4. Update the tables above and the Issue numbers in the same PR.
