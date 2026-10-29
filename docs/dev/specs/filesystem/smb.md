# SMB接続 仕様書

NextFiler における SMB/CIFS ネットワーク共有へのアクセス機能の仕様。
Win32 `WNetAddConnection2W` で接続を確立し、資格情報は Windows DPAPI で暗号化して永続化する。

SMB は資格情報の共通抽象（[`docs/dev/specs/auth/credentials.md`](../auth/credentials.md)）の
最初の利用者であり、接続情報は汎用の `ConnectionProfile` + `Credential` として保存する。

---

## 1. アーキテクチャ概要

```
Presentation 層
  SmbConnectDialog          ユーザー入力 (サーバー・共有・資格情報)
  command_handler/network   接続操作のディスパッチ

Application 層
  SmbConnectionService      接続の追加・削除・再接続

Infrastructure 層
  SmbConnectionManager      Win32 WNetAddConnection2W でのSMB接続
  SmbConnectionRepository   接続の永続化。汎用ストアへ委譲する薄いアダプタ:
    ├─ JsonConnectionProfileStore   接続プロファイル(非秘匿)の JSON 永続化
    └─ DpapiCredentialStore         資格情報(秘匿)の DPAPI 暗号化保存
```

実装ファイル:
- [`src/infrastructure/smb_filesystem.rs`](../../../../src/infrastructure/smb_filesystem.rs) — 接続管理
- [`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs) — Win32 実装
- [`src/infrastructure/smb_connection_repository.rs`](../../../../src/infrastructure/smb_connection_repository.rs) — 永続化（汎用ストアへのアダプタ + 旧形式移行）
- [`src/application/smb_connection_service.rs`](../../../../src/application/smb_connection_service.rs) — ユースケース
- [`src/domain/credential.rs`](../../../../src/domain/credential.rs) / [`src/domain/connection_profile.rs`](../../../../src/domain/connection_profile.rs) — 共通抽象
- [`src/infrastructure/credential.rs`](../../../../src/infrastructure/credential.rs) — 汎用ストア

---

## 2. 認証フロー

### 2.1 新規接続

ダイアログは **`AppMessage::ShowModalDialog(ModalDialogKind::SmbConnect { .. })` を投函してから**開く（#1940）。メニューの腕もアドレスバー Enter も `&mut WindowState` を握っている最中で、`run_modal_loop` はその借用と重なるため。

```
NetworkHandler::post_modal(ModalDialogKind::SmbConnect { .. })   ← メニュー / KeyboardHandler::preflight_unc（§9.3）
    ↓ 配送（ここで借用は 1 つも生きていない）
NetworkHandler::open_smb_connect()
    ↓
SmbConnectDialog::show()
    ↓ SmbConnectResult (server, share, credential: Option<Credential>, save_credentials)
SmbConnectionManager::connect()        ← Win32 WNetAddConnection2W
    ↓ 成功
SmbConnectionService::add()
    ├─ connections/smb.json に ConnectionProfile を保存（ユーザー名・ドメイン等）
    ├─ save_credentials=true の場合
    │   └─ SmbConnectionRepository::save_credential()
    │          └─ Credential::UsernamePassword を CryptProtectData で暗号化
    │             → %APPDATA%/nextfiler/smb_{server}_{share}.dat
    └─ それ以外（「保存しない」・資格情報なし）
        └─ SmbConnectionRepository::delete_credential()   ← 同じ接続先の古い .dat を消す（§4.2, #2480）
```

- **成功後の移動先**: アドレスバー / 移動先ダイアログから来た経路は入力どおりの深さへ移動する。ただしダイアログで
  server / share を書き換えて接続したときは、元の入力が別の共有を指すので、接続した共有のルートへ移動する
  （`smb_connect_target`。比較は大小文字を区別しない, #2503）。メニュー起動は接続した共有のルートへ。
- **失敗時**: エラーダイアログを出したあと、入力で直りうる失敗なら接続ダイアログを**投函し直して**開き直す
  （`SmbConnectInitial::retry_after`）。分類は UNC の自動接続と同じ `needs_connect_dialog`（`SmbAuthError`・
  アクセス拒否 5・共有名不明 67・1244・31, #2503）。初期値は**書き換えた後の** server / share と username /
  domain・「保存する」で、パスワードは空。移動先（`navigate_to`）は最初の入力のまま運ぶ。到達不能などそれ以外の
  失敗はエラーを出して終える。31 の期間中（§6 の注）は資格情報なしの［接続］が再び 31 になるので、開き直した
  ダイアログで資格情報を入れるか、時間を置いて再試行する（詳細文がそれを伝える）。

### 2.2 手動再接続（接続管理ダイアログ）

`SmbConnectionService::reconnect()` を呼ぶのは、接続管理ダイアログ
（[`smb_connections_dialog.rs`](../../../../src/presentation/dialogs/smb_connections_dialog.rs)）で
共有を選んで［再接続］を押したときだけ。

```
SmbConnectionService::reconnect()
    ↓
SmbConnectionRepository::load_all()    ← connections/smb.json から ConnectionProfile 取得
SmbConnectionRepository::load_credential()
    └─ CryptUnprotectData → Credential::UsernamePassword 復号
        ↓ 資格情報なし → username + 空パスワード（＝パスワードを使わない, §3.1）で接続（旧実装踏襲）
        ↓ username もなし → None（ログオンセッションの既定の資格情報で接続, §3.1）
        （プロファイルは server / share を大小文字を区別せずに引く。.dat があれば username の有無に
          かかわらず使う。解決は UNC の自動接続と同じ saved_credential_impl, #2478）
SmbConnectionManager::connect()        ← 復元した資格情報で再接続
    ↓ 認証系の失敗（is_smb_auth_failure: SmbAuthError / アクセス拒否 5）
エラーダイアログ → SmbConnectDialog::show(SmbConnectInitial::from_profile)
    └─ server / share / username / domain を埋め、パスワードは空（再入力させる）
       接続 → 成功なら SmbConnectionService::add() → 一覧更新
            → 入力で直りうる失敗（SmbConnectInitial::retry_after: needs_connect_dialog）なら
              直前の入力値で再表示（キャンセルで一覧へ戻る, #2503）
            → それ以外の失敗はエラー表示で終了
```

認証系の失敗に 67（共有名不明）と 1244（開発機の NAS が存在しない共有へ返した値, #2491）は含めない。新規接続では共有名の誤りだが、保存済み接続の再接続では共有の消失で、
資格情報の再入力では直らない（#2480）。31（1244 の直後の失敗の残り, #2497）も含めない。資格情報の誤りの証拠ではなく、
1 分足らずで消える。到達不能などその他の失敗はエラー文を出して終わる。

この除外は［再接続］ボタンそのものの失敗（保存済みの接続先）だけに効く。開いた接続ダイアログから送った入力の
失敗は、［新規］も再入力も §2.1 と同じ `retry_after`（67 / 1244 / 31 を含む）で開き直す——利用者がその場で共有名を
直せるため（#2503）。

接続ダイアログは一覧ダイアログを親にして**直に入れ子で**開く（［新規］も同じ `prompt_and_connect` を通る）。
一覧ダイアログの wndproc は `&mut WindowState` を握らないので #1940 の借用の重なりは起きず、
`ModalDialogKind::SmbConnect` の投函（メイン窓を親にし、接続後にペインを移動する）は使わない。

再入力ダイアログの server / share も編集できる。書き換えて接続すると、`add` は別の接続先として**新しい行を足し**、
元の行はそのまま残る（元の接続先の設定を消すのは［削除］だけ）。

**起動時の自動再接続は無い**（#135 の要件では「オプション」で、実装されていない）。

- UNC のタブはセッション保存時に除外され、復元されない（`layout_controller.rs` の `is_kept`）。起動時に
  開きにいく UNC が無いので、再接続を掛ける契機も無い。
- 接続は `CONNECT_TEMPORARY`・ドライブ文字なしで張る。`CONNECT_TEMPORARY` は「次回ログオンへ記憶しない」
  という意味でしかなく、接続そのものはログオンセッションに属する。アプリは終了時に切断しない
  （`disconnect_share` を呼ぶのは接続管理ダイアログの［削除］だけ）ので、**同じログオン中はアプリを再起動しても
  OS 側に接続が残りうる**（Win32 の契約からの推論で、実測していない）。一方、接続済みかどうかのアプリ側の記録
  （`is_connected`）はプロセス内だけで、再起動すると空になる。

再起動後に UNC を開くとき、アドレスバー / 移動先ダイアログの入口だけは `ensure_smb_connected` を通り、
`SmbConnectionService::auto_connect()` で接続する（到達性の事前チェックは §8.2）:

```
SmbConnectionService::auto_connect()
    ↓ 保存済み資格情報（.dat）あり、かつこのプロセスで弾かれていない → その資格情報で connect
    │     ├─ 成功 → remember_auto_connected（§4.2）
    │     ├─ 保存済みが弾かれた（is_saved_credential_rejected: 認証系の失敗 86 / 1326 / 5 と、
    │     │   アカウント制限 1327・パスワード期限切れ 1330・無効 1331・期限切れ 1793・ロックアウト 1909）
    │     │     → 弾かれた接続先として記録し、下の資格情報なしへ進む
    │     ├─ 1219（同じサーバーへ別の資格情報の接続がある）→ 記録せずに下の資格情報なしへ進む
    │     └─ それ以外の失敗（31 / 1244 を含む）→ そのまま返す（2 回目は試さない）
    ↓ 保存済みなし（username だけでパスワード未保存も含む）／弾かれた記録あり
資格情報なしで connect → 成功なら remember_auto_connected（§4.2）
    ↓ 失敗
ensure_smb_connected: needs_connect_dialog（SmbAuthError・アクセス拒否 5・共有名不明 67・1244・31）なら接続ダイアログ、それ以外は通知
```

- 資格情報の解決は［再接続］・再入力ダイアログの「保存する」の初期値と同じ `saved_credential_impl`。接続先の
  プロファイルを大小文字を区別せずに引き、そのプロファイルで .dat を読む（無ければ接続先だけの最小プロファイル）。
  .dat のファイルは接続先だけで決まるが、**旧形式の .dat（パスワードだけ）は読み手のプロファイルの username /
  domain で組み立てて新形式へ書き戻す**（`SmbConnectionRepository::load_credential`）ので、最小プロファイルで
  読むと username が空のまま恒久的に移行されてしまう。
- ［再接続］の「username + 空パスワード」の代替は使わない。資格情報なしの `WNetAddConnection2W` はログオン中の
  資格情報や資格情報マネージャーで通ることがあり、そちらを優先する。
- 保存済みが弾かれたときに資格情報なしへ進むのは、保存済みを先に試したことで従来開けていた共有を開けなくしない
  ため。期限切れ・ロックアウトなどは `map_wnet_error` が `SmbAuthError` に写さないので、`is_smb_auth_failure`
  （［再接続］ボタンの分岐。`needs_connect_dialog` を通して自動接続とダイアログの開き直しの分類にも入る）とは別の分類で拾う。資格情報で直らない失敗（到達不能・共有名不明 67 / 1244・直前の失敗の残り 31 など）で
  2 回目を試さないのは、UI スレッドの待ちを倍にしないため。
- **弾かれた保存済みは、同じプロセスではその接続先へ二度と送らない**（プロセス内の記録、接続先は大小文字を区別
  しない）。UNC を開くたびに誤ったパスワードを送ると、ドメインのアカウントロックアウトを誘発しうるため（保存した
  username がログオンユーザーと同じ構成はありふれている）。記録を外すのは、接続ダイアログからの接続成功（`add`）と
  ［再接続］の成功。再起動すると記録は消えるので、古い保存済みは起動ごとに最大 1 回だけ送られる。1219 は保存済みが
  誤っている証拠ではないので記録しない。
- 保存済みの資格情報でつながった後も、古い保存済みが弾かれて資格情報なしでつながった後も、既存のプロファイルと
  .dat は書き換えない（何も宣言していない入口なので, #2480）。プロファイルが無ければ足す（.dat だけ残っていても
  接続一覧に行が出て、［削除］で消せる）。

お気に入り・履歴・ツリー・argv などそれ以外の入口は `ensure_smb_connected` を通らず、一覧の列挙
（`LocalFileSystem`）が直接共有へ触る。

### 2.3 セッション切断時

**アプリは WNet の接続を張り直さない。** UNC の一覧・ファイル操作は `LocalFileSystem` 経由で Win32 API を直接呼び、
`SmbConnectionManager` を通らない。`ERROR_NETNAME_DELETED (64)` などのネットワーク断は一覧の列挙失敗として
表示し、表示中の場所は「在るかもしれない」側に倒して外さない（`presence_from_error`）。接続の張り直しは OS
（SMB リダイレクター）に任せる。手で張り直すには接続管理ダイアログの［再接続］（§2.2）を使う。

- 一過性のネットワークエラーで操作を続けるのは、ネットワーク越しの書庫の読み口と展開先の書き込みだけ
  （開き直して続きから。[commands.md](../operations/commands.md) の #2074 / #2081）。接続を張り直すわけではない。
- サーバーが応答しないとき OS のタイムアウトを待たずに失敗するのは、§8.2 の事前チェックを掛けた経路
  （一覧の列挙・UNC の自動接続・argv）だけ。コピーなどのジョブやプレビューの読み取りには掛からない。また到達可の
  判定は 30 秒キャッシュするので（§8.1）、切断の直後は一覧でも素通りしうる。

### 2.4 切断・削除

`SmbConnectionService::remove()` は切断失敗時もログ警告のみで設定を削除する（切断エラーはユーザーに通知しない）。

### 2.5 ネットワークドライブ（ドライブ文字の割り当て）との関係（#1378）

この文書の接続は**ドライブ文字を持たない**（`lpLocalName` が NULL・`CONNECT_TEMPORARY`）。共有をドライブ文字へ
割り当てる `map-network-drive` / `disconnect-network-drive` は別機能で、OS 標準の割り当てダイアログ
（`WNetConnectionDialog1W`）と `WNetCancelConnection2W(CONNECT_UPDATE_PROFILE)` を
[`src/infrastructure/network_drive.rs`](../../../../src/infrastructure/network_drive.rs) から呼ぶ。

- 資格情報は OS の資格情報マネージャーに入り、`connections\smb.json`・DPAPI ファイルには入らない。
  接続管理ダイアログ（§2.2）の一覧にも出ない。
- 逆に、接続管理ダイアログの［削除］はネットワークドライブを切らない（ドライブ文字の無い接続だけを扱う）。
- 同じサーバーへ両方の接続があるとき、別の資格情報で張ろうとすると OS が 1219 で拒むのは従来どおり（WNet の制約）。

---

## 3. 資格情報の構造

SMB は資格情報の共通抽象を用いる（詳細は [`docs/dev/specs/auth/credentials.md`](../auth/credentials.md)）。

### 3.1 メモリ上の資格情報（非永続）

SMB では常に `Credential::UsernamePassword`（資格情報なしなら `None`）。

```rust
// src/domain/credential.rs
pub enum Credential {
    UsernamePassword { username: String, domain: Option<String>, password: String },
    PrivateKey { .. },   // SFTP 等（SMB では未使用）
    SshAgent { .. },     // SFTP のエージェント認証（SMB では未使用）
    AccessKey { .. },    // S3 / S3 互換（#407。SMB では未使用）
    ApiToken { .. },     // Seafile（#2537。SMB では未使用）
    Oauth(AuthToken),    // クラウド（SMB では未使用）
}
```

`SmbConnectionManager::connect()` に `None`、または `UsernamePassword` 以外の種別を渡すと、
`WNetAddConnection2W` へ username / password を NULL のまま渡す。**NULL は匿名ではない**
（[`WNetAddConnection2W` の契約](https://learn.microsoft.com/en-us/windows/win32/api/winnetwk/nf-winnetwk-wnetaddconnection2w)）:

| 引数 | 値 | 意味 |
|------|----|------|
| `lpUserName` | NULL | 既定のユーザー名（プロセスのユーザーコンテキスト） |
| `lpPassword` | NULL | そのユーザーの現在の既定パスワード |
| `lpPassword` | 空文字列 | パスワードを使わない |

本書の「資格情報なし」は、NextFiler が資格情報を渡さない（NULL）ことを指し、OS 側ではログオンセッションの
既定の資格情報で接続される。

### 3.2 永続化される接続プロファイル（パスワードなし）

```rust
// src/domain/connection_profile.rs
pub struct ConnectionProfile {
    pub scheme: String,               // SMB では "smb"
    pub host: String,                 // 例: "fileserver.local"（旧 server）
    pub port: Option<u16>,            // SMB では None
    pub path: Option<String>,         // 例: "documents"（旧 share）
    pub username: Option<String>,
    pub domain: Option<String>,
    pub display_name: Option<String>, // UI表示用（現在未使用）
    pub credential_kind: Option<CredentialKind>,
}
```

---

## 4. 永続化スキーマ

### 4.1 接続プロファイルファイル

**パス:** `%APPDATA%\nextfiler\connections\smb.json`

```json
[
  {
    "scheme": "smb",
    "host": "fileserver.local",
    "path": "documents",
    "username": "alice",
    "domain": "CORP",
    "credential_kind": "UsernamePassword"
  },
  {
    "scheme": "smb",
    "host": "backup.local",
    "path": "archives"
  }
]
```

- 値が `None` のフィールドは省略される（`skip_serializing_if`）
- ファイルが存在しない場合は空リストを返す（ログは出さない）。存在するのに読めない場合は警告ログを出して空リストにフォールバックする
- JSON のデシリアライズに失敗した場合も警告ログを出して空リストにフォールバックする
- 保存（`save_all`）は書く直前に現ファイルを読み直す（#2875）。解釈できない原本は `smb.json.invalid` へ複製してから書き（中身の違う以前の退避があれば `.invalid.1` 以降へ。消さない）、複製できないとき・読めないとき（I/O エラー）は書かずにエラーを返す。空リストとして読んだ壊れたファイルを 1 件だけで上書きして、他の保存済み接続を消さないため
- 書き込みは同じフォルダーの一時ファイルへ書き切ってから置き換える（途中で落ちても旧版か新版のどちらかが残る）

**旧形式からの移行:** `connections\smb.json` が未作成で旧 `%APPDATA%\nextfiler\smb_connections.json`
が存在する場合、初回アクセス時に自動で新形式へ移行する（`{server, share, ...}` → `ConnectionProfile`）。
旧ファイルは削除しない。

### 4.2 暗号化資格情報ファイル

**パス:** `%APPDATA%\nextfiler\smb_{server}_{share}.dat`（バイナリ）

ファイル名のキーは `ConnectionProfile::credential_key()` が `scheme` / `host` / `path` を
以下のルールでサニタイズし、`smb_{host}_{path}` として生成する（旧実装と同一）：

| 入力文字 | 変換後 |
|---------|-------|
| 英数字・ハイフン | そのまま |
| それ以外（`.` `/` `\` スペース等） | `_` |

例:
- `"fileserver.local"` + `"docs"` → `smb_fileserver_local_docs.dat`
- `"my-server"` + `"share name"` → `smb_my-server_share_name.dat`

`save_credentials` チェックボックスをオフにした場合（資格情報なしの接続を含む）、資格情報ファイルは作成されず、
同じ接続先の既存ファイルは**削除される**（`SmbConnectionService::add`。「保存しない」は状態の宣言で、
古い資格情報を残すと次の［再接続］がそれを優先して再び失敗するため。SFTP / FTP と同じ規約, #2480）。
キーは接続先だけで決まり username を含まないので、username を変えて入れ直しても同じファイルが消える。

UNC の自動接続（`ensure_smb_connected` → `auto_connect`）が資格情報なしで成功した場合は `add` を通らず
`SmbConnectionService::remember_auto_connected` で記録する。**同じ接続先のプロファイルが既にあれば何もしない**
（username も .dat も残す）。「同じ」はサーバー名・共有名を**大小文字を区別せず**比べる（`\\SRV\DOCS` と
`\\srv\docs` は同じ共有で、.dat も Windows のファイル名比較で同じファイルを指す）。無ければプロファイルを足すだけで、
資格情報の削除経路（`add`）は通らない。利用者は UNC を開いただけで資格情報について何も宣言しておらず、OS 側に残った接続や
ログオン資格情報で資格情報なしの connect が通ったときに保存済みのパスワードを消してはならないため（#2480）。

接続ダイアログを再入力のために開き直すとき、「保存する」の初期チェックは、［再接続］の初回ならその接続先に .dat が
在るか、2 回目以降なら直前の入力に従う。既定値のまま押しただけで、保存を選んでいた接続が「保存しない」へ変わらない
ようにするため。

---

## 5. DPAPI 暗号化

Windows Data Protection API (`CryptProtectData` / `CryptUnprotectData`) を使用する。
暗号プリミティブは [`src/infrastructure/dpapi_crypto.rs`](../../../../src/infrastructure/dpapi_crypto.rs)
に集約され、OAuth トークン・BYO シークレット・SMB 資格情報が共有する。

| 特性 | 内容 |
|------|------|
| 暗号化スコープ | 同一ユーザー・同一コンピュータのみ復号可能 |
| UI | `CRYPTPROTECT_UI_FORBIDDEN` — ダイアログ表示なし |
| エントロピー | なし（追加エントロピー未使用） |
| 内部形式 | `Credential::UsernamePassword` を隣接タグ付き JSON 化し DPAPI で暗号化したバイナリ |
| 復号失敗時 | `AppError` を返す。`load_credential()` はこれを `None` に変換してフォールバック |

**旧パスワード形式からの移行:** 旧実装はパスワードを `AuthToken.access_token` に詰めた JSON で
保存していた。`load_credential()` は新形式（`Credential`）としてパースできない場合に旧 `AuthToken`
形式として読み、接続プロファイルの username/domain を組み合わせて `UsernamePassword` を復元し、
新形式へ書き戻す（ファイル名は不変）。

マシン移行やユーザープロファイル移行を行った場合、暗号化ファイルは復号不能になる。
その場合は `.dat` ファイルを削除し、再度接続ダイアログから資格情報を入力する。

---

## 6. エラー処理

Win32 `WNetAddConnection2W` の戻り値は `map_wnet_error()` で `AppError` に変換される
([`src/infrastructure/smb_filesystem/connection.rs`](../../../../src/infrastructure/smb_filesystem/connection.rs))。

| Win32 エラーコード | 定数名 | AppError バリアント |
|------------------|--------|-------------------|
| 5 | `ERROR_ACCESS_DENIED` | `SmbConnectionError` |
| 31 | `ERROR_GEN_FAILURE` | `SmbConnectionError`（直前の失敗の残り。専用の詳細文を付ける。下の注を参照） |
| 53 | `ERROR_BAD_NETPATH` | `SmbConnectionError` (サーバー到達不能) |
| 64 | `ERROR_NETNAME_DELETED` | `SmbConnectionError` (セッション切断) |
| 67 | `ERROR_BAD_NET_NAME` | `SmbConnectionError` (共有名不明) |
| 121 | `ERROR_SEM_TIMEOUT` | `SmbTimeout` |
| 1231 | `ERROR_NETWORK_UNREACHABLE` | `SmbConnectionError` (ネットワーク未到達) |
| 1244 | `ERROR_NOT_AUTHENTICATED` | `SmbConnectionError`（共有名不明または未認証。67 と同じく `SmbAuthError` へ写さない。下の注を参照） |
| 86 | `ERROR_INVALID_PASSWORD` | `SmbAuthError`（誤ったパスワード。`\\localhost\C$` で実測, #2480） |
| 1326 | `ERROR_LOGON_FAILURE` | `SmbAuthError` |
| その他 | — | `SmbConnectionError { win32_code: Some(n) }` |

1244 の注（#2491）: 開発機の NAS は、存在しない共有へ資格情報なしで接続すると 67 でなく 1244 を返した（Windows の
`\\localhost` は 67）。同じ NAS で、実在する共有は資格情報なしで通り、架空ユーザーでは共有の有無によらず 86 が先に返った。
資格情報ありで存在しない共有へ繋いだときの値と、ゲスト接続を許さない構成で実在する共有へ資格情報なしで繋いだときの値は
未実測。

31 の注（#2497）: 開発機の NAS へ資格情報なしで失敗（1244）したあと、1 分足らずのあいだ、同じサーバー名への資格情報なしの
試行はサーバーへ行かずに 31（`ERROR_GEN_FAILURE`）が即答された（30 秒おきの試行では 1244 と 31 が交互に返り、31 の試行はこの
期間を延ばさない）。共有名が違っても 31 で、ホスト名と IP は別に数えられる。既存の `net use` 接続の有無とは関係しない。
31 の期間中でも資格情報付きの試行はサーバーまで届いた（架空ユーザーで 86）。31 は汎用の失敗で他の原因でも返るため、
詳細文は観測した原因と対処（資格情報を指定するか、1 分ほど待つ）を伝える文にしている。この期間中、自動接続から開いた
接続ダイアログで資格情報なしのまま［接続］しても再び 31 になる（直るのは資格情報を入れたときか、期間が過ぎたとき）。

### UIでのエラー表示

- 接続ダイアログから送った接続（メニュー / アドレスバー / 移動先ダイアログ / 接続一覧の［新規］と再入力）の失敗 →
  `needs_connect_dialog`（認証系に加え 67（共有名不明）・1244・31）ならエラーダイアログを表示してから接続ダイアログを
  再表示（`SmbConnectInitial::retry_after`, #2503）。初期値は直前の入力の server / share / username / domain・「保存する」
- UNC の自動接続（`ensure_smb_connected`）も同じ `needs_connect_dialog` で接続ダイアログへ回す（§2.2）。新規の接続先なので
  共有名を直せ、31 の期間中でも資格情報付きの試行は届く
- 接続一覧の［再接続］ボタンそのものの失敗は認証系（`is_smb_auth_failure`: `SmbAuthError` とアクセス拒否 5）だけで
  再入力ダイアログを開く。67 / 1244 / 31 は足さない（保存済みの接続先にとっては共有の消失・直前の失敗の残りで、
  資格情報の再入力では直らない）
- その他エラー → エラーダイアログを表示して終了

---

## 7. 既知の制約

| 制約 | 詳細 |
|------|------|
| Windows 専用 | `WNetAddConnection2W` は Win32 API。Linux・macOS では動作しない |
| アプリ側の自動再接続なし | 起動時にも、セッション切断（`ERROR_NETNAME_DELETED`）時にもアプリは WNet の接続を張り直さない。張り直しは OS（SMB リダイレクター）に任せ、アプリから張り直す手段は接続管理ダイアログの［再接続］だけ（§2.2 / §2.3） |
| 同一マシン限定のパスワード復号 | DPAPI の制約。マシン移行時は再入力が必要 |
| 到達性は TCP 445 だけで見る | 445 を通さない経路で開ける共有——139（NetBIOS）だけの SMB、SMB over QUIC（UDP 443）、`@` も `DavWWWRoot` も付かない綴りで WebClient が拾う WebDAV——は、445 が予算内に応答しないと到達不能と判定して開けない。`[network] reachability_timeout_ms = 0` で事前チェックを切る（§8） |
| `display_name` 未使用 | `ConnectionProfile.display_name` は将来の UI 拡張用。現在は常に未設定 |
| 永続化失敗は静音 | `SmbConnectionService::add()` で JSON 保存が失敗してもエラーを表示せず、接続は維持する |
| 破損 JSON は空リスト扱い | `connections\smb.json` が壊れた場合、全接続設定が失われたように見える（自動修復なし） |

---

## 8. 到達性の事前チェック（#1376）

到達不能な IP の UNC へ `GetFileAttributesW` / `FindFirstFileW` / `WNetAddConnection2W` を掛けると、
初回は約 21 秒ブロックする（直後の再問い合わせは SMB リダイレクターの否定キャッシュで即座に返る）。
名前解決できないホストは約 1.3 秒で失敗するので対象ではない。そこで共有へ触る前に、サーバーの
TCP 445 へ予算内（既定 2500ms、[設定](../operations/configuration.md) の `[network]`）で接続を試みる。

実装: [`src/infrastructure/network_reachability.rs`](../../../../src/infrastructure/network_reachability.rs)

### 8.1 判定

| 結果 | 条件 | 扱い |
| --- | --- | --- |
| `Reachable` | いずれかのアドレスへ接続成功、または拒否（`ConnectionRefused`） | 従来どおり進む（SMB の可否は OS が決める） |
| `Unreachable` | 解決した**全**アドレスへの接続が予算いっぱい応答しない（タイムアウト）・ホスト/ネットワーク未到達 | `AppError::NetworkUnreachable`（Recoverable＝トースト）で即失敗 |
| `Unknown` | 対象外・名前解決の失敗・名前解決だけで予算を使い切った・その他のエラー・無効（予算 0） | 従来どおり進む |

- **「分からない」を「到達不能」に潰さない**（`PathPresence` の 3 値と同じ方針）。止めるのは応答が無いと
  確かめられたときだけ。
- **予算切れの意味は段で違う。** 名前解決の予算切れは `Unknown`（接続を 1 本も試していない）、接続の
  予算切れは `Unreachable`（応答が無かった）。
- **アドレスは並列に試す。** 名前が IPv6 と IPv4 の両方へ解決され IPv6 の 445 だけが捨てられる環境でも、
  IPv4 で通れば到達可になる（1 本ずつ順に試すと、先頭で予算を使い切って残りを試さないまま到達不能と言う）。
  並列に試すのは先頭 8 件までで、それを超えて**試していないアドレスが残ったときは、試した分が全部無応答でも
  `Unknown`**（残りで通るかもしれないので到達不能と言い切らない）。
- 対象ホストは UNC（`\\server\…` / `\\?\UNC\server\…`）と、マップドライブ（`GetDriveTypeW` が
  `DRIVE_REMOTE` のときだけ `WNetGetUniversalNameW`、駄目なら `WNetGetConnectionW` で UNC へ解く）。
  `tsclient`（RDP のドライブ転送）・`wsl$` / `wsl.localhost`（9P）・`@` を含むホスト（WebDAV
  リダイレクター）・共有名が `DavWWWRoot` のもの（WebClient が 80 番で拾う WebDAV）は SMB ではないので対象外。
- 結果はホスト単位でプロセス全域にキャッシュする（到達可 30 秒・不能 10 秒・不明 10 秒）。
- Windows は拒否を受けても SYN を再送し、拒否が返るまで約 2.05 秒かかる。既定の予算はこれを上回るよう
  2500ms にしてある。

### 8.2 掛ける場所

| 経路 | スレッド | 扱い |
| --- | --- | --- |
| 一覧の列挙（`Navigator::list_for_request`。移動・戻る/進む・更新・新規タブ・背景タブの活性化などすべて） | ワーカー | 正規化（`canonical_physical`）の前に判定し、到達不能なら列挙へ進まない |
| 列挙失敗の後処理（`report_listing_failure_with`） | UI | `NetworkUnreachable` で表示中パスがネットワーク越しなら、表示中パスの自己消失判定（`GetFileAttributesW`）を呼ばない。速く失敗させた結果、否定キャッシュが冷えたままここへ来ると UI が約 21 秒止まるため。表示中がローカルなら判定は速いので従来どおり呼ぶ |
| 起動時の初回列挙（`apply_initial_listing`） | UI（WM_CREATE） | ネットワークパスは同期列挙を見送り「読み込み中」にして、HWND 確定後の開き直し（非同期・上の判定つき）に任せる |
| 起動時の存在確認（`startup_tabs` のプローブ） | メイン | ネットワークパスは確かめず「在る」とする。欠落は非同期列挙の失敗処理に任せる |
| argv の分類（`command_from_args`） | メイン（窓の前） | 到達不能なら `is_dir()` を呼ばずフォルダー扱い |
| タブのアイコン（`icon_helper::get_tab_icon`。タブを足すたび） | UI | ネットワーク越しのパスは実体へ `SHGetFileInfoW` を掛けず、ドライブルートは標準のネットワークドライブアイコン、それ以外は属性だけの汎用フォルダーアイコンにする。実パスの問い合わせはシェルが `WNetGetResourceInformationW` 経由で各ネットワークプロバイダー（WebDAV の WinHTTP を含む）へ回し、到達不能なら約 21 秒返らない（復元タブ・argv のタブで窓ごと止まっていたのはここ。停止中のスタックで実測）。到達性の判定は掛けない（判定の予算ぶんでもタブ 1 枚ごとに UI が待つため） |
| UNC を開く入口の自動接続（`preflight_unc` → `ensure_smb_connected`。アドレスバー・移動先ダイアログ・一覧の共有行、§9.3） | UI | 未接続なら `WNetAddConnection2W` の前に判定し、到達不能なら通知して終える（UI は最大で予算ぶん待つ）。**判定できない（名前解決が遅い）ホストと 445 を拒否するホスト（拒否が返るまで約 2 秒）では、その待ちが接続の前に上乗せされる**——判定のキャッシュで入り直すたびには繰り返さない |

ツリーの展開（`TreeExpansionJob`）は対象外（ワーカーで動き UI を止めない）。

列挙の失敗の見せ方は従来どおり: 表示中の場所（新規タブ・更新）ならエラーのプレースホルダー、
別の場所への移動なら元の一覧を残して通知だけ出す（#897）。

---

## 9. ネットワークのブラウズ（#1489）

ツリー末尾のシェルの「ネットワーク」ノード → サーバー（`\\HOST`）→ 共有（`\\HOST\share`）と辿れる。

### 9.1 ホストの発見はシェルに任せる

ホストの一覧はシェルの「ネットワーク」フォルダー（`::{F02C1A0D-…}`、`NETWORK_SHELL_PARSING_NAME`）を
`ShellFileSystem` で列挙したもの（Explorer の「ネットワーク」と同じ。発見は OS の Function Discovery
＝WSD / NetBIOS などが担う）。`NetServerEnum` や `WNetOpenEnum` でワークグループを辿る方式は、SMB1 の
コンピューターブラウザーに依存し、Windows 11 では `net view` が 9.9 秒待って 6118
（`ERROR_NO_BROWSER_SERVERS_FOUND`）になる（実測）ので使わない。

ネットワーク探索が無効（Public プロファイル等）だと、シェルの列挙は 0 件になる。

#### 既知のサーバーを補う（#2561）

シェルの列挙結果の末尾へ、利用者が既に使っているサーバーを `\\HOST` の行として補う
（`known_network_hosts.rs`。`ShellFileSystem::with_network_hosts` で起動時に注入し、ネットワーク
フォルダーちょうどの列挙でだけ呼ぶ）。本番の `ShellFileSystem` は 1 インスタンスで、一覧・ツリー展開・
ツリーの同期取り直し・パンくずのフライアウトが同じ列挙を通るので、補完はどの経路にも同じに出る。

- 出所: 保存済み SMB 接続（`connections\smb.json` の `host`）と、WNet の接続中
  （`WNetOpenEnumW(RESOURCE_CONNECTED)`＝割り当て済みドライブ・ドライブ文字なしの `net use`）・
  記憶済み（`RESOURCE_REMEMBERED`＝再接続待ちの永続割り当て）の資源の `lpRemoteName` のサーバー部。
  後者 2 つはローカルの接続表を読むだけでネットワークへ出ない（9.1 で避けた `RESOURCE_GLOBALNET` の
  ワークグループ巡回とは別物）。所要は初回 11ms・以後 1ms 程度（実測、保存 4 件・接続 3 件）。
- WNet の資源は SMB（LanMan）プロバイダーのもの（`lpProvider` が `WNetGetProviderNameW(WNNC_NET_LANMAN)`
  と一致）だけを採る。WebDAV（`\\host@SSL\…`）やリモートデスクトップ（`\\tsclient\…`）の資源も
  サーバー名の形をしているが、`\\HOST` を開く `ServerShareFileSystem` は SMB の共有を列挙するので並べない。
  プロバイダー名は表示名なので定数で持たず実行時に引き、引けなければ WNet 由来は採らない。
- 補った行は並べるだけで触らない（到達不能なサーバーでも列挙は止まらない）。アイコンは `\\HOST` が
  相対パス扱いのため仮想扱い（`resolves_as_virtual`）で、シェル API へ渡らない。
- 重複はホスト名の大小無視で除き、**シェルが返した綴りを優先**する（シェルは大文字の NetBIOS 名で
  返すことが多い）。IP / FQDN と NetBIOS 名は同一か判定できないので別の行になる。
- シェルの列挙そのものが失敗したときは補わず、従来どおりエラーにする。

シェルも既知のサーバーも 0 件のときは、プレースホルダー `NoNetworkHosts`
（`placeholder-no-network-hosts`）で、探索が無効の可能性とアドレスバーへ `\\サーバー名` を入れて直接開く
道を示す（空フォルダーと区別するため）。

### 9.2 サーバーの共有一覧（`ServerShareFileSystem`）

`\\HOST`（共有名なし）だけを扱う読み取り専用 FS
（[`src/infrastructure/server_share_filesystem.rs`](../../../../src/infrastructure/server_share_filesystem.rs)）。
`WNetOpenEnumW(RESOURCE_GLOBALNET, RESOURCETYPE_DISK)` でディスク共有を列挙し、行は `\\HOST\share` の
フォルダー。IPC$ と隠し共有（`$` 終わり）は WNet が返さない。実測: 既知の NAS で 8ms、存在しないホストは
約 2.7 秒後に 1707。一覧はジョブ（ワーカー）で取り、UI スレッドでは呼ばない（ツリーの隠しファイル再取得
`refresh_tree_path` も `\\HOST` は飛ばす）。

- Rust の `std::path` は `\\HOST` を `Prefix::UNC` にしない（`is_smb()` 偽・相対扱い）。形の判定は
  `virtual_path::unc_server_root` を単一ソースにし、ルーター（`ServerSharesSchemeProvider`、Local より前）・
  ツリー展開のフォールバック・正規化（`normalize_path_buf` が `\server` に畳まない）・ルート相対連結
  （`PathResolver::normalize`）がこれを見る。
- 親子: `\\HOST\share` の親は `\\HOST`、`\\HOST` の親はネットワークノード（#2107 の「共有ルートに親なし」を
  改めた）。WSL の共有ルートの親は従来どおり `wsl://`。

### 9.3 共有を開く前の接続（`preflight_unc`）

利用者が明示的に UNC を開く入口——アドレスバー・移動先ダイアログ・一覧の行（`open_directory_listing_item`）——は
すべて `KeyboardHandler::preflight_unc` を通る。共有の分解は一覧の判定と同じ `unc_share_parts`
（`\\?\UNC\…` も受ける）。

| 入力 | 扱い |
| --- | --- |
| `\\HOST` | そのまま移動（接続は要らない。列挙は背景） |
| 共有ルート / 共有以下 | `ensure_smb_connected`（§8 の判定 → 自動接続）。資格情報が要れば `SmbConnect` を投函し、接続後に入力の深さへ移動 |
| それ以外（`\\` だけ等） | `unc-path-missing-share` を通知 |

一覧は**共有ルートちょうど**（`unc_share_root`。WSL は除く）の行だけを通す。配下のフォルダーは
共有が既に開けている前提で素通しする。

**ツリーの選択は通さない。** 選択の変化は矢印キーで通過するだけでも起き、未接続の共有ごとに到達性の判定と
接続が UI スレッドで走り、資格情報の要る共有では通過のたびに接続ダイアログが出るため。ツリーから開いた
共有が繋がらなければ一覧のエラー表示になる（列挙は背景ジョブ）。

ツリーの追随（`sync_tree_to_current`）は、ネットワークノードをセクション見出しと同じく展開しない。
`\\HOST` がネットワークの子に居ない（IP・FQDN での入力、探索が無効、シェルが別の綴りで返す）ときは
ネットワークを取り直さず、ハイライトが付かないだけにする。

`\\HOST` は共有ルートと同じく「ルートの場所」（`is_root_location`）で、削除・改名・転送の対象にならない。
