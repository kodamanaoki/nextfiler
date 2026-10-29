# Google Drive アクセス機能 詳細仕様

NextFiler における Google Drive ファイルシステムへのアクセス機能の詳細仕様。

> [!IMPORTANT]
> Google Drive は OneDrive / SharePoint（いずれも Microsoft Graph の **URL パスベース**）と異なり、
> ファイル/フォルダーを **ID で一意に識別する ID ベース** のストレージである。本仕様の各所でこの差異が現れる。

---

## 1. ファイルシステムの構成要素

### 1.1 ドメインモデル

Google Drive は簡易 REST 三種（Dropbox / Box / Google Drive）の共通基盤
`RestCloudFileSystem<P>` に載っており、`GoogleDriveFileSystem` は**型エイリアス**である
（`google_drive_filesystem.rs`）:

```rust
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;
```

`src/infrastructure/google_drive_filesystem.rs` および `google_drive_filesystem/` 配下に定義される主要型:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | `FileSystem` / `WritableFileSystem` トレイトの実装本体（共通）。`auth_service` / `reqwest::Client` / `base_url` と provider を保持し、全ページ収集ループ・件数ベースの cancel/progress ループ・トレイトブリッジを担う |
| `GoogleDriveProvider` | `google_drive_filesystem/provider.rs` | `CloudProvider` 実装。「1 ページ / 1 件」単位の API 呼び出しと Google Drive 固有ポリシー（フラット id・複製先導出・進捗表示名・`TimestampSupport::ModifiedOnly` など）のみを持つ |
| `CloudStreamingReader` | `cloud_primitives.rs` | ダウンロードのストリーミング `Read` 実装（クラウド FS 共通）。`spawn_streaming_download()` が生成する |
| `GoogleDriveWriter` | `google_drive_filesystem/writer.rs` | アップロードの `Write` 実装（Simple media / 再開可能セッションを内包）。モジュール内の非公開型で、`open_write()` が `Box<dyn Write + Send>` として返す |

`CloudProvider` トレイトに切り出されている provider 固有点は `list_page` / `get_metadata` /
`create_dir` / `create_file` / `rename` / `delete_one` / `copy_one` / `move_one` /
`update_modified_time` の単位操作と、衝突検出の `find_existing`、`open_read` / `open_write` の
橋渡し、および `item_name` / `duplicate_parent` / `requires_create_before_write` / `copies_folders` /
`resolve_existing` / `name_equivalence` / `is_same_item` などのポリシー hook である。
Google Drive 固有の hook には、ほかに次がある（網羅は `CloudProvider` トレイトの定義を正典とする）:

- `deletes_permanently`: `delete_one`（完全削除）が trash を経由しない（`true`、#862）。
- `trashes_restorably` / `trash_one` / `untrash_one`: 通常削除を Drive のごみ箱へ送り（`PATCH /files/{id}` `{"trashed": true}`）、`{"trashed": false}` で戻す（`true`、#2712）。ID は変わらない。
- `export_plan` / `open_export`: ネイティブ形式の書き出し（5.3.1）。
- `resolve_virtual_path`: ルートの綴りを `("root", "Google Drive")` へ揃え、各セグメントの所在を補完する。
- `supports_exclusive_create`: `true`（5.1、#2627）。
- `timestamp_change_support`: `TimestampSupport::ModifiedOnly`。

REST API レスポンスのデシリアライズに使用する内部 serde 型（`google_drive_filesystem/models.rs`）:

| 型 | 用途 |
| --- | --- |
| `DriveFile` | ファイル/フォルダーのメタデータ（`id`, `name`, `mime_type`, `size`, `modified_time`, `parents`） |
| `FileListResponse` | `{ "files": [...], "nextPageToken": "..." }` の一覧レスポンス |

`DriveFile::to_file_item()` が `DriveFile` を内部 `FileItem` に変換する。フォルダー判定は
`mime_type == "application/vnd.google-apps.folder"` で行う。

### 1.2 ベース URL

既定値は `https://www.googleapis.com/drive/v3`（`google_drive_filesystem/provider.rs` の `BASE_URL`）。
`GoogleDriveProvider::base_url()` が返した値を共通基盤側が `base_url` フィールドに保持し、各操作へ
`CloudHttp { client, base_url, token }` として引き回す。テスト時は `with_base_url()`
（`#[cfg(test)]`）でモックサーバー URL に差し替える。

---

## 2. VirtualPath::GoogleDrive

### 2.1 パス表現

`src/domain/virtual_path.rs` に定義される Google Drive パス表現:

```rust
VirtualPath::GoogleDrive {
    segments: Vec<(String, String)>,  // (file_id, display_name) のチェーン
}
```

各セグメントは `(file_id, 表示名)` のタプルで、ルートから現在地までの経路を保持する。

```text
ルート:        [("root", "Google Drive")]
ネストパス:    [("root", "Google Drive"), ("folder_id_1", "フォルダー1"), ("file_id_2", "メモ.txt")]
```

> [!NOTE]
> `segments` は「どの親をたどって現在地に来たか」を記録する**包み紙**に過ぎない。FileSystem 操作で
> 実際に意味を持つのは**末尾セグメントの `file_id`** のみ。`to_fs_path()` / `to_path_buf()` は末尾の ID
> （未指定時は `"root"`）を返す。マイドライブのルートは特殊な物理パスではなく ID 文字列 `"root"` で表す。

### 2.2 正規 URL 形式（`gdrive://`）

`to_canonical_url()` は次の形式の文字列を返す（`display.rs`）:

```text
gdrive://{id}:{name}/{id}:{name}/...
例（ルート）:   gdrive://root:Google%20Drive
例（ネスト）:   gdrive://root:Google%20Drive/folder_id_1:フォルダー1/file_id_2:メモ%2Etxt
```

- `id` と `name` は `:` で区切り、`name` は URL エンコードする
- 後方互換として `:` を含まない `gdrive://{id}` 形式（ID のみ）も受け付ける

### 2.3 URL 判定・パース

`parser.rs` は `gdrive://` プレフィックスを検出して `VirtualPath::GoogleDrive` にパースする。
`/` でセグメントに分割し、各セグメントを `id:name`（`name` はデコード）または `id` のみとして解釈する。
`gdrive://` の後ろが空（セグメントが 1 つも無い）ならルート `[("root", "Google Drive")]` になる。

### 2.4 パス操作

| 操作 | 動作 |
| --- | --- |
| `to_canonical_url()` | 上記 `gdrive://...` 形式を返す |
| `address_bar_path()` | 各セグメントの表示名を `/` で連結した人間可読パス。空なら `"Google Drive"` |
| `parent()` | `segments.len() <= 1`（ルート）なら `Some(Physical("cloud://"))`（ツリー階層の「クラウドドライブ」セクション、#656）、それ以外は末尾セグメントを除去 |
| `google_drive_child(file_id, display_name)` | Google Drive 専用。`segments` に `(file_id, display_name)` を追加した子パスを返す（他バリアントでは `None`）。一覧/ナビ時に ID チェーンを保つ |
| `join(child)` | `segments` に `(child, "")` を追加（表示名は後続の一覧取得で確定） |
| `file_name()` | 末尾セグメントの表示名（未設定時は ID または `"Google Drive"`） |
| `normalize()` | `.` / `..` の概念がないため no-op（自身を複製して返す） |

---

## 3. アクセス方法

### 3.0 認証情報の登録（Bring-your-own credentials）

Google Drive 連携は **Bring-your-own credentials 方式**である。ユーザーが自分の Google Cloud
プロジェクトで発行した OAuth クライアントの `client_id` / `client_secret` を NextFiler に登録して利用する。

> [!IMPORTANT]
> Google の「デスクトップアプリ」型 OAuth は PKCE を用いても token 交換に `client_secret` が必須で、
> 仕様上 secret をドロップできない（Dropbox の PKCE 移行とは異なる）。そのため NextFiler は公式 secret を
> **同梱せず**、各ユーザーが自分の credentials を登録する方式を採る。配布バイナリ・公開ソースに Google の
> `client_secret` は含まれない。

#### セットアップ手順

1. [Google Cloud Console](https://console.cloud.google.com/) でプロジェクトを作成（または既存を選択）する。
2. 「API とサービス → ライブラリ」で **Google Drive API** を有効化する。
3. 「API とサービス → OAuth 同意画面」を構成する。
   - User Type: 個人利用なら **External**。
   - スコープに `.../auth/drive` / `.../auth/userinfo.email` / `.../auth/userinfo.profile` を追加。
     `.../auth/drive`（フル Drive アクセス）は Google の**制限付きスコープ (restricted scope)** であり、
     同意画面に明示的に追加していないと Google が部分許可のトークンを返し、一覧取得が 403
     (`ACCESS_TOKEN_SCOPE_INSUFFICIENT`) で失敗する。
   - 公開ステータスが「テスト中」の場合は、自分の Google アカウントを**テストユーザー**に追加する
     （追加しないと認可時に拒否される）。
4. 「API とサービス → 認証情報 → 認証情報を作成 → OAuth クライアント ID」で、**アプリケーションの種類＝
   デスクトップアプリ**を選択して作成し、`client_id` と `client_secret` を取得する。
5. NextFiler の **設定ダイアログ → 「Google Drive」** カテゴリで `client_id` / `client_secret` を入力して
   OK する。設定は再起動なしで即時反映される。

#### 保存形式

| 項目 | 保存先 |
| --- | --- |
| `client_id` | `config.toml` の `[google_drive]`（公開識別子のため平文） |
| `client_secret` | DPAPI 暗号化ファイル `<data_dir>/nextfiler/google_drive_client_secret.dat`（**config.toml には書かない**） |
| アクセストークン / リフレッシュトークン | DPAPI 暗号化ファイル（`google_drive_token.dat`） |

> [!NOTE]
> 旧バージョンで `config.toml` の `[google_drive]` に平文の `client_secret` を記載していた場合は、
> 起動時に自動で DPAPI ストアへ移行し、`config.toml` からは除去される
> (`dpapi_secret_store::resolve_or_migrate_google_drive_secret`)。

未登録（`client_id` または `client_secret` が欠落）の状態で Google Drive ログイン／`gdrive://` への遷移を
行うと、`AppError::CredentialsNotConfigured` により設定ダイアログへ誘導する案内が表示され、ブラウザー認証は
開始されない。

> [!NOTE]
> **スコープ不足エラー（403 `ACCESS_TOKEN_SCOPE_INSUFFICIENT`）**: フルスコープ要求より前に発行した
> リフレッシュトークンが DPAPI に残っている場合、サイレントリフレッシュは `prompt=consent` を経ないため
> 古い（狭い）スコープのまま更新され続け、一覧取得が 403 で失敗する。この 403 は生 JSON ではなく
> `AppError::AuthorizationScopeInsufficient` に落とし、「一度ログアウトしてから再ログインして全権限を
> 許可してください」という案内を表示する（`check_drive_response`）。ログアウト→再ログインで完全な
> `drive` スコープのトークンに更新され解消する。同意画面に `.../auth/drive` を追加していない場合
> （上記セットアップ手順 3）も同じエラーになるため、その場合は同意画面のスコープ設定を確認する。

### 3.1 アドレスバー入力

```text
gdrive://
gdrive://root:Google%20Drive
gdrive://folder_id_1:フォルダー1
```

### 3.2 認証済みセッション

- メニュー「ネットワーク → Google Drive ログイン」で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持
- `Navigator`（`filesystem_router`）は `VirtualPath::GoogleDrive` への遷移時に `GoogleDriveFileSystem` を構築
- 各 API 呼び出し直前に `get_token()` でトークンを取得し、`Authorization: Bearer {token}` を付与する

> [!NOTE]
> マイドライブ / 共有ドライブ（Shared Drives）の区別は現状の実装では行っていない。`parents` 配列を辿る
> だけで、ドライブ種別による分岐はない。

---

## 4. ファイルシステムのブラウズ

### 4.1 一覧の取得

```text
GET /files?q={query}&fields=...&pageSize=1000&orderBy=folder,name
```

- クエリ: `'{parent_id}' in parents and trashed = false`
- `fields`: `id,name,mimeType,size,modifiedTime,createdTime,shortcutDetails(targetId,targetMimeType),trashed`
- `pageSize=1000`（Drive API の上限）

### 4.2 レスポンスのマッピング

| Drive API フィールド | `FileItem` フィールド | 備考 |
| --- | --- | --- |
| `name` | `name` | ファイル/フォルダー名 |
| `mimeType` | `file_type` | `application/vnd.google-apps.folder` → `Directory`、その他 → `File`。**ショートカットでは `shortcutDetails.targetMimeType` を代わりに見る**（4.4, #1869） |
| `shortcutDetails` | （`file_type` の材料） | ショートカット（`application/vnd.google-apps.shortcut`）の参照先（#1869）。`targetId` / `targetMimeType` を持つ。**その項目がショートカットのときだけ**返り、参照先が削除済み・権限が無いと中のフィールドが落ちる |
| `size` | `size` | バイト数。**ネイティブ形式にも返る**（実測 2026-08-26: document で 25403、spreadsheet で 15836〜33592）。ここに「ネイティブ形式は `0`」と書いてあったのは誤りだった（#1868）。ただし**本体バイトの量ではない**——`export` の実バイト数とは桁が違う（同じ document を docx へ書き出すと 3,032,344 バイト＝約 119 倍）。`0` になるのはフォルダー（`size` フィールドが無い）。**書き出し（5.3.1, #1874）の進捗とサイズヒントはこの値を使わず、`export` の応答の `Content-Length` を採る** |
| `modifiedTime` | `last_modified` | RFC 3339 → `SystemTime` 変換 |
| `createdTime` | `created` | 作成日時（#1748）。RFC 3339 → `SystemTime` 変換。`fields` に含めて要求したときだけ返る |
| `mimeType` | `subkind` | 書き出せるネイティブ形式（`…apps.document` / `.spreadsheet` / `.presentation` / `.drawing` / `.script` / `.video`）に `ItemSubkind::GoogleNative(種別)` を載せる（#1874）。**ショートカットは参照先の種別**。書き出せないネイティブ形式（フォーム・サイト等）と通常のファイルは `None` |
| `id` | `path` (PathBuf) | `gdrive://{id}` 形式で格納し、後続操作にそのまま渡せるようにする |
| `trashed` | （`get_metadata` の判定材料） | ごみ箱に入っているか（#2165）。一覧では `q` が先に絞るので常に `false`。`GET /files/{id}` はごみ箱内の項目にも 200 を返すため、`get_metadata` はこれが `true` なら `PathNotFound` に写す（5.1）。**親がごみ箱に入った子孫も `true`** |

> [!NOTE]
> 一覧から返す各アイテムの `path` は `gdrive://{id}` 形式（ID のみ）。コピー/削除/リネーム時はこの形式の
> まま渡ってくるため、API 呼び出し前に `extract_file_id` でスキームを剥がして ID を取り出す。

### 4.3 ページネーション

`nextPageToken` が返る間はループで追加リクエストを行い、全アイテムを収集してから返す。

### 4.4 ショートカット（#1869）

Drive のショートカット（`application/vnd.google-apps.shortcut`）は**本体バイトも子も持たない**
項目で、`shortcutDetails` が参照先を指す。Windows の `.lnk` / `.url` を解決する
`ShortcutResolveJob`（#1054 / #1055 / #1062）は `LinkKind` を**拡張子で**判定するため、
拡張子を持たないこの種別は経路に乗らない。

**同一性はショートカット自身に残し、種別と通行だけ参照先へ寄せる。**

| 何を | どちらを見るか | なぜ |
| --- | --- | --- |
| `FileItem.path` | **ショートカット自身の id** | 改名・削除・移動の対象はショートカット。参照先の id を載せると、ショートカットを消したつもりで本体が消える |
| `FileItem.file_type` | 参照先の `targetMimeType` | フォルダーへのショートカットをフォルダーとして並べる。往復ゼロ（`files.list` の応答に載る） |
| 配下の列挙（`list_page`） | 参照先の id | ショートカットの下へ降りられるようにする |
| 本体の読み取り（`open_read`） | 参照先の id | ショートカットに `alt=media` は成立しない |
| `browser_url` | **何も変えない**（ショートカット自身） | `webViewLink` はショートカットにも返る（下記の実測）。落ちる先を用意しても到達しない |

参照先が削除済み・権限が無いと `targetMimeType` はフィールドごと落ちるので、種別は自分の
mime（＝ショートカット）へ戻り、**リンク切れはファイルとして並ぶ**。フォルダーに倒すと
「空のフォルダー」に見えて、症状としては悪化する。

**サイズは 0 のまま。** `shortcutDetails` は参照先の id と mime しか持たず、参照先のサイズを
知るには 1 件ごとにもう 1 往復要る。一覧の件数ぶん往復を払う価値は無いと判断した。

#### 実測（2026-08-26・実アカウント）

| 測ったこと | 結果 |
| --- | --- |
| `files.list` の `shortcutDetails` | 返る（フォルダーへのショートカットが `<DIR>` として並んだ） |
| `files.get` の `shortcutDetails` | 返る（`targetId` が取れて引き直しが成立した） |
| ショートカット id への `?alt=media` | **失敗する**。引き直しを外した対照ビルドでは同じ項目のプレビューが「プレビューを生成できませんでした 0 B」になり、入れた版は参照先の画像を描画した |
| ショートカットの `webViewLink` | **返る**。値は `https://drive.google.com/file/d/{ショートカットの id}/view?usp=drivesdk` ＝**参照先ではなく自分自身**を指す |
| 参照先を削除したショートカット | `targetMimeType` が落ち、一覧では「ファイル」として並ぶ |

#### 差し替えの引き金

**やってみて成立しなかったら 1 回だけ参照先を引いてやり直す。** 親がショートカットかどうかは
id からは分からず、その id を渡してくる側（タブの復元・ピン留め・argv・階層再現コピー）も
持ち回っていないため、先に確かめる形にすると**通常経路すべてに 1 往復が乗る**。

| 経路 | 引き金 | 増える往復 |
| --- | --- | --- |
| `list_page` | 1 ページ目が空（`'{id}' in parents` はショートカットでも 200 + 空リスト） | 空のフォルダーへ入ったときの 1 回 |
| `open_read` | ダウンロードの失敗（#1864 で応答ヘッダーを見てから戻るようになった） | 読めなかったときの 1 回 |

覚え書き（キャッシュ）は置かない。フォルダーの中身は外から変わる値で、「さっきは空でなかった」
を根拠にできない。

#### 継続カーソル

`pageToken` は**その `q` に紐づく**ので、ショートカットの下を列挙している 2 ページ目で
ショートカット自身の id から `q` を組み直すと、トークンと問い合わせが食い違う（参照先の子が
`pageSize` = 1,000 を超えたときだけ出る）。そこで `list_page` が返す継続カーソルには
**そのページを実際に取った親 id** を `\u{1}` 区切りで綴じ込む。

カーソルは `list_page` が作って `list_page` が受け取るだけの不透明な値（共通層は素通しする
だけ）なので、この綴りは provider の中で閉じている。ショートカットのときだけ綴じ込む形には
せず**常に綴じ込む**——場合分けすると、区切りを含むトークンが来たときに「素のトークン」と
「綴じ込んだ値」が見分けられなくなる。

#### 循環

種別を参照先から採ると `is_dir()` が真になるので、**フォルダー A の中に A を指すショートカットが
在る**と階層再現コピー（5.5.1）が無限にフォルダーを作る。`CopyCtx::reproduced` はこの操作が
作った器しか見ないので、**元から在る循環には 1 件も一致しない**。フラット id 系は包含関係を
持てず、S3 のように入口で弾くこともできない（#1844）。降りた出所を `CopyCtx::visited` に控えて
止める。循環の入口ぶんの器（空フォルダー 1 つ）は宛先に残る。

控えは**スタック**（降り終えたら降ろす）。「この操作で一度でも降りた場所」を積みっぱなしに
すると、循環でない枝まで飛ばす——A の下に Z（さらに下に Y）と Z へのショートカットが在るとき、
ショートカット側を降りた時点で Y が既に載っていて**中身が丸ごと欠ける**。飛ばした結果は
エラーにならないので静かに消える。

---

## 5. ファイル操作

`GoogleDriveFileSystem`（= `RestCloudFileSystem<GoogleDriveProvider>`）は `FileSystem` /
`WritableFileSystem` トレイトを実装する。トレイトメソッドの本体は共通基盤側にあり、下表の
各 API 呼び出しは `GoogleDriveProvider` の単位操作として実装される。

### 5.1 実装状況

| 操作 | メソッド | 状態 | Drive REST API |
| --- | --- | --- | --- |
| 一覧取得 | `list_directory` | ✅ 実装済 | `GET /files?q=...` |
| 存在確認 | `exists` / `try_exists` | ✅ 実装済 | `get_item` と同じ `GET /files/{id}?fields=id,name,...,trashed`（`try_exists` は `PathNotFound` だけ `Ok(false)`、他の失敗は `Err`、#2139）。**ごみ箱内の項目（200 + `trashed: true`）も `Ok(false)`**（#2165）——一覧の `trashed = false` と同じ境界で、Box（ごみ箱内は 404）と揃う。表示中フォルダーの消滅判定（`fs_path_presence`）は `try_exists` を見る（#2164） |
| アイテム取得 | `get_item` | ✅ 実装済 | `GET /files/{id}?fields=id,name,...,trashed`。404 と `trashed: true` を `PathNotFound` に写す（#1310 / #2165） |
| ダウンロード | `open_read` | ✅ 実装済 | `GET /files/{id}?alt=media`。ネイティブ形式は本体バイトを持たないので届かない（5.3, #1868）。失敗したらショートカットとして参照先で 1 回だけ引き直す（4.4, #1869） |
| 書き出し | `open_export` | ✅ 実装済 | `GET /files/{id}/export?mimeType=...`（5.3.1, #1874）。ネイティブ形式を docx / xlsx / pptx / png 等へ変換して持ち出す（形式は設定で選べる, #1885）。**コピーと外部への D&D／貼り付けだけが通る** |
| アップロード | `open_write` | ✅ 実装済 | `PATCH /upload/.../files/{id}` (media / resumable) |
| リネーム | `rename` | ✅ 実装済 | `PATCH /files/{id}` `{ "name", "modifiedTime" }`（#1845。`name` だけの PATCH は更新日時を現在時刻へ進めるため、直前の値を同じ要求へ載せる） |
| 削除 | `delete_items` / `delete_items_permanently` | ✅ 実装済 | 通常削除は `PATCH /files/{id}` `{ "trashed": true }`（Drive のごみ箱。ID は変わらない。#2712）、完全削除（`Shift+Delete`）は `DELETE /files/{id}`（ごみ箱を経由しない・#862）。**Undo（`Z`）は `restore_trashed` が `{ "trashed": false }` で元へ戻し、Redo（`Y`）は再びごみ箱へ送る。** 取り消しの前に Drive のごみ箱から完全に消された項目は戻せずエラーになる（untrash の 404 を `PathNotFound` に写し、その項目は記録から外れて履歴を塞がない。Drive 側のごみ箱は 30 日で空になる）。仮想ごみ箱（#1434）は使わない。上書きの `delete_one` と書き出し後始末は従来どおり完全削除 |
| コピー | `copy_items` | ✅ 実装済 | ファイルは `POST /files/{id}/copy`、フォルダーは階層再現（5.5.1, #1844） |
| 移動 | `move_items` | ✅ 実装済 | `PATCH /files/{id}?addParents=...&removeParents=...` |
| 複製 | `duplicate_item` | ✅ 実装済 | コピーと同じ `copy_item` を通る（フォルダーは階層再現） |
| フォルダー作成 | `create_dir` | ✅ 実装済 | `POST /files`（folder mimeType） |
| ファイル作成 | `create_file` | ✅ 実装済 | `POST /files`（メタデータのみ）。同名があっても**別 id の新しい実体**を作り、既存は変えない（実測 2026-10-13: 同名で 2 回 POST → どちらも 200 で別 id）。`supports_exclusive_create() == true`（#2627） |
| タイムスタンプ変更 | `update_timestamps` | ⚠️ 部分対応 | `PATCH /files/{id}` `{ "modifiedTime": ... }`（更新日時のみ。作成/アクセス日時は非対応） |
| 属性変更 | `set_attributes` | ❌ 非サポート | （`AppError::Unsupported`） |
| ブラウザー URL 取得 | `browser_url` | ✅ 実装済 | `GET /files/{id}?fields=id,name,mimeType,webViewLink`（ショートカットも同じ。4.4 の実測） |
| Office 直リンク取得 | `document_url` | ❌ 非サポート | Google Drive にデスクトップ Office 用の直リンクは無い |

### 5.1.1 ファイルの実行（外部オープン、#858）

Google Drive 上のファイルは OS シェルで直接実行できないため、`as_web_openable()` で
`WebOpenableFileSystem` を提供する。デスクトップ Office 用の直リンクは持たないので
`document_url` は既定の `Err` のままで、実行（Enter / ダブルクリック）は**必ずブラウザー経路**
（`browser_url` を `ShellExecuteW` で既定ハンドラーへ）に落ちる。Google ドキュメント／
スプレッドシート等は Web エディターで開く。

URL は `files.get` の `webViewLink` をそのまま使う。ID から
`https://drive.google.com/open?id={id}` を合成することもでき、クリップボードへのパスコピー
（`domain/cloud_web_url.rs`、#863）はそうしているが、あちらは API 往復を許さない
best-effort。実行経路は 1 往復を許せるため、ドキュメント種別ごとの正しいエディター URL を
返す `webViewLink` を優先する。

### 5.2 create-before-write

`requires_create_before_write()` が `true` を返す。Google Drive ではファイル本体のアップロード前に
`create_file()` でメタデータのみのファイルを作成して**実 ID を取得**してから、その ID に対してコンテンツを
アップロードする。

`create_file()` は同名のファイルがあっても別 id の新実体を作り、既存の実体は変えない
（`supports_exclusive_create() == true`、#2627）。

### 5.3 ダウンロード（`open_read`）

`GoogleDriveProvider::open_read()` は共通プリミティブ `spawn_streaming_download()`
（`cloud_primitives.rs`）へリクエストと Drive 固有のレスポンス検証を渡すだけの薄い橋渡しである:

1. `GET /files/{id}?alt=media` をバックグラウンドスレッドの専用 Tokio ランタイムで実行
2. `response.chunk()` で逐次受信し、`sync_channel`（バッファ 4）経由で `CloudStreamingReader` に送信
3. 呼び出し元は `Read::read()` で消費し、実ネットワーク速度に律速される

> [!IMPORTANT]
> **Google ドキュメント等のネイティブ形式（`application/vnd.google-apps.*`）はここを通れない**（#1868）。
> Drive 上にしか実体が無く、`?alt=media` は 403 を返す（実測 2026-08-26: `"reason":
> "fileNotDownloadable"` / `"Only files with binary content can be downloaded. Use Export with
> Docs Editors files."`）。**フォルダーに投げても同じ本文**が返る。
>
> 一覧では `to_file_item` が `FOLDER_MIME` 以外を一律 `FileType::File` にするので普通のファイルと
> 同じように選べてしまい、クロス FS コピー・外部への D&D／貼り付けの遅延レンダリング・ハッシュ
> 検証・ファイル分割・重複走査が全部ここを通る。**Drive を使っていればほぼ必ず存在する**ので、
> Box の `web_link`（作らなければ存在しない・#1864）より到達性が高い。
>
> 翻訳は `check_drive_response` が行い、URL の組み立ては変えない。**種別を確かめる往復は要らない**
> ——サーバーが理由を名乗っているため、Box が必要とした「失敗した後に `/web_links/{id}` を撃つ」に
> 相当する種別判定の要求は 1 本も無い。
>
> ただし**落ちたときだけ `GET /files/{id}?fields=name` を 1 本撃って項目の名前を添える**
> （PR#1876 レビュー P2）。文言が「その項目をブラウザーで開いて書き出せ」と指示するものなので、
> 名前が無いとフォルダー配下や複数選択で**どれを書き出せばいいのか分からない**まま止まる。FS 境界の
> パスは `gdrive://{id}` の不透明 id で名前を含まず、呼び出し側（`cross_fs_copy_items`）が持つ
> `FileItem.name` は `open_read(&src_path)?` で捨てられるため、名前を引けるのはこの層だけ。
> **撃つのはこの失敗のときだけ**で、成功経路・スコープ不足・通信断・クォータ超過では増えない
> （tests の `expect(0)` で固定）。引けなければ `None` のまま名前に触れない文言へ倒す——**id で
> 代用しない**（`1a2B3c…` は利用者にとって雑音・#1427）。
>
> **この関数は書き出し（`files/{id}/export`）へ振らない**（#1874 の後も）。変換はコピーの意味論を
> 「同じものを運ぶ」から「変換して書き出す」へ変えるので、それが意味を持つ経路だけが別の入口
> （`open_export`）を通る。詳細は 5.3.1。ここへ来たネイティブ形式は、**書き出せる種別でも**
> #1868 の診断で止まるのが正しい。

### 5.3.1 書き出し（`open_export`、#1874）

Google ドキュメント等のネイティブ形式を**別の形式へ変換して**持ち出す。

```text
GET /files/{id}/export?mimeType={書き出す形式}
```

| 種別（`mimeType`） | 選べる形式（**太字が既定**） | 設定キー（`[google_drive]`） |
| --- | --- | --- |
| `application/vnd.google-apps.document` | **docx** / odt / rtf / pdf / txt / epub / md | `export_document` |
| `application/vnd.google-apps.spreadsheet` | **xlsx** / ods / pdf / csv / tsv | `export_spreadsheet` |
| `application/vnd.google-apps.presentation` | **pptx** / odp / pdf / txt | `export_presentation` |
| `application/vnd.google-apps.drawing` | **png** / pdf / jpg / svg | `export_drawing` |
| `application/vnd.google-apps.script` | json（**選択なし**） | — |
| `application/vnd.google-apps.video` | mp4（**選択なし**） | — |

形式ごとの `mimeType` と拡張子の対応は `domain::google_export` の `ExportFormatSpec` 定数が持つ。
撃つ URL の `mimeType` と宛先に作る名前の拡張子は**同じ 1 つの値から出る**——別々の綴りにすると、
片方を壊しても出力の形が変わらず**どちらの変異も素通りする**（#1842）。`pdf` は 4 種別すべてに
現れるが、綴りは `PDF` 定数 1 か所しか無い。

**種別ごとに別の型**（`DocumentFormat` / `SpreadsheetFormat` / `PresentationFormat` /
`DrawingFormat`）にしてあるので、スプレッドシートへ `epub` を選ぶといった組み合わせは書けない。
`GoogleNativeKind::spec` は種別から対応するフィールドを引くだけで、不正な組み合わせを実行時に
弾く腕を持たない。Apps Script と Vids は Drive が 1 形式しか返さないので選択を持たない
（選択肢が 1 つのコンボは出さない）。

**既定は Drive 自身のダウンロード既定**＝#1874 の固定値なので、設定を書かない利用者の出力は
変わらない。未設定・未知の綴りはすべて既定へ倒れる（綴り間違いで黙って別の形式になるより、
設定が効いていないほうが気付ける）。`csv` / `tsv` は Drive の仕様で**先頭のシートだけ**になる。

#### 選択はどうやって書き出す側へ届くか（#1885）

`domain::google_export::ExportFormatCell`（`Arc<RwLock<GoogleExportFormats>>` の薄い包み）を
**Google Drive の `FileSystem` インスタンスが持ち**、`export_plan` がそこから読む。設定そのもの
ではなく解決済みの値を配る形（#1375 / #1502 と同じ）。

書き出しを通る 2 経路——クロス FS コピー（`copy_one_item`）と外部への D&D／貼り付け
（`virtual_data_object` の記述子収集）——は**どちらも FS の `export_plan` を呼ぶ**ので、セルが
1 つであることがそのまま「2 経路が同じ選択を見る」を意味する。経路ごとに設定を運ぶ形
（#1486 の `TransferPolicy`）は採らない——外部 D&D は `EntrySet` 経由でジョブ層を通らず、同じ手が
使えない。

セルは `main` が起動時に作り、`CloudFileSystems` と GD の FS が共有する。FS の構築点は 3 つ
（起動時のセッション復元 / ログイン直後 / ルーターの遅延生成）で、いずれも
`google_drive_filesystem(auth, cloud_fs.google_export_formats())` を通る。設定変更は
`CloudFileSystems::set_google_export_formats` が**セルの中身を入れ替えるだけ**で、スロットは
差し替えない——差し替えると `Arc::ptr_eq` による同一 FS 判定が開いているタブの分だけ壊れる。

> [!NOTE]
> セルは実行中に書き換わるため、**コピー中に設定を変えると同一ジョブの中で項目ごとに形式が
> 変わりうる**。`TransferPolicy` の「同じ操作の途中で 2 つの世代が混ざらない」規約はここでは
> 成立しない。宛先の名前と中身は常に対で正しく（`ExportFormatSpec` が対を保つ）失われるものは
> 無いので、2 経路を貫く配線と引き換えに受け入れている。

**書き出せないネイティブ形式**（フォーム・サイト・マップ・Jamboard）は種別を持たず、#1868 の
`GoogleDriveNotDownloadable` へ落ちたまま。「全部のネイティブ形式が運べるようになった」ではない。

> [!IMPORTANT]
> **変換するのはコピーと外部への D&D／貼り付けだけ。** `open_read` を通る 5 経路のうち、残る
> 3 つ——ハッシュ検証・ファイル分割・重複走査——は変換されないほうが正しい（変換後のバイト列を
> 検証しても出所の同一性は言えず、変換結果どうしを比べても Drive 上の重複は分からない）。
> どの経路が変換するかは分岐ではなく**型**で決まる: 能力トレイト `ExportableFileSystem` を
> `FileSystem::as_exportable()` で見に行った経路だけが `open_export` を呼ぶ。

**宛先の名前は `名前 + 拡張子`**（`メモ` → `メモ.docx`）。既に同じ拡張子で終わる名前でも足す
（Drive 自身のダウンロードと同じ規約。省くと中身の違う同名を見分けられない）。**衝突判定・
「両方残す」の採番・`create_file` はすべてこの名前で行う**——元の名前で照会すると、宛先に既に
`メモ.docx` が在っても衝突として拾えず、確認を出さないまま上書きする。フラット id 系の宛先は
`resolve_existing` の名前照合、パスベースは合成パスの `exists` と**守っている窓が別**なので、
両方に検査がある。

**総量は応答の `Content-Length`。** 一覧の `size` は本体バイトの量ではない（上の 4.2）。分母を
取り替えられるのは `open_read` が `open_write` より前にあるから（#1878）——順序が逆なら、
アップロードを始めた後にしか本当の総量が分からず、進捗にもサイズヒントにも間に合わない。
`Content-Length` は本文のバイト数と必ず一致する（`reqwest` の feature に `gzip` / `brotli` /
`deflate` が無く透過解凍が起きない）。名乗らない応答では「不明」を渡し、**推測した値で埋めない**。

**変換した項目は `ItemOutcomeKind::Converted` として返す**（`copy_one_item`）。書き出した `.docx` は
Drive のネイティブ文書と同一物ではなく、コメント・変更履歴・共同編集の状態が落ちる。`Copied` を
返すと `MoveJob` が出所を削除し、それらは変換後の書き出しでは復元できない（出所の削除は Drive のごみ箱行き〔#2712〕なので、Web のごみ箱からは戻せる。Drive のごみ箱は
容量に数えられ最大 30 日残る——ローカルの FS 跨ぎ移動の出所がシェルのごみ箱へ行くのと同じ扱い。
フォルダー同期のミラーの余剰削除も同じく Drive のごみ箱行きになる）。

**`CopiedPartial` には畳まない**（PR#1884 レビュー P2）。あちらは Move の出所削除を抑えると同時に
**宛先を Undo の記録から落とす**ので、安全に取り消せる Copy まで取り消せなくなる。抑止したいのは
前者だけ。運び残しと変換が混ざった木は `CopiedPartial`（制約の強いほうが勝つ）。

**外部 D&D の MOVE は `ItemOutcome` を通らない**ので、`presentation` 側の
`Collected::retained_tops` にも同じ項目を載せる（PR#1884 レビュー P1）。削除の判断点が 2 つある
以上、対で塞がないと**外へドラッグしたときだけ**出所の Google ドキュメントが消える。

**ショートカット**（#1869）は自分の id で `export` できない。種別は `effective_mime` 経由で計画に
反映済み（＝形式と名前は正しい）なので、**失敗したときだけ**参照先の id で 1 回引き直す。同じ
1 往復から名前も取り、`GoogleDriveNotDownloadable` / `GoogleDriveExportTooLarge` に添える。
**成功経路の往復は 1 本**（test の `expect(0)` で固定）。

**10 MB 超え**は 403 `exportSizeLimitExceeded` で返り、`AppError::GoogleDriveExportTooLarge` へ
落とす。`fileNotDownloadable` と同じ 403 だが利用者の次の一手が違う（あちらは何度試しても
変わらない、こちらはブラウザーから落とせる）ので、分けないと #1868 が閉じた「403 を再ログインで
直ると読ませる」穴が開く。

**外部への D&D／貼り付け**（`virtual_data_object`）も同じ計画を通る。記述子（`FILEDESCRIPTORW`）は
書き出し後の名前を名乗り、**実バイト数が分からないので `FD_FILESIZE` を立てない**——`0` は
「空のファイル」という確かな答えになってしまい、ドロップ先はその総量で進捗と空き容量を判断する。
事前に確かめる形は採らない（選択 1 件ごとに `export` を撃つことになり、ドラッグを始めた時点で
全部ダウンロードするのと変わらない）。本体を要求された段では応答が長さを名乗るので、
`IStream::Stat` にはそれを載せる。

### 5.4 アップロード（`open_write`）

`GoogleDriveWriter` はサイズに応じて戦略を切り替える（定数は `upload_config.rs`）:

| サイズ | 戦略 | API |
| --- | --- | --- |
| ≤ 4 MiB（`SIMPLE_UPLOAD_LIMIT`） | **Simple media** | `PATCH /upload/.../files/{id}?uploadType=media` |
| > 4 MiB / 不明 | **Resumable（再開可能）** | `uploadType=resumable` → `PUT {session_url}` |

- Resumable はセッション URL（`Location` ヘッダ）取得後、`Content-Range` 付きでチャンク（`SESSION_CHUNK_SIZE = 1.25 MiB`）を順次 PUT
- 中間チャンクは `308 Resume Incomplete`、最終チャンクで `200/201`
- チャンク失敗時は最大 `MAX_CHUNK_ATTEMPTS = 3` 回試行（初回 + リトライ 2 回）。チャンク送信は `ChunkUploader` が統一的にオーケストレーションする
- `write()` は ACK 待ちでバックプレッシャーをかけ、実アップロード速度に律速

### 5.5 コピー（`copy_items`）

```text
POST /files/{id}/copy
{ "parents": ["{dest_parent_id}"], "name": "{new_name}", "modifiedTime": "{RFC 3339}" }
```

**ファイル**はサーバーサイドで処理され、単一リクエストで完了する。`modifiedTime` は出所の更新日時
（#1835。載せなければ Drive がコピー時刻を入れる）。

#### 5.5.1 フォルダーは階層再現でコピーする（#1844）

**`files.copy` はフォルダーを受け付けない。** 実測 2026-08-23（実アカウント）:

```text
POST /files/{folderId}/copy
→ 403 {"error":{"code":403,"errors":[{"reason":"cannotCopyFile"}],
       "message":"This file cannot be copied by the user."}}
```

そのため `CloudProvider::copies_folders()` を `false` にして、共通層
（`RestCloudFileSystem::copy_tree`）に**器の作成＋配下 1 件ずつのコピー**をさせる。Box
（`/folders/{id}/copy`）と Dropbox（`files/copy_v2`）は受けるので、これは Google Drive 固有。

```text
1. POST /files                                   # 器を作る（`{name, mimeType: folder, parents}`）
2. GET  /files?q='{srcId}' in parents …          # 配下を列挙する
3. 配下がファイル   → POST /files/{id}/copy       # 一覧が返した modifiedTime を載せる
   配下がフォルダー → 1. へ戻る（再帰）
```

- バイトはサーバー側に留まるので、ストリーミング経路（`cross_fs_copy_items`）へ落とすより速い。
- 器の作成に `modifiedTime` は**載せない**。フォルダーの更新日時は #1486 の
  `preserve_dir_timestamps` の担当で、設定を見ずにここで復元すると設定 OFF でも戻る経路ができる。
  代わりに **`(作った器の実 id, 出所の更新日時)` を控えてジョブ層へ返す**（#1854）。設定が有効
  なら、ジョブ層が配下を書き終えた後に深いほうから `PATCH /files/{id}` で書き戻す。上書きの
  後始末（一時名からの改名）が更新日時を進めた後に効く順序になっている。
- 配下ファイルの日時は**列挙が返した値をそのまま使う**ので往復は増えない。
- **`duplicate_item`（複製）も同じ経路**を通る。`copy_one` にフォルダーが渡るのは
  「コピー」「上書きの一時名」「複製」の 3 つで、動詞で数えると 2 つに見える。
- **自分の配下へコピーしても終わる。** この操作で作った器を控えて列挙から外す——外さないと、
  配下を列挙した時点でさっき作った複製が現れて際限なくフォルダーが増え続ける。フラット id 系では
  パスの包含関係を持てないので、入口で弾く形（S3）は採れない。
- 途中で失敗しても巻き戻さない（作った器と運べたぶんは残す）。**この FS の完全削除（`delete_one`）は trash を
  経由しない**ので、後始末のつもりの削除が取り返しのつかない消失になる。
- **移動は無関係。** 親の付け替え PATCH（5.6）はフォルダーにも効く。

### 5.6 移動（`move_items`）

Google Drive は親を `parents` 配列で管理するため、移動は親の付け替えで表現する:

```text
1. GET /files/{id}?fields=parents       # 現在の親を取得
2. PATCH /files/{id}?addParents={new_parent}&removeParents={current_parents}
```

「両方残す」で別名へ移すときは、2. のボディに `{"name": "...", "modifiedTime": "..."}` を載せて 1 往復で済ませる。
名前を載せた PATCH は更新日時を現在時刻へ進める（実測 2026-08-23。親の付け替えだけなら保たれる）ため、
出所の更新日時を同じボディの `modifiedTime` に載せて保つ（#1835）。

### 5.6.1 同一アカウント内 copy/move の衝突解決（#1153）

この経路は `supports_native_transfer()` が `true` のため共通層の `cross_fs_copy_items`（＝競合を
尋ねる場所）を通らない。宛先の同名検出と `ConflictResolver` の反映は FS 側で行う。

- **検出**: `GET /files?q='{parent}' in parents and name = '{name}' and trashed = false&pageSize=1`。
  Google Drive は**同一フォルダー内の同名を許す**ため、検出しないと衝突はエラーにすらならず
  黙って同名が 2 つできる。
- **上書き**: `files/copy` に replace 相当の指定が無いので、**①一時名で転送 → ②name 検索で置けた
  ことを確認 → ③既存 id を `DELETE /files/{id}` → ④`PATCH` で目的の名前へ改名**の 4 手で行う。
  **消すのは転送が成功してから**——**この削除（`delete_one`）は完全削除で trash を経由しない**（`deletes_permanently` = `true`,
  #862。通常削除の trash 送り〔#2712〕は通らない）ので、先に消すと転送の失敗が取り返しのつかない消失になる。
- **フォルダー同士の上書き**: 投げる前に `AppError::OverwriteUnsupported`（既存フォルダーを中身ごと
  消すことになるため）。
- **両方残す**: `resolve_duplicate_name`（`foo.txt` → `foo~1.txt`）。空き名は宛先フォルダーの列挙で判定。

詳細は [クラウドストレージ provider の追加手順](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account)。

### 5.7 進捗監視

コピー/移動はサーバーサイド処理のため、進捗は**アイテム単位**（`processed_items / total_items`）のみ
報告し、バイト単位の進捗は報告しない。`processed_items` は**宛先に作った項目**の走行合計で、
`total_items`（トップレベル件数）を超えうる——フォルダーの階層再現（5.5.1）はトップレベル 1 件の中で
器と配下ぶんの複数項目を作るため。「何件目の項目か」に固定すると、フォルダー 1 個のコピーが最後まで
`processed_items == 0` のままになり**進捗ダイアログが最後まで現れない**（表示の条件が
`processed_items > 0 || total_bytes > 0`）。ストリーミング経路が配下のファイルごとに進めるのと同じ
数え方である。`gdrive://{id}` パスからは実名を復元できないため、進捗 UI には
呼び出し元が渡した表示名（`names`）を優先して用いる。

### 5.8 ローカル ↔ Google Drive 間の操作

`open_read` / `open_write` を通じてクロス FS コピーが可能。`job_manager::cross_fs_copy_items` が
ソース側 `open_read`・デスティネーション側 `open_write` を組み合わせてストリーミング転送する。

---

## 6. 非同期とスレッドの設計

`FileSystem` / `WritableFileSystem` の同期シグネチャから内部の async 実装を呼ぶため、
`infrastructure/async_utils.rs` の `block_on_async` を用いる:

- Tokio コンテキストが存在する場合: `std::thread::scope` で別スレッドを建てて `rt.block_on()`（デッドロック回避）
- 存在しない場合: `new_current_thread` で新規ランタイムを生成して実行

---

## 7. エラーハンドリング

### 7.1 エラー型

`AppError::GoogleDriveError(String)` — 下表で個別の型に振り分けられない Google Drive 関連の
一般エラー（HTTP 失敗・ネットワーク・JSON パース失敗など）を包括。認証やスコープ不足など
UI の扱いが異なるものは専用バリアントへ落とす（下表）。

| エラー場面 | 返却型 |
| --- | --- |
| トークン無効（HTTP 401） | `AppError::Unauthorized` |
| スコープ不足（HTTP 403 + `ACCESS_TOKEN_SCOPE_INSUFFICIENT`） | `AppError::AuthorizationScopeInsufficient`（再ログイン誘導、`check_drive_response`） |
| 本体バイトが無い（HTTP 403 + `fileNotDownloadable`） | `AppError::GoogleDriveNotDownloadable`（#1868、`check_drive_response`）。**同じ 403 なので上の行と読み分けさせない**——生 JSON のままだと再ログインで直るように読める |
| その他の HTTP / ネットワーク / JSON パース失敗 | `AppError::GoogleDriveError` |
| 属性変更 | `AppError::Unsupported` |
| キャンセル | `AppError::OperationCancelled` |

---

## Appendix: REST API エンドポイント一覧

ベース URL: `https://www.googleapis.com/drive/v3`

| 操作 | メソッド | エンドポイント | 主なパラメーター |
| --- | --- | --- | --- |
| 一覧取得 | GET | `/files` | `q`, `fields`, `pageSize`, `pageToken`, `orderBy` |
| メタデータ取得 | GET | `/files/{id}` | `fields` |
| ダウンロード | GET | `/files/{id}` | `alt=media` |
| 作成（ファイル/フォルダー） | POST | `/files` | body: `{name, mimeType?, parents}` |
| メタデータ更新（リネーム/日時） | PATCH | `/files/{id}` | body: `{name, modifiedTime, ...}` |
| アップロード（小） | PATCH | `/upload/drive/v3/files/{id}` | `uploadType=media` |
| アップロードセッション開始 | PATCH | `/upload/drive/v3/files/{id}` | `uploadType=resumable` |
| チャンクアップロード | PUT | `{session_url}` | `Content-Range` |
| コピー（ファイル） | POST | `/files/{id}/copy` | body: `{parents, name?, modifiedTime?}` |
| コピー（フォルダー） | POST + GET | `/files` ＋ `/files?q=…` | `files.copy` が 403 `cannotCopyFile` なので階層再現（5.5.1） |
| 移動 | PATCH | `/files/{id}` | `addParents`, `removeParents` |
| 削除（完全削除） | DELETE | `/files/{id}` | — |
| 削除（ごみ箱へ送る／戻す。#2712） | PATCH | `/files/{id}` | body: `{trashed: true}` ／ `{trashed: false}` |
