# パス文字列の扱い

Nextfiler におけるパス文字列の表現・正規化・操作ルールの仕様。

---

## 1. VirtualPath — パスの統一表現

`src/domain/virtual_path.rs` で定義される `VirtualPath` 列挙型が、すべてのパスを統一的に扱う中心的な型。`std::path::PathBuf` を直接使うのではなく、必ず `VirtualPath` を通じてパスを扱う。

```rust
pub enum VirtualPath {
    Physical(PathBuf),                              // ローカル/UNC パス
    Archive { archive_path, internal_path },        // ZIP等の圧縮ファイル内パス（archive_path は Box<VirtualPath>。ネスト対応）
    Shell(String),                                  // Windowsシェルネームスペース
    SharePoint { url: String },                     // SharePoint Online URL
    OneDrive { url: String },                       // OneDrive (Consumer/Business) URL
    GoogleDrive { segments: Vec<(String, String)> },// Google Drive（(folder_id, 表示名) のチェーン）
    Dropbox { url: String },                        // Dropbox URL
}
```

---

## 2. パスの種類と内部表現

### 2.1 Physical（ローカルパス）

Windows の `PathBuf` で表現する。セパレータはバックスラッシュ (`\`)。

| 例 | 説明 |
| -- | ---- |
| `C:\Users\user\Documents` | 通常のドライブパス |
| `\\server\share\folder` | UNC パス |

- ドライブレターのみの入力（`C:`）は `C:\` と補完される（Issue #102）。
- `LocalFileSystem` はファイル名の大文字小文字を小文字に統一して比較する（Issue #101）。

### 2.2 Archive（圧縮ファイル内パス）

```text
archive_path: C:\data.zip
internal_path: images\pic.jpg
```

- `to_canonical_url()` は `archive:///C:/data.zip!/images/pic.jpg`、`address_bar_path()` は `C:\data.zip\images\pic.jpg` を返す。
- アーカイブルート（`internal_path` が空）の親は、アーカイブファイルのあるフォルダ（`Physical`）になる。

### 2.3 Shell（シェルネームスペース）

Windows シェルの仮想フォルダを CLSID またはシェルパス文字列で表現する。

| 形式 | 例 |
| ---- | -- |
| CLSID | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` （PC） |
| シェルパス | `shell:Desktop` |

- `Physical` ドライブ直下 (`C:\`) の親は、自動的に PC の Shell パスになる。

### 2.4 SharePoint（SharePoint Online）

`https://` URL をパーセントエンコードした形式で格納する。

```text
https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
```

**判定条件**: `https://` で始まり `.sharepoint.com` を含む、かつ `-my.sharepoint.com` ではない（OneDrive for Business を除外するため）。

**内部分解**: `parse_sharepoint_url_parts()` でオンデマンドに `(site_url, library_name, item_path)` に分割する。

```text
site_url:    "contoso.sharepoint.com/sites/Team"
library:     "Shared Documents"   (URLデコード済み)
item_path:   "Reports"            (URLデコード済み、/ 区切り)
```

### 2.5 OneDrive（OneDrive Consumer / Business）

`https://` URL をパーセントエンコードした形式で格納する。

| 種別 | ホスト例 |
| ---- | -------- |
| Consumer | `onedrive.live.com` |
| 短縮共有リンク | `1drv.ms` |
| Business | `contoso-my.sharepoint.com` (`/sites/` `/teams/` を含まないもの) |

OneDrive Business のパス構造:

```text
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder
segments: ["personal", "user_contoso_com", "Documents", "Folder"]
```

`segments.len() <= 3`（Documents フォルダまで）がルートとなり、それ以上は `parent()` が `None` を返す。

---

## 3. パスの生成

### 3.1 ユーザー入力からの生成 — `from_string()`

アドレスバーへの入力など、文字列からの生成には `VirtualPath::from_string()` を使う。判定の優先順位は以下の通り:

1. 正規 URL スキーム → `gdrive://` / `file://` / `archive://` / `shell://` を最優先で判定
2. `https://www.dropbox.com/` → `Dropbox`
3. `::{` または `shell:` で始まる → `Shell`
4. OneDrive URL に該当 → `OneDrive`
5. SharePoint URL に該当 → `SharePoint`
6. それ以外（ネイティブパス・UNC 等） → `Physical`

正規 URL スキーム（`scheme://`）と従来形式（ネイティブパス `C:\...`、実 https URL、`::{GUID}`）の双方を受理する。後者は後方互換ではなくアドレスバー入力 UX のため。OneDrive / SharePoint の URL は、エンコード済み・未エンコードのどちらの入力も受け付ける（`normalize_https_url_for_input()` で冪等正規化）。

### 3.2 コード内での直接生成

| ファクトリ | 用途 |
| ---------- | ---- |
| `VirtualPath::from_physical(path)` | `PathBuf` から生成 |
| `VirtualPath::from_archive(archive, internal)` | 圧縮ファイル内パスを生成 |
| `VirtualPath::from_shell(parsing_name)` | シェルパスを生成 |

---

## 4. 正規化ルール

### 4.1 Physical パスの正規化 — `normalize_path_buf()`

`.`（カレントディレクトリ）の除去と `..`（親ディレクトリ）の解決を行う。

```text
C:\a\b\..\c  →  C:\a\c
C:\.\foo     →  C:\foo
```

ルートを超える `..` は、スタックが空になった時点で止まる（`PathBuf::pop()` の動作に従う）。

あわせて、**ドライブ相対パス**（ルート区切り `\` を欠く `X:` / `X:foo`）をドライブルート基準の絶対パスへ揃える (Issue #958)。

```text
X:          →  X:\
X:foo\bar   →  X:\foo\bar
```

Windows のドライブ相対パスは本来「そのドライブのカレントディレクトリ」を指すが、ファイラーはドライブごとのカレントを持たないためルートと解釈する。Explorer のアドレスバーと同じ挙動であり、§4.3 のアドレスバー入力補完とも一致する。

補完しないと `X:` から `Path::join()` したパスが `X:name`（区切り無し）になり、一覧は正しく表示されるのに、そこから取った `FileItem::path` を使う操作（リネーム・削除・コピー/移動）がすべて失敗する。

判定は components ベースで、`Component::Prefix` が `Prefix::Disk` のとき直後に `RootDir` を push する（すでにルートがある場合も `PathBuf::push` は冪等なので二重にはならない）。`Prefix::Disk` だけを対象にするのは、区切りを省く `Path::join()` の特例がドライブレター固有だから。`\\?\C:` や `\\?\UNC\server\share` も components に `RootDir` を持たないが、`join()` は区切りを入れるため補完は不要（足すと verbatim パスの表記を変えてしまう）。UNC（`\\server\share`）とルート相対（`\foo`。ドライブレターは `PathResolver`（`src/application/navigator/path_resolver.rs`）がカレントパスから補完する）も影響を受けない。

クラウド疑似ルート（`onedrive-root://` 等）は `://` を含み、`Path::components()` を通すと区切りが畳まれて `onedrive-root:` に壊れるため、正規化せず素通しする。このガードは `normalize_path_buf()` 自身が持つので、`VirtualPath::normalize()` を経由しない infrastructure からの直接呼び出しでも保たれる。

疑似ルートかどうかの判定は `is_pseudo_root_path()` として公開し、`normalize_path_buf()` と `VirtualPath::parent()` が共有する。判定は **`://` の前が 2 文字以上か** で行う。`C://Windows` はドライブレター + 二重スラッシュの物理パスであり、単純な「`://` を含むか」では疑似ルートと誤判定してしまう（素通しすると `SHCreateItemFromParsingName` が `/` 混じりを拒否してリネーム・削除が失敗する）。物理パスで `:` が現れるのは先頭のドライブレターだけなので、この条件で両者を分けられる。

### 4.2 ローカルファイルシステムの大文字小文字統一 (Issue #101)

`LocalFileSystem` はパスの大文字小文字を小文字に統一して比較する。NTFS は大文字小文字を区別しないが、Rust の `PathBuf` による文字列比較では区別されるため、正規化が必要。

### 4.3 ドライブレター補完 (Issue #102)

ユーザーが `C:` と入力した場合、`C:\` と補完される。バックスラッシュなしのドライブレター入力は無効なパスになるため、アドレスバー入力時に自動補完する（`normalize_drive_letter_input()`）。単独の英字入力（`C`）も `C:\` に補完する点がドメイン側の正規化と異なるため、この入口固有の補完として残している。

ドライブ相対パスはアドレスバー以外の入口（コマンドライン引数、シングルインスタンス IPC の `ShowItems` が返す `path.parent()`、外部アプリからの起動）からも入り得る。それらは §4.1 の `normalize_path_buf()` が最終防衛線として受け止める。

### 4.4 https:// URL の入力正規化 — `normalize_https_url_for_input()`

エンコード済み・未エンコードのどちらの入力も受け入れ、各パスセグメントを `decode → encode` の冪等変換で統一する。

```text
入力: "https://tenant.sharepoint.com/sites/Team/Shared Documents/Reports"
出力: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"

入力: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"
出力: (変化なし)
```

- クエリ文字列 (`?` 以降) はそのまま保持する。
- `#` はパス内フォルダ名として扱い `%23` にエンコードする（URLフラグメントとして分割しない）。

### 4.5 URL パスの `.` / `..` 正規化 — `normalize_url_path()`

SharePoint / OneDrive URL の item_path 部分に対して `.` と `..` を解決する。

```text
"Reports/./Q1"   →  "Reports/Q1"
"a/b/../c"       →  "a/c"
```

### 4.6 ポータル URL のクエリ解決 — `resolve_onedrive_id_query()`

OneDrive ポータルの `?id=` / `?viewid=` クエリパラメータを正規のパス形式 URL に変換する。

```text
入力: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
出力: "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
```

`onedrive.live.com` の `viewid` パラメータは Graph API アイテム ID のため、`https://onedrive.live.com/items/{viewid}` 形式に変換する。

---

## 5. 共有リンクの扱い

SharePoint / OneDrive の共有リンクは通常の URL と構造が異なるため、特別扱いする。

**共有リンクの判定** — `is_sharepoint_sharing_url()`:

- `1drv.ms` ドメインを含む
- `/:X:/s/` または `/:X:/g/` のパスパターンを含む

**特別扱いの内容**:

- `from_string()` での URL 正規化（`normalize_https_url_for_input`）をスキップ。
- `normalize()` での `.`/`..` 解決をスキップ。
- クエリ文字列（`?e=xxx`）を保持する。

> [!NOTE]
> 共有リンク経由のアクセス（Drive not found エラー）は未解決。詳細は [SharePoint 仕様](sharepoint.md) の § 2.2「共有リンクへのアクセス」および § 3.6「共有リンクの正規パス解決」を参照。

---

## 6. パス操作 API

| メソッド | 動作 |
| -------- | ---- |
| `to_canonical_url()` | 永続化・シリアライズ用の正規 URL（`scheme://path`）を返す。`file://` / `archive://` / `shell://` / `https://` / `gdrive://`。`from_string()` との往復が保証される |
| `address_bar_path()` | アドレスバー表示用。ローカル/アーカイブ/シェルはネイティブ表記、リモートはデコード済み実 URL |
| `parent()` | 親パスを返す。ルートの場合は `None` またはシェルパス |
| `join(child)` | 子パスを連結。URL 系は `child` をエンコードしてから連結 |
| `file_name()` | 最後のパスセグメントを返す。URL 系はデコードして返す |
| `normalize()` | `.` / `..` を解決して正規化した新インスタンスを返す |
| `is_sharepoint()` / `is_onedrive()` / `is_in_archive()` / `is_shell()` | 種別判定 |
| `as_physical_path()` | `Physical` の場合のみ `&PathBuf` を返す。それ以外は `None` |
| `to_path_buf()` | `PathBuf` への変換（SharePoint/OneDrive は `to_canonical_url()` 経由のロッシー変換） |

> [!WARNING]
> `to_path_buf()` は SharePoint / OneDrive パスに対してはロッシーな変換となる。FileSystem 操作で物理パスが必要な場合は `as_physical_path()` を使い、`None` の場合は適切にエラー処理すること。

---

## 7. SharePoint URL のビルド / 分解

### 7.1 分解 — `parse_sharepoint_url_parts(url)`

```rust
VirtualPath::parse_sharepoint_url_parts(url)
// → Some(("contoso.sharepoint.com/sites/Team", "Shared Documents", "Reports/Q1.xlsx"))
//          site_url                              library_name         item_path
```

パスセグメントは URLデコードして返す。

### 7.2 組み立て — `build_sharepoint_url(site_url, library, item_path)`

```rust
VirtualPath::build_sharepoint_url("contoso.sharepoint.com/sites/Team", "Shared Documents", "Reports")
// → "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
```

`library` と `item_path` の各セグメントはパーセントエンコードして格納する。
