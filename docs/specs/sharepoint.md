# SharePoint Online アクセス機能 詳細仕様

NextFiler における SharePoint Online ファイルシステムへのアクセス機能の詳細仕様。

---

## 1. ファイルシステムの構成要素

SharePoint Online のリソース階層を NextFiler のファイルシステム抽象に対応付ける。

### 1.1 リソース階層

```
テナント (contoso.sharepoint.com)
└── サイト (/sites/TeamSite, /teams/ProjectX)
    └── ドキュメントライブラリ（ドライブ）("Documents", "Shared Documents" など)
        └── フォルダー
            └── ファイル
```

### 1.2 各構成要素の定義

| 構成要素       | Graph API リソース         | 説明                                                     |
| -------------- | -------------------------- | -------------------------------------------------------- |
| **テナント**   | —                          | 組織の SharePoint ホスト (`contoso.sharepoint.com`)      |
| **サイト**     | `/sites/{siteId}`          | SharePoint サイト。`site_url` (`host/sites/name`) で識別 |
| **ドライブ**   | `/drives/{driveId}`        | ドキュメントライブラリ。既定は "Documents"               |
| **フォルダー** | `/items/{itemId}` (folder) | ドライブ内のフォルダー。`folder` プロパティを持つ        |
| **ファイル**   | `/items/{itemId}` (file)   | ドライブ内のファイル。`folder` プロパティを持たない      |

### 1.3 ドメインモデル

`src/domain/sharepoint_models.rs` で定義される構造体:

| 構造体            | フィールド                                                    | 用途                            |
| ----------------- | ------------------------------------------------------------- | ------------------------------- |
| `SharePointSite`  | `id`, `display_name`, `web_url`                               | サイト情報の保持                |
| `SharePointDrive` | `id`, `name`, `drive_type`                                    | ドライブ情報の保持              |
| `SharePointItem`  | `id`, `name`, `size`, `is_folder`, `last_modified`, `web_url` | ファイル/フォルダーのメタデータ |

---

## 2. アクセス方法

### 2.1 SharePoint URL の直接指定

アドレスバーに SharePoint の Web URL を入力してアクセスする。

```
https://contoso.sharepoint.com/sites/TeamSite/Shared Documents/Reports/2024
```

**URL 解析ルール** (`VirtualPath::parse_sharepoint_url`):

| URL パスセグメント                                       | マッピング                                  |
| -------------------------------------------------------- | ------------------------------------------- |
| ホスト部分                                               | テナント識別子                              |
| `/sites/{name}` or `/teams/{name}` or `/personal/{name}` | `site_url` = `{host}/{prefix}/{name}`       |
| 3番目のセグメント                                        | ドキュメントライブラリ名（暫定 `drive_id`） |
| 4番目以降                                                | `item_path`（フォルダー/ファイルパス）      |

**判定条件**: `https://` で始まり `.sharepoint.com` を含む文字列。

### 2.2 内部 URL スキーム (`sp://`)

NextFiler 内部でのパス表現。アドレスバーの表示や履歴の保存に使用する。

```
sp://{site_url}/{drive_id}/{item_path}
```

**例**:
```
sp://contoso.sharepoint.com/sites/TeamSite/driveId123/Reports/2024/Q1.xlsx
```

**パース規則** (`VirtualPath::from_string`):
- `sp://` プレフィックスで開始する文字列を `VirtualPath::SharePoint` として解釈
- 2番目のセグメントが `sites` / `personal` / `teams` の場合、3番目まで含めて `site_url` を構成
- その次のセグメントを `drive_id`、残りを `item_path` とする

### 2.3 認証済みセッションからのアクセス

- メニュー「ネットワーク → SharePoint ログイン」で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持
- `Navigator` は `VirtualPath::SharePoint` の遷移時に `SharePointFileSystem` を動的に構築

### 2.4 事前登録サイト/ドライブの参照

> [!NOTE]
> この機能は未実装。将来的に `config.toml` でブックマーク的に登録したサイト/ドライブへのクイックアクセスを提供予定。

**想定される設定例**:
```toml
[[sharepoint.bookmarks]]
name = "チームサイト"
site_url = "contoso.sharepoint.com/sites/TeamSite"
library = "Shared Documents"
```

---

## 3. パスのハンドリング

### 3.1 VirtualPath::SharePoint

`src/domain/virtual_path.rs` に定義される SharePoint パス表現:

```rust
VirtualPath::SharePoint {
    site_url: String,     // "contoso.sharepoint.com/sites/TeamSite"
    drive_id: String,     // Graph API drive ID（または未解決のライブラリ名）
    item_path: PathBuf,   // ドライブ内の相対パス
}
```

### 3.2 パス操作

| 操作             | 動作                                                                        |
| ---------------- | --------------------------------------------------------------------------- |
| `display_path()` | `sp://{site_url}/{drive_id}/{item_path}` 形式の文字列を返す                 |
| `parent()`       | `item_path` が空なら `None`、そうでなければ `item_path` の親                |
| `join(child)`    | `item_path` に子パスを連結                                                  |
| `file_name()`    | `item_path` が空なら `"SharePoint Drive"`、そうでなければ末尾コンポーネント |
| `normalize()`    | `item_path` 内の `.` / `..` を解決                                          |

### 3.3 drive_id の解決フロー

SharePoint URL から `VirtualPath` を生成する際、`drive_id` はドキュメントライブラリ名（例: `"Shared Documents"`）が暫定的に設定される。実際の Graph API `driveId` への解決は以下のフローで行う:

```
1. parse_sharepoint_url() → drive_id = ライブラリ名（暫定値）
2. Navigator.update_current_fs() → SharePointFileSystem を構築
3. SharePointFileSystem.resolve_site_id(site_url) → site_id を取得
4. SharePointFileSystem.resolve_drive_id(site_id, library_name) → drive_id を解決
```

> [!IMPORTANT]
> 現在の実装では drive_id 解決が `list_directory_async` 内で暫定的に処理されている。将来的に初回アクセス時に一括解決し、VirtualPath を更新する設計に改善予定。

### 3.4 パス変換（Navigator との連携）

`Navigator.list_current()` では SharePoint パスを `{drive_id}/{item_path}` 形式の `PathBuf` に変換し、`SharePointFileSystem.list_directory()` に渡す:

```rust
VirtualPath::SharePoint { drive_id, item_path, .. } => {
    let p = PathBuf::from(format!("{}/{}", drive_id, item_path.display()));
    self.current_fs.list_directory(&p)
}
```

---

## 4. ファイルシステムのブラウズ

### 4.1 フォルダー/ファイル一覧の表示

**Graph API エンドポイント**:

| ケース             | API                                            |
| ------------------ | ---------------------------------------------- |
| ドライブルート直下 | `GET /drives/{driveId}/root/children`          |
| サブフォルダー内   | `GET /drives/{driveId}/root:/{path}:/children` |

**レスポンスのマッピング**:

| Graph API フィールド   | `FileItem` フィールド | 備考                                  |
| ---------------------- | --------------------- | ------------------------------------- |
| `name`                 | `name`                | ファイル/フォルダー名                 |
| `size`                 | `size`                | バイト数                              |
| `folder` (存在有無)    | `file_type`           | `Some` → `Directory`, `None` → `File` |
| `lastModifiedDateTime` | `last_modified`       | ISO 8601 → `SystemTime` 変換          |
| `id`                   | —                     | アイテム識別子（パス構築に使用）      |

### 4.2 ドライブ一覧の表示

**Graph API エンドポイント**: `GET /sites/{siteId}/drives`

> [!NOTE]
> 現在の `list_drives()` 実装は空のベクタを返す。サイト内のドキュメントライブラリ一覧を表示するためには、サイト選択 UI との連携が必要。

### 4.3 サイト一覧の表示

> [!NOTE]
> 未実装。将来的にユーザーがアクセス可能なサイトの検索・一覧表示機能を提供予定。
> - `GET /sites?search={query}` — サイト検索
> - `GET /users/{user}/followedSites` — フォロー中のサイト

### 4.4 表示上の考慮事項

- SharePoint パスではアイコンにネットワークオーバーレイを表示（将来）
- ステータスバーに認証状態と接続先テナントを表示
- ページネーション: Graph API の `@odata.nextLink` による追加ページの取得（未実装）

---

## 5. ファイルシステム要素の操作

`SharePointFileSystem` は `FileSystem` トレイトと `WritableFileSystem` トレイトを実装する。

### 5.1 実装状況

| 操作               | メソッド            | 状態                   | Graph API                                             |
| ------------------ | ------------------- | ---------------------- | ----------------------------------------------------- |
| 一覧取得           | `list_directory`    | ✅ 実装済               | `GET /drives/{id}/root/children`                      |
| 存在確認           | `exists`            | ⚠️ スタブ (常に `true`) | `GET /drives/{id}/items/{itemId}`                     |
| アイテム取得       | `get_item`          | ❌ 未実装               | `GET /drives/{id}/items/{itemId}`                     |
| リネーム           | `rename`            | ✅ 実装済               | `PATCH /drives/{id}/items/{itemId}`                   |
| 削除               | `delete_items`      | ✅ 実装済               | `DELETE /drives/{id}/items/{itemId}`                  |
| コピー             | `copy_items`        | ❌ 未実装               | `POST /drives/{id}/items/{itemId}/copy`               |
| 移動               | `move_items`        | ❌ 未実装               | `PATCH /drives/{id}/items/{itemId}` (parentReference) |
| 複製               | `duplicate_item`    | ❌ 未実装               | `POST /drives/{id}/items/{itemId}/copy`               |
| フォルダー作成     | `create_dir`        | ❌ 未実装               | `POST /drives/{id}/items/{parentId}/children`         |
| ファイル作成       | `create_file`       | ❌ 未実装               | `PUT /drives/{id}/items/{parentId}:/{name}:/content`  |
| タイムスタンプ変更 | `update_timestamps` | ❌ 未実装               | (非サポート)                                          |
| 属性変更           | `set_attributes`    | ❌ 未実装               | (非サポート)                                          |

### 5.2 ファイルを開く

> [!NOTE]
> 未実装。ファイルを開く操作には以下の2つのアプローチが考えられる:
> 1. **ダウンロード → ローカルで開く**: `GET /drives/{id}/items/{itemId}/content` でダウンロード後、ローカルアプリで開く
> 2. **ブラウザで開く**: `web_url` を使用してブラウザで開く（Office Online 連携）

### 5.3 コピー操作

Graph API を使用した SharePoint 内コピー:

```
POST /drives/{driveId}/items/{itemId}/copy
{
    "parentReference": { "driveId": "{destDriveId}", "id": "{destFolderId}" },
    "name": "コピーされたファイル.docx"
}
```

- 非同期操作: レスポンスヘッダの `Location` URL で進捗を監視
- クロスサイトコピーはサポートされない場合がある

### 5.4 移動操作

Graph API を使用した SharePoint 内移動:

```
PATCH /drives/{driveId}/items/{itemId}
{
    "parentReference": { "id": "{newParentId}" },
    "name": "移動後のファイル名.docx"  // リネームも同時に可能
}
```

### 5.5 削除操作（実装済）

```
DELETE /drives/{driveId}/items/{itemId}
```

- 複数アイテムの一括削除: ループで逐次実行
- 削除失敗時はログ出力して次のアイテムに進む（エラーを握りつぶす設計）

### 5.6 リネーム操作（実装済）

```
PATCH /drives/{driveId}/items/{itemId}
{ "name": "新しい名前.docx" }
```

### 5.7 ローカル ↔ SharePoint 間の操作

> [!IMPORTANT]
> ローカルファイルシステムと SharePoint 間のコピー/移動は、現在の `FileSystem` トレイト設計ではサポートされない。異なる FileSystem インスタンス間の転送を仲介する新しいメカニズムが必要。

考えられるアプローチ:
1. ダウンロード/アップロードを `FileService` レベルで仲介
2. `TransferBridge` トレイトを新設
3. クリップボード経由のコピー＆ペースト

---

## 6. エラーハンドリング

### 6.1 エラー型

`AppError::SharePointError(String)` — SharePoint 関連の全エラーを包括。

### 6.2 エラーの種類

| エラー場面     | 原因                          | ユーザー通知                                      |
| -------------- | ----------------------------- | ------------------------------------------------- |
| 認証未完了     | `sharepoint_fs` が `None`     | `"SharePoint is not configured or not logged in"` |
| サイト解決失敗 | 無効な URL / 権限不足         | `"Failed to resolve site: {details}"`             |
| ドライブ未発見 | 存在しないライブラリ名        | `"Drive not found: {name}"`                       |
| API エラー     | ネットワーク / サーバーエラー | `"Graph API error: {details}"`                    |
| 操作失敗       | リネーム / 削除の失敗         | `"Failed to rename/delete: {details}"`            |

### 6.3 未サポート操作

`AppError::Unsupported` — SharePoint では実行できない操作（タイムスタンプ変更、属性変更など）に使用。

---

## Appendix: Graph API エンドポイント一覧

| 操作                 | メソッド | エンドポイント                                             |
| -------------------- | -------- | ---------------------------------------------------------- |
| サイト取得           | GET      | `/v1.0/sites/{host}:/{serverRelativePath}`                 |
| ドライブ一覧         | GET      | `/v1.0/sites/{siteId}/drives`                              |
| ルート子要素         | GET      | `/v1.0/drives/{driveId}/root/children`                     |
| パス指定子要素       | GET      | `/v1.0/drives/{driveId}/root:/{path}:/children`            |
| アイテム取得         | GET      | `/v1.0/drives/{driveId}/items/{itemId}`                    |
| アイテム更新         | PATCH    | `/v1.0/drives/{driveId}/items/{itemId}`                    |
| アイテム削除         | DELETE   | `/v1.0/drives/{driveId}/items/{itemId}`                    |
| アイテムコピー       | POST     | `/v1.0/drives/{driveId}/items/{itemId}/copy`               |
| コンテンツ取得       | GET      | `/v1.0/drives/{driveId}/items/{itemId}/content`            |
| ファイルアップロード | PUT      | `/v1.0/drives/{driveId}/items/{parentId}:/{name}:/content` |
| フォルダー作成       | POST     | `/v1.0/drives/{driveId}/items/{parentId}/children`         |
