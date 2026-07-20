# 新しい FileSystem 実装の最低要件と基盤選択ガイド

Nextfiler に**新しい種類のファイルシステム**（クラウド・接続型プロトコル・疑似ルート等）を
追加するときの、**最低要件チェックリスト**と、**どの共通基盤に乗せるかの判断フロー**をまとめる。

- クラウド（HTTP）を追加する具体手順は
  [`cloud_storage_providers.md`](cloud_storage_providers.md) を参照（本書はその上位の判断ガイド）。
- アーカイブ形式の追加は [`archive_providers.md`](archive_providers.md) を参照。

---

## 1. どの基盤に乗せるか（判断フロー）

新 FS は、まず既存の**汎用基盤**に乗るかを検討する。乗るなら「provider（trait 実装）を差し込む」
だけで `FileSystem` / `WritableFileSystem` を得られ、列挙・進捗・cancel・エラー整形などの共通ボディを
再利用できる。3 基盤のいずれにも乗らない場合のみ、`FileSystem` を 1 から実装する。

```text
新しいストレージ/プロトコルを追加したい
│
├─ HTTP ベースか？
│   ├─ Yes ─ OAuth + ステートレス REST（件数ベースの逐次 delete/copy/move・
│   │        cursor / offset / pageToken ページング）か？
│   │        ├─ Yes → ① RestCloudFileSystem<P> + trait CloudProvider
│   │        │         （例: Dropbox / Box / Google Drive）
│   │        └─ Microsoft Graph（root:/{path}・202+monitor ポーリング）か？
│   │            └─ Yes → ② GraphFileSystem<P> + trait GraphProvider
│   │                      （例: OneDrive / SharePoint）
│   │        ※ WebDAV（PROPFIND/XML マルチステータス）は HTTP だが REST-JSON/cursor と
│   │           構造が異なる。§4 の判断メモを参照。
│   └─ No ── ステートフルな接続型プロトコル（セッション確立・接続維持・再接続が要る）か？
│            └─ Yes → ③ ConnectionFileSystem<P> + trait ConnectionProvider
│                      （例: SFTP / FTP・FTPS）
│
└─ いずれの汎用基盤にも当てはまらない
   （合成/疑似ルート・アーカイブ・OS 委譲など）
   → FileSystem を直接実装する（§3 の最低要件を満たす）
      例: SectionRootFileSystem / ArchiveFileSystem / LocalFileSystem /
          ShellFileSystem / SmbConnectionManager（OS の UNC マウントへ委譲）
```

### 3 つの汎用基盤の要約

| 基盤 | trait | 位置 | 適するプロトコル | 特徴 |
|------|-------|------|------------------|------|
| ① `RestCloudFileSystem<P>` | `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | Dropbox / Box / Google Drive | OAuth + ステートレス HTTP。async(reqwest) を `block_on_async` で同期橋渡し。cursor ページング。 |
| ② `GraphFileSystem<P>` | `GraphProvider` | `infrastructure/graph_filesystem.rs` | OneDrive / SharePoint | Microsoft Graph 双子。202+monitor ポーリング。 |
| ③ `ConnectionFileSystem<P>` | `ConnectionProvider` | `infrastructure/connection_filesystem.rs` | SFTP / FTP・FTPS | ステートフル接続。セッション/プール/再接続/タイムアウトを共通化。**同期実装**（tokio 不要）。 |

> **SMB は基盤に乗らない例外**: SMB はファイル操作を Windows の UNC マウント
> （`WNetAddConnection2W`）経由で `LocalFileSystem` に委譲するため、ユーザー空間で
> プロトコルを喋る ③ とは別物。接続管理だけを `SmbConnectionManager` が担う。

---

## 2. `FileSystem` / `WritableFileSystem` トレイトの全体像

`src/domain/file_system.rs` を参照。`FileSystem` はパスの**読み取り面**、`WritableFileSystem` は
**変更面**で、書き込み可能な FS は `as_writable()` で後者を返す。

---

## 3. 最低要件チェックリスト（`FileSystem` を直接実装する場合）

汎用基盤に乗せる場合は provider trait 側（§1 の表）が大半を肩代わりするため、ここは
**基盤に乗らず 1 から実装する**ときの必須項目。

### 3.1 必須メソッド（デフォルト実装なし ＝ 実装必須）

| メソッド | 役割 | 最低限の実装 |
|----------|------|--------------|
| `list_directory(path, sink, cancel)` | ディレクトリ列挙 | 得られた項目を `sink.push_batch()` へ 1 回以上のバッチで渡す。`cancel` がセットされたら `Err(AppError::OperationCancelled)` を返してよい。 |
| `exists(path)` | 存在判定 | 真偽を返す（`get_item` の成否で代用可）。 |
| `list_drives()` | ドライブ一覧 | 概念が無ければ `Ok(vec![])`。 |
| `get_item(path)` | 単一項目のメタデータ | `FileItem`（name/path/file_type/size/last_modified/attributes）を返す。 |

### 3.2 よく上書きするデフォルトありメソッド

- `open_read(path)` — 読み取りストリーム。既定は `Unsupported` エラー。**読めるなら実装必須**。
- `preserves_listing_order()` — 合成リスティングで表示順を固定したいとき `true`。
- `parent(path)` / `get_display_name(path)` / `canonicalize_path(path)` /
  `resolve_canonical_path(path)` / `resolve_virtual_path(path)` — 必要に応じて。

### 3.3 ケイパビリティ・アクセサ（既定 `None` ＝ 非対応）

- `as_writable()` → `Option<&dyn WritableFileSystem>`（変更操作に対応するなら `Some(self)`）
- `as_compressible()` → 圧縮/展開
- `as_shell_actionable()` → OS シェルの実行/プロパティ
- `as_watchable()` → 外部変更監視（#693）

### 3.4 `WritableFileSystem`（`as_writable` で `Some` を返すなら）

`create_dir` / `create_file` / `rename` / `delete_items` / `copy_items` / `move_items` /
`duplicate_item` / `update_timestamps` / `set_attributes` / `open_write` を実装する。
`requires_create_before_write` / `supports_native_transfer` / `resolve_existing` は
デフォルトありで、id ベースや非ネイティブ転送の FS が上書きする。

- `copy_items` / `move_items` は**トップレベル項目ごと**に `TransferDest`（実宛先・上書き有無）を返す。
  実宛先を捕捉できない FS（クラウド/接続型）は空 `Vec` を返し、呼び出し側はそれを非可逆
  （Undo 対象外）として扱う。`delete_items` も同様に `TrashedItem`（ごみ箱内パス）を返す。

### 3.5 配線・横断要件

- **`VirtualPath` バリアント**（`src/domain/virtual_path.rs`）: 新スキームを表す enum バリアントを追加
  （ローカル物理パスで表せるなら `Physical` を流用）。
- **スキーム登録**（`src/application/navigator/scheme_provider.rs`）: `SchemeProvider` を実装し
  `build_scheme_providers()` に登録する（先頭一致ディスパッチ。キャッチオールの `LocalSchemeProvider`
  より前に置く）。クラウド/セクションは `scheme_registry.rs` の統合テーブルへも記述子を足す。
- **エラー**: すべて `AppError`（`src/domain/error.rs`）へ写像し、`?` で伝播する。
- **i18n**: ユーザー可視文字列は Fluent（`assets/i18n/{en,ja}/nextfiler.ftl`）へ。
- **モジュール構成**: `module.rs` + `module/` サブディレクトリ（`mod.rs` 禁止）。
- **テスト**: ドメイン/アプリは `MockFileSystem`、インフラは `tempfile`。CI は `windows-latest` のみ。

---

## 4. 接続型プロトコルを ③ `ConnectionProvider` へ写像する

`ConnectionFileSystem<P>` は接続ライフサイクル
（[`ConnectionPool`] が担う遅延接続・セッション再利用・切断検出＋1 回再接続・タイムアウト）と
`FileSystem` / `WritableFileSystem` ブリッジ（列挙・open_read/open_write・件数ベース進捗・cancel）を
実装済み。新プロトコルは **`ConnectionProvider` trait の実装 1 つ + スキーム登録**に還元される。

`ConnectionProvider`（`src/domain/connection_provider.rs`）の要点:

- `type Session` — 確立済みライブ接続。プールが `&Session` を貸し出し、転送（read/write）では
  `SessionLease` で **1 本を占有**する（FTP のようにデータ転送中は制御チャネルへ他コマンドを送れ
  ないプロトコルでも安全）。
- `connect(profile, credential, timeout)` — #885 の [`Credential`] からセッションを確立する。
- 単位操作 — `list_dir` / `stat` / `create_dir` / `create_file` / `rename` / `delete_one` /
  `copy_one` / `move_one` / `open_read` / `open_write`。
- `is_fatal_disconnect(err)` — セッション断の判定。既定の `is_disconnect_io_error`（ソケット由来の
  `ConnectionReset` / `BrokenPipe` / `UnexpectedEof` / `TimedOut` 等）をそのまま使える。
- ポリシー hook — `finalize_listing` / `progress_name` / `requires_create_before_write` /
  `supports_native_transfer`。

**基盤が保証する契約（provider が前提にしてよい点）:**

- **切断時の自動再試行は読み取りのみ**。`ConnectionPool` は冪等な**読み取り**（`list_dir` / `stat`）を
  切断時に 1 回だけ再接続して再試行するが（`with_session_read`）、**副作用を伴う操作**（`create_*` /
  `rename` / `delete_one` / `copy_one` / `move_one`）は自動再実行しない（`with_session_write`）。
  「サーバー側で確定した直後に応答だけ切断」された場合の二重コピー・偽 `AlreadyExists` /
  `PathNotFound` を避けるため。書き込みの再試行が要る場合は呼び出し側（ジョブ）が明示的に行う。
- **転送セッションはプールへ返る**。`open_read` / `open_write` は `SessionLease` を受け取り、返した
  リーダー／ライターがそれを保持する。転送が健全に終わってリースが drop されるとセッションは
  プールへ戻り、次の転送で再利用される（複数ファイル転送で毎回 SSH/FTP 再接続・再認証しない）。
  I/O が失敗しセッションが壊れた場合は、リーダー／ライター内で **`SessionLease::poison()` を呼んで
  返却を抑止する**こと。
- **`supports_native_transfer` の既定は `false`**。`copy_one` / `move_one` の既定は `Unsupported` で、
  既定のまま（native 非対応）だと同一 FS の copy/move はクロス FS ストリーミングへフォールバック
  する。サーバーサイド操作を持つ provider は、**`copy_one` と `move_one` の双方を実装したうえで**
  `true` を返して opt-in する。

### SFTP（#539）の写像

実装済み（`infrastructure/sftp_filesystem/`）。async な `russh` を provider が所有する tokio
ランタイム上で `block_on` して同期契約へ橋渡しする。

| 要素 | 実装 |
|------|----------|
| クレート | `russh` 0.62 + `russh-sftp` 2.3（純 Rust・async・既存 `ring` を再利用し新規 C 依存なし） |
| `Session` | SSH 接続ハンドル + 開いた `SftpSession` サブシステム |
| `connect` | `Credential::PrivateKey`（鍵+パスフレーズ）/ `UsernamePassword` で認証。ホスト鍵は known_hosts で TOFU 検証。`timeout` を接続確立に適用（SSH トランス層は keepalive で上限化） |
| `list_dir` / `stat` | `SftpSession::read_dir` / `metadata` |
| `open_read` | `SftpSession::open` の `File` を `SftpReader`（`Read`）で包み `SessionLease` で 1 本占有（健全終了でプール返却／I/O 失敗時 `lease.poison()`） |
| `open_write` | `SftpSession::create`（`CREATE\|TRUNCATE\|WRITE`）の `File` を `SftpWriter`（`Write`）で包む。`flush` で ack をドレインし耐久性を確保。キャンセルは `ErrorKind::Other`（`write_all` が再試行する `Interrupted` は不可）で中断し `poison` |
| `create_dir` / `create_file` / `rename` | `create_dir` / `create`（空ファイル）/ POSIX `rename`（同一ディレクトリ内改名） |
| `delete_one` | `symlink_metadata` で種別判定。ディレクトリは配下を再帰削除後 `remove_dir`、それ以外は `remove_file`（シンボリックリンクは辿らずリンク自体を削除） |
| `copy_one` / native | 素の SFTP にサーバーサイド copy は無い。capability フラグは copy/move 一体のため、`supports_native_transfer` は**既定 `false` のまま**にして copy/move をストリーミング（copy=download+upload、move=copy+delete）へ流す。POSIX `rename` を使った同一サーバー move のネイティブ最適化は後続 Issue で検討 |
| `is_fatal_disconnect` | 既定（ソケット断） |

### FTP / FTPS（#871）の写像

| 要素 | 実装方針 |
|------|----------|
| クレート | `suppaftp`（純 Rust、同期 API・FTPS 対応）等 |
| `Session` | 制御コネクション（`FtpStream`）。データ転送は都度データコネクションを張る（**2 チャネル**） |
| `connect` | `Credential::UsernamePassword`（匿名は user=anonymous）。パッシブモード既定 |
| `list_dir` | `LIST` |
| `open_read`/`open_write` | `RETR`/`STOR`。転送中は制御チャネルを占有するため `SessionLease` で 1 本占有（健全終了でプール返却／I/O 失敗時 `poison`）が必須 |
| `rename` / `move_one` | `RNFR` + `RNTO` |
| `delete_one` | `DELE`（ファイル）/ `RMD`（ディレクトリ） |
| `copy_one` / native | サーバーサイド copy 無し → `supports_native_transfer` は既定 `false` のまま（copy/move をストリーミングへ流す） |

### WebDAV（#870）の判断メモ

WebDAV は **HTTP** のため ③ の接続型基盤には自然には乗らない。一方で `PROPFIND` +
XML マルチステータスは、REST-JSON / cursor 前提の `CloudProvider::list_page` とも構造がズレる。
既存 reqwest 基盤に薄い WebDAV 用 provider を足すか、`FileSystem` を直接実装するかは
#870 の設計時に判断する（本基盤③には乗せない想定）。

---

## 5. 前例（参照するとよい既存コード）

| 前例 | 位置 | 何の実例か |
|------|------|-----------|
| `ConnectionProvider` | `domain/connection_provider.rs` | 接続型プロトコル固有点の trait |
| `ConnectionFileSystem<P>` / `ConnectionPool<P>` | `infrastructure/connection_filesystem.rs`, `.../connection_filesystem/pool.rs` | 接続型の汎用本体・接続プール |
| `MockConnectionProvider` | `infrastructure/connection_filesystem/mock.rs` | provider 実装＋切断注入テストの雛形 |
| `RestCloudFileSystem<P>` / `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | HTTP-REST 汎用本体と trait |
| `Credential` / `ConnectionProfile` | `domain/credential.rs`, `domain/connection_profile.rs` | 資格情報・接続プロファイルの共通抽象（#885） |
| `DpapiCredentialStore` / `JsonConnectionProfileStore` | `infrastructure/credential/` | 資格情報の DPAPI 保護保存・プロファイル JSON 永続化 |
| `SchemeProvider` / `build_scheme_providers()` | `application/navigator/scheme_provider.rs` | スキーム→FS 解決の登録制ディスパッチ |

---

## 6. 検証手順

1. `cargo check` — コンパイルエラーがないこと。
2. `cargo clippy -- -D warnings` — 警告がないこと。
3. `cargo test` — provider / 基盤の単体テストが通ること。
4. （実プロトコルを配線した場合）スキームでアクセスし、list / open / copy / move / delete /
   アップロードと、接続断からの自動再接続が動作すること。

[`ConnectionPool`]: ../../src/infrastructure/connection_filesystem/pool.rs
[`Credential`]: ../../src/domain/credential.rs
