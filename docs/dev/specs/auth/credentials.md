# 資格情報の共通抽象

プロトコル非依存の資格情報・接続プロファイルの共通抽象。OAuth 前提だった認証スタックを
一般化し、パスワード・秘密鍵・接続プロファイルを統一的に扱う（#885）。

SMB がこの抽象の最初の利用者であり、SFTP（#539）・WebDAV（#870）・FTP/FTPS（#871）・
S3（#407）・Seafile（#2537）・MEGA（#2536）の各接続型 FS も同じ抽象を使っている
（接続プロファイルは `*_filesystem/repository.rs` が `JsonConnectionProfileStore::for_scheme(..)` で保存する）。

---

## 1. レイヤー構成

```text
Domain
  Credential (enum)                src/domain/credential.rs
    ├─ UsernamePassword            ユーザー名 + パスワード（SMB/FTP/WebDAV）
    ├─ PrivateKey                  秘密鍵ファイル + パスフレーズ（SFTP）
    ├─ SshAgent                    SSH エージェントへ署名委譲（SFTP、#949。秘匿部を持たない）
    ├─ AccessKey                   アクセスキー ID + シークレットアクセスキー + リージョン（S3、#407）
    ├─ ApiToken                    ログイン名 + API トークン（Seafile、#2537。パスワードは保存しない）
    ├─ MegaSession                 ログイン名 + セッション（MEGA、#2536。`0x01 || ECB(sek, master) || sid` の base64url。パスワードは保存しない。接続の削除で `sml` してサーバー側も閉じる）
    └─ Oauth(AuthToken)            OAuth 2.0 トークン（クラウド）
  CredentialKind (enum)            種別のみ（接続プロファイルへ記録）
  CredentialStore (trait)          秘匿部の save/load/delete
  ConnectionProfile (struct)       src/domain/connection_profile.rs（非秘匿メタデータ）
  ConnectionProfileStore (trait)   プロファイル一覧の load_all/save_all

Infrastructure
  dpapi_crypto                     src/infrastructure/dpapi_crypto.rs
                                     DPAPI encrypt/decrypt プリミティブ（全ストア共有）
  DpapiCredentialStore             src/infrastructure/credential/
                                     Credential を DPAPI 暗号化 JSON で保存
  JsonConnectionProfileStore         ConnectionProfile を平文 JSON で保存
```

秘匿部（`Credential`）は DPAPI で暗号化し、非秘匿メタデータ（`ConnectionProfile`）は平文 JSON で
保存する（接続一覧を復号なしに表示できる）。両者は `ConnectionProfile::credential_key()` で
導出される同一キーで対応づく。

---

## 2. 永続化レイアウト

| 種別 | パス | 形式 |
|------|------|------|
| 接続プロファイル | `%APPDATA%\nextfiler\connections\<scheme>.json` | 平文 JSON（`Vec<ConnectionProfile>`）|
| 資格情報 | `%APPDATA%\nextfiler\<credential_key>.dat` | DPAPI 暗号化 JSON（`Credential`）|
| OAuth トークン | `%APPDATA%\nextfiler\<STORAGE_KEY>.dat` | DPAPI 暗号化 JSON（`Credential::Oauth`）|

`Credential` は `#[serde(tag = "type", content = "data")]` の隣接タグ付きで JSON 化する。
これにより旧来の「素の `AuthToken` JSON」等と構造が明確に異なり（`type` フィールドの有無）、
読み込み側で新旧を判別して遅延移行できる。

---

## 3. 新しいプロトコル FS への組み込み手順

1. `Credential` の適切な variant を選ぶ（新方式が必要なら variant を追加。例: S3 のアクセスキー、Seafile の API トークン、MEGA のセッション）。
2. 接続入力を集めて `ConnectionProfile { scheme: "<scheme>", host, port, path, .. }` を組み立てる。
3. `JsonConnectionProfileStore::for_scheme("<scheme>")` でプロファイルを永続化する。
4. `DpapiCredentialStore::with_key(&profile.credential_key())` で `Credential` を保存・復元する。

SMB の実装（[`src/infrastructure/smb_connection_repository.rs`](../../../../src/infrastructure/smb_connection_repository.rs)
・[`src/application/smb_connection_service.rs`](../../../../src/application/smb_connection_service.rs)）が
参考実装となる。

---

## 4. 既存経路との関係（移行方針）

新抽象は既存の稼働経路と後方互換を保ちながら統合する。ファイル名（DPAPI キー）は不変とし、
読み込み時に旧形式を検出したら新形式へ書き戻す**遅延移行**を行う。

| 既存経路 | 旧形式 | 統合後 |
|----------|--------|--------|
| OAuth トークン | 素の `AuthToken` JSON | `DpapiTokenStorage` が `DpapiCredentialStore` 上のファサードとなり `Credential::Oauth` で保存。`TokenStorage` trait は温存 |
| SMB パスワード | `AuthToken.access_token` にパスワードを詰めた JSON | `Credential::UsernamePassword` で保存。プロファイルの username/domain で復元 |

いずれも判別・移行の判定ロジックは DPAPI 非依存の純粋関数として実装しユニットテストする
（`DpapiTokenStorage::parse_token_bytes` / `SmbConnectionRepository::parse_credential_bytes`）。
