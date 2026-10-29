# Box アクセス機能 詳細仕様

NextFiler における Box ファイルシステムへのアクセス機能の詳細仕様。

> [!IMPORTANT]
> Box は OneDrive / SharePoint（いずれも Microsoft Graph の **URL パスベース**）と異なり、
> ファイル/フォルダーを **ID で一意に識別する ID ベース** のストレージである（Google Drive と同型）。
> 本仕様の各所でこの差異が現れる。

---

## 1. ファイルシステムの構成要素

### 1.1 ドメインモデル

Box は簡易 REST 三種（Dropbox / Box / Google Drive）の共通基盤 `RestCloudFileSystem<P>`
に載っており、`BoxFileSystem` は**型エイリアス**である（`box_filesystem.rs`）:

```rust
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;
```

`src/infrastructure/box_filesystem.rs` および `box_filesystem/` 配下に定義される主要型:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | `FileSystem` / `WritableFileSystem` トレイトの実装本体（共通）。`auth_service` / `reqwest::Client` / `base_url` と provider を保持し、全ページ収集ループ・件数ベースの cancel/progress ループ・トレイトブリッジを担う |
| `BoxProvider` | `box_filesystem/provider.rs` | `CloudProvider` 実装。「1 ページ / 1 件」単位の API 呼び出しと Box 固有ポリシー（フラット id・`/folders`↔`/files`↔`/web_links` の 404 フォールバック・複製先導出・進捗表示名・`requires_create_before_write() == true`・`supports_exclusive_create() == true`）のみを持つ |
| `open_read` | `box_filesystem/reader.rs` | ダウンロードの実体（`GET /files/{id}/content`）。失敗後にだけ種別を確かめ、`web_link` は `Unsupported` に落とす（#1864）。`BoxProvider::open_read()` はここへ委譲するだけ |
| `CloudStreamingReader` | `cloud_primitives.rs` | ダウンロードのストリーミング `Read` 実装（クラウド FS 共通）。`spawn_streaming_download()` が生成する |
| `BoxWriter` | `box_filesystem/writer.rs` | アップロードの `Write` 実装（Simple multipart / chunked upload セッションを内包）。モジュール内の非公開型で、`open_write()` が `Box<dyn Write + Send>` として返す |

REST API レスポンスのデシリアライズに使用する内部 serde 型（`box_filesystem/models.rs`）:

| 型 | 用途 |
| --- | --- |
| `BoxEntry` | ファイル/フォルダーのメタデータ（`type`, `id`, `name`, `size`, `modified_at`, `content_modified_at`, `created_at`, `parent`） |
| `BoxFolderItems` | `{ "entries": [...], "total_count", "offset", "limit" }` の一覧レスポンス |
| `BoxUploadResult` | simple upload の `{ "entries": [file] }` レスポンス |
| `BoxUploadSession` | chunked upload セッション（`id`, `part_size`, `session_endpoints`） |
| `BoxUploadSessionEndpoints` | パート PUT / commit の実 URL（`upload_part`, `commit`） |

`BoxEntry::to_file_item()` が `BoxEntry` を内部 `FileItem` に変換する。フォルダー判定は
`type == "folder"` で行う。

### 1.2 ベース URL

| 用途 | URL |
| --- | --- |
| Content API（一覧・メタデータ・作成・更新・削除・コピー・移動） | `https://api.box.com/2.0` |
| アップロード（simple / chunked） | `https://upload.box.com/api/2.0` |

既定値は `https://api.box.com/2.0`。テスト時は `with_base_url()` で差し替え可能。アップロード用
ベース URL は `upload_base()` が `api.box.com/2.0` → `upload.box.com/api/2.0` の置換で導出する
（テストではモックサーバー URL のため置換は no-op となり同一サーバーへ向かう）。

---

## 2. VirtualPath::Box

### 2.1 パス表現

`src/domain/virtual_path.rs` に定義される Box パス表現:

```rust
VirtualPath::Box {
    segments: Vec<(String, String)>,  // (item_id, display_name) のチェーン
}
```

各セグメントは `(item_id, 表示名)` のタプルで、ルートから現在地までの経路を保持する。

```text
ルート:        [("0", "Box")]
ネストパス:    [("0", "Box"), ("folder_id_1", "フォルダー1"), ("file_id_2", "メモ.txt")]
```

> [!NOTE]
> `segments` は「どの親をたどって現在地に来たか」を記録する**包み紙**に過ぎない。FileSystem 操作で
> 実際に意味を持つのは**末尾セグメントの `item_id`** のみ。`to_fs_path()` / `to_path_buf()` は末尾の ID
> （未指定時は `"0"`）を返す。ルートフォルダーは特殊な物理パスではなく Box の予約 ID 文字列 `"0"` で表す。

> [!NOTE]
> Rust の `box` は予約語のため、バリアントは `VirtualPath::Box`、構造体は `BoxFileSystem`、モジュールは
> `box_filesystem`、`AppConfig` のフィールドは `box_storage`（`#[serde(rename = "box")]` で toml セクションは
> `[box]`）としている。

### 2.2 正規 URL 形式（`box://`）

`to_canonical_url()` は次の形式の文字列を返す（`display.rs`）:

```text
box://{id}:{name}/{id}:{name}/...
例（ルート）:   box://0:Box
例（ネスト）:   box://0:Box/folder_id_1:フォルダー1/file_id_2:メモ%2Etxt
```

- `id` と `name` は `:` で区切り、`name` は URL エンコードする
- 後方互換として `:` を含まない `box://{id}` 形式（ID のみ）も受け付ける

### 2.3 URL 判定・パース

`parser.rs` は `box://` プレフィックスを検出して `VirtualPath::Box` にパースする。`/` でセグメントに
分割し、各セグメントを `id:name`（`name` はデコード）または `id` のみとして解釈する。空（`box://`）は
ルート `[("0", "Box")]` にフォールバックする。

### 2.4 パス操作

| 操作 | 動作 |
| --- | --- |
| `to_canonical_url()` | 上記 `box://...` 形式を返す |
| `address_bar_path()` | 各セグメントの表示名を `/` で連結した人間可読パス（例 `Box/フォルダー1`） |
| `parent()` | `segments.len() <= 1`（ルート）なら `Some(Physical("cloud://"))`（ツリー階層の「クラウドドライブ」セクション、#656）、それ以外は末尾セグメントを除去 |
| `box_child(id, name)` | `segments` に `(id, name)` を追加した子パスを返す（一覧/ナビ時に ID チェーンを保つ） |
| `file_name()` | 末尾セグメントの表示名（未設定時は ID または `"Box"`） |
| `normalize()` | `.` / `..` の概念がないため no-op（自身を複製して返す） |

> [!NOTE]
> アドレスバーや移動ダイアログには `address_bar_path()` の人間可読パス（例 `Box/フォルダー1`）が表示・入力
> される。これを ID チェーン付き `VirtualPath::Box` へ戻すため、`keyboard/navigation.rs` の
> `resolve_cloud_display_path`（Google Drive と共通）が「完全一致・祖先・直下の子（子は list view の
> 名前→id で解決）」を逆引きする。

---

## 3. アクセス方法

### 3.0 認証情報の登録（Bring-your-own credentials）

Box 連携は **Bring-your-own credentials 方式**である。ユーザーが自分の Box Developer Console で作成した
OAuth 2.0 アプリの `client_id` / `client_secret` を NextFiler に登録して利用する。

> [!IMPORTANT]
> Box の OAuth 2.0 は **confidential client（`client_secret` 必須）** であり、**PKCE 非対応**（authorize に
> `code_challenge` パラメーターが定義されていない）。信頼は `client_secret` で担保する。Dropbox の PKCE 移行
> （secret 廃止）とは逆で、Google Drive と同じく公式 secret を**同梱しない**。配布バイナリ・公開ソースに Box の
> `client_secret` は含まれない。

#### セットアップ手順

1. [Box Developer Console](https://app.box.com/developers/console) で **カスタムアプリ** を新規作成する。
2. 認証方式は **「ユーザー認証 (OAuth 2.0)」** を選択する（JWT / Client Credentials は不可）。
3. 構成（Configuration）タブで:
   - **OAuth 2.0 リダイレクト URI** に `http://localhost:48485` を追加する。
   - **アプリケーションスコープ** で「すべてのファイルとフォルダーの読み取り/書き込み」（`root_readwrite` 相当）を有効化する。
   - 変更を保存する。
4. `client_id` / `client_secret` を取得する。
5. NextFiler の **設定ダイアログ → 「Box」** カテゴリで `client_id` / `client_secret` を入力して OK する。
   設定は再起動なしで即時反映される（`AuthService` の config を差し替え）。

> [!IMPORTANT]
> **リダイレクト URI はポートまで完全一致**で照合される。Box には Google のような「localhost ならポート
> 任意」の特例が無いため、NextFiler は Box 用に**固定ポート `48485`** を使用する
> （`oauth_token_provider.rs` の `bind_addr`、Dropbox と同方式）。Developer Console には必ず
> `http://localhost:48485` を登録すること。
>
> また、**Enterprise 管理アカウントでは管理者のセキュリティポリシーにより `http://localhost` 形式の
> リダイレクト URI 登録が拒否される**ことがある（保存時にエラーになる）。その場合は管理者にポリシー緩和を
> 依頼するか、個人の Box 開発者アカウントでアプリを作成する。

#### 保存形式

| 項目 | 保存先 |
| --- | --- |
| `client_id` | `config.toml` の `[box]`（公開識別子のため平文） |
| `client_secret` | DPAPI 暗号化ファイル `<data_dir>/nextfiler/box_client_secret.dat`（**config.toml には書かない**） |
| アクセストークン / リフレッシュトークン | DPAPI 暗号化ファイル（`box_token.dat`） |

> [!NOTE]
> 旧バージョンで `config.toml` の `[box]` に平文の `client_secret` を記載していた場合は、起動時に自動で
> DPAPI ストアへ移行し、`config.toml` からは除去される
> (`dpapi_secret_store::resolve_or_migrate_box_secret`)。

未登録（`client_id` または `client_secret` が欠落）の状態で Box ログイン／`box://` への遷移を行うと、
設定ダイアログへ誘導する案内が表示され、ブラウザー認証は開始されない（`AuthConfig::is_ready()` が `false`）。

### 3.1 アドレスバー入力

```text
box://
box://0:Box
box://folder_id_1:フォルダー1
Box/フォルダー1            # 人間可読の表示パス（resolve_cloud_display_path が逆解決）
```

### 3.2 認証済みセッション

- メニュー「ネットワーク → Box ログイン」で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持し、トークンリフレッシュタイマーを開始
- `Navigator`（`filesystem_router`）は `VirtualPath::Box` への遷移時に `BoxFileSystem` を構築
- 各 API 呼び出し直前に `get_token()` でトークンを取得し、`Authorization: Bearer {token}` を付与する

---

## 4. ファイルシステムのブラウズ

### 4.1 一覧の取得

```text
GET /folders/{folder_id}/items?fields=id,name,type,size,modified_at,content_modified_at,created_at&limit=1000&offset={offset}
```

- `fields`: `id,name,type,size,modified_at,content_modified_at,created_at`
  - 更新日時は `content_modified_at` から採るが、`modified_at` も要求する。`web_link` が
    `content_modified_at` を持たず、そちらへフォールバックするため（#1847。4.2 参照）
- `limit=1000`（Box の上限）

### 4.2 レスポンスのマッピング

| Box API フィールド | `FileItem` フィールド | 備考 |
| --- | --- | --- |
| `name` | `name` | ファイル/フォルダー名 |
| `size` | `size` | バイト数（フォルダー等は省略され `0`） |
| `type` | `file_type` | `"folder"` → `Directory`、その他 → `File` |
| `content_modified_at` | `last_modified` | 更新日時（#1847）。RFC 3339（オフセット付き）→ `SystemTime` 変換。Box Web UI が "Modified" として出しているのもこの値（実測 2026-08-24）。クライアントから `PUT` で指定でき、コピーでは元の値が自動継承され、改名・移動でも保たれる |
| `modified_at` | （`content_modified_at` の代替） | **サーバー側の最終更新時刻**で、更新日時としては読まない。クライアントから指定できず、`PUT /files/{id}` を撃つたび——たとえ改名だけでも——現在時刻へ進む。使うのは `content_modified_at` を持たない `web_link`（Box のブックマーク）のフォールバックとしてだけ（#1847。落とすと web_link の更新日時が空欄になる） |
| `created_at` | `created` | 作成日時（#1748）。RFC 3339 → `SystemTime` 変換。**`content_created_at` ではない**——更新日時を `content_modified_at` へ移した（#1847）今も、作成日時はこちら。**フォルダーでは `content_created_at` が `content_modified_at` に連動して動く**（実測 2026-08-24: `PUT /folders/{id}` に `content_modified_at` だけを送ると `content_created_at` も同じ値になった）ので、そちらへ移すと「更新日時だけ変えられる」という `ModifiedOnly` の宣言がフォルダーに対して振る舞いと割れる |
| `id` | `path` (PathBuf) | `box://{id}` 形式で格納し、後続操作にそのまま渡せるようにする |

> [!NOTE]
> 一覧から返す各アイテムの `path` は `box://{id}` 形式（ID のみ）。コピー/削除/リネーム時はこの形式の
> まま渡ってくるため、API 呼び出し前に `extract_file_id` でスキームを剥がして ID を取り出す。

### 4.3 ページネーション

`offset` ベースのページネーション。`offset + len(entries) >= total_count` になるか `entries` が空になる
まで `offset` を進めて全アイテムを収集してから返す。

### 4.4 メタデータ取得と種別の判別

Box の ID は種別を持たず、エンドポイントは **`files` / `folders` / `web_links` の 3 族**に分かれる。
アプリが持つのは `box://{id}` だけなので、当たるまで順に試すしかない（`try_item_kinds`）。
取得（`fetch_entry`）は `GET /folders/{id}` → `404` なら `GET /files/{id}` → `404` なら
`GET /web_links/{id}`。この 404 フォールバックは rename / move / delete / copy でも種別判別に用いる。

- **`web_links` は必ず最後に試す**（#1858）。ブックマークは稀なので、3 族目を足してもファイルは
  1 往復・フォルダーは 2 往復のままで、増えるのは web_link のときだけ（3 往復）。
- **試す族は操作ごとに違う。** タイムスタンプ変更だけは `files` / `folders` の 2 族で、`web_links` を
  含めてはならない（5.1 の「タイムスタンプ変更」参照）。
- **最後の族まで `404` なら `AppError::PathNotFound`。** 最終腕を `check_box_response` に通すと
  Box の生 JSON を載せた `BoxError` になり、「消えた項目」と「Box 側の異常」が同じ顔をする。
  継続の判定は**残りの族があるかどうか**で行う——先頭の族名を決め打ちすると、族を足したときに
  最後の腕が黙って握り潰される。

> [!NOTE]
> **`web_link`（Box のブックマーク）は普通のファイルとして一覧に並ぶ**（`type` が `folder` 以外は
> `File`）。実測 2026-08-24（#1858）: `GET /web_links/{id}` は `fields=` に `size` と
> `content_modified_at` を含めても**返さない**。`BoxEntry` の既定（`0` / `None` → `modified_at`
> へフォールバック）で吸収する。`path_collection` は返るので所在の補完（`resolve_virtual_path`）も
> そのまま効く。**本体バイトは持たない**ので `open_read`（`GET /files/{id}/content`）だけは届かない。
> ただし `FileType` へ丸めた種別とは別に、`BoxEntry::subkind()` が `FileItem::subkind`
> （`ItemSubkind::Bookmark`）を載せて presentation まで運ぶ（#1873）——Web URL の経路が
> `/web_link/{id}` と別なので、パスコピーがそれを読む（5.1.1）。

---

## 5. ファイル操作

`BoxFileSystem`（= `RestCloudFileSystem<BoxProvider>`）は `FileSystem` / `WritableFileSystem`
トレイトを実装する。トレイトメソッドの本体は共通基盤側にあり、下表の各 API 呼び出しは
`BoxProvider` の単位操作として実装される。

### 5.1 実装状況

| 操作 | メソッド | 状態 | Box REST API |
| --- | --- | --- | --- |
| 一覧取得 | `list_directory` | ✅ 実装済 | `GET /folders/{id}/items` |
| 存在確認 | `exists` / `try_exists` | ✅ 実装済 | `GET /folders\|files\|web_links/{id}`（`try_exists` は 404 だけ `Ok(false)`、他の失敗は `Err`、#2139） |
| アイテム取得 | `get_item` | ✅ 実装済 | `GET /folders\|files\|web_links/{id}` |
| ダウンロード | `open_read` | ✅ 実装済 | `GET /files/{id}/content`（302 追従）。実体は `box_filesystem/reader.rs`。`web_link` は本体バイトを持たないので `AppError::Unsupported`（#1864） |
| アップロード | `open_write` | ✅ 実装済 | `POST /files/{id}/content`（simple） / upload session（chunked） |
| リネーム | `rename` | ✅ 実装済 | `PUT /files\|folders\|web_links/{id}` `{ "name": ... }` |
| 削除 | `delete_items` | ✅ 実装済 | `DELETE /files\|web_links/{id}` ／ `DELETE /folders/{id}?recursive=true`（`recursive` はフォルダーの腕にだけ付く）。ごみ箱行きで、`Z` は `POST /{files\|folders\|web_links}/{id}` で戻す（`trashes_restorably`、#2713） |
| コピー | `copy_items` | ✅ 実装済 | `POST /files\|folders\|web_links/{id}/copy` |
| 移動 | `move_items` | ✅ 実装済 | `PUT /files\|folders\|web_links/{id}` `{ "parent": { "id": ... } }` |
| 複製 | `duplicate_item` | ✅ 実装済 | `POST /files\|folders\|web_links/{id}/copy`（ラッパー） |
| フォルダー作成 | `create_dir` | ✅ 実装済 | `POST /folders` `{ name, parent }` |
| ファイル作成 | `create_file` | ✅ 実装済 | 空ファイルの simple upload（`POST /files/content`）。同名があると 409 `item_name_in_use` で既存は変わらない（`supports_exclusive_create() == true`、#2627） |
| 空フォルダー削除 | `remove_empty_dir` | ✅ 実装済 | `DELETE /folders/{id}`（`recursive` を付けない）。空でなければ 409 `folder_not_empty`、ファイル id は `folders` で 404 になりフォルダー以外は消えない（#2029） |
| 検索 | サーバー側検索 | ✅ 実装済 | `GET /search`（offset は 10000 で頭打ち）。詳細は [search_backends.md](../../development/search_backends.md) |
| タイムスタンプ変更 | `update_timestamps` | ✅ 実装済（更新日時のみ） | `PUT /files\|folders/{id}` `{ "content_modified_at": ... }`。`TimestampSupport::ModifiedOnly`（#1847）。読み側を `content_modified_at` へ移したことで、**書ける口と読む値が同じフィールドになった**（#1846 の時点で非対応だったのは、読み側が指定不能な `modified_at` だったため）。作成日時は不可——`content_created_at` はフォルダーで `content_modified_at` に連動して動き、独立に指定できない。**秒未満は落として送る**（Box は小数部を RFC 3339 と認めず 400 を返す。実測 2026-08-24。Google Drive は逆に秒未満まで渡す必要がある・#1845）。**ここだけ試す族が 2 つで、`web_links` を含めてはならない**（#1858）。改名・移動・削除・コピーは `web_links` を 3 族目に足したが、`content_modified_at` を載せた `PUT /web_links/{id}` は **200 を返して黙って無視し、`modified_at` はその PUT で「今」へ進む**（実測 2026-08-24）——足すと「成功と出るのに変わらない」（#1828 と同じ形）になる。**同じ `update_item` を通る操作でも「web_link に届くか」は操作ごとに違う。** そこで `web_link` は `AppError::Unsupported` へ落とす（#1847。`PUT /files\|folders/{id}` が両方 404 になり、そのままだと実体は在るのに「見つからない」という嘘のエラーになるため）。判定は失敗した後の `GET /web_links/{id}` 1 本なので、成功経路の往復は増えない |
| 属性変更 | `set_attributes` | ❌ 非サポート | （`AppError::Unsupported`） |
| ブラウザー URL 取得 | `browser_url` | ✅ 実装済 | `box://{id}` から合成するが、**綴りを決める種別を訊く往復が 1 本要る**（#1859。`GET /files\|folders\|web_links/{id}`、ファイル先行なので通常のファイルは 1 往復）。URL の経路は種別ごとに厳密で、取り違えると Box 内の 404 になる（5.1.1） |
| Office 直リンク取得 | `document_url` | ❌ 非サポート | Box にデスクトップ Office 用の直リンクは無い |

### 5.1.1 ファイルの実行（外部オープン、#858）

Box 上のファイルは OS シェルで直接実行できないため、`as_web_openable()` で
`WebOpenableFileSystem` を提供する。デスクトップ Office 用の直リンクは持たないので
`document_url` は既定の `Err` のままで、実行（Enter / ダブルクリック）は**必ずブラウザー経路**
に落ちる。

Box の Web URL は id だけで決まる純関数（`domain/cloud_web_url.rs` の `box_web_url`）だが、
**経路は種別ごとに 3 つに分かれ、取り違えると Box 内の 404 ページになる**（実測 2026-08-26・
#1859: ブックマークの id を `/file/` に載せると「お探しのページが見つかりません。」）。

| 種別 | URL | 備考 |
| --- | --- | --- |
| ファイル | `https://app.box.com/file/{id}` | |
| フォルダー | `https://app.box.com/folder/{id}` | ルートは id `0` |
| ブックマーク（`web_link`） | `https://app.box.com/web_link/{id}` | **Box 側が参照先へリダイレクトする**（実測 2026-08-26: `web_link/48284096920` → `folder/394572347602`）。参照先 URL を API から引き直す必要は無い |

`box://{id}` は種別を運ばないので、**種別の入手経路は 2 つあり、払えるコストが違う**:

- **実行経路**（`browser_url`）は `GET /files|folders|web_links/{id}` を 1 本撃って訊く（#1859）。
  利用者が明示的に開いた 1 項目に対する 1 要求なので、UI スレッドが 1 往復ぶん止まることを
  受け入れられる（Google Drive の同名メソッドが `webViewLink` を引くのと同じ判断）。
- **パスコピー**（#863）は `V` 押下から同期で走り、複数選択なら 1 件ごとに往復することになる
  ため往復を持てない。そこで**列挙のときに種別を一緒に運ぶ**——`BoxEntry::subkind()` が
  `FileItem::subkind`（`ItemSubkind::Bookmark`）を載せ、presentation 側はそれを読む（#1873）。

どちらも写像は `BoxItemKind::from_item` 1 つで、`BoxEntry::web_url_kind()` はそれを
`(is_folder, subkind)` から呼ぶだけなので、**2 つの経路が別々の綴りへ分かれることはない**。

### 5.2 create-before-write

`requires_create_before_write()` が `true` を返す。Box にはメタデータのみのファイル作成エンドポイントが
無いため、`create_file()` で**空ファイルを simple upload** して**実 ID を取得**し、その後 `open_write()` が
その ID へ**新バージョン**をアップロードする（Google Drive と同パターン）。

`create_file()` は同名のファイルがあると 409 `item_name_in_use` を返し、既存の中身を変えない。
`supports_exclusive_create()` は `true`（#2627。実アカウントの生 API プローブ、2026-10-13）。

### 5.3 ダウンロード（`open_read`）

`GET /files/{id}/content` を呼び、`302` リダイレクト（実体の配信 URL）を追従してストリーミング受信する。
実体は `box_filesystem/reader.rs` の `open_read` で、`BoxProvider::open_read()` はそこへ委譲するだけ。
`open_read` は共通プリミティブ `spawn_streaming_download()`（`cloud_primitives.rs`）へ
リクエストと Box 固有のレスポンス検証を渡し、実体の `Read` は共通の
`CloudStreamingReader`（バックグラウンドスレッド + `sync_channel` バッファ 4）である。

ダウンロードが失敗したときにだけ `GET /web_links/{id}` で種別を確かめ、`web_link`（ブックマーク）なら
`AppError::Unsupported` に落とす（#1864）。ブックマークに本体バイトは無く `/files/{id}/content` は 404 に
なるため。成功経路には往復を足さない。

### 5.4 アップロード（`open_write`）

`BoxWriter` はサイズに応じて戦略を切り替える（閾値は writer 内定数 `CHUNK_THRESHOLD = 20 MiB`）:

| サイズ | 戦略 | API |
| --- | --- | --- |
| ≤ 20 MiB / 不明 | **Simple multipart** | `POST /files/{id}/content`（`attributes` + `file` の multipart） |
| > 20 MiB | **Chunked upload session** | `POST /files/{id}/upload_sessions` → 各パート `PUT` → `commit` |

- **simple**: multipart/form-data に `attributes`（JSON）と `file` パートを送る。新バージョンでは
  `attributes` は空オブジェクト `{}`、新規作成では `{ name, parent }` を入れる。`attributes` パートは
  Box が必須とするため省略しない。
- **chunked**: `file_size` を指定してセッションを作成し、レスポンスの `part_size` 単位でパートを送る。
  各パート PUT には `Digest: sha=<base64(SHA-1(part))>` と `Content-Range` を付け、レスポンスの `part`
  オブジェクトを収集する。全パート送信後、`commit` に全パート配列と全体の `Digest: sha=<base64(SHA-1(file))>`
  を送って確定する。
- パート PUT / commit の URL は**自前で組み立てず、セッション作成レスポンスの `session_endpoints` を使う**
  （リージョン等で upload ホストが変わり得るため）。
- chunked はセッション作成時に総サイズが必須のため、**サイズ不明時は simple にフォールバック**する。
- `write()` は ACK 待ちでバックプレッシャーをかけ、実アップロード速度に律速。
- チャンク失敗時は最大 `MAX_CHUNK_ATTEMPTS = 3` 回試行（初回 + リトライ 2 回）。

> [!NOTE]
> chunked upload は共有の `ChunkUploader`（`chunk_uploader.rs`）にオーケストレーションを委譲する。
> Box 固有の commit を表現するため、`ChunkUploadStrategy` に **既定 no-op の `finalize()` フック**を追加し、
> `BoxChunkStrategy::finalize()` が commit を行う。Microsoft Graph / Google Drive は最終チャンクの
> レスポンスで確定するため `finalize()` の既定実装（no-op）をそのまま使い、挙動は変わらない。

### 5.5 リネーム / 移動 / コピー / 削除

いずれも `files` → `folders` → `web_links` の順に試す（4.4）。`404` は「その族には無い」だけなので
次の族へ進み、最後まで `404` なら `PathNotFound`。

- **リネーム**: `PUT /files\|folders\|web_links/{id}` `{ "name": ... }`。
- **移動**: `PUT /files\|folders\|web_links/{id}` `{ "parent": { "id": dest } }`（親 ID の付け替え。Box は単一親）。
- **コピー**: `POST /files\|folders\|web_links/{id}/copy` `{ "parent": { "id": dest }, "name"? }`。
- **削除**: `DELETE /files\|web_links/{id}`、フォルダーだけ `DELETE /folders/{id}?recursive=true`（ごみ箱行き）。
  `trashes_restorably` は `true`（#2713）。`trash_one` は同じ DELETE で、id が変わらないので入力パスを鍵として返す。
  **`recursive=true` はフォルダーの腕にだけ付ける**——配下を持たない種別へ引きずらない。
- **復元**（`untrash_one`, #2713）: `POST /files|folders|web_links/{id}`（body `{}`）。`files` → `folders` →
  `web_links` の順に試し、404 なら次の族、全族 404 なら `PathNotFound`（もう戻せない）。実測（2026-10-21）:
  成功は 201（id 不変・元の親へ・フォルダーは中身ごと）。元の親に同名がある → 409 `item_name_in_use`
  （既存は変わらない）→ `GET /{kind}/{id}/trash?fields=name` の名前で `AlreadyExists`。親もごみ箱にある → 400
  `invalid_request_parameters`（親を戻せば子も戻る）。すでに生きている項目へ POST → 403
  `access_denied_insufficient_permissions` → `GET /{kind}/{id}?fields=item_status` が `active` なら外で戻された
  のでこちらも成功扱い。汎用の `try_item_kinds` は 404 以外を `check_box_response` へ通して 409 / 403 を区別
  できないので、専用のループを持つ。

`web_link`（ブックマーク）にもこの 4 つはすべて届く（実測 2026-08-24・#1858）。届かないのは
ダウンロードとタイムスタンプ変更だけ。削除の行き先も files / folders と同じくごみ箱で
（`DELETE /web_links/{id}` の `204` のあと `GET /web_links/{id}/trash` が `item_status:"trashed"` と
30 日後の `purged_at` を返す）、`deletes_permanently()` は `false` のままでよい。

「両方残す」で別名へ移すときは、移動の `PUT` のボディに `name` を併記して 1 往復で済ませる。

### 5.5.1 同一アカウント内 copy/move の衝突解決（#1153）

この経路は `supports_native_transfer()` が `true` のため共通層の `cross_fs_copy_items`（＝競合を
尋ねる場所）を通らない。宛先の同名検出と `ConflictResolver` の反映は FS 側で行う。

- **検出**: 宛先フォルダーの子を列挙して名前一致を引く（`resolve_existing` と同じ手段。フラット id
  では合成パスが有効な id にならず `exists` が常に false になるため, #774）。
- **上書き**: copy に replace 相当の指定が無く、同名があると `409 item_name_in_use` になるので、
  **①一時名で転送 → ②列挙で置けたことを確認 → ③既存 id を削除 → ④`PUT` で目的の名前へ改名**の
  4 手で行う。**消すのは転送が成功してから**（先に消すと転送の失敗が既存の消失になる）。この削除は
  trash 行きで復元できる（#862）。
- **フォルダー同士の上書き**: 投げる前に `AppError::OverwriteUnsupported`（既存フォルダーを中身ごと
  消すことになるため）。
- **両方残す**: `resolve_duplicate_name`（`foo.txt` → `foo~1.txt`）を copy の `name` に載せる。

詳細は [クラウドストレージ provider の追加手順](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account)。

### 5.6 進捗監視

コピー/移動/削除はアイテム単位（`processed_items / total_items`）で進捗を報告する。`box://{id}` パスからは
実名を復元できないため、進捗 UI には呼び出し元が渡した表示名（`names`）を優先して用いる。

### 5.7 ローカル ↔ Box 間の操作

`open_read` / `open_write` を通じてクロス FS コピーが可能。`job_manager::cross_fs_copy_items` が
ソース側 `open_read`・デスティネーション側 `open_write` を組み合わせてストリーミング転送する。
20 MiB 超のファイルは chunked upload セッション経由で送られる。

---

## 6. 非同期とスレッドの設計

`FileSystem` / `WritableFileSystem` の同期シグネチャから内部の async 実装を呼ぶため、
`infrastructure/async_utils.rs` の `block_on_async` を用いる:

- Tokio コンテキストが存在する場合: `std::thread::scope` で別スレッドを建てて `rt.block_on()`（デッドロック回避）
- 存在しない場合: `new_current_thread` で新規ランタイムを生成して実行

chunked upload のバックグラウンドタスクは既存の Tokio ランタイム上（または `open_write` 内で生成した
専用ランタイム上）で動作し、`write()`/`flush()` とは mpsc + ACK チャネルで連携する。

---

## 7. エラーハンドリング

### 7.1 エラー型

`AppError::BoxError(String)` — Box 関連の全エラーを包括。

| エラー場面 | 返却型 |
| --- | --- |
| トークン無効（HTTP 401） | `AppError::Unauthorized` |
| HTTP / ネットワーク / JSON パース失敗 | `AppError::BoxError` |
| 属性変更 | `AppError::Unsupported` |
| `web_link` の `open_read` / 更新日時の変更 | `AppError::Unsupported`（#1864 / #1847） |
| `files` / `folders` / `web_links` の最後の族まで 404 | `AppError::PathNotFound`（4.4） |
| キャンセル | `AppError::OperationCancelled` |

---

## Appendix: REST API エンドポイント一覧

ベース URL: `https://api.box.com/2.0`（アップロードのみ `https://upload.box.com/api/2.0`）

| 操作 | メソッド | エンドポイント | 主なパラメーター |
| --- | --- | --- | --- |
| 一覧取得 | GET | `/folders/{id}/items` | `fields`, `limit`, `offset` |
| メタデータ取得（フォルダー） | GET | `/folders/{id}` | `fields` |
| メタデータ取得（ファイル） | GET | `/files/{id}` | `fields` |
| メタデータ取得（ブックマーク） | GET | `/web_links/{id}` | `fields`（`size` / `content_modified_at` は返らない） |
| ダウンロード | GET | `/files/{id}/content` | （302 追従） |
| フォルダー作成 | POST | `/folders` | body: `{ name, parent: { id } }` |
| アップロード（simple） | POST | `{upload}/files/content` ／ `{upload}/files/{id}/content` | multipart: `attributes` + `file` |
| アップロードセッション作成 | POST | `{upload}/files/{id}/upload_sessions` | body: `{ file_size }` |
| パートアップロード | PUT | `{session_endpoints.upload_part}` | `Digest`, `Content-Range` |
| アップロード確定 | POST | `{session_endpoints.commit}` | `Digest`, body: `{ parts }` |
| リネーム / 移動 | PUT | `/files\|folders\|web_links/{id}` | body: `{ name }` / `{ parent: { id } }`。タイムスタンプ変更だけは `/web_links` を含めない（5.1） |
| コピー | POST | `/files\|folders\|web_links/{id}/copy` | body: `{ parent: { id }, name? }` |
| 削除（ファイル / ブックマーク） | DELETE | `/files\|web_links/{id}` | — |
| 削除（フォルダー） | DELETE | `/folders/{id}` | `recursive=true` |
| ごみ箱からの復元（#2713） | POST | `/files\|folders\|web_links/{id}` | body: `{}`。404 は次の族、409 `item_name_in_use` は `GET /{kind}/{id}/trash?fields=name`、403 は `GET /{kind}/{id}?fields=item_status` で確認 |

OAuth 2.0 エンドポイント:

| 用途 | URL |
| --- | --- |
| authorize | `https://account.box.com/api/oauth2/authorize` |
| token | `https://api.box.com/oauth2/token` |
| redirect（固定） | `http://localhost:48485` |
| スコープ | `root_readwrite` |
