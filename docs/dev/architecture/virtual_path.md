# VirtualPath 設計書

ローカルパス・アーカイブ内パス・シェル仮想フォルダー・クラウドストレージ（SharePoint / OneDrive /
Google Drive / Dropbox / Box）・接続型サーバー（SFTP / FTP / WebDAV / S3 / Seafile）・検索結果ロケーション・
タグの横断集約ロケーションを  
単一の型で統一表現するドメインモデル（バリアントは 15 個、2026-10 時点）。

実装: [`src/domain/virtual_path.rs`](../../../src/domain/virtual_path.rs) および  
[`src/domain/virtual_path/`](../../../src/domain/virtual_path)

| サブモジュール | 役割 |
|------|------|
| `parser.rs` | `VirtualPath::from_string` の文法（下記「`parser.rs` の文法定義」） |
| `ops.rs` | `VirtualPathOps`（`parent` / `is_root_location` / `join` / `file_name` / `normalize`） |
| `display.rs` | 正規 URL（`to_canonical_url`）とアドレスバー表示（`address_bar_path`） |
| `url_normalizer.rs` | https URL のセグメント正規化とポータル URL（`?id=`）の解決 |
| `search_query.rs` | 検索条件 `SearchQuery` とその URL / Omnibar 表記 |
| `metadata_condition.rs` | 検索・即時フィルターのメタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、#2572）。I/O をしない照合 |
| `location_key.rs` | 場所ごとの設定（タブ装飾 #1437・フォルダー別ビュー #478・カーソル位置の記憶 #1405）を引く照合キー `location_match_key`（#2302）。大小を区別しない FS だけ畳む |
| `unc.rs` | 共有名を持たない UNC（`\\HOST`、サーバーだけ）の形の判別（#1489）。std の `Path` は UNC と見なさないので、ここが単一ソース |
| `wsl.rs` | WSL のディストリビューション共有（`\\wsl.localhost\…` / `\\wsl$\…`）の判別（#658） |
| `remote_scheme.rs` | 手で打てる接続型スキーム（`sftp` / `ftp` / `ftps` / `webdav` / `davs` / `s3` / `s3http` / `seafile` / `seafilehttp`）の表 `REMOTE_SCHEMES`（#1493）。パーサーの分岐・表示の書き出し・接続一覧の表示名・アドレスバーのスキーム補完の単一ソース |

---

## 設計意図とユースケース

ファイルマネージャーが扱うパスには複数の種類がある。

| 種類 | 例 |
|------|-----|
| Windows ローカルパス | `C:\Users\foo\Documents` |
| UNC パス | `\\server\share\folder` |
| ZIP アーカイブ内パス | `C:\archive.zip` の中の `folder/file.txt` |
| シェル仮想フォルダー | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| SharePoint Online URL | `https://contoso.sharepoint.com/sites/Team/Shared Documents/file.xlsx` |
| OneDrive Consumer URL | `https://onedrive.live.com/Documents/folder` |
| OneDrive Business URL | `https://contoso-my.sharepoint.com/personal/user/Documents/folder` |
| Dropbox URL | `https://www.dropbox.com/home/Work` |
| Google Drive / Box のフォルダー ID チェーン | `gdrive://root:Google%20Drive/abc123:Folder1` / `box://0:Box/12345:Folder1` |
| 接続型サーバー上のパス（SFTP / FTP / WebDAV / S3 / Seafile） | `sftp://alice@example.com:22/home/alice` / `s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports` |
| 検索結果ロケーション | `search://file:///C:/Users/foo?q=report` |
| タグの横断集約ロケーション | `tag://t1` |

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
    Box { segments: Vec<(String, String)> },
    Sftp { host: String, port: u16, user: String, path: String },
    Ftp { host: String, port: u16, user: String, path: String, secure: bool },
    WebDav { host: String, port: u16, user: String, path: String, secure: bool },
    S3 { host: String, port: u16, user: String, path: String, secure: bool },
    Seafile { host: String, port: u16, user: String, path: String, secure: bool },
    Search { base: Box<VirtualPath>, query: Box<SearchQuery> },
    TagQuery { id: String },
}
```

> `Archive.archive_path` は `Box<VirtualPath>` であり、物理アーカイブだけでなく
> アーカイブ内アーカイブ（ネスト）も表現できる。`Search.base` も同様に任意の
> `VirtualPath` を包むため、クラウドやアーカイブを起点にした検索も表現できる。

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

Windowsシェルネームスペース（仮想フォルダー）を格納する。  
以下のプレフィックスで始まる文字列が対象:

- `::{GUID}` 形式（例: PC フォルダー = `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}`）
- `shell:` スキーム（例: `shell:MyComputerFolder`）

`parent()` は、`\` 区切りの階層があれば（最後の `\` が先頭以外にあれば）その手前までの `Shell` を返し、
区切りが無ければ `None`（ナビゲーション階層の最上位）。`::{GUID}\サブ` のような階層はこの規則で上へ辿れる。

### `SharePoint { url }`

SharePoint Online のファイル/フォルダー URL を RFC 3986 準拠のパーセントエンコード済み形式で格納する。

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
OneDrive Consumer のドライブルートは `https://onedrive.live.com`（0 セグメント）で、`Documents` はその直下の普通のフォルダー（#2790）。ブラウザーの `?id=` を展開した `https://onedrive.live.com/personal/{cid}/…` 形は `personal/{cid}`（2 セグメント）までがドライブルート（FS 側の `url_prefix` 解決と同じ境界）。

### `GoogleDrive { segments }`

Google Drive のフォルダー階層を `(id, name)` のセグメント列で表す。  
Google Drive はパスではなくフォルダー ID でアイテムを特定するため、ID と表示名のペアを順に保持する。

- `segments` — ルートからの `(folder_id, display_name)` の並び（例: `[("root", "Google Drive"), ("abc123", "Folder1")]`）
- 正規 URL 表現は `gdrive://` スキームを用いる（後述）。

### `Dropbox { url }`

Dropbox のフォルダー/ファイル URL（`https://www.dropbox.com/home/...`）を格納する。

クエリ（`?role=…` / `?preview=…`）は Dropbox Web UI の表示切り替えであって場所を表さないため、
`from_string()` が**格納時に落とす**（#1788）。保持していた頃は名前の一部として読まれ、
`file_name()` が `Work?role=personal`、API パスが `/Work?role=personal` になり、`join()` は
クエリの後ろへ子を付け、`…/home?role=…` がルートと判定されなかった。落としてよい根拠は
Dropbox API に `path` 以外の居場所が無いこと（personal / work スペースの切り替えは
`Dropbox-API-Path-Root` ヘッダーの仕事で、本アプリは未実装）。

**このバリアントになるのは `/home` 配下と共有リンクだけ**（#1800 / #1806）。ルートの別綴り
（ホストのみ・末尾スラッシュ）は `…/home` へ潰し、それ以外の dropbox.com のページ
（`/login`・Paper の `/scl/pr/…` 等）はそもそも受けない——前方一致で受けていた頃は FS が
アカウントのルートを黙って列挙し、実機ではルートを開いたのと区別が付かなかった。

共有リンク（`/scl/fo/…`・`/scl/fi/…`・旧形式の `/sh/…`・`/s/…`）は**貼られた綴りのまま**格納する
（#1806）。`rlkey` はリンクの一部で、上のクエリ落としを通すとリンク自体が成立しなくなるため、
`/home` 配下とは正反対の扱いになる。この値は `is_opaque_sharing_location()` が真を返す
**不透明な locator** で、正規パスへの解決は FS 側（`resolve_sharing_url` →
`SharingUrlResolver`）が担う。

### `Box { segments }`

Box のフォルダー階層を `(id, name)` のセグメント列で表す。Google Drive と同じ ID ベース方式で、
ルートフォルダーの ID は `"0"`（Google Drive の `"root"` に相当）。

- `segments` — ルートからの `(folder_id, display_name)` の並び（例: `[("0", "Box"), ("12345", "Folder1")]`）
- 正規 URL 表現は `box://` スキームを用いる（後述）。
- 詳細は [Box 仕様](../specs/filesystem/box.md) を参照。

### `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`（接続型サーバー）

HTTP/OAuth ではなく接続プロファイル + 資格情報で認証するサーバー上のパス。5 バリアントは
`host` / `port` / `user` でサーバー identity を表し、`path` にサーバー上の絶対パス
（`/` 区切り、ルートは `/`、**デコード済み**）を持つという同じモデルを共有する。`S3` / `Seafile` も
`secure` を持つ（`Sftp` だけ持たない）。

| バリアント | スキーム | 既定ポート | 備考 |
|-----------|---------|-----------|------|
| `Sftp` | `sftp://` | 22 | SSH ベース (#539) |
| `Ftp { secure: false }` | `ftp://` | 21 | 平文 FTP (#871) |
| `Ftp { secure: true }` | `ftps://` | 21 | Explicit FTPS。証明書は指紋 TOFU |
| `WebDav { secure: false }` | `webdav://` | 80 | 平文 HTTP (#870) |
| `WebDav { secure: true }` | `davs://` | 443 | HTTPS。証明書は指紋 TOFU |
| `S3 { secure: true }` | `s3://` | 443 | HTTPS（#407）。**短い綴りが TLS 側**（FTP / WebDAV とは割り当てが逆。`s3://` は AWS のツール群で実サービスを指す綴りとして定着しているため） |
| `S3 { secure: false }` | `s3http://` | 80 | 平文 HTTP（開発用の MinIO など） |
| `Seafile { secure: true }` | `seafile://` | 443 | HTTPS（#2537）。S3 と同じく短い綴りが TLS 側 |
| `Seafile { secure: false }` | `seafilehttp://` | 80 | 平文 HTTP |

- パスワード / 秘密鍵パスフレーズは `VirtualPath` に持たせない。接続リポジトリ（DPAPI 暗号化）が保持する。
- `S3` の `user` はアクセスキー ID（非秘匿の識別子。同じエンドポイントを別アカウントで使い分けるため identity に含める）、
  `path` は **`/バケット名/キー`**（ルート `/` がバケット一覧。キー空間はフラットだが `delimiter=/` の共通プレフィックスを
  フォルダーとして見せる）。`Seafile` の `user` はログイン名（メールアドレス）、`path` は **`/<repo_id>/<ライブラリ内パス>`**
  （ルート `/` がライブラリ一覧。同名のライブラリが並びうるので名前でなく repo_id で識別する）。どちらもルートの直下
  （`/bucket` / `/repo_id`）は一覧の中の 1 項目であって、`is_root_location()` は真にならない。
- Nextcloud/ownCloud の `/remote.php/dav/files/USER` のような深いベースパスも、そのまま `path` に持つ。
- `parent()` はサーバールート `/`（`S3` ならバケット一覧、`Seafile` ならライブラリ一覧）で `None` を返す（それより上へは行けない）。
- 各プロトコルの FS 側の要件は [filesystem_requirements.md](../development/filesystem_requirements.md) を参照。

### `TagQuery { id }`

タグの横断集約ロケーション（#1318）。`id` は `TagId` の文字列（`t1` / `t2` …）で、正規 URL は `tag://{id}`。
そのタグが付いた**あらゆる場所の実体**を 1 つの一覧に並べる（ローカルとクラウドが混ざる）ので、通常の
「行ける場所」を表すパスとは違い、配下に降りる操作を持たない。

- `parent()` — ツリーの「タグ」セクション見出し `Physical("tag://")` を返す（ツリー階層と一致）。
- `join(child)` — 子を完全なロケーションとして `from_string(child)` で復元する（行の `item.path` が既に完全なロケーションのため）。
- `file_name()` — `None`。名前は改名で変わる別の属性で、URL が持つのは安定 ID だけなので、名前は FS の `get_display_name` が供給する。
- `tag://`（id が空）はこのバリアントにならない。あちらは `pinned://` と同じ `Physical` の疑似ルート（セクション見出し）。
- `address_bar_path()` もタグ名には置き換えず `tag://t1` を出す（改名で復元できなくなるため）。

### `Search { base, query }`

検索結果を 1 つのロケーションとして表す仮想パス (#482)。

- `base` — 検索を開始したフォルダー（任意の `VirtualPath`）。`parent()` はここへ戻る。
- `query` — 検索条件（`SearchQuery`）。名前（部分一致・ワイルドカードマスク・正規表現 `m/…/`、
  #2217 / #1444）`term` / 種類 `type` / 更新日時 `modified_since`・`modified_before` / サイズ `size` /
  属性 `attributes`（#1356）/ 内容の部分一致 `content` / 空フォルダー `empty_folders`（#941）/
  タグ `tags`（#1319）/ 起点 `roots`・除外 `exclude`・平坦化 `flatten`（下記）/ メタデータ条件 `metadata`
  （`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、#2572）を持つ。
- 走査の起点は既定では `base` 自身だが、`query.roots`（`in:`, #1400）があればそちらに差し替わる
  （ローカル基底のみ）。`base` は「上へ」の戻り先と「場所」列の基準として残る。除外パターン
  `query.exclude`（`exclude:`）も同じく走査の範囲を決める。
- `query.flatten`（URL `flatten=1`、#1424）は「サブフォルダーを含めて表示」の全件一致フラグ。
  条件が 1 つも無い検索は 0 件で終わる規約（`SearchQuery::is_empty`）の例外で、これだけで配下の
  全項目を返す。Omnibar のトークン文法は持たない。平坦化表示かの判定は
  `VirtualPath::is_flattened_search()` 1 本（メニューのチェックとトグルの向きが共有する）。
  正規 URL は他の検索と同じく `q=` を必ず持つ（`search://file:///C:/Users/foo?q=&flatten=1`）。
- 読み取り専用のビューであり、`join()` した子は `base` 配下の実体を指す。
- 正規 URL 表現は `search://` スキームを用いる（後述）。検索の実行側は
  [search_backends.md](../development/search_backends.md) を参照。

---

## `parser.rs` の文法定義

`VirtualPath::from_string(s)` は以下の優先順位で種別を判定する。  
正規 URL スキーム（`scheme://`）を最優先で判定し、続いて従来形式（ネイティブパス・実 https URL・`::{GUID}` 等）も受理する。後者は後方互換ではなくアドレスバー入力 UX のため。

```
入力文字列 s
  │
  ├─ starts_with("gdrive://")  → GoogleDrive
  ├─ starts_with("box://")     → Box（"/" 区切り、各セグメントは "id:name" または "id" のみ）
  │   （以下 seafile:// までの 9 本は REMOTE_SCHEMES 表を回す 1 分岐。`://` まで比較するので順序に依存しない。#1493）
  ├─ starts_with("sftp://")    → Sftp（[user@]host[:port][/path]、既定ポート 22）
  ├─ starts_with("ftps://")    → Ftp { secure: true }（既定ポート 21）
  ├─ starts_with("ftp://")     → Ftp { secure: false }（既定ポート 21）
  ├─ starts_with("davs://")    → WebDav { secure: true }（既定ポート 443）
  ├─ starts_with("webdav://")  → WebDav { secure: false }（既定ポート 80）
  ├─ starts_with("s3http://")  → S3 { secure: false }（既定ポート 80）
  ├─ starts_with("s3://")      → S3 { secure: true }（既定ポート 443）
  ├─ starts_with("seafilehttp://") → Seafile { secure: false }（既定ポート 80）
  ├─ starts_with("seafile://") → Seafile { secure: true }（既定ポート 443）
  ├─ starts_with("file://")    → Physical（/C:/.. → C:\.. / authority → \\..）
  ├─ starts_with("archive://") → Archive（"!/" で archive_path と internal_path に分割）
  ├─ starts_with("shell://")   → Shell（プレフィックス除去後の文字列が parsing name）
  ├─ starts_with("tag://") かつ id が非空 → TagQuery { id }（`tag://` だけは見出しで、末尾の Physical へ落ちる）
  ├─ starts_with("search://")  → Search（最初の "?" でクエリ境界、base は再帰的に from_string。
  │                                       base が空なら "base=" の退避形式を使う）
  │
  ├─ is_dropbox_sharing_url(s) → Dropbox（共有リンクは綴りのまま・#1806）
  │   （https://www.dropbox.com/{scl/fi|scl/fo|s|sh}/... 。rlkey はリンクの一部なので落とさない）
  ├─ dropbox_location_url(s) → Dropbox
  │   （https://www.dropbox.com/home[/...] とルートの別綴り（ホストのみ・末尾スラッシュ）だけ。
  │     /home 配下でも共有リンクでもない dropbox.com の URL（/login・Paper の /scl/pr/… 等）は
  │     受けず、末尾の Physical へ落ちる。ルーターでは `UnsupportedSchemeProvider` が止めて
  │     UnsupportedUrl になる。#1800 / #1302）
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
  ├─ starts_with("//") かつ starts_with("///") でない
  │   → Physical(s.replace("/", "\"))  ← UNC パス正規化
  │
  └─ その他
      → Physical(PathBuf::from(s))
```

### `box://` / `sftp://` 系 / `search://` の分解規則

| スキーム | 分解 |
|---------|------|
| `box://{id}:{name}/{id}:{name}/...` | `/` でセグメント分割し、`id:name`（`name` はパーセントデコード）または `id` のみとして解釈する。空（`box://`）はルート `[("0", "Box")]`。`:` を含まない後方互換形式では ID が `"0"` のときだけ表示名を `"Box"` に補う |
| `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` | 最初の `/` までを authority、以降を path とする。authority は**最後の** `@` で `user` を、**最後の** `:` で `port` を切る（最後の `@` で切るので `@` を含むユーザー名も通る。IPv6 の角括弧表記は非対応）。`user@` / `:port` / `/path` はいずれも省略可（省略時は空ユーザー・スキーム既定ポート・ルート `/`）。port が数値でなければ既定ポートに落とす。path の各セグメントはパーセントデコードして格納する |
| `search://{base}?q={term}[&type=..][&modified_since=..][&modified_before=..][&size=..][&attr=..][&content=..][&empty=folders][&tag=..][&in=..][&exclude=..][&flatten=1][&width=..…]` | **最初の** `?` をクエリ境界とし、base を再帰的に `from_string()` で復元する。キーは `q` / `type` / `modified_since` / `modified_before` / `size` / `attr` / `content` / `empty` / `tag` / `in` / `exclude` / `flatten`（`attr` / `tag` / `in` は同じキーを繰り返して AND / 複数起点を表す）と、メタデータ条件のキー（Omnibar のトークンと同名: `width` `height` `pages` `taken` `title` `artist` `album`、#2572）。それ以外のキーと不正な値（解釈できない日付など）は黙って捨てる（手打ち URL でも解決を止めない） |
| `search://?base={エンコード済み base}&q={term}[&...]` | base 自身がクエリを持つ場合の退避形式（#1026）。**位置指定の base が空のときだけ** `base=` を base として採用し、パーセントデコードしてから再帰的に `from_string()` で復元する。base が非空なら `base=` は未知キーとして捨てる（手打ち URL が乗っ取られない） |

> [!NOTE]
> base 自身がクエリを持つ場合、位置指定形式では生の `?` がクエリ境界と衝突して往復できない。
> 該当するのは SharePoint / OneDrive の共有リンク（正規化をスキップして `?e=xxxx` を保持する）、
> クエリを含んだまま格納された Dropbox URL、そして入れ子の `search://`（base が必ず `?q=` を含む）。
> `Search { base: SharePoint(".../:f:/s/Team/XXXX?e=abcd"), term: "report" }` を素直に並べると
> `search://https://.../XXXX?e=abcd?q=report` となり、base は `?e=abcd` 抜きで復元され、`e` が
> 未知キーとして捨てられて検索語まで失われていた（#1026）。現在は書き出し側が
> `base.to_canonical_url()` に `?` が含まれるときだけ base を丸ごとパーセントエンコードして
> `base=` へ退避するため、URL 中の生の `?` は境界の 1 個だけになる。base に `?` が無い通常の
> ケースは位置指定形式のまま（#482 当時の URL と一字一句同じ）で、保存済み URL もそのまま通る。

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

以下のパターンを共有リンクとして扱う:

`is_sharepoint_sharing_url()`（SharePoint / OneDrive）

- URL パスに `/:X:/s/` または `/:X:/g/` を含む（`X` はファイルタイプ識別子: `f`, `u`, `b`, `w`, `x`, `p`）
- ホストが `1drv.ms`（**部分文字列ではなくホストで判定する**——`1drv.ms` は項目名として実在しうる）

`is_dropbox_sharing_url()`（Dropbox, #1806）

- `https://www.dropbox.com` の**先頭セグメント**が `s`（旧形式ファイル）・`sh`（旧形式フォルダー）・
  `scl/fi`（ファイル）・`scl/fo`（フォルダー）のいずれか

この 2 つを `is_opaque_sharing_location()` が「バリアント持ち上げ」でまとめ、構造を読む動詞
（`parent()` / `join()` / `normalize()` / アドレスバー表示）は**その合流点 1 本だけ**を引く。
動詞ごとにサービス別の腕を書き写さないための入れ物（#1753 / #1796 / #1806）。

共有リンクは正規化処理をスキップして元の形式を保持する（理由は後述）。

---

## `url_normalizer.rs` の正規化ルール

### `normalize_https_url_for_input(url)` — 入力 URL 正規化

1. `https://` プレフィックスを分離
2. ホスト部はそのまま保持
3. パス部を `/` で分割し、各セグメントを decode → encode（冪等変換）
4. クエリ（`?` 以降）は変更せず保持
5. `#` はパス内のフォルダー名として扱い `%23` にエンコード（URL フラグメントと混同させない）

**冪等性の保証:**

```
"Shared Documents"      → "Shared%20Documents"
"Shared%20Documents"    → "Shared%20Documents"  （変わらない）
"Shared%2520Documents"  → "Shared%2520Documents"（二重エンコードは保持）
```

### `resolve_onedrive_id_query(url)` — ポータル URL の解決

OneDrive/SharePoint のブラウザー URL には `?id=` クエリが付くことがある:

```
https://onedrive.live.com/?id=%2FDocuments%2Ffolder
  → https://onedrive.live.com/Documents/folder

https://contoso-my.sharepoint.com/personal/user/Documents/?id=%2Fpersonal%2Fuser%2FDocuments%2Ffolder
  → https://contoso-my.sharepoint.com/personal/user/Documents/folder
```

`onedrive.live.com` の `?viewid=` パラメーターは Graph API アイテム ID として扱い、  
`https://onedrive.live.com/items/{viewid}` 形式に変換する。

### 共有リンク保護の理由

共有リンク（例: `https://contoso.sharepoint.com/:f:/s/Team/XXXXXX`）を  
通常の正規化サイクルに通すと、`:f:` が `%3Af%3A` にエンコードされる。  
次回 `from_string()` を呼んだとき `is_sharepoint_sharing_url()` の判定が失敗し、  
SharePoint URL として誤解釈される。これを防ぐため共有リンクは正規化をスキップする。

---

## `ops.rs` の主要操作仕様

`VirtualPathOps` トレイトが提供するメソッドは `parent` / `is_root_location` / `join` / `file_name` / `normalize` の 5 つ。

### `is_root_location() -> bool`

この場所自体が「ルート」か（＝項目として転送・改名の対象にできないか、#1164）。ドライブ／クラウドサービスの
ルート／セクション見出しは、その中身を持つ入れ物であって親の中の 1 項目ではないので真になる。
**`parent().is_none()` では代用できない**——GD / Box / Dropbox のルートはツリー階層に合わせて `cloud://` を
親として返すので、`parent()` の `None` はこれらを取りこぼす。判定の要点:

- `Physical` — 疑似ルート（`drives://` 等）・ドライブルート・UNC 共有ルート（WSL ディストロ含む）・サーバーだけの `\\HOST`。
- `GoogleDrive` / `Box` — **セグメント数ではなくルート ID（`root` / `0`）との一致**。一覧の項目パス（`gdrive://{id}`）を
  `from_string` で復元すると親チェーンを失い 1 セグメントになるので、段数で見ると全項目がルート扱いになる。
- `Dropbox` — `/home` または共有リンク（共有リンクは入れ物そのもの）。
- `SharePoint` / `OneDrive` / `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` — `parent().is_none()` に委譲する
  （`S3` のバケット、`Seafile` のライブラリは一覧の中の 1 項目なのでルートではない）。
- `Archive` / `Shell` / `Search` / `TagQuery` — 偽（アーカイブのルートは書庫ファイル自身＝親フォルダーの中の 1 項目）。

以下は `parent` / `join` / `file_name` / `normalize` の仕様。

### `parent() -> Option<VirtualPath>`

| パス | 戻り値 |
|------|--------|
| `Physical("C:\foo\bar")` | `Some(Physical("C:\foo"))` |
| `Physical("C:\")` | `Some(Physical("drives://"))` — 「ドライブ」セクションへ (#656) |
| `Physical(r"\\wsl.localhost\Ubuntu")` / `Physical(r"\\wsl$\Ubuntu")` | `Some(Physical("wsl://"))` — 「WSL」セクションへ (#658) |
| `Physical(r"\\server\share")`（WSL 以外の UNC 共有ルート） | `Some(Physical(r"\\server"))` — その共有を持つサーバーの共有一覧へ (#1489。#2107 では `None`) |
| `Physical(r"\\server")`（共有名の無いサーバー） | `Some(Shell("::{F02C1A0D-…}"))` — ツリー末尾の「ネットワーク」ノードへ (#1489) |
| `Physical("drives://" 等の疑似ルート)` | `None` — `://` 入り Physical に親はない |
| `Archive { internal: "folder/file.txt" }` | `Some(Archive { internal: "folder" })` |
| `Archive { internal: "folder" }` | `Some(Archive { internal: "" })` — アーカイブルートへ |
| `Archive { internal: "" }` | `Some(Physical("C:\"))` — 物理親フォルダーへ（`is_archive_root()` が真＝書庫 FS の天井で、ここだけ FS 境界を跨ぐ、#2174） |
| `Shell(...)`（`\` 区切りの階層あり） | `Some(Shell(最後の \ の手前まで))` |
| `Shell(...)`（区切りなし） | `None` — ナビゲーション最上位 |
| `SharePoint` / `OneDrive` / `Dropbox`（共有リンク） | `None` — 不透明な locator に上位階層は無い（#1796 / #1806） |
| `SharePoint { ライブラリルート }` | `None` |
| `OneDrive { Consumer の 0 セグメント（`/personal/{cid}` 形は 2 セグメント）以下 }` | `None`。ルート直下の親は `https://onedrive.live.com`（末尾 `/` なし, #2790） |
| `OneDrive { Business の 3 セグメント以下 }` | `None` |
| `GoogleDrive` / `Box`（2 セグメント以上） | 末尾セグメントを 1 つ落とした同バリアント |
| `GoogleDrive` / `Box`（ルート = 1 セグメント以下） | `Some(Physical("cloud://"))` — 「クラウドドライブ」セクションへ (#656) |
| `Dropbox { ".../home" }` | `Some(Physical("cloud://"))` — 同上 |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`（`path` が `/` または空） | `None` — サーバールート（`S3` はバケット一覧、`Seafile` はライブラリ一覧）に親はない |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`（それ以外） | 親ディレクトリを持つ同バリアント（`/foo` の親はルート `/`。`S3` の `/bucket`、`Seafile` の `/repo_id` の親もルート） |
| `Search { base }` | `Some(base)` — 検索を開始したフォルダーへ戻る |
| `TagQuery { .. }` | `Some(Physical("tag://"))` — 「タグ」セクション見出しへ |

URL バリアントの `parent()` は decode → セグメント除去 → encode のサイクルで URL を再構築する。
`Sftp` / `Ftp` / `WebDav` の `path` はデコード済みで保持するため、この再構築は不要（末尾 `/` を
落として最後の `/` で切るだけ）。

`Path::parent()` が `None` を返す絶対パス（＝ルート級）は 3 種に分かれる。WSL のディストリビューション
共有（`\\wsl.localhost\Ubuntu` 等）はツリーの「WSL」セクション配下に属するので、他の判定より手前で
拾って `wsl://` へ繋ぐ（判定は `virtual_path/wsl.rs` の `is_wsl_distro_root`。`\\wsl.localhost\` と
旧来の `\\wsl$\` の双方を大小無視で受理する）。それ以外の一般の UNC 共有ルート（`\\server\share`、
先頭コンポーネントが `Prefix::UNC` / `Prefix::VerbatimUNC`）の親はサーバー `\\server`（#1489）、
`\\server` の親はネットワークノード——`drives://` はドライブレターしか含まないため、共有ルートを
そこへ繋ぐと「偽の階層」ができてしまう（#2107 はこれを避けて親なしにしていた。#1489 でサーバーの
共有一覧が開けるようになり、本来の階層へ繋いだ）。`\\server` は std では `Prefix::UNC` にならず相対扱い
なので、判定は `virtual_path::unc_server_root` が持ち、`Path::parent()` より手前で捌く。ドライブルート
（`C:\`、`Prefix::Disk` / `Prefix::VerbatimDisk`）だけが従来どおり「ドライブ」セクション
（`drives://`）へ繋がる。

### `join(child: &str) -> Option<VirtualPath>`

`child` はデコード済みファイル名（例: `"Shared Documents"`）を受け取る。

**配下を持たない場所では `None`**（#1808）。当てはまるのは不透明な共有リンク
（`is_opaque_sharing_location()`）で、`parent()` が `None` を返すのと対（#1796）。

| パス | 処理 |
|------|------|
| `Physical` | `path.join(child)` |
| `Archive` | `internal_path.join(child)` |
| `Shell` | `format!("{}\\{}", s, child)` |
| `SharePoint` / `OneDrive` / `Dropbox`（共有リンク） | `None` — 不透明な locator に配下は無い（#1808 / #1806） |
| `SharePoint` / `OneDrive` / `Dropbox` | `child` をエンコードして本体へ足し、クエリを末尾へ付け直す（#1795） |
| `GoogleDrive` / `Box` | `(child, "")` をセグメント末尾に push。この経路の `child` は**表示名ではなく file_id**（表示名付きで辿るには `google_drive_child()` / `box_child()` / `id_based_child()` を使う） |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | `path` の末尾 `/` を落として `"{base}/{child}"`。`path` はデコード済みで保持するためエンコードしない（ルート直下の子は `S3` ならバケット、`Seafile` ならライブラリ） |
| `Search` | `base.join(child)` — 基点の直下に置く（`parent()` が基点を返すのと対）。**検索結果の行の所在はここでは組めない**（行は基点より深い階層や別起点の下にある）ので、行からは `child_for_listing_item` / `child_location_of` で組む |
| `TagQuery` | `from_string(child)` — 配下を持たず、子は完全なロケーションとして復元する |

### `file_name() -> Option<String>`

| パス | 戻り値 |
|------|--------|
| `Physical("C:\foo\bar.txt")` | `Some("bar.txt")` |
| `Physical(r"\\wsl.localhost\Ubuntu")` | `Some("Ubuntu")` — UNC 共有ルートは `Path::file_name()` が `None` なので、WSL のみディストリビューション名へフォールバックする (#658) |
| `Physical("C:\")` / `Physical(r"\\server\share")` | `None` — ルートに名前は無い。消費側（パンくず・タブ名等）は `address_bar_path()` へフォールバックする (#2107) |
| `Archive { internal: "" }` | アーカイブファイル名（例: `"archive.zip"`） |
| `Archive { internal: "folder/file.txt" }` | `Some("file.txt")` |
| `Shell("::{GUID}")` | 最後の `\` 以降を簡易的な表示名として返す（区切りが無ければ parsing name 全体）。正確な仮想フォルダー名は別途シェル API で取得する |
| `SharePoint { url }` | URL 末尾セグメントをデコードした文字列 |
| `OneDrive { url }` | URL 末尾セグメントをデコードした文字列 |
| `Dropbox { ".../home" }` | `Some("Dropbox")`。それ以外は URL 末尾セグメントをデコードした文字列 |
| `GoogleDrive` / `Box` | 末尾セグメントの表示名。表示名が空ならルート ID（`"root"` / `"0"`）をサービス名（`"Google Drive"` / `"Box"`）に、それ以外の ID はそのまま返す |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | `path` の末尾セグメント。サーバールート `/` ではホスト名（タブ名等に使う）。`Seafile` のライブラリ直下の名前は repo_id で、表示名は FS の `get_display_name` が担う |
| `Search { query }` | 検索条件の Omnibar 表記（`query.to_omnibar_text()`）。検索語なしの条件（`type:image` 等）でも名前が空にならない |
| `TagQuery` | `None` — タグ名は改名で変わる別の属性で、URL からは導けない（FS の `get_display_name`、無ければ `address_bar_path()`） |

### `normalize() -> VirtualPath`

| パス | 処理 |
|------|------|
| `Physical` | `.` / `..` セグメントを解決し、ドライブ相対パス（`X:` / `X:foo`）を `X:\` 基準へ揃える（`normalize_path_buf()`） |
| `Archive` | `archive_path` と `internal_path` の両方を正規化 |
| `Shell` | クローンのみ（変更なし） |
| `SharePoint` / `OneDrive` | 共有リンク → スキップ / 通常 URL → `normalize_https_url_for_input()` |
| `GoogleDrive` / `Dropbox` / `Box` | クローンのみ（変更なし。Dropbox の共有リンクもここで恒等） |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | `path` の `.` / `..` を `normalize_url_path()` で解決し、先頭 `/` を復元する（ナビゲーションの `..` のためで、S3 のキーそのものの正規化ではない） |
| `Search` | `base` を再帰的に正規化する（`query` はそのまま） |
| `TagQuery` | クローンのみ（`id` は解決対象を持たない不透明な ID） |

---

## 表示形式

`VirtualPathDisplay` トレイトが 2 種類の文字列形式を提供する。

### `to_canonical_url()` — 永続化・シリアライズ用（正規 URL）

すべてのバリアントを `scheme://path` 形式で表現する。履歴・登録フォルダー・タブ・ペインパスの保存に使う。

| パス | 出力例 |
|------|--------|
| `Physical`（ドライブ） | `file:///C:/Users/foo` |
| `Physical`（UNC） | `file://server/share/folder` |
| `Physical`（疑似ルート） | `drives://` — `://` を含む Physical は `file://` 化せずそのまま返す（履歴の往復のため） |
| `Archive` | `archive:///C:/data.zip!/folder/file.txt`（jar 風 `!/` 区切り、ルートは末尾 `!/`） |
| `Shell` | `shell://::{20D04FE0-3AEA-1069-A2D8-08002B30309D}` |
| `SharePoint` | `https://contoso.sharepoint.com/sites/Team/Shared%20Documents` |
| `OneDrive` | `https://onedrive.live.com/Documents/folder` |
| `Dropbox` | `https://www.dropbox.com/home/Work` |
| `GoogleDrive` | `gdrive://root:Google%20Drive/abc123:Folder1` |
| `Box` | `box://0:Box/12345:Folder1` |
| `Sftp` | `sftp://alice@example.com:22/home/alice` |
| `Ftp` | `ftp://alice@example.com:21/pub`（`secure: true` なら `ftps://...`） |
| `WebDav` | `davs://alice@cloud.example.com:443/remote.php/dav/files/alice`（`secure: false` なら `webdav://...`） |
| `S3` | `s3://AKIAEXAMPLE@s3.ap-northeast-1.amazonaws.com:443/my-bucket/reports`（`secure: false` なら `s3http://...`） |
| `Seafile` | `seafile://alice@example.com@seafile.example.com:443/{repo_id}/docs`（`secure: false` なら `seafilehttp://...`。`user` の `@` は生のまま書く——parser が最後の `@` で分けるので往復する） |
| `TagQuery` | `tag://t1` |
| `Search` | `search://file:///C:/Users/foo?q=report&type=pdf`（base 自身がクエリを持つときのみ `search://?base=https%3A%2F%2F...%3Fe%3Dabcd&q=report`） |

- `file://` のローカルパスはセパレータを `/` に変換するのみで、パーセントエンコードは行わない（`from_string()` 側はプレフィックス除去とセパレータ復元で逆変換するため、エンコードなしでも往復が保証される）。
- SharePoint / OneDrive / Dropbox は `https://`（https も正当なスキーム）であり、現状の URL をそのまま正規形とする。3 者とも `from_string()` がパスセグメントを decode→encode の冪等変換にかけて格納するため（共有リンクは除く）、**エンコード済み・未エンコードのどちらを打っても同じ値**へ落ちる。表示側（`address_bar_path()`）がデコードした綴りを出す以上、この正規化と対でないと同じ場所が別物になる（#1779）。
- `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` は `path` の各セグメントをパーセントエンコードし、ポートは既定値でも省略せず常に出力する。ユーザーが空のとき（ユーザー名を書かない入口。匿名を意味しない。匿名 FTP は `anonymous@` を持ち、匿名 WebDAV は資格情報を持たない接続として空になる）は 5 者とも `user@` を省く（`sftp://example.com:22/`）。`from_string()` は `user@` の有無どちらも受理するため往復は保たれる。`Sftp` だけは以前 `@` を残しており（`sftp://@example.com:22/`）、正規 URL を文字列キーにする永続データは config の v1→v2 migration で書き換える（#1232。[config_migration.md](../development/config_migration.md)）。
- `Search` は未指定のフィルターをキーごと省く。条件が `term` だけなら #482 当時の URL と一字一句同じになり、保存済みの `search://` がそのまま通る。base の正規 URL が `?` を含むときだけ `base=` への退避形式に切り替える（#1026。上記の NOTE）。
- `Search` の検索起点（`in:`, #1400）は起点ごとに `&in=` を繰り返し、除外パターン（`exclude:`）は 1 つの `&exclude=` にまとめる（`search://file:///C:/work?q=report&in=src&in=D%3A%5Cdata&exclude=node_modules%2F`）。`in=` の値は読み込み時に `;` でも割る（Omnibar の `in:a;b` と同じ読み方）ので、`;` を名前に含む起点は表せない。読めない `exclude=`（途中に区切りを含む等）は捨てる。起点は URL に**書いたままの綴り**で持ち、相対パスの解決は検索の実行時に base から行う。
- `Search` の `query` は `Box<SearchQuery>`。条件のフィールドが増えても `VirtualPath` 全体の大きさを押し上げないため（#1400 で 216 バイトに達し、`VirtualPath` を素で持つ enum が `large_enum_variant` に掛かった）。
- `to_canonical_url()` → `from_string()` の往復変換で元と同じ `VirtualPath` が復元できることが保証される。

### `address_bar_path()` — アドレスバー表示用

ユーザーに見せる人間可読形式。ローカル系はネイティブ表記、リモートは実 URL を返す。

| パス | 出力例 |
|------|--------|
| `Physical` | `C:\Users\foo`（ネイティブ。ドライブルート `C:\` は末尾 `\` 保持） |
| `Physical`（疑似ルート） | `OneDrive` / `SharePoint` / `Pinned` / `Drives` / `Cloud Drives` — 生の `onedrive-root://` 等を出さずフレンドリ名にする。domain からは section_spec レジストリを参照できないため英語フォールバックのみ返し、presentation 層がローカライズ名で上書きする (#664) |
| `Archive` | `C:\data.zip\folder\file.txt`（ネイティブ連結） |
| `Shell` | `::{20D04FE0-3AEA-1069-A2D8-08002B30309D}`（parsing name そのまま） |
| `SharePoint` / `OneDrive` | `https://...`（パスセグメントをデコードした実 URL） |
| `Dropbox` | `https://www.dropbox.com/home/My Work`（パスセグメントをデコードした実 URL。クエリ `?role=…` / `?preview=…` は**格納時に落としてある**ので表示にも出ない（#1788）。名前の中の `%` / `/` / `?` は構造の区切りに化けるため `%25` / `%2F` / `%3F` のまま残す。#1779） |
| `GoogleDrive` | `Google Drive/Folder1`（パンくず名） |
| `Box` | `Box/Folder1`（パンくず名） |
| `Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile` | `sftp://alice@example.com:22/home/alice`（`path` はデコード済みなのでそのまま。ユーザーが空なら `user@` を省く） |
| `TagQuery` | 正規 URL と同じ `tag://t1`（タグ名へは置き換えない。名前は改名で変わり、`from_string` で戻せなくなるため。名前で見せるのはタブ名とツリー） |
| `Search` | 正規 URL と同じ `search://...`。アドレスバーで Enter すると `from_string()` が同じ検索を復元する（base 自身がクエリを持つ共有リンク等では退避形式のため base がパーセントエンコードされて見える。#1026） |

```
正規形:        https://contoso.sharepoint.com/Shared%20Documents/Reports
address_bar(): https://contoso.sharepoint.com/Shared Documents/Reports
```
