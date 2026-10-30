# Dropbox アクセス機能 詳細仕様

NextFiler における Dropbox ファイルシステムへのアクセス機能の詳細仕様。

> [!NOTE]
> Dropbox API v2 は RPC エンドポイント（`api.dropboxapi.com`）とコンテンツエンドポイント
> （`content.dropboxapi.com`）を分離し、ファイルは `/folder/file` 形式の**パスベース**で識別する。
> Microsoft Graph（OneDrive / SharePoint）のような非同期コピー監視ジョブは存在せず、コピー/移動は
> サーバーサイドで即時完了する。

---

## 1. ファイルシステムの構成要素

### 1.1 ドメインモデル

Dropbox は簡易 REST 三種（Dropbox / Box / Google Drive）の共通基盤 `RestCloudFileSystem<P>`
に載っており、`DropboxFileSystem` は**型エイリアス**である（`dropbox_filesystem.rs`）:

```rust
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;
```

`src/infrastructure/dropbox_filesystem.rs` および `dropbox_filesystem/` 配下に定義される主要型:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `RestCloudFileSystem<P>` | `rest_cloud_filesystem.rs` | `FileSystem` / `WritableFileSystem` の実装本体（共通）。`auth_service` / `reqwest::Client` / `base_url`（= RPC 側 `API_BASE_URL`）と provider を保持し、全ページ収集ループ・件数ベースの cancel/progress ループ・トレイトブリッジを担う |
| `DropboxProvider` | `dropbox_filesystem.rs` | `CloudProvider` 実装。「1 ページ / 1 件」単位の API 呼び出しと Dropbox 固有ポリシー（階層パスの複製先 `src.parent()`・`file_name()` 由来の進捗表示名・`finalize_listing` のクライアント側ソート）を持つ。コンテンツ系の追加ベース URL `content_base_url` は provider 側フィールド |
| `open_read` | `dropbox_filesystem/reader.rs` | ダウンロードの実体（`POST /files/download`）。`DropboxProvider::open_read()` はここへ委譲する |
| `CloudStreamingReader` | `cloud_primitives.rs` | ダウンロードのストリーミング `Read` 実装（クラウド FS 共通）。`spawn_streaming_download()` が生成する |
| `DropboxWriter` | `dropbox_filesystem/writer.rs` | Upload Session を用いた段階的アップロードの `Write` 実装（4 MB チャンク）。モジュール内の非公開型で、`open_write()` が `Box<dyn Write + Send>` として返す |

レスポンスのデシリアライズに使う内部 serde 型（`dropbox_filesystem/models.rs`）:

| 型 | 用途 |
| --- | --- |
| `DropboxEntry` | エントリのメタデータ（`.tag`, `name`, `path_display`, `size`, `server_modified`） |
| `ListFolderResponse` / `ListFolderContinueResponse` | `entries` / `cursor` / `has_more` を含む一覧レスポンス |
| `SharedLinkMetadata` | 共有リンクのメタデータ（`id`, `path_lower`）。`path_lower` の有無が「自分のリンクか」の判定そのもの（`§2.5`, #1806） |

`DropboxEntry::to_file_item()` が `FileItem` に変換する。フォルダー判定は `.tag == "folder"`。

### 1.2 ベース URL

いずれも `dropbox_filesystem.rs` の `pub const`。

| 定数 | 値 | 用途 | 保持先 |
| --- | --- | --- | --- |
| `API_BASE_URL` | `https://api.dropboxapi.com/2` | RPC 系（一覧・メタデータ・コピー・移動・削除・作成） | 共通基盤の `base_url`（`CloudProvider::base_url()` が返す） |
| `CONTENT_BASE_URL` | `https://content.dropboxapi.com/2` | コンテンツ系（ダウンロード・アップロード） | `DropboxProvider::content_base_url` |

---

## 2. VirtualPath::Dropbox

### 2.1 パス表現

`src/domain/virtual_path.rs` に定義される Dropbox パス表現:

```rust
VirtualPath::Dropbox {
    url: String,  // Dropbox Web URL（https://www.dropbox.com/home 以下）
}
```

```text
ルート:      https://www.dropbox.com/home
フォルダー:  https://www.dropbox.com/home/Work/Projects
エンコード:  https://www.dropbox.com/home/My%20Folder
```

### 2.2 URL 判定（`dropbox_location_url`）

`parser.rs` が受けるのは **`/home` 配下（とルートの別綴り）だけ**（#1800）。

| 入力 | 結果 |
| --- | --- |
| `…/home`・`…/home/`・ホストのみ（`https://www.dropbox.com[/]`） | `Dropbox`（ルート `…/home` へ潰す） |
| `…/home/{パス}` | `Dropbox`（下記の正規化を通す） |
| 共有リンク（`/scl/fo/…`・`/scl/fi/…`・`/sh/…`・`/s/…`） | `Dropbox`（**綴りをそのまま**格納。`§2.5`, #1806） |
| その他の dropbox.com のページ（`/login`・Paper の `/scl/pr/…` 等） | 受けない（`Physical` → `UnsupportedUrl`） |

以前は `https://www.dropbox.com/` で始まる文字列を無条件に `VirtualPath::Dropbox` にしていた。
FS 側の `url_to_api_path()` は `/home` を剥がせないと**空文字列＝ Dropbox API のルート指定**を
返していたので、共有リンクを貼るとエラーも警告も出さずに**アカウントのルートの中身**が一覧に
出た。実機では**ルートを開いたのと区別が付かない**（一覧・パンくず・タブのいずれも Dropbox の
ルートそのもの）ため、利用者からは「共有リンクの中身が開けた」ようにしか見えない。子も全部
ルートを指し、ルート判定（#1164）も外れて転送元ガードを素通りした。
受けない側は `UnsupportedSchemeProvider`（#1302）が「この URL は開けません」で止める——**黙って
ルートを出すよりは開けないと言う方が正しい。** 共有リンクは #1806 で
`sharing/get_shared_link_metadata` 経由の解決が付き、受ける側へ移った（`§2.5`）。

**ルートの綴りは格納時に 1 つへ潰す。** `…/home/`（末尾スラッシュ）とホストのみの URL は
「ルートを指しているのに `…/home` と一致しない」値で、API パスが `/`（Dropbox はルートを空文字列で
しか受けない）、`file_name()` が `"home"`、`is_root_location()` が偽、と値として読む側が軒並み
外れる。読む側を個別に直すと入口の数だけ取りこぼしが再発するので、下記のクエリ落としと同じく
入口の 1 点で潰す。

格納するのは `normalize_https_url_for_input()` を通した値——パスセグメントを decode→encode する
冪等変換（SharePoint / OneDrive と同じ扱い）。**綴りを 1 通りへ揃えるための必須処理**で、
アドレスバーの表示（`§2.3` の `address_bar_path()`）はデコード済みなので、無変更の Enter は
「表示値の打ち直し」と同じ経路を通る。ここで正規化しないと `Dropbox { "…/My Work" }` という
別の値が生まれ、タブ合流（#1712）・履歴の重複排除・現在パスとの一致判定が揃って外れる
（#1779）。**表示と入力は対で塞ぐ。**

**クエリ（`?role=…` / `?preview=…`）は `strip_dropbox_query()` が格納前に落とす（#1788）。**
クエリは Dropbox Web UI の表示切り替えであって場所を表さない。保持していた頃は名前の一部として
読まれ、`file_name()` が `Work?role=personal`、`url_to_api_path()` が `/Work?role=personal` に
なり、`join()` はクエリの後ろへ子を付け、`…/home?role=…` がルートと判定されず（#1164 の
転送元ガードが外れる）、`file_preview_url()` は `?` が 2 個ある URL をブラウザーへ渡していた。

落としてよい根拠:

- Dropbox API に渡るのは `path` だけでクエリの居場所が無い。personal / work スペースの切り替えは
  `Dropbox-API-Path-Root` ヘッダーの仕事だが、本アプリは未実装——`?role=` は原理的に尊重できない。
- 一覧の子項目 URL は `path_display_to_url()` が組むのでクエリを持たない。クエリが生き延びるのは
  貼り付けた当の 1 件だけだった。

> [!NOTE]
> **SharePoint / OneDrive はこの形を採れない**（#1795）。共有リンクがトークンをクエリに持ち、
> Graph の `GET /shares/{id}` が URL 全体を base64 したものを取るため、落とすとリンクを解決
> できなくなる。あちらは「クエリを保持したうえで、名前と `join` が見ない」形で塞いだ——
> 割り方（`split_https_url_query()`）は 3 バリアントで共有するので、Dropbox もクエリを持たない
> まま同じ規則を通る。詳細は [パス文字列の扱い](path_handling.md) §2.5 / §4.4。

名前の中の `?` は格納形でも表示形でも `%3F` のまま残る（#1779）ので、**裸の `?` は必ず
クエリ境界**であり、最初の 1 個で切ってよい。落とす先を格納時にすることで、#1779 が求める
「表示値の打ち直しが同じ場所へ戻る」も保たれる（表示にも最初からクエリが無い）。この結果
`search://` の base 退避（#1026）が起きる条件は Dropbox については消え、`base` 自身が `?` を
持つ実例は SharePoint 共有リンク（`?e=…`）と入れ子 `search://` だけになる。

### 2.3 パス操作

| 操作 | 動作 |
| --- | --- |
| `to_canonical_url()` | `url` フィールドをそのまま返す（既に正規形） |
| `address_bar_path()` | パスセグメントを**デコード**した URL（`…/My Work`）。オリジンとクエリ（`?role=…` / `?preview=…`）は触らない。ただし名前の中の `%` / `/` / `?` は `%25` / `%2F` / `%3F` のまま残す（#1779） |
| `parent()` | ルート（`.../home`）なら `Some(Physical("cloud://"))`（ツリー階層の「クラウドドライブ」セクション、#656）、それ以外は末尾セグメントを除去 |
| `join(child)` | `child` をパーセントエンコードして URL 末尾に追加 |
| `file_name()` | 末尾セグメント（デコード済み）。ルートは `"Dropbox"` |
| `normalize()` | no-op（自身を複製して返す） |

> [!IMPORTANT]
> `address_bar_path()` のデコードは**素通しではない**。デコード後に `%` / `/` / `?` の 3 文字だけを
> `%XX` へ戻す。これは読み手（`normalize_https_url_for_input`）が特別扱いする文字で、名前の中の
> これらを裸にすると変換が全単射でなくなり、**表示値の打ち直しが別の場所を指す**——
> `…/What%3Fnext` は `next` がクエリに、`…/a%2Fb` は存在しない階層が 1 段増え、
> `…/a%2541b`（名前は `a%41b`）は `aAb` になる。`%` を最初に戻すこと（後回しにすると足した
> `%3F` / `%2F` を二重にエスケープする）。
>
> 代償は「名前に `%` `/` `?` を含むフォルダーだけ綴りが読みにくくなる」ことだが、空白・非 ASCII
> ——日常的に効く側——は素のまま出る。パンくずは `file_name()` 由来なのでこれらの名前でも
> デコード済みのまま出る（そちらは打ち直しの入口ではない）。

### 2.4 Web URL ↔ API パスの変換

Dropbox API は `/folder/file` 形式のパスを要求するため、Web URL との相互変換を行う
（`dropbox_filesystem/models.rs`）:

| 関数 | 変換 |
| --- | --- |
| `url_to_api_path(url)` | `https://www.dropbox.com/home/Work/Projects` → `Ok("/Work/Projects")`（ルートは空文字列 `""`）。`/home` を剥がせない URL は `Err(UnsupportedUrl)`（#1800） |
| `path_display_to_url(path)` | API の `path_display`（`/Work/file.txt`）→ Web URL（URL エンコード済み） |

変換は `url_to_api_path()` の 1 本だけが持つ。同じ導出を 2 度書いた
`VirtualPath::dropbox_api_path()` は参照が無いまま残っていたので削除した（#1788）。

戻り値が `Result` なのは、**「ルートである」と「前置が違って剥がせなかった」を同じ空文字列へ
畳まない**ため（#1800）。入口（`§2.2`）が `/home` 配下だけを受けるようになったのでここへ非
`/home` が届く経路は無いが、握り潰す形を残すと同じ欠陥が再発する——呼び出し側に判別する材料が
無いことが根だった。

---

### 2.5 共有リンク（#1806）

ブラウザーの「リンクをコピー」で得られる形（`…/scl/fo/{id}/…`・`…/scl/fi/{id}/…`、旧形式の
`…/sh/{key}/…`・`…/s/{key}/{名前}`）を **`VirtualPath::Dropbox` として貼られた綴りのまま**受ける。
判定は `VirtualPath::is_dropbox_sharing_url()` の 1 本で、**ドメインと FS 境界の両方がこれを引く**。

**クエリを落としてはいけない。** `/home` 配下のクエリ（`?role=…` / `?preview=…`）は場所を表さない
ので格納時に落とす（#1788）が、共有リンクの `rlkey` は**リンクの一部**で、落とすと Dropbox 側で
リンクが成立しない。同じホストの下で経路が正反対になる。アドレスバー表示（`address_bar_path()`）も
対で恒等写像にしてあり、無変更の Enter が同じ値へ戻る。

この値は `is_opaque_sharing_location()` が真を返す**不透明な locator** で、`parent()` / `join()` は
`None`、`normalize()` は恒等、`is_root_location()` は真（SharePoint / OneDrive の共有リンクと同じ扱い、
#1796 / #1808）。

#### 解決（`DropboxProvider::resolve_sharing_url`）

列挙の入口（`RestCloudFileSystem::list_all_on`）が共有リンクを検出すると、**正規パスへの列挙へ
差し替える**。差し替えてしまえば以降は普通の項目とまったく同じ経路を通るので、子のパス・`join` /
`parent`・ダウンロード・検索に**共有リンク専用の第 2 のパス空間は要らない**。

| 往復 | エンドポイント | 得るもの |
| --- | --- | --- |
| 1 | `POST /sharing/get_shared_link_metadata`（`{"url": …}`） | `path_lower` の有無＝「自分のリンクか」・項目の安定 ID |
| 2 | `POST /files/get_metadata`（`{"path": "id:…"}`） | 大小を保った `path_display` |

2 往復目が要るのは、`path_lower` が**小文字化されている**から。そのまま項目 URL にすると
`…/home/my work` になり、通常ナビゲーションが作る `…/home/My Work` と**別の値**になって、タブ合流
（#1712）・履歴の重複排除・現在パスとの一致判定が揃って外れる。払うのは共有リンクを開いたその 1 回
だけで、結果は `RestCloudFileSystem::sharing_url_cache` に載り、`SharingUrlResolver` の差し替えは
往復なしで済む（`resolve_canonical_path` は UI スレッドから呼ばれるので、そこで API を叩くと
「上へ」のたびにネットワークが UI を止める）。

**ファイルの共有リンクは親フォルダーへ解決する。** ファイル自身のパスを返しても
`files/list_folder` が `not_folder` で落ちるだけで利用者は何も見られない。親フォルダーを開けば
目的のファイルはその一覧の中にあり、アドレスバーとパンくずも解決先を表示する。

#### 開けない共有リンク

`path_lower` は「リンク先が自分の Dropbox にあり、**かつ**リンクの作成者も自分」のときだけ返る
（Dropbox の仕様）。他人が作った共有リンクは自分のパス空間に居場所を持たないので翻訳先が存在せず、
`AppError::SharingLinkNotInAccount`（「この共有リンクの項目は自分の Dropbox にありません」）で止める。
`UnsupportedUrl`（「この URL は開けません」）と分けるのは、**URL の綴りは正しい**から——打ち直しても
直らないので案内すべきことが違う。他人の共有リンクを別パス空間として開く案（`files/list_folder` の
`shared_link` パラメーター）は、子のパス・`join` / `parent`・`get_metadata`・ダウンロード・能力宣言が
すべてそこを通ることになるため、この仕様には含めていない。

#### `.url` ショートカット

`.url` に保存された共有リンクは**フォルダーだけが遷移対象**（`internet_shortcut.rs` の
`is_definitely_file`）。`scl/fo` / `sh` はフォルダー、`scl/fi` / `s` はファイルと綴りだけで確定できる。
ファイルの共有リンクは従来どおりブラウザーへ落とす——`.url` をダブルクリックした利用者の意図は
「そのファイルを開く」であって「そのファイルが入っているフォルダーを開く」ではない（アドレスバーへ
貼る入口とは答えが違う）。

---

## 3. アクセス方法

### 3.1 アドレスバー入力

```text
https://www.dropbox.com/home
https://www.dropbox.com/home/Work/Projects
```

エンコード済み・未エンコードのいずれも受け付け、`§2.2` の正規化で同じ値へ揃える（アドレスバーが
表示するのはデコード済みの綴りなので、そのまま打ち直しても同じ場所へ戻る）。ブラウザーからコピーした
クエリ付きの URL（Dropbox Business の `…/home/Work?role=personal` 等）も受け付け、クエリは落として
`…/home/Work` として開く（#1788）。

**共有リンクも開ける**（#1806）。ブラウザーの「リンクをコピー」で得られる `…/scl/fo/…`・
`…/scl/fi/…`・旧形式の `…/sh/…`・`…/s/…` は、`§2.5` の解決を通って自分の Dropbox の正規パスへ
差し替わる。開けるのは**自分が作成した共有リンク**だけで、他人のリンクはその旨のエラーで止まる。
`/home` 配下でも共有リンクでもない dropbox.com のページ（`/login`・Paper の `/scl/pr/…` 等）は
`§2.2` が受けず、「この URL は開けません」で止まる（#1800）。

### 3.2 認証済みセッション

- メニュー「ネットワーク → Dropbox ログイン」で OAuth 2.0 認証を実行
- `get_token()` が `AuthService::get_access_token()` を呼び、全リクエストに `Authorization: Bearer {token}` を付与
- ルート `https://www.dropbox.com/home` は API パス `""`（空文字列）に対応する

### 3.3 OAuth フロー（PKCE）

Dropbox はデスクトップアプリ（パブリッククライアント）として **PKCE フロー** で認証する。
`client_secret`（app secret）は送信せず、`config.toml` にも持たない（`client_id` = app key のみ）。
公開バイナリ／ソースへ app secret を埋め込むとクォータ窃取・規約違反・失効のリスクがあるため、
OAuth 2.1 が必須とする PKCE で secret 不要の認証を行う。

- 認可リクエストに `code_challenge` / `code_challenge_method=S256` を付与し、`token_access_type=offline`
  で refresh token を取得する。
- トークン交換・リフレッシュは `client_id` + `code_verifier`（交換時）のみを送り、`client_secret` は送らない。
- 実装は全サービス共通の `src/infrastructure/auth/oauth_token_provider.rs`。`AuthConfig.client_secret`
  が `None` のとき secret 非送信の PKCE 経路に乗る（`AuthConfig::from_dropbox_config` は常に `None`）。
- redirect_uri は完全一致が必要なため固定ポート `http://localhost:48484` を使用する。

#### Dropbox App Console でのアプリ登録手順

1. [Dropbox App Console](https://www.dropbox.com/developers/apps) で「Create app」を実行する。
2. API は **Scoped access**、アクセス範囲はアプリ要件に応じて **Full Dropbox** または **App folder** を選ぶ。
3. 「Settings」→ **OAuth 2** → **Redirect URIs** に `http://localhost:48484` を登録する。
4. PKCE を使うため **App secret は使用しない**（コピー・配布しない）。表示される **App key** を
   `config.toml` の `[dropbox] client_id` に設定する（未設定・空文字・空白のみなら「未構成」としてログインを始めず、登録を促す案内を出す。NextFiler は
   Dropbox 用の app key を同梱しない。#2821）。
5. 「Permissions」で次のスコープを有効化する: `files.content.read` / `files.content.write` /
   `files.metadata.read` / `sharing.read`。

> [!IMPORTANT]
> `sharing.read` は共有リンクの解決（`§2.5`, #1806）に要る。**既存のトークンには付いていない**
> ——Dropbox のリフレッシュトークンは発行時のスコープに縛られ、リフレッシュでは増えないため、
> 更新前にログインした利用者が共有リンクを開くと 1 度だけ「認証の期限が切れました。もう一度
> ログインしてください」が出る。再ログインが実際の解決手段なので案内は合っている。

---

## 4. ファイルシステムのブラウズ

### 4.1 一覧の取得

```text
POST /files/list_folder
{ "path": "/Work", "recursive": false, "include_deleted": false, "limit": 2000 }
```

ルートは `"path": ""` を指定する。

### 4.2 レスポンスのマッピング

| Dropbox フィールド | `FileItem` フィールド | 備考 |
| --- | --- | --- |
| `name` | `name` | エントリ名 |
| `.tag` | `file_type` | `"folder"` → `Directory`、`"file"` → `File` |
| `size` | `size` | バイト数 |
| `server_modified` | `last_modified` | RFC 3339 → `SystemTime` 変換 |
| `path_display` | `path` (PathBuf) | `path_display_to_url` で Web URL に変換して格納 |

並び順はフォルダー優先 → 名前昇順でソートする。`..` アイテムは生成しない（親への移動は `parent()` で処理）。

### 4.3 ページネーション

`has_more` が `true` の間、`cursor` を `POST /files/list_folder/continue` に渡してループ取得する。

---

## 5. ファイル操作

`DropboxFileSystem`（= `RestCloudFileSystem<DropboxProvider>`）は `FileSystem` /
`WritableFileSystem` を実装する。トレイトメソッドの本体は共通基盤側にあり、下表の各 API
呼び出しは `DropboxProvider` の単位操作として実装される。

### 5.1 実装状況

| 操作 | メソッド | 状態 | Dropbox API |
| --- | --- | --- | --- |
| 一覧取得 | `list_directory` | ✅ 実装済 | `POST /files/list_folder` |
| 存在確認 | `exists` / `try_exists` | ✅ 実装済 | `POST /files/get_metadata`（`try_exists` は 409 `path/not_found` だけ `Ok(false)`、他の失敗は `Err`、#2139） |
| アイテム取得 | `get_item` | ✅ 実装済 | `POST /files/get_metadata` |
| ダウンロード | `open_read` | ✅ 実装済 | `POST /files/download`（実体は `dropbox_filesystem/reader.rs`） |
| アップロード | `open_write` | ✅ 実装済 | `POST /files/upload`（< 4 MB）/ `upload_session/*`（≥ 4 MB） |
| リネーム | `rename` | ✅ 実装済 | `POST /files/move_v2` |
| 削除 | `delete_items` | ✅ 実装済 | `POST /files/delete_v2`（ごみ箱行き）。`trashes_restorably`（#2713・#2751）: ファイルと、往復 100 以内のフォルダーを戻せる。ファイルは応答の `metadata.id`（`id:...`）を鍵にし、`Z` は `untrash_one` が `files/get_metadata`（`include_deleted`）で元のパスを確かめ → `files/list_revisions {path: id, mode: "id", limit: 1}` の最新 rev で `files/restore {path, rev}`。フォルダーは削除の前に `files/list_folder {recursive}` で配下のファイル（相対パス・id・rev）と空のフォルダー（葉）を控え、その控えを鍵 `dbxtree:{JSON}` にしてから削除する（`folder_trash.rs`。ファイル 1 件の削除でも列挙の往復が 1 回増え、409 `not_folder` で種別を判定する。列挙から削除までの間に足された項目は控えに載らない）。往復の数（ファイル＋空のフォルダー）が 100 を超える・列挙に失敗したフォルダーは鍵 `None` で、1 件でも含む削除はその全体が取り消せない記録になる。詳細は 5.6 |
| コピー | `copy_items` | ✅ 実装済 | `POST /files/copy_v2` |
| 移動 | `move_items` | ✅ 実装済 | `POST /files/move_v2` |
| 複製 | `duplicate_item` | ✅ 実装済 | `POST /files/copy_v2`（ラッパー） |
| フォルダー作成 | `create_dir` | ✅ 実装済 | `POST /files/create_folder_v2` |
| ファイル作成 | `create_file` | ✅ 実装済 | `POST /files/upload`（空コンテンツ、`mode:add` / `autorename:false` / `strict_conflict:true`）。同名があれば 409 `path/conflict` → `AppError::AlreadyExists` で既存は変わらない（`supports_exclusive_create() == true`、#2627）。`strict_conflict` が要る理由は 5.3.1 |
| 空フォルダー削除 | `remove_empty_dir` | ❌ 非実装 | `files/delete_v2` は配下ごと消すので「空でなければ失敗する」を満たせない（#2029） |
| 検索 | サーバー側検索 | ✅ 実装済 | `POST /files/search_v2`（続きは `search/continue_v2`）。共有リンクを基点にした検索は引き受けず走査へ回す（#1806）。詳細は [search_backends.md](../../development/search_backends.md) |
| タイムスタンプ変更 | `update_timestamps` | ❌ 非サポート | Dropbox API v2 は更新日時の直接設定に未対応（`client_modified` を申告できるのはアップロード時だけ）。`AppError::Unsupported` を返す（#1846。以前は `Ok(())` で黙って成功していた） |
| 属性変更 | `set_attributes` | ❌ 非サポート | `Ok(())` を返すのみ（実変更なし） |
| ブラウザー URL 取得 | `browser_url` | ✅ 実装済 | （API 呼び出しなし。項目パスから合成） |
| Office 直リンク取得 | `document_url` | ❌ 非サポート | Dropbox にデスクトップ Office 用の直リンクは無い |

### 5.1.1 ファイルの実行（外部オープン、#858）

Dropbox 上のファイルは OS シェルで直接実行できないため、`as_web_openable()` で
`WebOpenableFileSystem` を提供する。デスクトップ Office 用の直リンクは持たないので
`document_url` は既定の `Err` のままで、実行（Enter / ダブルクリック）は**必ずブラウザー経路**
に落ちる。

Dropbox の項目パスは元々 `https://www.dropbox.com/home/{path}` なので API 往復は要らない。
Dropbox Web はフォルダーを表示して中の 1 件をプレビューする作りのため、
`…/home/{親}?preview={ファイル名}` へ整えてから渡す（`models::file_preview_url`）。

なお、項目パスは `…/Work/q4.xlsx` のように**拡張子で終わる**ため、そのまま Office URI に
渡すと直リンク判定（`office_uri::office_open_uri`）を通ってしまう。`document_url` を
実装しないことでこの取り違えを構造的に防いでいる。

### 5.2 ダウンロード（`open_read`）

実体は `dropbox_filesystem/reader.rs` の `open_read` で、`DropboxProvider::open_read()` はそこへ委譲する。
`open_read` は共通プリミティブ `spawn_streaming_download()`（`cloud_primitives.rs`）へ
リクエストと Dropbox 固有のレスポンス検証を渡すだけの薄い橋渡しである:

1. バックグラウンドスレッドで Tokio ランタイムを生成し `POST /files/download` を実行
2. `response.chunk()` で逐次受信し、`sync_channel`（バッファ 4）経由で `CloudStreamingReader` に送信
3. 呼び出し元は `Read::read()` で消費し、実ネットワーク速度に律速

### 5.3 アップロード（`open_write`）

`DropboxWriter` は 4 MB（`CHUNK_SIZE`）を境にアップロード戦略を切り替える:

| サイズ | 戦略 |
| --- | --- |
| < 4 MB | **Simple upload** — `flush()` 時に `POST /files/upload` で一括送信 |
| ≥ 4 MB | **Upload Session** — `start` → `append_v2`（複数回）→ `finish` |

Upload Session のフロー:

```text
1. POST /files/upload_session/start       (Dropbox-API-Arg: {"close": false}, body: 先頭 4 MB)
   → session_id を取得
2. POST /files/upload_session/append_v2    (cursor {session_id, offset}, body: 次の 4 MB) を繰り返し
3. POST /files/upload_session/finish       (cursor + commit {path, mode:"overwrite", autorename:false, mute:true})
```

`write()` は 4 MB に達するとブロッキングでチャンクを送信する。コンテンツ系の API パラメーターは
`Dropbox-API-Arg` ヘッダに JSON として載せる（ボディはファイルデータが占有するため）。日本語などの
非 ASCII を含むパスは `header_safe_json()` で `\uXXXX` エスケープしてヘッダに格納する。

**未使用の writer を `Drop` しても何も送らない**（#1080）。`cross_fs_copy_items` は writer を作った
直後・最初の `write` の前にキャンセル判定を行うため、そこで中断すると 1 バイトも書かれないまま
`Drop` に来る。ここで送ると中断したはずの上書きコピーが宛先を 0 バイトにしてしまう（`mode: overwrite`）。
空ボディの確定を許すのは明示的な `flush()` だけで、まだ 1 度も送っていない場合に限る。

### 5.3.1 ファイル作成（`create_file`）

`create_file` は `POST /files/upload` に空ボディを `mode: add` / `autorename: false` /
`strict_conflict: true` で送る。同名があれば 409 `path/conflict` が返り `AppError::AlreadyExists` に
なって、既存の実体は変わらない。`supports_exclusive_create()` は `true`（#2627）。

`strict_conflict: true` が要る理由: 実測（2026-10-13）では、既存が**空ファイル（同一内容）**だと
`mode: add` / `autorename: false` だけでは 409 にならず、200 で**既存のメタデータ（同じ id）**を返す。
他者の空ファイルを自分が作った物として返してしまう。`strict_conflict` を足すと 409
`path/conflict/file/` になる。中身のある既存には strict の有無によらず 409 になる。

### 5.4 コピー / 移動

```text
POST /files/copy_v2   { "from_path": "...", "to_path": "...", "autorename": false }
POST /files/move_v2   { "from_path": "...", "to_path": "...", "autorename": false }
```

いずれもサーバーサイドで即時完了する。複数アイテムはループで逐次処理し、各完了時に `ProgressInfo`
（アイテム単位）をコールバックする。`AtomicBool` のキャンセルトークンを各反復前に確認する。

> [!IMPORTANT]
> `from_path` / `to_path` は**デコード済みの API パス**で送る。FS 境界のパス（`§2.1`）は各
> セグメントが `path_display_to_url()` でパーセントエンコードされているため、`to_path` の末尾に
> `std::path::Path::file_name()` の結果をそのまま繋いではならない（宛先に `My%20File.txt` という
> 名前のファイルが作られる＝#1161）。末尾の名前は `url_to_api_path()` を通した `from_path` から
> 取る。ただし呼び出し元が渡す別名（複製名・「両方残す」の名前・上書きの一時名）は**既に実名**
> なので、デコードを挟まず素通しする。
>
> 紛らわしいが `VirtualPath::file_name()`（`§2.3`）はデコード済みの名前を返す。デコードされないのは
> provider が受け取る `&Path`（FS 境界のパスをそのまま載せたもの）の `file_name()` のほう。

> [!NOTE]
> Graph API のような非同期コピージョブのポーリングは存在しない。1 リクエストの完了 = その操作の完了。
> 大きなファイルでもバイト単位の進捗は報告されない。

#### 同一アカウント内 copy/move の衝突解決（#1153）

この経路は `supports_native_transfer()` が `true` のため共通層の `cross_fs_copy_items`（＝競合を
尋ねる場所）を通らない。宛先の同名検出と `ConflictResolver` の反映は FS 側で行う。

- **検出**: 宛先パス直下を `POST /files/get_metadata` で 1 往復（409 = `path/not_found` なら衝突なし）。
  FS 境界のパスは各セグメントが URL エンコード済みなので、**実名を同じ規則でエンコードしてから**繋ぐ
  （素で繋ぐと `50%20off.txt` が `50 off.txt` に化ける）。
- **上書き**: `copy_v2` / `move_v2` に replace 相当の指定が無い（`autorename` だけ）ので、
  **①一時名で転送 → ②`get_metadata` で置けたことを確認 → ③既存を `files/delete_v2` →
  ④`move_v2` で目的の名前へ改名**の 4 手で行う。**消すのは転送が成功してから**（先に消すと転送の
  失敗が既存の消失になる）。この削除は trash 行きで一定期間復元できる。
- **フォルダー同士の上書き**: 投げる前に `AppError::OverwriteUnsupported`（既存フォルダーを中身ごと
  消すことになるため）。
- **両方残す**: `resolve_duplicate_name`（`foo.txt` → `foo~1.txt`）を `to_path` の末尾に載せる。
  空き名は宛先フォルダーの列挙で判定。

詳細は [クラウドストレージ provider の追加手順](../../development/cloud_storage_providers.md#conflict-resolution-for-copymove-within-the-same-account)。

### 5.5 ローカル ↔ Dropbox 間の操作

`open_read` / `open_write` を通じてクロス FS コピーが可能（`job_manager::cross_fs_copy_items`）。

### 5.6 ごみ箱からの復元（`restore_trashed`, #2713）

実測（2026-10-21、実アカウント）に基づく。

- `files/delete_v2` の応答は `{"metadata":{".tag":"file"|"folder","id":"id:...","rev":...}}`（フォルダーに `rev` は無い）。
  ファイルの `id` を復元の鍵にする。
- ファイルの `files/restore {path, rev}` は 200 で **id 不変**。`path` に `id:...` は使えない（400）ので実パスが要る。
- **同じパスに生きているファイルがあると restore は黙って上書きする**（既存の中身が消える）。そのため `untrash_one`
  は先に `files/get_metadata {path, include_deleted: true}` で確かめる: 生きていて id が鍵と同じなら既に戻って
  いる（成功扱い）、別の id なら restore を呼ばず `AlreadyExists`、`.tag == "deleted"` または 409 `path/not_found`
  なら復元へ進む。確認から restore までの間に別の項目が作られる競争は残る（API に「無ければ」条件が無い）。
- 削除後でも `files/list_revisions {path: "id:...", mode: "id"}` は最新 rev を返す。409 `path/not_found`・entries 空、
  `files/restore` の 409 `path/not_found` / `invalid_revision` は `PathNotFound`（もう戻せない）。
- 親フォルダーが消えていても restore は親を作り直して成功する。
- **フォルダーは削除前に控える**（#2751）: `files/restore` は rev 必須でフォルダーに無く、削除済みフォルダーへの
  `list_folder` は 409 `path/not_found` なので、後から中身を列挙できない。そこで `delete_items` は削除の前に
  `files/list_folder {recursive}` で配下のファイル（相対パス・id・rev）と空のフォルダー（葉）を控え、
  `dbxtree:{JSON}` を鍵にする。往復の数（ファイル＋空のフォルダー）が 100 を超える・列挙に失敗したフォルダーは
  控えず鍵 `None`（その削除全体が取り消せない記録）。
- `Z`（フォルダー）: 元の場所に生きているフォルダーがあれば中身を見て、控えに無い id のファイル、または控えと別の相対パスに居る控えの id のファイル（利用者が改名・移動した）が 1 つでもあれば
  `AlreadyExists` で何もしない。控えの id だけ／ファイルが無いなら合流して足りない分だけ戻す。足りない
  ファイルを控えた rev で `files/restore` し、その後に空のフォルダーを `create_folder_v2` で作り直す。409
  `in_progress` は呼び直さず、同じ id で生きるまで最大 60 秒待つ（待ちきれなければエラーで止め、記録は残す。前回の
  `in_progress` が未完了のまま次の `Z` をすると複製 `f (1).txt` ができうる競争は残る）。全ファイルがもう戻せなければ
  gone（記録を捨てる）。一部だけ戻せないファイルがあっても残りを戻して成功扱い（失ったものはログに警告）。1 件約
  3.5 秒なので 100 ファイルで最悪約 6 分。取消は往復の合間で効く。
- 実測（2026-10-24、実アカウント）:
  - 子の `files/restore` は消えた親フォルダーを作り直すが、**作り直したフォルダーの id は新しい**（元の id は
    戻らない）。
  - 控えた rev はそのまま `files/restore` に渡せ（`list_revisions` を経なくてよい）、戻ったファイルは元の id のまま。
  - `files/restore` は同じパスの別 id のファイルを黙って上書きし、利用者が作り直した同名フォルダーへはその中へ
    200 で戻る。
  - `files/restore` は 1 件約 3.5 秒かかり、時に 409 `in_progress`（受け付けたが未完了。後で完了し、その間に
    呼び直すと `f (1).txt` のような複製ができる）。
  - `files/create_folder_v2` は途中の親もまとめて作る。

---

## 6. 非同期とスレッドの設計

同期トレイトから async 実装を呼ぶため `infrastructure/async_utils.rs` の `block_on_async` を用いる:

- Tokio コンテキストありの場合: `std::thread::scope` で別スレッドを建てて `block_on`
- なしの場合: `new_current_thread` ランタイムを生成して実行

Reader / Writer はそれぞれ専用スレッド・ランタイムでブロッキング I/O を行う。

---

## 7. エラーハンドリング

### 7.1 エラー型

`AppError::DropboxError(String)` — Dropbox 関連の全エラーを包括。

| エラー場面 | 返却型 |
| --- | --- |
| HTTP 401（トークン無効） | `AppError::Unauthorized`（上位で強制リフレッシュ） |
| HTTP 409（パス不在、`get_metadata` 時） | `AppError::PathNotFound` |
| その他 HTTP / ネットワークエラー | `AppError::DropboxError`（`HTTP {status} — {body}`） |
| キャンセル | `AppError::OperationCancelled` |

---

## Appendix: REST API エンドポイント一覧

| 操作 | メソッド | エンドポイント | ベース |
| --- | --- | --- | --- |
| 一覧取得 | POST | `/files/list_folder` | API |
| ページ続行 | POST | `/files/list_folder/continue` | API |
| メタデータ取得 | POST | `/files/get_metadata` | API |
| 共有リンクのメタデータ | POST | `/sharing/get_shared_link_metadata` | API |
| フォルダー作成 | POST | `/files/create_folder_v2` | API |
| リネーム / 移動 | POST | `/files/move_v2` | API |
| コピー | POST | `/files/copy_v2` | API |
| 削除 | POST | `/files/delete_v2` | API |
| ごみ箱からの復元（ファイルのみ。#2713） | POST | `/files/restore` | API。body `{path, rev}`。`path` は実パス（`id:...` は不可） |
| 削除済みの最新 rev（#2713） | POST | `/files/list_revisions` | API。body `{path: "id:...", mode: "id", limit: 1}` |
| 復元前の確認（#2713） | POST | `/files/get_metadata` | API。body に `include_deleted: true` |
| 検索 | POST | `/files/search_v2` ／ `/files/search/continue_v2` | API |
| ダウンロード | POST | `/files/download` | CONTENT |
| アップロード（小）／ファイル作成 | POST | `/files/upload`（`create_file` は `mode:add` / `autorename:false` / `strict_conflict:true`） | CONTENT |
| セッション開始 | POST | `/files/upload_session/start` | CONTENT |
| セッション追記 | POST | `/files/upload_session/append_v2` | CONTENT |
| セッション終了 | POST | `/files/upload_session/finish` | CONTENT |
