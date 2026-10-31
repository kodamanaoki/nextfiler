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
