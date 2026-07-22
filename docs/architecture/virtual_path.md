# VirtualPath 設計書

ローカルパス・アーカイブ内パス・シェル仮想フォルダ・SharePoint / OneDrive / Google Drive / Dropbox URL を  
単一の型で統一表現するドメインモデル。

実装: [`src/domain/virtual_path.rs`](../../src/domain/virtual_path.rs) および  
[`src/domain/virtual_path/`](../../src/domain/virtual_path/)

---

## 設計意図とユースケース

ファイルマネージャーが扱うパスには複数の種類がある。

| 種類 | 例 |
|------|-----|
| Windows ローカルパス | `C:\Users\foo\Documents` |
| UNC パス | `\\server\share\folder` |
| ZIP アーカイブ内パス | `C:\archive.zip` の中の `folder/file.txt` |
| シェル仮想フォルダ | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| SharePoint Online URL | `https://contoso.sharepoint.com/sites/Team/Shared Documents/file.xlsx` |
| OneDrive Consumer URL | `https://onedrive.live.com/Documents/folder` |
| OneDrive Business URL | `https://contoso-my.sharepoint.com/personal/user/Documents/folder` |

これらを `std::path::PathBuf` 単体では表現できない。`VirtualPath` は enum による型安全な統一表現を提供し、  
上位レイヤー（`JobManager`、UI コンポーネント）がパス種別を意識せずに操作できるようにする。

---

## バリアント一覧と内部表現

```rust
pub enum VirtualPath {
    Physical(PathBuf),
    Archive { archive_path: Box<VirtualPath>, internal_path: PathBuf },
    Shell(String),
    SharePoint { url: String },
    OneDrive { url: String },
    GoogleDrive { segments: Vec<(String, String)> },
    Dropbox { url: String },
}
```

> `Archive.archive_path` は `Box<VirtualPath>` であり、物理アーカイブだけでなく
> アーカイブ内アーカイブ（ネスト）も表現できる。

### `Physical(PathBuf)`

Windows ローカルパスおよび UNC パスを格納する。  
UNC パスは `//server/share` 入力を `\\server\share` に正規化して保存する。

### `Archive { archive_path, internal_path }`

ZIP などのアーカイブ内パスを表す。

- `archive_path` — アーカイブファイル自体を指す `VirtualPath`（例: `Physical("C:\archive.zip")`）。  
  ネストしたアーカイブの場合は内側アーカイブを指す `Archive { ... }` になる。
- `internal_path` — アーカイブ内の相対パス（例: `folder/file.txt`）。  
  アーカイブルートの場合は空文字列 `""`。

階層構造のイメージ:

```
Physical(C:\)
  └─ Physical(C:\archive.zip)
       └─ Archive { archive_path: C:\archive.zip, internal_path: "" }     ← アーカイブルート
            └─ Archive { ..., internal_path: "folder" }
                 └─ Archive { ..., internal_path: "folder/file.txt" }
```

### `Shell(String)`

Windowsシェルネームスペース（仮想フォルダ）を格納する。  
以下のプレフィックスで始まる文字列が対象:

- `::{GUID}` 形式（例: PC フォルダ = `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}`）
- `shell:` スキーム（例: `shell:MyComputerFolder`）

`parent()` は常に `None` を返す（ナビゲーション階層の最上位）。

### `SharePoint { url }`

SharePoint Online のファイル/フォルダ URL を RFC 3986 準拠のパーセントエンコード済み形式で格納する。

内部保存形式の例:

```
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
```

ドキュメントライブラリのルートより上への `parent()` は `None`。

### `OneDrive { url }`

Consumer（`onedrive.live.com`）と Business（`-my.sharepoint.com/personal/`）を同一バリアントで表す。  
パーセントエンコード済み形式で格納する。

OneDrive Business のナビゲーション可能ルート:

```
https://contoso-my.sharepoint.com/personal/{username}/Documents
```

このパスより上への `parent()` は `None`。  
OneDrive Consumer のナビゲーション可能ルートは 1 セグメント（例: `Documents`）まで。

### `GoogleDrive { segments }`

Google Drive のフォルダ階層を `(id, name)` のセグメント列で表す。  
Google Drive はパスではなくフォルダ ID でアイテムを特定するため、ID と表示名のペアを順に保持する。

- `segments` — ルートからの `(folder_id, display_name)` の並び（例: `[("root", "Google Drive"), ("abc123", "Folder1")]`）
- 正規 URL 表現は `gdrive://` スキームを用いる（後述）。

### `Dropbox { url }`

Dropbox のフォルダ/ファイル URL（`https://www.dropbox.com/home/...`）を格納する。

---

## `parser.rs` の文法定義

`VirtualPath::from_string(s)` は以下の優先順位で種別を判定する。  
正規 URL スキーム（`scheme://`）を最優先で判定し、続いて従来形式（ネイティブパス・実 https URL・`::{GUID}` 等）も受理する。後者は後方互換ではなくアドレスバー入力 UX のため。

```
入力文字列 s
  │
  ├─ starts_with("gdrive://")  → GoogleDrive
  ├─ starts_with("file://")    → Physical（/C:/.. → C:\.. / authority → \\..）
  ├─ starts_with("archive://") → Archive（"!/" で archive_path と internal_path に分割）
  ├─ starts_with("shell://")   → Shell（プレフィックス除去後の文字列が parsing name）
  │
  ├─ is_dropbox_url(s) (https://www.dropbox.com/) → Dropbox
  ├─ starts_with("::{") または starts_with("shell:") → Shell(s)
  │
  ├─ https://onedrive.live.com/...
  │   または https://1drv.ms/... (Consumer 短縮リンク)
  │   または https://{tenant}-my.sharepoint.com/... かつ /sites/, /teams/ を含まない
  │   → OneDrive { url: normalize(s) }
  │
  ├─ https://*.sharepoint.com/... (上記以外)
  │   → SharePoint { url: normalize(s) }
  │
  ├─ starts_with("//")
  │   → Physical(s.replace("/", "\"))  ← UNC パス正規化
  │
  └─ その他
      → Physical(PathBuf::from(s))
```

### SharePoint URL の構造解析

`parse_sharepoint_url_parts(url)` は URL を 3 要素に分解する。

```
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports/file.xlsx
│                                                                               │
└─ site_url: "contoso.sharepoint.com/sites/Team"
             library: "Shared Documents"    ← デコード済み
                      item_path: "Reports/file.xlsx"  ← デコード済み
```

`build_sharepoint_url(site_url, library, item_path)` は逆方向の変換を行う。  
各セグメントをエンコードして URL を組み立てる（冪等）。

### 共有リンクの判定

以下のパターンを共有リンクとして扱う（`is_sharepoint_sharing_url()`）:

- URL パスに `/:X:/s/` または `/:X:/g/` を含む（`X` はファイルタイプ識別子: `f`, `u`, `b`, `w`, `x`, `p`）
- URL に `1drv.ms` を含む

共有リンクは正規化処理をスキップして元の形式を保持する（理由は後述）。

---

## `url_normalizer.rs` の正規化ルール

### `normalize_https_url_for_input(url)` — 入力 URL 正規化

1. `https://` プレフィックスを分離
2. ホスト部はそのまま保持
3. パス部を `/` で分割し、各セグメントを decode → encode（冪等変換）
4. クエリ（`?` 以降）は変更せず保持
5. `#` はパス内のフォルダ名として扱い `%23` にエンコード（URL フラグメントと混同させない）

**冪等性の保証:**

```
"Shared Documents"      → "Shared%20Documents"
"Shared%20Documents"    → "Shared%20Documents"  （変わらない）
"Shared%2520Documents"  → "Shared%2520Documents"（二重エンコードは保持）
```

### `resolve_onedrive_id_query(url)` — ポータル URL の解決

OneDrive/SharePoint のブラウザ URL には `?id=` クエリが付くことがある:

```
https://onedrive.live.com/?id=%2FDocuments%2Ffolder
  → https://onedrive.live.com/Documents/folder

https://contoso-my.sharepoint.com/personal/user/Documents/?id=%2Fpersonal%2Fuser%2FDocuments%2Ffolder
  → https://contoso-my.sharepoint.com/personal/user/Documents/folder
```

`onedrive.live.com` の `?viewid=` パラメータは Graph API アイテム ID として扱い、  
`https://onedrive.live.com/items/{viewid}` 形式に変換する。

### 共有リンク保護の理由

共有リンク（例: `https://contoso.sharepoint.com/:f:/s/Team/XXXXXX`）を  
通常の正規化サイクルに通すと、`:f:` が `%3Af%3A` にエンコードされる。  
次回 `from_string()` を呼んだとき `is_sharepoint_sharing_url()` の判定が失敗し、  
SharePoint URL として誤解釈される。これを防ぐため共有リンクは正規化をスキップする。

---

## `ops.rs` の主要操作仕様

`VirtualPathOps` トレイトが提供するメソッド:

### `parent() -> Option<VirtualPath>`

| パス | 戻り値 |
|------|--------|
| `Physical("C:\foo\bar")` | `Some(Physical("C:\foo"))` |
| `Physical("C:\")` | `Some(Physical("drives://"))` — 「ドライブ」セクションへ (#656) |
| `Physical("drives://" 等の疑似ルート)` | `None` — `://` 入り Physical に親はない |
| `Archive { internal: "folder/file.txt" }` | `Some(Archive { internal: "folder" })` |
| `Archive { internal: "folder" }` | `Some(Archive { internal: "" })` — アーカイブルートへ |
| `Archive { internal: "" }` | `Some(Physical("C:\"))` — 物理親フォルダへ |
| `Shell(...)` | `None` — ナビゲーション最上位 |
| `SharePoint { ライブラリルート }` | `None` |
| `OneDrive { Consumer の 1 セグメント以下 }` | `None` |
| `OneDrive { Business の 3 セグメント以下 }` | `None` |

URL バリアントの `parent()` は decode → セグメント除去 → encode のサイクルで URL を再構築する。

### `join(child: &str) -> VirtualPath`

`child` はデコード済みファイル名（例: `"Shared Documents"`）を受け取る。

| パス | 処理 |
|------|------|
| `Physical` | `path.join(child)` |
| `Archive` | `internal_path.join(child)` |
| `Shell` | `format!("{}\\{}", s, child)` |
| `SharePoint` / `OneDrive` | `child` をエンコードして `"{url}/{encoded}"` |

### `file_name() -> Option<String>`

| パス | 戻り値 |
|------|--------|
| `Physical("C:\foo\bar.txt")` | `Some("bar.txt")` |
| `Archive { internal: "" }` | アーカイブファイル名（例: `"archive.zip"`） |
| `Archive { internal: "folder/file.txt" }` | `Some("file.txt")` |
| `Shell("::{GUID}")` | `None`（仮想フォルダ名は別途シェルAPIで取得） |
| `SharePoint { url }` | URL 末尾セグメントをデコードした文字列 |
| `OneDrive { url }` | URL 末尾セグメントをデコードした文字列 |

### `normalize() -> VirtualPath`

| パス | 処理 |
|------|------|
| `Physical` | `.` / `..` セグメントを解決し、ドライブ相対パス（`X:` / `X:foo`）を `X:\` 基準へ揃える（`normalize_path_buf()`） |
| `Archive` | `archive_path` と `internal_path` の両方を正規化 |
| `Shell` | クローンのみ（変更なし） |
| `SharePoint` / `OneDrive` | 共有リンク → スキップ / 通常 URL → `normalize_https_url_for_input()` |

---

## 表示形式

`VirtualPathDisplay` トレイトが 2 種類の文字列形式を提供する。

### `to_canonical_url()` — 永続化・シリアライズ用（正規 URL）

すべてのバリアントを `scheme://path` 形式で表現する。履歴・登録フォルダー・タブ・ペインパスの保存に使う。

| パス | 出力例 |
|------|--------|
| `Physical`（ドライブ） | `file:///C:/Users/foo` |
| `Physical`（UNC） | `file://server/share/folder` |
| `Archive` | `archive:///C:/data.zip!/folder/file.txt`（jar 風 `!/` 区切り、ルートは末尾 `!/`） |
| `Shell` | `shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| `SharePoint` | `https://contoso.sharepoint.com/sites/Team/Shared%20Documents` |
| `OneDrive` | `https://onedrive.live.com/Documents/folder` |
| `Dropbox` | `https://www.dropbox.com/home/Work` |
| `GoogleDrive` | `gdrive://root:Google%20Drive/abc123:Folder1` |

- `file://` のローカルパスはセパレータを `/` に変換するのみで、パーセントエンコードは行わない（`from_string()` 側はプレフィックス除去とセパレータ復元で逆変換するため、エンコードなしでも往復が保証される）。
- SharePoint / OneDrive / Dropbox は `https://`（https も正当なスキーム）であり、現状の URL をそのまま正規形とする。
- `to_canonical_url()` → `from_string()` の往復変換で元と同じ `VirtualPath` が復元できることが保証される。

### `address_bar_path()` — アドレスバー表示用

ユーザーに見せる人間可読形式。ローカル系はネイティブ表記、リモートは実 URL を返す。

| パス | 出力例 |
|------|--------|
| `Physical` | `C:\Users\foo`（ネイティブ。ドライブルート `C:\` は末尾 `\` 保持） |
| `Archive` | `C:\data.zip\folder\file.txt`（ネイティブ連結） |
| `Shell` | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}`（parsing name そのまま） |
| `SharePoint` / `OneDrive` | `https://...`（パスセグメントをデコードした実 URL） |
| `Dropbox` | `https://www.dropbox.com/home/...` |
| `GoogleDrive` | `Google Drive/Folder1`（パンくず名） |

```
正規形:        https://contoso.sharepoint.com/Shared%20Documents/Reports
address_bar(): https://contoso.sharepoint.com/Shared Documents/Reports
```
