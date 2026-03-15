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

**URL 解析ルール** (`VirtualPath::parse_sharepoint_url_parts`):

| URL パスセグメント                                       | マッピング                            |
| -------------------------------------------------------- | ------------------------------------- |
| ホスト部分                                               | テナント識別子                        |
| `/sites/{name}` or `/teams/{name}` or `/personal/{name}` | `site_url` = `{host}/{prefix}/{name}` |
| 3番目のセグメント                                        | ドキュメントライブラリ名              |
| 4番目以降                                                | `item_path`（フォルダー/ファイルパス） |

**判定条件**: `https://` で始まり `.sharepoint.com` を含む文字列。

**内部表現** (`VirtualPath::SharePoint { url }`): URL をデコードしてそのまま保持。
例: `"https://contoso.sharepoint.com/sites/TeamSite/Shared Documents/Reports/Q1.xlsx"`

> [!NOTE]
> 旧スキーム `sp://` は非サポートになりました。`sp://` で始まる文字列は Physical パスとして扱われます。

### 2.2 認証済みセッションからのアクセス

- メニュー「ネットワーク → SharePoint ログイン」で OAuth 2.0 認証を実行
- 認証成功後、`AuthService` がアクセストークンを保持
- `Navigator` は `VirtualPath::SharePoint` の遷移時に `SharePointFileSystem` を動的に構築

### 2.3 事前登録サイト/ドライブの参照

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
    url: String,  // デコード済み https:// WebURL
                  // 例: "https://contoso.sharepoint.com/sites/TeamSite/Shared Documents/Reports"
}
```

URL は `parse_sharepoint_url_parts()` でオンデマンドに分解される:

```rust
VirtualPath::parse_sharepoint_url_parts(&url)
// → Some(("contoso.sharepoint.com/sites/TeamSite", "Shared Documents", "Reports"))
//       (site_url,                                   library_name,        item_path)
```

### 3.2 パス操作

| 操作             | 動作                                                          |
| ---------------- | ------------------------------------------------------------- |
| `display_path()` | url フィールドをそのまま返す                                  |
| `parent()`       | ライブラリルートなら `None`、それ以外は URL の末尾セグメントを除去 |
| `join(child)`    | URL 末尾に `/{child}` を追加                                  |
| `file_name()`    | URL の最後のパスセグメントを返す                              |
| `normalize()`    | URL 内の item_path 部分の `.` / `..` を解決                   |

### 3.3 drive_id の解決フロー

`VirtualPath::SharePoint` は drive_id を保持しない。Graph API 呼び出し時に `SharePointFileSystem` がライブラリ名から都度解決し、キャッシュする:

```text
1. parse_sharepoint_url_parts(url) → (site_url, library_name, item_path)
2. SharePointFileSystem.resolve_site_id(site_url) → site_id
3. SharePointFileSystem.resolve_drive_id(site_id, library_name) → drive_id (キャッシュ)
4. Graph API 呼び出し: /drives/{drive_id}/root:/{item_path}:/children
```

### 3.4 パス変換（Navigator との連携）

`Navigator.list_current()` では `VirtualPath::SharePoint { url }` の URL を `PathBuf` に変換して `SharePointFileSystem.list_directory()` に渡す:

```rust
VirtualPath::SharePoint { url } => {
    self.current_fs.list_directory(&PathBuf::from(url))
}
```

`SharePointFileSystem.parse_drive_path()` が `https://` URL を検出して `parse_sharepoint_url_parts()` に委譲し、`(site_url, library_name, item_path)` タプルを返す。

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
