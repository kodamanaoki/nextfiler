# VirtualPath 設計書

ローカルパス・アーカイブ内パス・シェル仮想フォルダ・SharePoint URL・OneDrive URL を  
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
上位レイヤー（`FileService`、UI コンポーネント）がパス種別を意識せずに操作できるようにする。

---

## バリアント一覧と内部表現

```rust
pub enum VirtualPath {
    Physical(PathBuf),
    Archive { archive_path: PathBuf, internal_path: PathBuf },
    Shell(String),
    SharePoint { url: String },
    OneDrive { url: String },
}
```

### `Physical(PathBuf)`

Windows ローカルパスおよび UNC パスを格納する。  
UNC パスは `//server/share` 入力を `\\server\share` に正規化して保存する。

### `Archive { archive_path, internal_path }`

ZIP などのアーカイブ内パスを表す。

- `archive_path` — アーカイブファイル自体の物理パス（例: `C:\archive.zip`）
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

---

## `parser.rs` の文法定義

`VirtualPath::from_string(s)` は以下の優先順位で種別を判定する。

```
入力文字列 s
  │
  ├─ starts_with("::{") または starts_with("shell:")
  │   → Shell(s)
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
| `Physical("C:\")` | `Some(Shell("::{20D04FE0...}"))` — PC フォルダへ |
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
| `Physical` | `.` / `..` セグメントを解決（`normalize_path_buf()`） |
| `Archive` | `archive_path` と `internal_path` の両方を正規化 |
| `Shell` | クローンのみ（変更なし） |
| `SharePoint` / `OneDrive` | 共有リンク → スキップ / 通常 URL → `normalize_https_url_for_input()` |

---

## 表示形式

`VirtualPathDisplay` トレイトが 2 種類の表示形式を提供する。

### `display_path()` — 内部表示・シリアライズ用

| パス | 出力例 |
|------|--------|
| `Physical` | `C:\Users\foo` |
| `Archive` | `C:\archive.zip\folder\file.txt`（Windows セパレータ） |
| `Shell` | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| `SharePoint` | `https://contoso.sharepoint.com/sites/Team/Shared%20Documents` |
| `OneDrive` | `https://onedrive.live.com/Documents/folder` |

URL はパーセントエンコード済み形式で出力される。  
`display_path()` → `from_string()` の往復変換で元と同じ `VirtualPath` が復元できることが保証される。

### `address_bar_path()` — アドレスバー表示用

URL バリアントのみ動作が異なり、パスセグメントをデコードして人間が読める形で表示する。

```
内部:          https://contoso.sharepoint.com/Shared%20Documents/Reports
address_bar(): https://contoso.sharepoint.com/Shared Documents/Reports
```

Physical / Archive / Shell は `display_path()` と同じ出力。
