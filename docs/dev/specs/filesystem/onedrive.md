# OneDrive アクセス機能 詳細仕様

NextFiler における OneDrive（個人用 / OneDrive for Business）ファイルシステムへのアクセス機能の詳細仕様。

---

## 1. ファイルシステムの構成要素

### 1.1 OneDrive の種別

NextFiler は2種類の OneDrive を `OneDriveType` enum で区別する。実装は `OneDriveFileSystem` として共通化されており、種別は `OneDriveProvider` が構築時に受け取って保持する（Graph API のルートはどちらも `/me/drive` で、URL 分解の分岐はホスト名で行う）。

| 種別 | enum 値 | ホスト | 説明 |
| --- | --- | --- | --- |
| **個人用 OneDrive** | `OneDriveType::Personal` | `onedrive.live.com` | Microsoft アカウントに紐付いた個人ストレージ |
| **OneDrive for Business** | `OneDriveType::Business` | `{tenant}-my.sharepoint.com` | 組織の Microsoft 365 アカウントに紐付いたストレージ |

> [!NOTE]
> OneDrive for Business は物理的には SharePoint の `-my.sharepoint.com` ホスト上に存在するが、Graph API のアクセス方法（`/me/drive/root`）が通常の SharePoint（`/sites/{siteId}/drives`）と根本的に異なるため、`SharePointFileSystem` とは独立した実装になっている。

### 1.2 リソース階層

**個人用 OneDrive**:

```text
ドライブ (onedrive.live.com)
└── フォルダー ("Documents", "Pictures" など)
    └── サブフォルダー
        └── ファイル
```

**OneDrive for Business**:

```text
ドライブ ({tenant}-my.sharepoint.com/personal/{username}/Documents)
└── フォルダー
    └── サブフォルダー
        └── ファイル
```

Business では `/personal/{username}` がユーザーコンテナ、その下の `Documents`（または組織設定のライブラリ名）がドライブルートに相当する。

### 1.3 ドメインモデル

OneDrive は Graph 双子（OneDrive / SharePoint）の共通基盤 `GraphFileSystem<P>` に載っており、
`OneDriveFileSystem` は**型エイリアス**である（`onedrive_filesystem.rs`）:

```rust
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;
```

主要型:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `GraphFileSystem<P>` | `graph_filesystem.rs` | `FileSystem` / `WritableFileSystem` トレイトの実装本体（共通）。`auth_service` / `reqwest::Client` / `base_url` / `sharing_url_cache` と provider を保持し、delete/copy/move の外側ループと 202 Accepted → monitor URL ポーリングを担う |
| `OneDriveProvider` | `onedrive_filesystem.rs` | `GraphProvider` 実装。OneDrive 固有の差分（`/me/drive` ルート・3系統のパス分解・`1drv.ms` 共有リンク・`items/{id}` 正規化）のみを持つ。`OneDriveType` を保持 |
| `OneDriveCtx` | `onedrive_filesystem.rs` | パス解決コンテキスト（`{url_prefix, item_path}`）。`GraphProvider::resolve_context()` の戻り値で、`items/{id}` 形式は canonical パスへ正規化済み |
| `OneDriveType` | `onedrive_filesystem.rs` | Personal / Business の種別を保持する enum |
| `GraphWriter` | `graph_filesystem/writer.rs` | アップロードの `Write` 実装（`GraphUploadMode::SimplePut` / `UploadSession` を内包）。SharePoint と共通 |
| `CloudStreamingReader` | `cloud_primitives.rs` | ダウンロードのストリーミング `Read` 実装（クラウド FS 共通）。`spawn_streaming_download()` が生成する |

`GraphProvider` トレイトに切り出されている provider 固有点は `resolve_context_impl`（`resolve_context` は
関門を通す唯一の入口で、オーバーライドしない）/ `item_path` / `content_root` / `build_result_path` /
`dest_parent_reference` / `is_sharing_url` / `list_sharing_url` / `should_refresh_on_unauthorized` /
`make_error` / `SERVICE_NAME`、および既定実装を持つ `supports_conflict_behavior` / `document_url` /
`browser_url` である（網羅は `GraphProvider` の定義を正典とする）。

Graph API レスポンスのデシリアライズに使用する内部 serde 型:

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `GraphResponse<T>` | `graph_api_utils.rs` | `{ "value": [...], "@odata.nextLink": "..." }` の汎用ラッパー（SharePoint と共通） |
| `GraphItem` | `graph_api_utils.rs` | ファイル/フォルダーのメタデータ（SharePoint と共通） |
| `GraphMonitorResponse` | `graph_api_utils.rs` | コピー非同期操作の進捗監視レスポンス（SharePoint と共通） |
| `GraphDriveItem` | `onedrive_filesystem.rs` | 共有アイテムのメタデータ（`id` / `webUrl`）。OneDrive 固有 |

---

## 2. VirtualPath::OneDrive

### 2.1 パス表現

`src/domain/virtual_path.rs` に定義される OneDrive パス表現:

```rust
VirtualPath::OneDrive {
    url: String,  // パーセントエンコード済み https:// WebURL
}
```

**Personal 例**:

```text
https://onedrive.live.com
https://onedrive.live.com/Documents/Reports/Q1.xlsx
```

**Business 例**:

```text
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Reports/Q1.xlsx
```

SharePoint (`VirtualPath::SharePoint`) と同じく、OneDrive もパーセントエンコード済み URL を格納する。入力は `normalize_https_url_for_input`（パスセグメントの decode→encode の冪等変換）を通して 1 通りの綴りへ揃える（共有リンクは正規化をスキップして綴りのまま格納する、2.3）。Graph の `{item_path}` はデコード済みで扱い、URL の組み立ては `graph_api_utils::build_graph_url`（セグメントごとのパーセントエンコード）、API 呼び出し用のパスは `encode_item_path_for_api` が担う。

### 2.2 URL 判定ロジック（`is_onedrive_url`）

以下のいずれかに該当する場合に `VirtualPath::OneDrive` として扱われる:

- `onedrive.live.com` を含む
- `1drv.ms` を含む（個人用の短縮共有リンク、3.2.1）
- `{tenant}-my.sharepoint.com` を含む（`-my.sharepoint.com` パターン）。ただし `/sites/` か `/teams/` を含むものは偽（SharePoint 側）

`.sharepoint.com` を含んでも `-my.` でない場合、および `-my.sharepoint.com` でも `/sites/` か `/teams/` を含む場合は `VirtualPath::SharePoint` として扱われる。

### 2.3 入力時の正規化フロー

アドレスバーへの URL 入力は `VirtualPath::from_string` で以下のように処理される:

```text
1. is_sharepoint_sharing_url(path_str) が真 (/:X:/g/ 形式の共有リンク)?
   → 正規化をスキップして OneDrive { url: path_str } をそのまま格納
     （normalize_https_url_for_input が /:X:/ を %3AX%3A に壊すのを防ぐ）
2. normalize_https_url_for_input(path_str)
     パスセグメントを decode → encode の冪等変換で正規化
3. resolve_onedrive_id_query(normalized)
     ?id={resid} クエリを解決してパスベース URL に変換 (失敗時はそのまま)
4. OneDrive { url } として格納
```

### 2.4 parse_onedrive_path による分解

`OneDriveFileSystem::parse_onedrive_path(path)` は URL を `(url_prefix, item_path)` に分解する。`item_path` は Graph API の `/me/drive/root:/{item_path}` に使う相対パス（デコード済み）。

| ホスト形式 | url_prefix | item_path |
| --- | --- | --- |
| `onedrive.live.com` （通常） | `https://onedrive.live.com` | `Documents/folder` |
| `onedrive.live.com/personal/{user_id}/...` （ブラウザーの ?id= 展開後） | `https://onedrive.live.com` | ユーザーID以降のパス |
| `{tenant}-my.sharepoint.com/personal/{user}/Documents/...` | `https://{host}/personal/{user}/Documents` | ライブラリ名以降のパス |
| `{tenant}-my.sharepoint.com/my` （ポータル URL） | `https://{host}` | `""` （ルート扱い） |

**Business の重要な特殊処理**: `Documents`（または3番目のパスセグメント）はドライブルートに相当するため `url_prefix` に含め、`item_path` から除外する。これにより `/me/drive/root` がライブラリルートに対応する。

### 2.5 パス操作

| 操作 | 動作 |
| --- | --- |
| `to_canonical_url()` | `url` フィールドをそのまま返す（`https://` が正規 URL） |
| `address_bar_path()` | URL のパスセグメントをデコードして人が読みやすい形式にする |
| `parent()` | URL の末尾セグメントを除去。`url_prefix` と一致したらドライブルートの親として `None` を返す（個人用は `https://onedrive.live.com` が 0 段のルートで、`/personal/{cid}/…` 形は `personal/{cid}` までがルート。#2790）。**共有リンクは `None`**（不透明な locator に上位階層は無い、#1796） |
| `join(child)` | `child` をパーセントエンコードして URL 末尾に `/{encoded_child}` を追加。**共有リンクは `None`**（不透明な locator に配下は無い、#1808） |
| `file_name()` | URL の最後のパスセグメント（デコード済み）を返す |

---

## 3. アクセス方法

### 3.1 WebURL の直接入力

アドレスバーに OneDrive の Web URL を入力してアクセスする。

**個人用**:

```text
https://onedrive.live.com
https://onedrive.live.com/Documents/Reports
```

**Business**:

```text
https://contoso-my.sharepoint.com/my
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Reports
```

**判定条件** (`is_onedrive_url`): `onedrive.live.com`・`1drv.ms`、または `{tenant}-my.sharepoint.com`（`/sites/` と `/teams/` を含まないもの）を含む文字列。

**内部表現**: パスセグメントを正規化（decode→encode）してから `VirtualPath::OneDrive { url }` として格納。

### 3.2 共有リンクへのアクセス

#### 3.2.1 個人用 OneDrive の短縮共有リンク（`1drv.ms`）

`https://1drv.ms/f/c/...` 形式の短縮リンクを貼り付けてアクセスできる。

**判定条件** (`is_sharing_url`): ホストで判定する `VirtualPath::is_onedrive_short_link`（`onedrive_filesystem.rs` の `is_sharing_url_impl` が呼ぶ）。`1drv.ms` は項目名として実在しうる綴りなので部分文字列では判定しない。

**解決フロー**:

1. 共有リンクを base64url エンコード (`u!{base64}` 形式) して `shares` エンドポイントに渡す
2. `GET /shares/{shareId}/driveItem` でアイテム ID と `webUrl` を取得
3. `GET /me/drive/items/{id}` でアイテムの `parentReference.path` を取得し、`/drive/root:/Documents/Temp` 形式から `Documents/Temp` に変換して正規パスを構築
   - 失敗時は `https://onedrive.live.com/items/{id}` にフォールバック（BackSpace は機能しないが一覧は表示される）
4. 子アイテムは `/me/drive/items/{id}/children` で取得
   - `/shares/{shareId}/driveItem/children` は consumer OneDrive で空リストを返す場合があるため使用しない
5. 共有リンク → 正規 URL のマッピングを `sharing_url_cache` にキャッシュ（BackSpace ナビゲーション用）

#### 3.2.2 OneDrive for Business の共有リンク（`/:X:/g/` 形式）

SharePoint 上の OneDrive for Business フォルダーの「リンクのコピー」で生成される共有リンク（`/:f:/g/`, `/:fl:/g/` 等）をアドレスバーに貼り付けてアクセスできる。

**判定条件** (`is_sharing_url`): `/:` と `:/g/` を含む文字列。

**解決フロー**:

1. 共有リンクを base64url エンコードして `shares` エンドポイントに渡す
2. `GET /shares/{shareId}/driveItem` で `webUrl` を取得
3. `webUrl` をそのまま正規 URL として使用
4. 子アイテムは `/shares/{shareId}/driveItem/children` で取得
5. 共有リンク → 正規 URL のマッピングを `sharing_url_cache` にキャッシュ

### 3.3 認証済みセッション

- メニュー「ネットワーク → OneDrive (個人) ログイン」（`IDM_NET_ODP_LOGIN`、個人用）または「Microsoft 365 ログイン」（`IDM_NET_M365_LOGIN`、OneDrive for Business。SharePoint と共通）で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持
- `Navigator` は `VirtualPath::OneDrive` の遷移時に `OneDriveFileSystem` を動的に構築

### 3.4 共有リンクの正規パス解決（BackSpace ナビゲーション）

`resolve_canonical_path()` は `sharing_url_cache` を参照し、共有リンク URL に対応する解決済み WebURL を返す。これにより `BackSpace`（`go_up`）時に共有リンクを通常の親フォルダーパスに変換できる。

---

## 4. ファイルシステムのブラウズ

### 4.1 フォルダー/ファイル一覧の取得

**Graph API エンドポイント**:

| ケース | API |
| --- | --- |
| ドライブルート直下 | `GET /me/drive/root/children` |
| サブフォルダー内 | `GET /me/drive/root:/{item_path}:/children` |
| アイテム ID 指定（フォールバック） | `GET /me/drive/items/{id}/children` |
| 個人用共有リンク | `GET /me/drive/items/{id}/children` |
| Business 共有リンク | `GET /shares/{shareId}/driveItem/children` |

**レスポンスのマッピング**:

| Graph API フィールド | `FileItem` フィールド | 備考 |
| --- | --- | --- |
| `name` | `name` | ファイル/フォルダー名 |
| `size` | `size` | バイト数 |
| `folder`（存在有無） | `file_type` | `Some` → `Directory`, `None` → `File` |
| `lastModifiedDateTime` | `last_modified` | ISO 8601 → `SystemTime` 変換 |
| `createdDateTime` | `created` | 作成日時（#1748）。ISO 8601 → `SystemTime` 変換。driveItem の既定プロパティで、`$select` を付けないため一覧・検索・単一取得のどれでも返る |
| `webUrl` | `path` (PathBuf) | 子アイテムのパス。`None` の場合は `url_prefix + "/" + item_path + "/" + name` で構築 |

**`..` アイテムの生成**: `item_path` が空（ドライブルート）でない場合、一覧の先頭に `FileType::ParentDir` の `..` アイテムを自動追加する。

### 4.2 ページネーション

Graph API の `@odata.nextLink` による追加ページ取得に対応している。`next_link` が返ってくる間はループでリクエストを続け、すべてのアイテムを収集してから返す。

### 4.3 アイテム ID からの正規パス解決

`items/{id}` 形式の URL（ブラウザーの `?id=` クエリから展開された場合など）が `item_path` として渡された場合:

```text
1. /me/drive/items/{id} で parentReference.path を取得
   → "/drive/root:/Documents/Temp" → "Documents/Temp" に変換
2. url_prefix = "https://onedrive.live.com" に変換して通常のパスベース処理に移行
```

---

## 5. ファイル操作

`OneDriveFileSystem`（= `GraphFileSystem<OneDriveProvider>`）は `FileSystem` トレイトと
`WritableFileSystem` トレイトを実装する。トレイトメソッドの本体は共通基盤側にあり、
`OneDriveProvider` は URL ルート（`/me/drive`）とパス解決・結果パス構築・parentReference の
組み立てだけを差し込む。

### 5.1 実装状況

| 操作 | メソッド | 状態 | Graph API |
| --- | --- | --- | --- |
| 一覧取得 | `list_directory` | ✅ 実装済 | `GET /me/drive/root/children` 等 |
| 存在確認 | `exists` / `try_exists` | ✅ 実装済 | `GET /me/drive/root:/{path}`（`try_exists` は 404 だけ `Ok(false)`、他の失敗は `Err`、#2139） |
| アイテム取得 | `get_item` | ✅ 実装済 | `GET /me/drive/root:/{path}` |
| ダウンロード | `open_read` | ✅ 実装済 | `GET /me/drive/root:/{path}:/content` |
| アップロード | `open_write` | ✅ 実装済 | `PUT` (≤4 MB) / Upload Session (>4 MB) |
| リネーム | `rename` | ✅ 実装済 | `PATCH /me/drive/root:/{path}` |
| 削除 | `delete_items` / `delete_items_partial` | ✅ 実装済 | `DELETE /me/drive/root:/{path}`（recycle bin 行き）。**個人用だけ** `trashes_restorably`（#2713）: 削除前に `GET ?$select=id,parentReference` で item id と元の親の id を控え、解決済みの item_path と合わせて `{id}|{親 id}|{item_path}` を鍵にし（`|` は名前にも id にも現れない。`items/{id}` 形式の元パスは消えた後に解決できないので、元の場所はこの item_path で確かめる）、`Z` は `restore_trashed` が `POST /me/drive/items/{id}/restore`（body `{}`）で戻す（実測 2026-10-21: id 不変・フォルダーは中身ごと）。restore は元の親の id でなく**削除時のパスへ**戻す（実測 2026-10-24、#2775）。**元の場所に同名があっても restore は 200 で通り既存の方を `a(1).txt` に改名する**ので、先に元のパスを `GET` し、別の id がいれば restore を呼ばず `AlreadyExists`、同じ id なら成功扱い。restore の**前に**元の親の旧パス（`GET root:/{親の item_path}`、ルートなら `GET root`）に居る項目の id が鍵の元の親の id と一致するかを確かめ、一致しなければ restore を呼ばず通常のエラーで記録に残す。文言は `GET items/{親 id}` の生死で分ける（生きていなければ「戻っていない」、生きていれば「元のフォルダーが移動された」）。restore を呼ぶと壊れるため: 旧パスに**同名の別フォルダーが居ると 200 でその中へ戻ってしまう**（親もごみ箱に居る回は 2026-10-21、親が移動されて旧パスに別フォルダーが作られた回は 2026-10-24 に実測）。旧パスに何も居なければ 404 になり、元の親（または祖先）が**移動・改名された**回もこれに当たる——親を元の場所へ戻せば 200 で戻るので、404 を gone と読むと戻せる記録を捨てる。パスに居るだけでは元の親とは限らないので、id を照合する。元の親が旧パスに居るのに restore が 404 なら、ごみ箱から消えたとして `PathNotFound`（もう戻せない）。元の親がごみ箱からも消えていた場合も「戻っていない」に入り記録は残る（v1.0 では区別できない）。業務用は restore が 400 `notSupported` なので宣言しない |
| コピー | `copy_items` | ✅ 実装済 | `POST /me/drive/root:/{path}:/copy` |
| 移動 | `move_items` | ✅ 実装済 | `PATCH /me/drive/root:/{path}` |
| 複製 | `duplicate_item` | ✅ 実装済 | `POST /me/drive/root:/{path}:/copy` |
| フォルダー作成 | `create_dir` | ✅ 実装済 | `POST /me/drive/root:/{path}:/children` |
| ファイル作成 | `create_file` | ✅ 実装済 | `PUT /me/drive/root:/{path}:/content` |
| Office 直リンク取得 | `document_url` | ✅ 実装済 | Business は項目パスそのもの（API 呼び出しなし）／Personal は `d.docs.live.net`（下記） |
| ブラウザー URL 取得 | `browser_url` | ✅ 実装済 | Business は項目パスそのもの（API 呼び出しなし）／Personal は `GET /me/drive/root:/{path}?select=id,webUrl` |
| タイムスタンプ変更 | `update_timestamps` | ❌ 非サポート | (Graph API 非サポート) |
| 属性変更 | `set_attributes` | ❌ 非サポート | (Graph API 非サポート) |
| 空フォルダー削除 | `remove_empty_dir` | ❌ 非実装 | `DELETE driveItem` は配下ごと消すので「空でなければ失敗する」を満たせない（#2029） |
| 検索 | サーバー側検索 | ✅ 実装済 | Graph 検索（#1301）。詳細は [search_backends.md](../../development/search_backends.md) |
| ルートビュー | `onedrive-root://` | ✅ 実装済 | Personal / Business を束ねる読み取り専用の合成ビュー（#608）。`OneDriveRootFileSystem`（`onedrive_root_filesystem.rs`）が各ドライブのルートを項目として列挙し、未ログインは `onedrive-personal://` / `onedrive-business://` のプレースホルダーで表示する |

### 5.1.1 ファイルの実行（外部オープン、#857 / #858）

OneDrive 上のファイルは OS シェルで直接実行できないため、`as_web_openable()` で
`WebOpenableFileSystem` を提供する。Office ファイルは Office URI スキーム
（`ms-excel:ofe|u|{直リンク}` 等）でデスクトップ Office を直接開き、それ以外は
ブラウザー URL を既定ハンドラーへ渡す。経路は SharePoint と共通で、詳細は
[sharepoint.md](sharepoint.md) の 5.1.1 を参照（Graph 双子共通の `GraphFileSystem` 実装）。

**種別による差**: Business は項目パスがそのまま両用途に使えるのに対し、Personal は
`document_url` / `browser_url` を個別に組み立てる（`OneDriveProvider` が override）。

| 種別 | 項目パス | `document_url` | `browser_url` |
| --- | --- | --- | --- |
| Business | `https://{tenant}-my.sharepoint.com/personal/{user}/Documents/{path}` — 実在の URL | 項目パスそのもの | 項目パスそのもの |
| Personal | `https://onedrive.live.com/{path}` — NextFiler 内部のナビゲーション locator | `https://d.docs.live.net/{CID}/{item_path}` | Graph の `webUrl` |

#### 個人用 OneDrive の直リンク（#858）

個人用の項目パスはナビゲーション locator でしかなく、実 URL（`?cid={cid}&id={resid}`）を
復元できない。そこで Office 用には **WebDAV エンドポイント**
`https://d.docs.live.net/{CID}/{item_path}` を組み立てる。これは Excel の
「ファイル > 情報 > パスのコピー」が返す URL と一致する形式で、パス部の組み立ては項目パスと
同じ `build_graph_url`（セグメントごとのパーセントエンコード）なので、非 ASCII を含む
フォルダー名でもバイト単位で一致する。

CID の解決は `GET /me/drive` の 1 往復で、`id` を第一候補、同じ応答の `webUrl` の `cid=`
クエリをフォールバックとする。実機で確定した表記に合わせて**小文字 16 進**へ正規化し
（アイテム ID 由来だと `155619F8C0A76AC3!123` のように大文字＋サフィックスが付く）、
ログイン中は不変なので `OneDriveProvider` にキャッシュして 2 回目以降の往復を省く。

ブラウザー用にこの直リンクは使えない（`d.docs.live.net` はブラウザーで開くと認証を求められる）
ため、`browser_url` は Graph の `webUrl` を別途取得する。

### 5.2 ファイルのダウンロード（`open_read`）

ダウンロードは Graph 双子共通の `graph_filesystem/download.rs` から、クラウド FS 共通プリミティブ
`spawn_streaming_download()`（`cloud_primitives.rs`）を呼んでバックグラウンドスレッドで
ストリーミング実行される:

1. パス解決（`resolve_context`）を同期的に済ませ、`GET /me/drive/root:/{path}:/content` の
   リクエストを組み立てる（ドライブルートは `/me/drive/root/content`）
2. バックグラウンドスレッドに専用のシングルスレッド Tokio ランタイムを生成
3. `response.chunk()` で逐次受信
4. 受信チャンクを `sync_channel(4)` 経由で `CloudStreamingReader` に送信
5. 呼び出し元は `Read::read()` でチャンクを消費し、実際のネットワーク速度に律速される

これにより `cross_fs_copy_items` がリアルなダウンロード進捗を報告できる。

### 5.3 ファイルのアップロード（`open_write`）

Graph 双子共通の `GraphWriter`（`graph_filesystem/writer.rs`）がファイルサイズに応じて
2つのアップロード戦略（`GraphUploadMode`）を切り替える:

| サイズ | 戦略 | 定数 |
| --- | --- | --- |
| ≤ 4 MB | **Simple PUT** | `SIMPLE_UPLOAD_LIMIT = 4 MiB` |
| > 4 MB / 不明 | **Upload Session（再開可能）** | チャンク = 1.25 MiB (4 × 320 KiB) |

**Simple PUT**:

- `write()` 呼び出しでバッファに積算
- `flush()` 時に `PUT /me/drive/root:/{path}:/content` を 1 リクエストで送信

**Upload Session** (`createUploadSession` → チャンク PUT):

1. `open_write()` 時に `POST .../root:/{path}:/createUploadSession` でセッション URL を取得
   - `conflictBehavior: "replace"` はセッション作成ボディの `item` オブジェクト内で指定
2. バックグラウンド Tokio タスクがチャンク（`SESSION_CHUNK_SIZE` 単位）を `Content-Range` ヘッダ付きで順次 PUT
3. `write()` は `tx.blocking_send()` 後に `ack_rx.recv()` でブロックし、実アップロード速度に律速
4. チャンク失敗時は最大 `MAX_CHUNK_ATTEMPTS = 3` 回試行（初回 + リトライ 2 回。線形バックオフ: 500ms × 試行回数）
5. キャンセル要求（`AtomicBool`）はチャンク送信前に確認

### 5.4 コピー操作（`copy_items`）

Graph API を使用したサーバーサイドコピー:

```text
POST /me/drive/root:/{srcPath}:/copy[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "id": "{destFolderId}" },
    "name": "コピーされたファイル.docx"   // new_name が指定された場合のみ
}
```

- 宛先フォルダーの item ID は `GraphFileSystem::resolve_item_id` で事前に解決する
- `conflictBehavior` は URL クエリパラメーターとして渡す（リクエストボディでは無効）
- `conflictBehavior=replace` は**宛先に同名があり、ユーザーが上書きを選んだときだけ**付ける（#1102）。
  Graph は `replace` をフォルダーに受け付けず、宛先に同名が無くても
  `invalidRequest: overwrite is not supported for folders.` で弾くため、無条件に付けると
  フォルダーのコピー・複製が必ず失敗する。衝突が無い経路ではクエリを省き Graph 既定の `fail` に委ねる
- **個人用（Consumer）は `conflictBehavior` 自体が非対応**（[Graph ドキュメント][copy-doc]:
  "The `conflictBehavior` parameter isn't supported for OneDrive Consumer."）。
  `OneDriveProvider::supports_conflict_behavior` が `drive_type == Business` でのみ `true` を返し、
  個人用で上書きを選ばれた場合は投げる前に `AppError::OverwriteUnsupported` で止める。
  宛先の同名項目がフォルダーの場合も同様（`replace` はファイル専用）

[copy-doc]: https://learn.microsoft.com/en-us/graph/api/driveitem-copy?view=graph-rest-1.0
- コピー元がドライブのルート自身なら `AppError::Unsupported` で止める
  （`graph_filesystem::ensure_not_drive_root`。コピー/移動で共通、#1102）

**進捗監視**: Graph API が `202 Accepted` を返した場合、`Location` ヘッダの URL を最大 1.5 秒間隔でポーリングして `percentageComplete` を取得し、`total_bytes=100` を固定スケールとした百分率として `ProgressInfo` に変換する。

**競合処理**: 複数アイテムのコピー時に宛先に同名ファイルが存在する場合、ダイアログで上書き/スキップを確認する。

### 5.5 移動操作（`move_items`）

Graph API を使用した移動:

```text
PATCH /me/drive/root:/{srcPath}[?@microsoft.graph.conflictBehavior=replace]
{
    "parentReference": { "id": "{destFolderId}" }
}
```

- 宛先フォルダーの item ID を `GraphFileSystem::resolve_item_id` で解決してから実行
- 競合処理はコピーと同様のダイアログを使用し、**上書きの判定・可否ガードもコピーと完全に同型**
  （#1124）。衝突確認は `get_item_async`（1 往復で「存在するか」と「フォルダーか」を得る）、
  上書きと決めたときだけ `conflictBehavior=replace` を付ける、上書き不能な組み合わせ
  （宛先がフォルダー / 個人用 Consumer）は投げる前に `AppError::OverwriteUnsupported`
- 移動元がドライブのルート自身ならコピーと同じ `AppError::Unsupported`（#1102）

### 5.6 複製操作（`duplicate_item`）

同一フォルダー内でのコピー（ファイル名変更あり）: `copy_item_async` を `dest_parent = src.parent()`・
`overwrite = false` で呼び出す（複製名は一意名解決済みなので衝突しない）。

### 5.7 削除操作（`delete_items`）

```text
DELETE /me/drive/root:/{itemPath}
```

- 複数アイテムの一括削除: ループで逐次実行
- 個別アイテムの削除に失敗したらそこで止めてエラーを返す。消せた分は `delete_items_partial` の実績として返す（以前は失敗をログに出すだけで成功を返していた。#2713）
- 個人用（`trashes_restorably`）は各項目の削除前に `GET {item}?$select=id` で item id を取り、全項目で取れたときだけ `TrashedItem{src: 元パス, trash: item id}` を返す

### 5.8 リネーム操作（`rename`）

```json
PATCH /me/drive/root:/{itemPath}
{ "name": "新しい名前.docx" }
```

### 5.9 フォルダー作成（`create_dir`）

```json
POST /me/drive/root:/{parentPath}:/children
{ "name": "{name}", "folder": {}, "@microsoft.graph.conflictBehavior": "fail" }
```

### 5.10 ファイル作成（`create_file`）

空ファイルを作成する:

```text
PUT /me/drive/root:/{parentPath}/{name}:/content?@microsoft.graph.conflictBehavior=fail
(body: 空)
```

同名があれば 409 `nameAlreadyExists` を返し、既存の中身は変えない（`supports_exclusive_create() == true`、#2627。
個人用・Business とも実アカウントの生 API プローブで確認、2026-10-13）。`create_file` はコピー/移動の
`supports_conflict_behavior`（個人用は `false`）を見ずに常に `conflictBehavior=fail` を付ける。

成功時は新規アイテムの `VirtualPath::OneDrive` URL を `PathBuf` で返す。

### 5.11 ローカル ↔ OneDrive 間の操作

`open_read` / `open_write` を通じてローカルと OneDrive 間のクロス FS コピーが可能。`job_manager::cross_fs_copy_items`（`CopyJob` / `MoveJob` が呼び出す）がソース側 `open_read`・デスティネーション側 `open_write` を組み合わせてストリーミング転送する。

> [!IMPORTANT]
> クロス FS の移動（Move）はサポートされない。移動先が異なる FS の場合は `FileSystem` トレイトの `move_items` は呼べず、コピー＋削除の二段階での対応が必要。

---

## 6. 非同期とスレッドの設計

### 6.1 `block_on_async` ヘルパー

`FileSystem` / `WritableFileSystem` トレイトのメソッドは同期シグネチャのため、内部の非同期実装を `block_on_async` でラップして呼び出す:

```rust
fn block_on_async<F, R>(future: F) -> R { ... }
```

- Tokio コンテキストが存在する場合: 新しいスレッドをスコープしてその中で `rt.block_on()` を実行（デッドロック回避）
- Tokio コンテキストが存在しない場合: `new_current_thread` で新規ランタイムを生成して実行

### 6.2 ダウンロードのスレッドモデル

`open_read` はシングルスレッド Tokio ランタイムを持つ専用のバックグラウンドスレッドを起動し、`sync_channel(4)` でチャンクをストリーミング転送する。

### 6.3 アップロードタスクのランタイム管理

`open_write` はアップロードタスクを `graph_filesystem.rs` の `spawn_upload_task()` で起動する。
Simple PUT / Upload Session のいずれも Tokio ランタイムの有無に応じて挙動が異なる:

- Tokio コンテキストが存在する場合: 既存のランタイムで `handle.spawn()` する（ランタイム所有権は `None`）
- Tokio コンテキストが存在しない場合: `new_multi_thread` でランタイムを生成し `GraphWriter` に所有させる
  （`GraphUploadMode` の `_runtime` フィールド）

`GraphWriter` がドロップされる際にランタイムも同時に解放される。

---

## 7. エラーハンドリング

### 7.1 エラー型

`AppError::OneDriveError(String)` — OneDrive 関連の全エラーを包括。

### 7.2 エラーの種類

| エラー場面 | 原因 | メッセージ例 |
| --- | --- | --- |
| 認証未完了 | `CloudSchemeProvider` のスロット（`get_slot`）が空 → `not_configured` | `"OneDrive Personal is not configured or not logged in"`（個人用）／`"OneDrive for Business is not configured or not logged in"`（Business）（`scheme_provider.rs`） |
| 共有リンク解決失敗 | 無効なリンク / 権限不足 | `"Graph API error: {details}"` |
| webUrl 未取得 | 共有アイテムに `webUrl` なし | `"Shared item has no webUrl"` |
| アイテム ID 解決失敗 | 存在しないパス | `"Failed to resolve item ID: {details}"` |
| API エラー | ネットワーク / サーバーエラー | `"Graph API error: {details}"` |
| コピー失敗 | 権限不足 | `"Failed to copy item: {details}"` |
| 移動失敗 | 権限不足 | `"Failed to move item: {details}"` |
| リネーム失敗 | 権限不足 / 名前重複 | `"Failed to rename: {details}"` |
| アップロード失敗 | セッション作成 / チャンク失敗 | `"Failed to upload to Graph drive: {details}"`（`graph_filesystem/upload.rs`） |
| ドライブルートへの書き込み | item_path が空 | `"Cannot write file content to drive root"` |
| キャンセル | ユーザー操作 | `AppError::OperationCancelled` |

### 7.3 非サポート操作

`AppError::Unsupported` — OneDrive では実行できない操作（タイムスタンプ変更、属性変更）に使用。

---

## Appendix: Graph API エンドポイント一覧

| 操作 | メソッド | エンドポイント |
| --- | --- | --- |
| ルート子要素 | GET | `/v1.0/me/drive/root/children` |
| パス指定子要素 | GET | `/v1.0/me/drive/root:/{path}:/children` |
| アイテム ID 指定子要素 | GET | `/v1.0/me/drive/items/{id}/children` |
| アイテム取得（パス指定） | GET | `/v1.0/me/drive/root:/{path}` |
| アイテム取得（ID 指定） | GET | `/v1.0/me/drive/items/{id}` |
| アイテム更新 | PATCH | `/v1.0/me/drive/root:/{path}` |
| アイテム削除 | DELETE | `/v1.0/me/drive/root:/{path}` |
| アイテムの id 取得（削除前・復元前の確認） | GET | `/v1.0/me/drive/root:/{path}?$select=id`（個人用のみ） |
| ごみ箱からの復元（#2713） | POST | `/v1.0/me/drive/items/{id}/restore`（個人用のみ。body `{}`） |
| アイテムコピー | POST | `/v1.0/me/drive/root:/{path}:/copy` |
| コンテンツ取得 | GET | `/v1.0/me/drive/root:/{path}:/content` |
| ファイルアップロード (PUT) | PUT | `/v1.0/me/drive/root:/{path}:/content` |
| アップロードセッション作成 | POST | `/v1.0/me/drive/root:/{path}:/createUploadSession` |
| フォルダー作成 | POST | `/v1.0/me/drive/root:/{path}:/children` |
| 共有アイテム取得 | GET | `/v1.0/shares/{shareId}/driveItem` |
| 共有アイテム子要素 | GET | `/v1.0/shares/{shareId}/driveItem/children` |

