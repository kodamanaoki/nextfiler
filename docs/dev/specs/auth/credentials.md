# Shared Credential Abstraction

A protocol-independent shared abstraction for credentials and connection profiles. It generalizes
the authentication stack that assumed OAuth, so that passwords, private keys, and connection
profiles are handled uniformly (#885).

SMB was the first user of this abstraction, and the connection file systems for SFTP (#539),
WebDAV (#870), FTP/FTPS (#871), S3 (#407), Seafile (#2537), and MEGA (#2536) use the same
abstraction (each `*_filesystem/repository.rs` saves its connection profiles with
`JsonConnectionProfileStore::for_scheme(..)`).

---

## 1. Layer structure

```text
Domain
  Credential (enum)                src/domain/credential.rs
    ├─ UsernamePassword            username + password (SMB/FTP/WebDAV)
    ├─ PrivateKey                  private key file + passphrase (SFTP)
    ├─ SshAgent                    delegates signing to an SSH agent (SFTP, #949; holds no secret part)
    ├─ AccessKey                   access key ID + secret access key + region (S3, #407)
    ├─ ApiToken                    login name + API token (Seafile, #2537; the password is not saved)
    ├─ MegaSession                 login name + session (MEGA, #2536; base64url of `0x01 || ECB(sek, master) || sid`; the password is not saved; deleting the connection sends `sml` so the server side is closed too)
    └─ Oauth(AuthToken)            OAuth 2.0 token (cloud)
  CredentialKind (enum)            the kind only (recorded in the connection profile)
  CredentialStore (trait)          save/load/delete of the secret part
  ConnectionProfile (struct)       src/domain/connection_profile.rs (non-secret metadata)
  ConnectionProfileStore (trait)   load_all/save_all of the profile list

Infrastructure
  dpapi_crypto                     src/infrastructure/dpapi_crypto.rs
                                     DPAPI encrypt/decrypt primitives (shared by all stores)
  DpapiCredentialStore             src/infrastructure/credential/
                                     saves Credential as DPAPI-encrypted JSON
  JsonConnectionProfileStore         saves ConnectionProfile as plain JSON
```

The secret part (`Credential`) is encrypted with DPAPI, and the non-secret metadata
(`ConnectionProfile`) is saved as plain JSON (so the list of connections can be shown without
decrypting anything). The two correspond through the same key, derived by
`ConnectionProfile::credential_key()`.

---

## 2. Persistence layout

| Kind | Path | Format |
|------|------|------|
| Connection profile | `%APPDATA%\nextfiler\connections\<scheme>.json` | Plain JSON (`Vec<ConnectionProfile>`) |
| Credential | `%APPDATA%\nextfiler\<credential_key>.dat` | DPAPI-encrypted JSON (`Credential`) |
| OAuth token | `%APPDATA%\nextfiler\<STORAGE_KEY>.dat` | DPAPI-encrypted JSON (`Credential::Oauth`) |

`%APPDATA%\nextfiler` is the default of the per-user data folder. The single source is
`app_paths::user_data_dir()` (`src/infrastructure/app_paths.rs`); no other module may call
`dirs::data_dir` (pinned by `tests/user_data_dir_scan_test.rs`). The folder next to the executable
(`app_paths::data_dir`: `config.toml`, tags, logs) is a different folder and does not move.

### Using a separate per-user data folder

The environment variable `NEXTFILER_USER_DATA_DIR` (`USER_DATA_DIR_ENV`) replaces the folder for one
launch. It is read by release builds too.

- The value must be an absolute path; a missing folder is created.
- An empty value, a relative path, or a folder that cannot be created **stops the launch**. It never
  falls back to the usual folder, because a verification run that silently used the real sign-in
  data is the accident this variable exists to prevent. The reason goes to the log, standard error
  and the debugger output; there is no dialog.
- A value that points at the usual folder (differing in case or through `..`; compared after
  `canonicalize`) is treated as the default.
- It is deliberately not a `config.toml` key: an imported settings file must not be able to move
  where secrets are kept.
- Only when the folder is replaced, an identifier (FNV-1a 64-bit of the normalized path as UTF-16,
  16 hex digits) is added to the single-instance pipe name
  `\\.\pipe\nextfiler-<SID>-<session>-<id>` and to the token-storage mutex name
  `Local\NextFiler.TokenStorage.<id>.<key>`. The names of a default launch are unchanged. Launches
  with different folders therefore run at the same time, and launches with the same folder forward
  to one window.
- The files next to the executable are not moved, so two primaries of **one executable folder**
  would save `config.toml` and tags over each other. Every primary holds the mutex
  `Local\NextFiler.ExeFolder.<SID>.<exe folder id>` (`single_instance::exe_folder`), and a later
  launch of the same executable folder on another data folder stops with a message box and a log
  line. Different builds (different folders) are not affected.
- The main window title becomes `NextFiler — user data: <path>`, and the log records the folder and
  the identifier.
- Not covered: HKCU registrations (startup entry, Explorer verbs, jump list) are not redirected —
  the jump list is refreshed by the app on its own, and its items start the executable without the
  variable, i.e. on the usual folder — and executables built before this change do not read the
  variable.

`Credential` is serialized to JSON with the adjacently tagged form `#[serde(tag = "type", content = "data")]`.
As a result its structure is clearly different from the old "bare `AuthToken` JSON" and similar
formats (the `type` field is present or absent), so the reading side can tell old from new and
perform a lazy migration.

---

## 3. Steps to integrate into a new protocol file system

1. Choose the appropriate variant of `Credential` (add a variant if a new method is needed. Examples: S3's access key, Seafile's API token, MEGA's session).
2. Collect the connection input and build `ConnectionProfile { scheme: "<scheme>", host, port, path, .. }`.
3. Persist the profile with `JsonConnectionProfileStore::for_scheme("<scheme>")`.
4. Save and restore the `Credential` with `DpapiCredentialStore::with_key(&profile.credential_key())`.

The SMB implementation
([`src/infrastructure/smb_connection_repository.rs`](../../../../src/infrastructure/smb_connection_repository.rs)
and [`src/application/smb_connection_service.rs`](../../../../src/application/smb_connection_service.rs))
is the reference implementation.

---

## 4. Relationship to the existing routes (migration policy)

The new abstraction is integrated while staying backward compatible with the existing live routes.
The file name (the DPAPI key) does not change, and when the old format is detected on load it is
written back in the new format (**lazy migration**).

| Existing route | Old format | After integration |
|----------|--------|--------|
| OAuth token | A bare `AuthToken` JSON | `DpapiTokenStorage` becomes a facade over `DpapiCredentialStore` and saves as `Credential::Oauth`. The `TokenStorage` trait is kept |
| SMB password | JSON with the password packed into `AuthToken.access_token` | Saved as `Credential::UsernamePassword`. Restored with the profile's username/domain |

In every case, the logic that detects and migrates is implemented as a pure function independent of
DPAPI and is unit tested (`DpapiTokenStorage::parse_token_bytes` /
`SmbConnectionRepository::parse_credential_bytes`).
