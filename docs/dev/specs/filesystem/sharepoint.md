# SharePoint Online アクセス機能 詳細仕様

NextFiler における SharePoint Online ファイルシステムへのアクセス機能の詳細仕様。

---

## 1. ファイルシステムの構成要素

SharePoint Online のリソース階層を NextFiler のファイルシステム抽象に対応付ける。

### 1.1 リソース階層

```text
テナント (contoso.sharepoint.com)
└── サイト (/sites/TeamSite, /teams/ProjectX)
    └── ドキュメントライブラリ（ドライブ）("Documents", "Shared Documents" など)
        └── フォルダー
            └── ファイル
```

### 1.2 各構成要素の定義

| 構成要素 | Graph API リソース | 説明 |
| --- | --- | --- |
| **テナント** | — | 組織の SharePoint ホスト (`contoso.sharepoint.com`) |
| **サイト** | `/sites/{siteId}` | SharePoint サイト。`site_url` (`host/sites/name`) で識別 |
| **ドライブ** | `/drives/{driveId}` | ドキュメントライブラリ。既定は "Documents" |
| **フォルダー** | `/items/{itemId}` (folder) | ドライブ内のフォルダー。`folder` プロパティを持つ |
| **ファイル** | `/items/{itemId}` (file) | ドライブ内のファイル。`folder` プロパティを持たない |

### 1.3 ドメインモデル

`src/domain/sharepoint_models.rs` で定義される構造体。**名残であり現行ビルドは使わない**
（参照は `domain.rs` の `pub mod sharepoint_models;` だけ。現行の SharePoint FS は Graph 双子共通の
`GraphItem` などと `sharepoint_filesystem/models.rs` の `GraphDrive` を使う）:

| 構造体 | フィールド | 用途 |
| --- | --- | --- |
| `SharePointSite` | `id`, `display_name`, `web_url` | サイト情報の保持 |
| `SharePointDrive` | `id`, `name`, `drive_type` | ドライブ情報の保持 |
| `SharePointItem` | `id`, `name`, `size`, `is_folder`, `last_modified`, `web_url: Option<String>` | ファイル/フォルダーのメタデータ |

### 1.4 ファイルシステムの型構成

SharePoint は Graph 双子（OneDrive / SharePoint）の共通基盤 `GraphFileSystem<P>` に載っており、
`SharePointFileSystem` は**型エイリアス**である（`sharepoint_filesystem.rs`）:

```rust
pub type SharePointFileSystem = GraphFileSystem<SharePointProvider>;
```

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `GraphFileSystem<P>` | `graph_filesystem.rs` | `FileSystem` / `WritableFileSystem` トレイトの実装本体（共通）。`auth_service` / `reqwest::Client` / `base_url` / `sharing_url_cache` と provider を保持し、delete/copy/move の外側ループと 202 Accepted → monitor URL ポーリングを担う |
| `SharePointProvider` | `sharepoint_filesystem.rs` | `GraphProvider` 実装。SharePoint 固有の差分（`/drives/{drive_id}` ルート・site/drive の非同期解決・`{driveId, id}` の parentReference・ドライブ跨ぎ禁止・401 再試行・共有リンク解決）を担う。`drive_id_cache` を provider 内状態として保持 |
| `SharePointCtx` | `sharepoint_filesystem.rs` | パス解決コンテキスト。`parse_drive_path()` の結果（`site_url` / `drive_id_or_name` / `item_path`）に解決済み `drive_id` を加えたもの |
| `GraphWriter` | `graph_filesystem/writer.rs` | アップロードの `Write` 実装（`GraphUploadMode::SimplePut` / `UploadSession` を内包）。OneDrive と共通 |
| `CloudStreamingReader` | `cloud_primitives.rs` | ダウンロードのストリーミング `Read` 実装（クラウド FS 共通）。`spawn_streaming_download()` が生成する |

`GraphProvider` トレイトに切り出されている provider 固有点は `resolve_context_impl`（`resolve_context` は
関門を通す唯一の入口で、オーバーライドしない）/ `item_path` / `content_root` / `build_result_path` /
`dest_parent_reference` / `is_sharing_url` / `list_sharing_url` / `should_refresh_on_unauthorized` /
`make_error` / `SERVICE_NAME`、および既定実装を持つ `supports_conflict_behavior` / `document_url` /
`browser_url` である（網羅は `GraphProvider` の定義を正典とする）。

---

## 2. アクセス方法

### 2.1 SharePoint URL の直接指定

アドレスバーに SharePoint の Web URL を入力してアクセスする。

```text
https://contoso.sharepoint.com/sites/TeamSite/Shared Documents/Reports/2024
```

**URL 解析ルール** (`VirtualPath::parse_sharepoint_url_parts`):

| URL パスセグメント | マッピング |
| --- | --- |
| ホスト部分 | テナント識別子 |
| `/sites/{name}` or `/teams/{name}` or `/personal/{name}` | `site_url` = `{host}/{prefix}/{name}` |
| 3番目のセグメント | ドキュメントライブラリ名 |
| 4番目以降 | `item_path`（フォルダー/ファイルパス。**1 セグメント 1 要素の `Vec<String>`**、#1794） |
| 上記の接頭辞が無い URL | `(host, 先頭セグメント, 残り)`（`site_url` = ホストのみ、先頭セグメントがライブラリ名） |

**判定条件**: `https://` で始まり `.sharepoint.com` を含む文字列。

**内部表現** (`VirtualPath::SharePoint { url }`): パスセグメントを `normalize_https_url_for_input`（decode→encode の冪等変換）で正規化した**エンコード済み**の URL を保持する。共有リンクは正規化をスキップして綴りのまま保持する。
例: `"https://contoso.sharepoint.com/sites/TeamSite/Shared%20Documents/Reports/Q1.xlsx"`

> [!NOTE]
> 旧スキーム `sp://` は非サポートになりました。`sp://` で始まる文字列は Physical パスとして扱われます。

### 2.2 共有リンクへのアクセス

SharePoint の「リンクのコピー」で生成される共有リンク（`/:f:/s/` や `/:g:/s/` 等を含む URL）をアドレスバーに貼り付けることでアクセスできる。

**判定条件** (`sharing::is_sharing_url`、`GraphProvider::is_sharing_url` 経由で共通基盤から呼ばれる): `/:` と `:/s/` または `:/g/` を含む文字列。

**解決フロー**:

1. 共有リンクを base64url エンコード (`u!{base64}` 形式) して `shares` エンドポイントに渡す
2. `GET /shares/{shareId}/driveItem` で `webUrl` を取得し、通常の SharePoint URL に変換
3. 変換結果を `sharing_url_cache` にキャッシュ（`BackSpace` による `go_up` で再利用）
4. `GET /shares/{shareId}/driveItem/children` で子アイテム一覧を取得

### 2.3 認証済みセッションからのアクセス

- メニュー「ネットワーク → Microsoft 365 ログイン」（`IDM_NET_M365_LOGIN`。OneDrive for Business と共通）で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持
- `Navigator` は `VirtualPath::SharePoint` の遷移時に `SharePointFileSystem` を動的に構築

### 2.4 事前登録サイト/ドライブの参照

登録したサイト/ライブラリはツリーの SharePoint ノード配下に並ぶ。専用の設定セクション（`[[sharepoint.bookmarks]]` のようなもの）は無く、
実体は**登録フォルダー**（`RegisteredFolderManager`）に入る `VirtualPath::SharePoint` の URL である
（登録フォルダー全般は [registered_folders.md](../operations/registered_folders.md) を参照）。

- **サイトの追加**: 認証済みの状態で SharePoint ルートノード（`sharepoint-root://`）を展開したとき、登録済みの SharePoint フォルダーが 0 件ならば「SharePoint サイトの追加」ダイアログ（`dialogs/sharepoint_site_dialog.rs`）が開く（`ModalDialogKind::SharepointSite` の投函。`tree_controller.rs` の `populate_sharepoint_root_children`）。
  利用者が入力した URL と表示名（省略可）を、`open_sharepoint_site` が `registered_folder_manager.add_with_label` で登録し、`save_config` で永続化してから `populate_sharepoint_root_children` で子を作り直す。取り消した場合は折り畳んで未ロードへ戻す。
  未認証のときは、登録の有無によらずログインの確認が先に出る。
- **ナビゲーションによる自動登録**: SharePoint の URL へ遷移に成功すると、その URL が未登録なら登録フォルダーへ追加され、ツリーにも反映される（`directory_listing_controller.rs`）。
- **ツリーの形**: 通常のサイト（`site_url` に `/` を含む）は 1 サイト 1 ノードの `sharepoint-site://{site_url}` として並び、ライブラリはその下に遅延展開される。デフォルトサイト（`/sites/` を含まない）はライブラリが SharePoint ノードの直下に並ぶ。
- **疑似 FS**: `sharepoint-root://` / `sharepoint-site://{site_url}` を ListView で開いたときの中身は、読み取り専用の疑似 FS（`sharepoint_root_filesystem.rs`、#609）が登録フォルダーから列挙する。ネットワークアクセスや認証は行わない。

サイトの検索 API（4.3）は未実装のまま。

---

## 3. パスのハンドリング

### 3.1 VirtualPath::SharePoint

`src/domain/virtual_path.rs` に定義される SharePoint パス表現:

```rust
VirtualPath::SharePoint {
    url: String,  // パーセントエンコード済み https:// WebURL
                  // 例: "https://contoso.sharepoint.com/sites/TeamSite/Shared%20Documents/Reports"
}
```

URL は `parse_sharepoint_url_parts()` でオンデマンドに分解される:

```rust
VirtualPath::parse_sharepoint_url_parts(&url)
// → Some(("contoso.sharepoint.com/sites/TeamSite", "Shared Documents", vec!["Reports"]))
//       (site_url,                                   library_name,        item_segments)
//    戻り値の型は Option<(String, String, Vec<String>)>。各要素はデコード済み（#1794）
```

### 3.2 パス操作

| 操作 | 動作 |
| --- | --- |
| `to_canonical_url()` | url フィールドをそのまま返す（`https://` が正規 URL） |
| `parent()` | ライブラリルートなら `None`、それ以外は URL の末尾セグメントを除去。**共有リンクは `None`**（不透明な locator に上位階層は無い、#1796） |
| `join(child)` | URL 末尾に `/{child}` を追加。**共有リンクは `None`**（不透明な locator に配下は無い、#1808） |
| `file_name()` | URL の最後のパスセグメントを返す |
| `normalize()` | URL 内の item_path 部分の `.` / `..` を解決 |

### 3.3 drive_id の解決フロー

`VirtualPath::SharePoint` は drive_id を保持しない。Graph API 呼び出し時に
`SharePointProvider::resolve_context()` がライブラリ名から都度解決し、`(site_url, library_name)`
をキーとして `SharePointProvider::drive_id_cache` にキャッシュする（キャッシュは provider 内状態で、
共通基盤 `GraphFileSystem<P>` は provider 非依存のフィールドのみを持つ）。解決の実体は
`sharepoint_filesystem/sharing.rs` の関数群:

```text
1. parse_sharepoint_url_parts(url) → (site_url, library_name, item_segments)
   （FS 境界では parse_drive_path が item_segments を join_sharepoint_item_path で `/` 連結の item_path にする）
2. sharing::resolve_drive_id_cached(fs, site_url, library_name)
   └── キャッシュヒット時はそのまま返す
   └── キャッシュミス時:
       a. resolve_site_id(site_url) → site_id
          GET /sites/{host}:/{serverRelativePath}
       b. resolve_drive_id(site_id, library_name) → drive_id
          GET /sites/{siteId}/drives  (drive.name または drive.webUrl の末尾で照合)
       c. drive_id_cache に保存
3. Graph API 呼び出し: /drives/{drive_id}/root:/{item_path}:/children
```

**`resolve_drive_id` の照合ロジック**: ドライブ名の一致判定はパーセントデコード後に行う。ドライブ名が一致しない場合は `webUrl` の末尾が `/{library_name}` に一致するかでフォールバック照合する。

**ID 形式の検出**: `drive_id_or_name` が `b!xxx` 形式（`!` を含む）や UUID 形式（`-` を含む 36 文字）の場合はライブラリ名解決をスキップして直接 ID として使用する。

### 3.4 item_path のエンコード

Graph API の URL に埋め込む `item_path` は `encode_item_path_for_api()` でスラッシュ区切りを保持しつつセグメントごとにパーセントエンコードする。`parse_drive_path()` がデコード済み URL から取り出した生の `item_path` を API URL に埋め込む前に必ず適用する。

### 3.5 パス変換（Navigator との連携）

`Navigator::list_current()` は `collect_directory(self.current_fs.as_ref(), &self.current_path.to_fs_path())` で列挙する。`VirtualPath::SharePoint { url }` の `to_fs_path()` は URL を `PathBuf` にしたもので、それが `SharePointFileSystem` の `list_directory()` へ届く。

`sharing::parse_drive_path()`（`sharepoint_filesystem/sharing.rs`）が `https://` URL を検出して `parse_sharepoint_url_parts()` に委譲し、`item_segments` を `join_sharepoint_item_path` で連結した `(site_url, library_name, item_path)` タプルを返す。

### 3.6 共有リンクの正規パス解決

`resolve_canonical_path()` は `sharing_url_cache` を参照し、共有リンク URL に対応する解決済み SharePoint WebURL を返す。これにより `BackSpace`（`go_up`）時に共有リンクを通常の親フォルダーパスに変換できる。

---

## 4. ファイルシステムのブラウズ

### 4.1 フォルダー/ファイル一覧の表示

**Graph API エンドポイント**:

| ケース | API |
| --- | --- |
| ドライブルート直下 | `GET /drives/{driveId}/root/children` |
| サブフォルダー内 | `GET /drives/{driveId}/root:/{path}:/children` |
| 共有リンク | `GET /shares/{shareId}/driveItem/children` |

**レスポンスのマッピング**:

| Graph API フィールド | `FileItem` フィールド | 備考 |
| --- | --- | --- |
| `name` | `name` | ファイル/フォルダー名 |
| `size` | `size` | バイト数 |
| `folder` (存在有無) | `file_type` | `Some` → `Directory`, `None` → `File` |
| `lastModifiedDateTime` | `last_modified` | ISO 8601 → `SystemTime` 変換 |
| `createdDateTime` | `created` | 作成日時（#1748）。ISO 8601 → `SystemTime` 変換。driveItem の既定プロパティで、`$select` を付けないため一覧・検索・単一取得のどれでも返る |
| `webUrl` | `path` (PathBuf) | 子アイテムのパスとして使用。`None` の場合は親パス + `/{name}` で構築 |
| `id` | — | アイテム識別子（コピー/移動の宛先解決に使用） |

**`..` アイテムの生成**: `item_path` が空（ライブラリルート）でない場合、一覧の先頭に `FileType::ParentDir` の `..` アイテムを自動追加する。

### 4.2 ドライブ一覧の表示

**Graph API エンドポイント**: `GET /sites/{siteId}/drives`

> [!NOTE]
> `FileSystem::list_drives()` の Graph 双子共通実装は空のベクタを返す。ツリーに並ぶライブラリは、この API ではなく登録フォルダーから組み立てる（2.4）。

### 4.3 サイト一覧の表示

> [!NOTE]
> 未実装。将来的にユーザーがアクセス可能なサイトの検索・一覧表示機能を提供予定。
>
> - `GET /sites?search={query}` — サイト検索
> - `GET /users/{user}/followedSites` — フォロー中のサイト

### 4.4 表示上の考慮事項

- SharePoint パスでアイコンにネットワークオーバーレイを重ねる機能は**未実装（構想）**。現行のオーバーレイ（`OverlayState`）は VCS の状態バッジ（変更・追加・削除・衝突・未追跡）だけである。
- ステータスバー右端に、接続中のクラウドサービスのアイコンが並ぶ（`cloud_status_icons.rs`）。Microsoft 365（SharePoint）もその 1 つで、ツールチップに接続中のユーザー（`Microsoft 365: {user}`）が出る。**接続先テナントの表示は未実装（構想）**。
- ページネーション: Graph API の `@odata.nextLink` による追加ページの取得は実装済み（一覧は `graph_filesystem.rs` の取得ループが `next_link` を辿る。サーバー側検索はページ単位で進み、401 の再試行は失敗したページだけをやり直す）。

---

## 5. ファイルシステム要素の操作

`SharePointFileSystem`（= `GraphFileSystem<SharePointProvider>`）は `FileSystem` トレイトと
`WritableFileSystem` トレイトを実装する。トレイトメソッドの本体は共通基盤側にあり、
`SharePointProvider` は URL ルート（`/drives/{driveId}`）と site/drive 解決・結果パス構築・
parentReference の組み立てだけを差し込む。

### 5.1 実装状況

| 操作 | メソッド | 状態 | Graph API |
| --- | --- | --- | --- |
| 一覧取得 | `list_directory` | ✅ 実装済 | `GET /drives/{id}/root/children` |
| 存在確認 | `exists` / `try_exists` | ✅ 実装済 | `GET /drives/{id}/root:/{path}`（`try_exists` は 404 だけ `Ok(false)`、他の失敗は `Err`、#2139） |
| アイテム取得 | `get_item` | ✅ 実装済 | `GET /drives/{id}/root:/{path}` |
| ダウンロード | `open_read` | ✅ 実装済 | `GET /drives/{id}/root:/{path}:/content` |
| アップロード | `open_write` | ✅ 実装済 | `PUT` (≤4 MB) / Upload Session (>4 MB) |
| リネーム | `rename` | ✅ 実装済 | `PATCH /drives/{id}/root:/{path}` |
| 削除 | `delete_items` | ✅ 実装済 | `DELETE /drives/{id}/root:/{path}` |
| コピー | `copy_items` | ✅ 実装済 | `POST /drives/{id}/root:/{path}:/copy` |
| 移動 | `move_items` | ✅ 実装済 | `PATCH /drives/{id}/root:/{path}` |
| 複製 | `duplicate_item` | ✅ 実装済 | `POST /drives/{id}/root:/{path}:/copy` |
| フォルダー作成 | `create_dir` | ✅ 実装済 | `POST /drives/{id}/root:/{parentPath}:/children`（ライブラリルート直下は `POST /drives/{id}/root/children`） |
| ファイル作成 | `create_file` | ✅ 実装済 | `PUT /drives/{id}/root:/{path}:/content?@microsoft.graph.conflictBehavior=fail`（同名は 409 `nameAlreadyExists` で既存は変わらない。#2627） |
| Office 直リンク取得 | `document_url` | ✅ 実装済 | （API 呼び出しなし。項目パスがそのまま直リンク） |
| ブラウザー URL 取得 | `browser_url` | ✅ 実装済 | （API 呼び出しなし。項目パスをそのまま使う） |
| タイムスタンプ変更 | `update_timestamps` | ❌ 非サポート | (Graph API 非サポート) |
| 属性変更 | `set_attributes` | ❌ 非サポート | (Graph API 非サポート) |
| 空フォルダー削除 | `remove_empty_dir` | ❌ 非実装 | `DELETE driveItem` は配下ごと消すので「空でなければ失敗する」を満たせない（#2029） |
| 検索 | サーバー側検索 | ✅ 実装済 | Graph 検索（#1301）。詳細は [search_backends.md](../../development/search_backends.md) |

### 5.1.1 ファイルの実行（外部オープン、#857 / #858）

SharePoint 上のファイルは OS シェルで直接実行できないため、`as_web_openable()` で
`WebOpenableFileSystem` を提供する。この能力は用途別に 2 メソッドを持ち（#858）、
SharePoint では**どちらも項目パスそのもの**を返す（Graph API は呼ばない）。
実行（Enter / ダブルクリック）時の分岐は `application/web_open.rs` の
`web_open_uri()` が行う:

- Office ファイル（xlsx/docx/pptx 等）で、かつ `document_url()` が**そのファイルの直リンク**
  を返すとき → Office URI スキーム `ms-excel:ofe|u|{url}` / `ms-word:` / `ms-powerpoint:` を
  `ShellExecuteW` で起動する。デスクトップ Office が直接開き、認証・保存同期は Office 側が
  担う（NextFiler のトークンは渡さない）。拡張子→スキームの対応表は `domain/office_uri.rs`。
- それ以外（Office 対象外の拡張子 `.pdf` 等、または直リンクでない URL）
  → `browser_url()` を既定ハンドラー（ブラウザー）へ渡す。

この分岐は `.url`（インターネットショートカット）のリンク先が SharePoint 上のファイルだった
場合（#1063）も同じ関数を通る。ペイン内で開いたときと `.url` 経由とで開き方が食い違わない
ようにするため、判断はこの 1 か所だけに置く。

直リンク判定は「クエリ／フラグメントを除いた URL の末尾が項目の拡張子で終わること」
（`office_uri::office_open_uri`）。共有リンク経由の一覧（`list_sharing_url`）では項目パスが
Graph の `webUrl` 由来のため下記 `Doc.aspx` 形式になりうるが、拡張子だけで Office URI に
包むと失敗するため、この判定で弾いてブラウザー経路へ流す。

URL には **`build_sharepoint_url` が組み立てた項目パスそのもの**（`https://{site}/{library}/{item_path}`）
を使い、Graph API は呼ばない。

`document_url` に Graph の `webUrl` フィールドは使わないこと。テナント／ライブラリの設定次第で

```
https://{site}/_layouts/15/Doc.aspx?sourcedoc={GUID}&file=Book.xlsx&action=default&mobileredirect=true
```

という **Web ビューアーの URL** を返すことがあり、Office URI（`ofe|u|`）は直リンクしか
受け付けないため「Office は指定されたコマンドを認識できなかったため、この操作は実行できません
でした。」で失敗する（実機で確認）。同じ URL でも直リンク形式なら Excel が開く。

起動に失敗した場合（Office 未インストール等でスキーム未登録）は `ExternalOpenFailed` を
トーストで通知し、無反応にしない。URL をそもそも用意できない場合（外部オープン能力を
持たない FS、URL 解決失敗）は `ExternalOpenUnavailable` を通知する（#858）。

### 5.2 ファイルのダウンロード（`open_read`）

ダウンロードは Graph 双子共通の `graph_filesystem/download.rs` から、クラウド FS 共通プリミティブ
`spawn_streaming_download()`（`cloud_primitives.rs`）を呼んでバックグラウンドスレッドで
ストリーミング実行される:

1. パス解決（`resolve_context` = `drive_id` キャッシュ検索を含む）を同期的に実行
2. バックグラウンドスレッドに専用のシングルスレッド Tokio ランタイムを生成
3. `GET /drives/{driveId}/root:/{path}:/content` から `response.chunk()` で逐次受信
4. 受信チャンクを `sync_channel(4)` 経由で `CloudStreamingReader` に送信
5. 呼び出し元は `Read::read()` でチャンクを消費し、実際のネットワーク速度に律速される

これにより `cross_fs_copy_items` がリアルなダウンロード進捗を報告できる。

### 5.3 ファイルのアップロード（`open_write`）

Graph 双子共通の `GraphWriter`（`graph_filesystem/writer.rs`）がファイルサイズに応じて
2つのアップロード戦略（`GraphUploadMode`）を切り替える:

| サイズ | 戦略 | 定数 |
| --- | --- | --- |
| ≤ 4 MB | **Simple PUT** | `SIMPLE_UPLOAD_LIMIT = 4 MiB` |
| > 4 MB / 不明 | **Upload Session (再開可能)** | チャンク = 1.25 MiB (4 × 320 KiB) |

**Simple PUT**:

- `write()` 呼び出しでバッファに積算
- `flush()` 時に `PUT /drives/{id}/root:/{path}:/content` を 1 リクエストで送信

**Upload Session** (`createUploadSession` → チャンク PUT):

1. `open_write()` 時に `POST .../root:/{path}:/createUploadSession` でセッション URL を取得
2. バックグラウンド Tokio タスクがチャンク (`SESSION_CHUNK_SIZE` 単位) を `Content-Range` ヘッダ付きで順次 PUT
3. `write()` は `tx.blocking_send()` 後に `ack_rx.recv()` でブロックし、実アップロード速度に律速
4. チャンク失敗時は最大 `MAX_CHUNK_ATTEMPTS = 3` 回試行（初回 + リトライ 2 回）
5. キャンセル要求 (`AtomicBool`) はチャンク送信前に確認

`conflictBehavior = "replace"` はセッション作成ボディの `item` オブジェクト内で指定する。

### 5.4 コピー操作（`copy_items`）

Graph API を使用した SharePoint 内サーバーサイドコピー:

```text
POST /drives/{driveId}/root:/{srcPath}:/copy[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "driveId": "{destDriveId}", "id": "{destFolderId}" },
    "name": "コピーされたファイル.docx"   // new_name が指定された場合のみ
}
```

> [!IMPORTANT]
> `conflictBehavior` は URL クエリパラメーターとして渡す必要がある。リクエストボディに含めると SharePoint に無視され `nameAlreadyExists` エラーになる。

> [!IMPORTANT]
> `conflictBehavior=replace` は**宛先に同名があり、ユーザーが上書きを選んだときだけ**付ける（#1102）。
> Graph は `replace` をフォルダーに対して受け付けず、宛先に同名が無くても
> `invalidRequest: overwrite is not supported for folders.` で弾くため、無条件に付けると
> フォルダーのコピー・複製が必ず失敗する。衝突が無いと分かっている経路（複製＝一意名解決済み、
> コピー＝事前の存在確認が false）ではクエリを省き、Graph 既定の `fail` に委ねる。

**上書きの可否判定**（#1102）: 衝突確認は `exists_async` ではなく `get_item_async` で行い、同じ 1 往復で
「宛先が存在するか」と「それがフォルダーか」を得る。上書きを選ばれても Graph が実行できない次の
組み合わせは、リクエストを投げる前に `AppError::OverwriteUnsupported` で止める（生の API エラーを
見せず、別名コピー／宛先削除を促す）。

| 条件 | 根拠（[Graph ドキュメント][copy-doc]） |
| --- | --- |
| 宛先の同名項目がフォルダー | `replace` はファイル専用。"folders with conflicts use the `fail` behavior instead" |
| プロバイダーが `conflictBehavior` 非対応 | "The `conflictBehavior` parameter isn't supported for OneDrive Consumer." 判定は `GraphProvider::supports_conflict_behavior`（SharePoint は常に `true`） |

[copy-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-copy?view=graph-rest-1.0

**進捗監視**: Graph API が `202 Accepted` を返した場合、`Location` ヘッダの URL を最大 1.5 秒間隔でポーリングして `percentageComplete` を取得し、`total_bytes=100` を固定スケールとした百分率として `ProgressInfo` に変換する。

**制約**:

- 同一ドライブ内のみ対応。クロスドライブコピーは `AppError::SharePointError("Cross-drive copy/move is not supported")`
  （コピー/移動で共通の判定。`SharePointProvider::dest_parent_reference` が `src_ctx.drive_id != dest_ctx.drive_id` を検出して返す）
- コピー元がドライブ（ドキュメントライブラリ）のルート自身なら `AppError::Unsupported` で止める
  （`graph_filesystem::ensure_not_drive_root`。コピー/移動で共通）。ルートは driveItem として
  コピー・移動できないうえ、複製は複製先を `src.parent()` で導くため、ルートの親がライブラリを
  失った URL になり「ドライブ跨ぎ」と誤判定されていた（#1102）
- 複数アイテム選択時に競合（同名ファイルが宛先に存在）した場合はダイアログで確認

### 5.5 移動操作（`move_items`）

Graph API を使用した SharePoint 内移動:

```text
PATCH /drives/{driveId}/root:/{srcPath}[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "driveId": "{destDriveId}", "id": "{destFolderId}" }
}
```

**上書きの扱い**（#1124）: 競合チェックはコピーと同様のダイアログを使用し、**そこから先もコピーと
完全に同型**。衝突確認は `get_item_async`（1 往復で「存在するか」と「フォルダーか」を得る）、
上書きと決めたときだけ `conflictBehavior=replace` を URL クエリに付ける、上書き不能な組み合わせ
（宛先がフォルダー / OneDrive Consumer）は投げる前に `AppError::OverwriteUnsupported` で止める。

> [!IMPORTANT]
> `conflictBehavior` は [driveItem: move][move-doc] / [driveItem: update][update-doc] の
> ドキュメントには記載がなく、driveItem リソースの Instance Attributes も「actions that
> **create a new item**」と説明している。それでも **SharePoint / OneDrive for Business の実機では
> PATCH でも `replace` が効く**ことを A/B で確認済み（付けない＝`nameAlreadyExists`、
> 付ける＝上書き成功）。無効だという外部報告（[onedrive-api-docs#1383][ext-report]）とは
> 一致しないため、仕様ではなく実測に基づく挙動として扱う。
>
> ただし**フォルダーの衝突には移動でも効かない**。ガードを外して `replace` 付きで PATCH すると、
> コピーの `invalidRequest: overwrite is not supported for folders.` とは違って
> `nameAlreadyExists` が返る（`replace` が黙って無効になるだけ）。上書き不能な組み合わせを
> 手前で止める判断はコピーと同じでよい、というのも実測結果。

[move-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-move?view=graph-rest-1.0
[update-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-update?view=graph-rest-1.0
[ext-report]: https://github.com/OneDrive/onedrive-api-docs/issues/1383

**制約**: 同一ドライブ内のみ対応。クロスドライブ移動はコピーと同じ
`"Cross-drive copy/move is not supported"` エラー（判定は `dest_parent_reference` に統合されている）。
移動元がドライブルート自身の場合もコピーと同じ `AppError::Unsupported`。

### 5.6 複製操作（`duplicate_item`）

同一フォルダー内でのコピー（ファイル名変更あり）: `copy_item_async` を `dest_parent = src.parent()`・
`overwrite = false` で呼び出す（複製名は一意名解決済みなので衝突しない）。

### 5.7 削除操作（`delete_items`）

```text
DELETE /drives/{driveId}/root:/{itemPath}
```

- 複数アイテムの一括削除: ループで逐次実行
- 個別アイテムの削除失敗時は `log::error!` を出力して次のアイテムに進む（処理は継続）

### 5.8 リネーム操作（`rename`）

```json
PATCH /drives/{driveId}/root:/{itemPath}
{ "name": "新しい名前.docx" }
```

### 5.9 フォルダー作成（`create_dir`）

```json
POST /drives/{driveId}/root:/{parentPath}:/children
{ "name": "{name}", "folder": {}, "@microsoft.graph.conflictBehavior": "fail" }
```

### 5.10 ファイル作成（`create_file`）

空ファイルを作成する:

```text
PUT /drives/{driveId}/root:/{parentPath}/{name}:/content?@microsoft.graph.conflictBehavior=fail
(body: 空)
```

同名があれば 409 `nameAlreadyExists` を返し、既存の中身は変えない（`supports_exclusive_create() == true`、#2627。
SharePoint は OneDrive for Business と同じ Graph で、実アカウントの生 API プローブは OneDrive 個人・Business で確認、2026-10-13）。

成功時は新規アイテムの `VirtualPath::SharePoint` URL を `PathBuf` で返す。

### 5.11 ローカル ↔ SharePoint 間の操作

`open_read` / `open_write` を通じてローカルと SharePoint 間のクロス FS コピーが可能。`job_manager::cross_fs_copy_items`（`CopyJob` / `MoveJob` が呼び出す）がソース側 `open_read`・デスティネーション側 `open_write` を組み合わせてストリーミング転送する。

> [!IMPORTANT]
> クロス FS の移動（Move）はサポートされない。移動先が異なる FS の場合は `FileSystem` トレイトの `move_items` は呼べず、コピー＋削除の二段階で対応が必要。

---

## 6. 非同期とスレッドの設計

### 6.1 `block_on_async` ヘルパー

`FileSystem` / `WritableFileSystem` トレイトのメソッドは同期シグネチャのため、内部の非同期実装を `block_on_async` でラップして呼び出す:

```rust
fn block_on_async<F, R>(future: F) -> R { ... }
```

- Tokio コンテキストが存在する場合: 新しいスレッドをスコープしてその中で `rt.block_on()` を実行（デッドロック回避）
- Tokio コンテキストが存在しない場合: `new_current_thread` で新規ランタイムを生成して実行

### 6.2 内部デシリアライズ型

Graph API レスポンスのデシリアライズに使用する内部 `serde` 構造体:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `GraphResponse<T>` | `graph_api_utils.rs` | `{ "value": [...], "@odata.nextLink": "..." }` の汎用ラッパー（OneDrive と共通） |
| `GraphItem` | `graph_api_utils.rs` | ファイル/フォルダーのメタデータ（OneDrive と共通） |
| `GraphMonitorResponse` | `graph_api_utils.rs` | コピー非同期操作の進捗監視レスポンス（OneDrive と共通） |
| `GraphDrive` | `sharepoint_filesystem/models.rs` | ドライブのメタデータ（`id` / `name` / `webUrl`）。`resolve_drive_id` の照合に使う SharePoint 固有型 |

---

## 7. エラーハンドリング

### 7.1 エラー型

`AppError::SharePointError(String)` — SharePoint 関連の全エラーを包括。

### 7.2 エラーの種類

| エラー場面 | 原因 | ユーザー通知 |
| --- | --- | --- |
| 認証未完了 | `sharepoint_fs` が `None` | `"SharePoint is not configured or not logged in"` |
| サイト解決失敗 | 無効な URL / 権限不足 | `"Failed to resolve site: {details}"` |
| ドライブ未発見 | 存在しないライブラリ名 | `"Drive not found: {name}"` |
| アイテム ID 解決失敗 | 存在しないパス | `"Failed to resolve item ID: {details}"` |
| API エラー | ネットワーク / サーバーエラー | `"Graph API error: {details}"` |
| コピー失敗 | クロスドライブ / 権限不足 | `"Failed to copy item: {details}"` |
| 移動失敗 | クロスドライブ / 権限不足 | `"Failed to move item: {details}"` |
| リネーム失敗 | 権限不足 / 名前重複 | `"Failed to rename: {details}"` |
| アップロード失敗 | セッション作成 / チャンク失敗 | `"Failed to upload to Graph drive: {details}"`（`graph_filesystem/upload.rs`） |
| キャンセル | ユーザー操作 | `AppError::OperationCancelled` |

### 7.3 非サポート操作

`AppError::Unsupported` — SharePoint では実行できない操作（タイムスタンプ変更、属性変更）に使用。

---

## Appendix: Graph API エンドポイント一覧

| 操作 | メソッド | エンドポイント |
| --- | --- | --- |
| サイト取得 | GET | `/v1.0/sites/{host}:/{serverRelativePath}` |
| ドライブ一覧 | GET | `/v1.0/sites/{siteId}/drives` |
| ルート子要素 | GET | `/v1.0/drives/{driveId}/root/children` |
| パス指定子要素 | GET | `/v1.0/drives/{driveId}/root:/{path}:/children` |
| アイテム取得（パス指定） | GET | `/v1.0/drives/{driveId}/root:/{path}` |
| アイテム更新 | PATCH | `/v1.0/drives/{driveId}/root:/{path}` |
| アイテム削除 | DELETE | `/v1.0/drives/{driveId}/root:/{path}` |
| アイテムコピー | POST | `/v1.0/drives/{driveId}/root:/{path}:/copy` |
| コンテンツ取得 | GET | `/v1.0/drives/{driveId}/root:/{path}:/content` |
| ファイルアップロード (PUT) | PUT | `/v1.0/drives/{driveId}/root:/{path}:/content` |
| アップロードセッション作成 | POST | `/v1.0/drives/{driveId}/root:/{path}:/createUploadSession` |
| フォルダー作成 | POST | `/v1.0/drives/{driveId}/root:/{parentPath}:/children` |
| 共有アイテム取得 | GET | `/v1.0/shares/{shareId}/driveItem` |
| 共有アイテム子要素 | GET | `/v1.0/shares/{shareId}/driveItem/children` |

