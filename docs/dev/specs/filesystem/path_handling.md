# パス文字列の扱い

NextFiler におけるパス文字列の表現・正規化・操作ルールの仕様。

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
    Box { segments: Vec<(String, String)> },        // Box（(folder_id, 表示名) のチェーン。ルート id は "0"）
    Sftp { host, port, user, path },                // SFTP サーバー上の絶対パス（#539）
    Ftp { host, port, user, path, secure },         // FTP / FTPS（secure で分岐、#871）
    WebDav { host, port, user, path, secure },      // WebDAV（secure で davs:// / webdav:// を分岐、#870）
    S3 { host, port, user, path, secure },          // S3 / S3 互換（secure で s3:// / s3http:// を分岐、#407）
    Seafile { host, port, user, path, secure },     // Seafile（secure で seafile:// / seafilehttp:// を分岐、#2537）
    Search { base: Box<VirtualPath>, query },       // 検索結果ロケーション（#482）
    TagQuery { id: String },                        // タグの横断集約ロケーション（#1318）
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
- ローカルのファイル名は大文字小文字を区別せずに比較する（Issue #101 / #970。§4.2）。

### 2.2 Archive（圧縮ファイル内パス）

```text
archive_path: C:\data.zip
internal_path: images\pic.jpg
```

- `to_canonical_url()` は `archive:///C:/data.zip!/images/pic.jpg`、`address_bar_path()` は `C:\data.zip\images\pic.jpg` を返す。
- アーカイブルート（`internal_path` が空）の親は、アーカイブファイルのあるフォルダー（`Physical`）になる。
- 生成は、一覧から侵入する経路が `VirtualPath::enter_archive()`、argv / IPC のような外部入口が `from_physical_resolving_archives()`（§3.3）。どちらも同じ形を作る。

### 2.3 Shell（シェルネームスペース）

Windows シェルの仮想フォルダーを CLSID またはシェルパス文字列で表現する。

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

**判定条件**: `https://` で始まり `.sharepoint.com` を含む。ただし判定は OneDrive が先（§3.1）なので、`-my.sharepoint.com` は OneDrive for Business になる。`-my.sharepoint.com` でも `/sites/` か `/teams/` を含むものは OneDrive にならず、SharePoint 側で受ける（§2.5）。

**内部分解**: `parse_sharepoint_url_parts()` でオンデマンドに `(site_url, library_name, item_segments)` に分割する。戻り値は `Option<(String, String, Vec<String>)>`。

```text
site_url:       "contoso.sharepoint.com/sites/Team"
library:        "Shared Documents"        (URLデコード済み)
item_segments:  ["Reports", "Q1.xlsx"]    (URLデコード済み、1 セグメント 1 要素 — #1794)
```

アイテム側を `/` 連結の 1 本の文字列にすると、名前に含まれる `/`（`a%2Fb`）が階層に化けるので、ドメインではセグメント列のまま持つ。`/` 連結の `item_path` が要るのは FS 境界だけで、`join_sharepoint_item_path()` / `split_sharepoint_item_path()` を通す。

### 2.5 OneDrive（OneDrive Consumer / Business）

`https://` URL をパーセントエンコードした形式で格納する。

| 種別 | ホスト例 |
| ---- | -------- |
| Consumer | `onedrive.live.com` |
| 短縮共有リンク | `1drv.ms` |
| Business | `contoso-my.sharepoint.com` (`/sites/` `/teams/` を含まないもの) |

判定は OneDrive が先で（§3.1）、`-my.sharepoint.com` を含んでいても `/sites/` か `/teams/` を含む URL は OneDrive ではなく SharePoint 側になる。

OneDrive Business のパス構造:

```text
https://contoso-my.sharepoint.com/personal/user_contoso_com/Documents/Folder
segments: ["personal", "user_contoso_com", "Documents", "Folder"]
```

`segments.len() <= 3`（Documents フォルダーまで）がルートとなり、それ以上は `parent()` が `None` を返す。

#### SharePoint / OneDrive はクエリを持ちうる（#1795）

Dropbox（§2.7）と違い、`SharePoint { url }` / `OneDrive { url }` は**クエリを持ったまま格納される**
——共有リンクは**トークンをクエリに持ち**（`/:f:/s/…?e=…`・`1drv.ms/f/s!…?e=…`）、Graph の
`GET /shares/{id}` が URL 全体を base64 したものを取るため、落とすとリンクを解決できなくなる。
クエリが残るのは次の 3 経路（他はライブラリ再構築 §7 や `resolve_onedrive_id_query()` §4.7 の
過程で落ちる）:

| 経路 | 例 |
| ---- | -- |
| 共有リンク | `https://contoso.sharepoint.com/:f:/s/Team/Ec12345?e=abcd` |
| OneDrive 個人用サイト | `https://contoso-my.sharepoint.com/personal/u/Documents/My%20Work?role=personal` |
| サイト直下（ライブラリ名なし） | `https://contoso.sharepoint.com/sites/Team?x=1` |

代わりに、**クエリは場所の接尾辞であって最終セグメントの一部ではない**という不変条件を置く。
パスとして読む操作は `split_https_url_query()`（§4.4）で本体とクエリに割り、`file_name()` は
本体の最終セグメント、`join()` は本体へ足してクエリを付け直す。素で `rsplit('/')` / 連結すると
タブ・パンくずに `Ec12345?e=abcd` が出て、`join()` が `…?e=abcd/a.txt` という**クエリの後ろに
子が付いた** URL を作る（#1795）。

同じ不変条件は **FS 境界パス**（§6.1 の `join_child()` / `split_child()`）にも要る。ドメインの
`join()` を直しても、境界での連結は `VirtualPath` を通らない別の関数なので取り残される
（#1804）。

> [!IMPORTANT]
> **この不変条件は `normalize()` がクエリを落とすことと両立する。** `normalize()` は「同じ場所か」の
> 判定キー（#1712）なので、**非トークンのクエリ（`?role=` / `?x=`）はそこで落ちる**——
> `…/My Work?role=personal` と `…/My Work` は同じ場所であり、残すと同じフォルダーが 2 枚のタブに
> 分かれる。**共有リンクのトークンは落ちない**（`normalize()` の共有リンクガードが素通しする）。
>
> `join()` の結果はナビゲーションで必ず `PathResolver::normalize()` を通るため、そこまで通した
> 形を `path_resolver.rs` のテストが対で縛っている。#1795 以前はこの境界で**子ごと消えていた**
> ——`…/My Work?role=personal` + `a.txt` が `…/My Work` になり、元居たフォルダー自身へ戻っていた。

### 2.6 GoogleDrive / Box（ID ベースのクラウド）

フォルダーをパスではなく不透明な ID で特定するサービス。ルートからの `(id, 表示名)` を順に保持する。

| バリアント | 正規 URL | ルート ID | 詳細 |
| ---------- | -------- | --------- | ---- |
| `GoogleDrive` | `gdrive://root:Google%20Drive/abc123:Folder1` | `"root"` | [Google Drive 仕様](google_drive.md) |
| `Box` | `box://0:Box/12345:Folder1` | `"0"` | [Box 仕様](box.md) |

- `segments` の表示名はデコード済みで保持し、正規 URL に書き出すときだけパーセントエンコードする。
  `:` を含まない `{id}` のみの形式も後方互換で受理する。
- 等価比較（`PartialEq`）は **ID チェーンのみ**で行い、表示名は無視する。
- `is_id_based()` が真になるバリアントで、FS 境界へは末尾セグメントの ID を渡す。

### 2.7 Dropbox

Dropbox の Web URL（`https://www.dropbox.com/home/...`）をパーセントエンコードした形式で格納する
（SharePoint / OneDrive と同じ扱い。#1779）。ルートは `https://www.dropbox.com/home` で、その親は
「クラウドドライブ」セクション（`cloud://`）になる。**クエリ（`?role=…` / `?preview=…`）は
格納時に落とす**ので、`/home` 配下の `Dropbox { url }` はクエリを持たない（#1788）。
**共有リンク**（`/scl/fo/…`・`/scl/fi/…`・`/sh/…`・`/s/…`）は #1806 以降 `Dropbox` として**貼られた綴りのまま**
格納する（`rlkey` はリンクの一部なのでクエリを落とさない。判定は `is_dropbox_sharing_url()`）。
**共有リンク以外で `/home` 配下でない dropbox.com の URL はこのバリアントにならない**——ルートの別綴り
（ホストのみ・末尾スラッシュ）だけがルートへ潰され、残りは `Physical` として `UnsupportedUrl` になる
（#1800）。詳細は [Dropbox 仕様](dropbox.md)。

### 2.8 Sftp / Ftp / WebDav / S3 / Seafile（接続型サーバー）

OAuth ではなく接続プロファイル + 資格情報（DPAPI 暗号化して保存）で認証するサーバー。5 バリアントは
`host` / `port` / `user` でサーバー identity を表し、`path` に**サーバー上の絶対パス**
（`/` 区切り、ルートは `/`、**デコード済み**で保持）を持つ同じモデルを共有する。`is_connection()` が
この 5 バリアントで真になる。

| バリアント | スキーム | 既定ポート |
| ---------- | -------- | ---------- |
| `Sftp` | `sftp://` | 22 |
| `Ftp { secure: false }` / `{ secure: true }` | `ftp://` / `ftps://` | 21 |
| `WebDav { secure: false }` / `{ secure: true }` | `webdav://` / `davs://` | 80 / 443 |
| `S3 { secure: false }` / `{ secure: true }` | `s3http://` / `s3://` | 80 / 443 |
| `Seafile { secure: false }` / `{ secure: true }` | `seafilehttp://` / `seafile://` | 80 / 443 |

- **S3 / Seafile は `secure` の割り当てが FTP / WebDAV と逆**——短い綴り（`s3://` / `seafile://`）が HTTPS、`http` を足した綴りが平文 HTTP。
  FTP / WebDAV は短い綴り（`ftp://` / `webdav://`）が平文で、TLS 側が別綴り（`ftps://` / `davs://`）。
- `S3` の `user` はアクセスキー ID、`path` は `/バケット名/キー`（ルート `/` がバケット一覧）。`Seafile` の `user` はログイン名（メールアドレス）、`path` は `/<repo_id>/<ライブラリ内パス>`（ルート `/` がライブラリ一覧）。詳細は [virtual_path.md](../../architecture/virtual_path.md)。

- パスワード・秘密鍵パスフレーズは `VirtualPath` に含めない（正規 URL にも出さない）。
- `ftps://` / `davs://` のサーバー証明書は指紋 TOFU（`infrastructure::cert_tofu`）で検証する。
- Nextcloud/ownCloud の `/remote.php/dav/files/USER` のような深いベースパスも、そのまま `path` に持つ。
- 各プロトコルの FS 側要件は [filesystem_requirements.md](../../development/filesystem_requirements.md)。

### 2.9 Search（検索結果ロケーション）

検索結果を 1 つのロケーションとして表す (#482)。`base`（検索を開始したフォルダー。任意の
`VirtualPath`）と `query`（`SearchQuery`）を持つ。

```text
search://file:///C:/Users/foo?q=report&type=pdf&modified_since=2026-01-01&content=VirtualPath
```

- 条件は名前（部分一致・ワイルドカードマスク・正規表現 `m/…/`、#2217 / #1444）`q` / 種類 `type` / 更新日時
  `modified_since` / 内容の部分一致 `content` の 4 つ。
  Omnibar のトークン文法（`report type:pdf after:2026-01-01 content:VirtualPath`）と相互変換できる。
- `flatten=1`（#1424）は「サブフォルダーを含めて表示」の全件一致フラグで、URL にだけ現れる
  （Omnibar のトークンは無い）。`search://file:///C:/Users/foo?q=&flatten=1`（正規形。`q=` を
  省いた `?flatten=1` も読める）は配下の全項目を返す。値が `1` 以外なら未指定と同じ。
- 読み取り専用のビュー。`parent()` は `base` へ戻り、`join()` した子は `base` 配下の実体を指す。
- base の正規 URL 自身が `?` を含むとき（`?e=xxxx` を保持する SharePoint / OneDrive の共有リンク、
  入れ子の `search://`）だけ、base を丸ごとパーセントエンコードして `base=` キーへ退避する
  （#1026）。生の `?` がクエリ境界と衝突して往復が壊れるのを防ぐため。Dropbox はクエリを
  格納時に落とすようになったので（#1788）この形の実例ではなくなった。

  ```text
  search://?base=https%3A%2F%2Fcontoso.sharepoint.com%2F%3Af%3A%2Fs%2FTeam%2FXXXX%3Fe%3Dabcd&q=report
  ```

  復元側は**位置指定の base が空のときだけ** `base=` を base として採用する（非空なら未知キーとして
  捨てる）ため、`search://file:///C:/foo?base=x&q=a` のような手打ち URL が乗っ取られることはない。
- 検索の実行側は [search_backends.md](../../development/search_backends.md)。

---

## 3. パスの生成

### 3.1 ユーザー入力からの生成 — `from_string()`

アドレスバーへの入力など、文字列からの生成には `VirtualPath::from_string()` を使う。判定の優先順位は以下の通り:

1. 正規 URL スキーム → `gdrive://` / `box://` / `sftp://` / `ftps://` / `ftp://` / `davs://` / `webdav://` /
   `s3http://` / `s3://` / `seafilehttp://` / `seafile://` / `file://` / `archive://` / `shell://` /
   `tag://`（id が非空のときだけ `TagQuery`。`tag://` だけは「タグ」セクション見出しで `Physical` へ落ちる）/
   `search://` を最優先で判定
2. Dropbox → 共有リンク（`is_dropbox_sharing_url()`）は綴りのまま、`/home` 配下とルートの別綴り（ホストのみ・末尾スラッシュ）は `dropbox_location_url()` を通して `Dropbox`。それ以外の dropbox.com の URL は受けず、後続の判定を経て `Physical` に落ちる
3. `::{` または `shell:` で始まる → `Shell`
4. OneDrive URL に該当 → `OneDrive`
5. SharePoint URL に該当 → `SharePoint`
6. それ以外（ネイティブパス・UNC 等） → `Physical`

`from_string()` は `shell:` の別名を**そのまま** `Shell` にする。実際に開く場所への揃えは遷移の合流点
（`Navigator::prepare_set_path` / `set_path`。内部の `resolve_location`）が行う:

- 実フォルダーへ解決する場所（`shell:Downloads` 等）は `Physical` へ正規化する（#2299）。
- 名前空間の場所を指す別名（`shell:RecycleBinFolder` / `shell:MyComputerFolder` 等）は、シェルが返す
  `::{CLSID}` 形の解析名の `Shell` へ揃える（#2416）。ごみ箱の文脈（復元・ごみ箱内の削除・ごみ箱基点の
  検索）は解析名で判定するため、別名のままでは一覧が同じでも効かない。
- `shell:Desktop` のような名前空間のルートは実パスを返すが、どちらの対象にもならず `Shell` のまま開く。
- 戻る・進む・履歴ジャンプ・再読込は正規化しない（履歴の値と現在地を一致させるため）。別名を受けた新規
  タブ（argv 等）の初回列挙が失敗すると現在地と履歴が別名のまま残り、その後の再読込は別名のまま開く。

正規 URL スキーム（`scheme://`）と従来形式（ネイティブパス `C:\...`、実 https URL、`::{GUID}`）の双方を受理する。後者は後方互換ではなくアドレスバー入力 UX のため。OneDrive / SharePoint / Dropbox の URL は、エンコード済み・未エンコードのどちらの入力も受け付ける（`normalize_https_url_for_input()` で冪等正規化。共有リンクは除く）。3 者とも `address_bar_path()` がデコード済みの綴りを出すため、**アドレスバーの表示値をそのまま打ち直しても同じ値へ戻る**（#1779。表示と入力は対で塞ぐ）。

スキーム別の分解規則:

| スキーム | 分解 |
| -------- | ---- |
| `gdrive://` / `box://` | `/` でセグメント分割し、各セグメントを `id:name`（`name` はパーセントデコード）または `id` のみとして解釈する。空（`gdrive://` / `box://`）はルート扱い |
| `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` | 最初の `/` までを authority、以降を path とする。authority は**最後の** `@` で `user`、**最後の** `:` で `port` を切る（最後の `@` で切るので、メールアドレス形のユーザー名のように `@` を含むユーザー名も通る。IPv6 角括弧表記は非対応）。`user@` / `:port` / `/path` はすべて省略可（省略時は空ユーザー・スキーム既定ポート・ルート `/`）。path の各セグメントはパーセントデコードして格納する |
| `search://` | **最初の** `?` をクエリ境界とし、base を再帰的に `from_string()` で復元する。未知のキーと不正な値は黙って捨てる（手打ち URL でも解決を止めない）。境界より前が空（`search://?...`）のときだけ `base=` キーの値をパーセントデコードして base とする（§2.9 の退避形式、#1026） |

> [!NOTE]
> `search://` の base を最初の `?` までとして切り出す規則は、**base 自身がクエリを持つ場合**に衝突する。
> 該当するのは SharePoint / OneDrive の共有リンク（正規化をスキップして `?e=xxxx` を保持する）、
> クエリを含んだまま格納された Dropbox URL、入れ子の `search://`。例えば
> `Search { base: SharePoint(".../:f:/s/Team/XXXX?e=abcd"), term: "report" }` を素直に並べた
> `search://https://.../XXXX?e=abcd?q=report` からは、base が `?e=abcd` 抜きで復元され、`e` が
> 未知キーとして捨てられて検索語まで失われていた（#1026）。現在は書き出し側がこのケースだけ
> base を `base=` へエンコードして退避するため往復できる。base に `?` が無い通常のケースは
> 従来の位置指定形式のままで、保存済み URL もそのまま通る。

### 3.2 コード内での直接生成

| ファクトリ | 用途 |
| ---------- | ---- |
| `VirtualPath::from_physical(path)` | `PathBuf` から生成 |
| `VirtualPath::from_archive(archive, internal)` | 圧縮ファイル内パスを生成 |
| `VirtualPath::from_physical_resolving_archives(path, is_archive_file)` | 物理パスに含まれるアーカイブ成分を解決して生成（§3.3） |
| `VirtualPath::from_physical_entering_archives(path, is_archive_file)` | 同上＋末尾のアーカイブファイルはその中身ルートへ入る（§3.3） |
| `VirtualPath::from_shell(parsing_name)` | シェルパスを生成 |

### 3.3 物理パスからのアーカイブ成分の解決 — `from_physical_resolving_archives()` (Issue #1199)

`C:\work\src.zip\Report.txt` のように**アーカイブファイルの先にコンポーネントが続く**物理パスを `Archive` へ組み立てる。

```text
C:\work\src.zip\Report.txt            →  Archive { Physical(C:\work\src.zip), "Report.txt" }
C:\work\outer.zip\dir\inner.zip\foo   →  Archive { Archive { Physical(C:\work\outer.zip), "dir\inner.zip" }, "foo" }
C:\work\src.zip                       →  Physical(C:\work\src.zip)（分割しない）
```

一覧から Enter で入る経路は `VirtualPath::enter_archive()` を通るので `Archive` になるが、**外から来たパスはこの関数を通さないと `Physical` のまま `LocalFileSystem` へ落ちる**（アーカイブファイルをディレクトリとして列挙し `ERROR_DIRECTORY_INVALID` で失敗する）。現在の入口は argv / シングルインスタンス IPC（`single_instance` の `virtual_path_from_arg()`）。ネスト（§2.2、#526 / #1094）も同じ規則で多段に組み立て、`archive://` の解析結果と一致する形になる。

- **末尾コンポーネントがアーカイブの場合は分割しない。** 「アーカイブファイルという 1 項目」を指しているので、`ShowItems` が親フォルダーを開いてそれを選択する従来の扱いが正しい。
  - 末尾も「場所」として扱う入口には変種 **`from_physical_entering_archives()`**（#1212）を使う。アドレスバーの編集初期値は `address_bar_path()` のネイティブ表記で、アーカイブのルートを表示中は**アーカイブファイル自身のパス**（`C:\work\src.zip`）になる。Enter 側（`KeyboardHandler::handle_return_key`）はこちらを通し、その中身ルート `Archive { Physical(...), "" }` へ入る（`archive://` ルート URL の解析結果と同形）。判定規則は共通で、末尾の扱いだけが違う。
  - **「その場所へ行く」入口はすべてこちらを通す。** アドレスバー Enter に加えて移動先（Goto）ダイアログ（`KeyboardHandler::open_goto`、#1217。要求を出すのは `request_goto_dialog` で、開くのは投函後の配送先, #1940）も対象で、両者は `KeyboardHandler::resolve_native_archive_path()` を共有する。Goto は初期値が `to_input_default()` の正規 `archive://` URL なので穴が開くのは**手入力時だけ**だった。クラウド表示パスの逆解決（`Physical` にならない）は素通りし、相対パス入力を現在パスへ `join` した結果も同じ解決を通る。
- `is_archive_file` は「その候補が**実体としてアーカイブファイル**か」の判定を呼び出し側から注入する（本番は `FileSystemRouter::is_archive_file`。物理は `local_fs`、アーカイブ内は親アーカイブのエントリ種別を引く）。**拡張子だけで判定してはいけない。**
  - 物理側: `foo.zip` という名前の**ディレクトリ**は作れる。
  - アーカイブ内側: ZIP の中に `assets.zip/` という**ディレクトリ**があり得る。
  - どちらも一覧経路は「ディレクトリ判定 → 拡張子」の順で見る（`local_filesystem` / `ArchiveFileSystem`）ので、ここで拡張子を先に見ると**一覧では開けるパスが argv からだけ開けなくなる**。判定順は `is_enterable_archive_item()`（`scheme_provider.rs`）に一本化してある。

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

疑似ルートかどうかの判定は `is_pseudo_root_path()` として公開し、`normalize_path_buf()` と `VirtualPath::parent()` のほか、argv / IPC 入口（`single_instance` の `classify_paths()` / `needs_full_qualification()` / `virtual_path_from_arg()`）が共有する。後者はスキーム付き文字列全般（`https://` や `sftp://` を含む）を「物理パスとして扱ってはいけないもの」として見分けるために使っており、判定式が同じなので実装を共有している。判定は **`://` の前が 2 文字以上か** で行う。`C://Windows` はドライブレター + 二重スラッシュの物理パスであり、単純な「`://` を含むか」では疑似ルートと誤判定してしまう（素通しすると `SHCreateItemFromParsingName` が `/` 混じりを拒否してリネーム・削除が失敗する）。物理パスで `:` が現れるのは先頭のドライブレターだけなので、この条件で両者を分けられる。

### 4.2 ローカルファイルシステムの大文字小文字統一 (Issue #101)

NTFS は大文字小文字を区別しないが、Rust の `PathBuf` による文字列比較では区別されるため、名前を比べる側で正規化が要る。
この正規化は `LocalFileSystem` 自身ではなく、FS が宣言する `FileSystem::name_equivalence()` に従って**比べる側**が行う
（#970）。既定値は `NameEquivalence::IgnoreCase`（Windows ローカル FS の挙動）で、`LocalFileSystem` は既定のまま。
比較キーは `NameEquivalence::key` が作り、`IgnoreCase` なら区切りを揃えたうえで小文字化する。大小を区別する FS
（書庫・Google Drive 等）は `Exact` を、Box は `IgnoreCaseAndAccents` を宣言する（宣言の一覧は
[FS 実装の要件](../../development/filesystem_requirements.md) を参照）。

### 4.3 ドライブレター補完 (Issue #102)

ユーザーが `C:` と入力した場合、`C:\` と補完される。バックスラッシュなしのドライブレター入力は無効なパスになるため、アドレスバー入力時に自動補完する（`normalize_drive_letter_input()`）。単独の英字入力（`C`）も `C:\` に補完する点がドメイン側の正規化と異なるため、この入口固有の補完として残している。

ドライブ相対パスはアドレスバー以外の入口（コマンドライン引数、シングルインスタンス IPC の `ShowItems` が返す `path.parent()`、外部アプリからの起動）からも入り得る。それらは §4.1 の `normalize_path_buf()` が最終防衛線として受け止める。

**前後の空白の扱いは入口で分かれる** (Issue #1894)。URL を貼り付けると先頭へ空白が入ることがあり、残したままだと「URL の形か」の唯一の規則である `url_scheme()`（#1302）が `" https"` の先頭を英字でないと読んで `None` を返す。すると URL が物理パス扱いになり、移動先ダイアログでは現在地の子の名前として `join` され（#1892 の再発）、アドレスバーではスキーム用の分岐を通らず `" home://"` が `" home:"` へ化け、argv では `GetFullPathNameW` が `C:\<cwd>\ https:\host\x` を作る。`url_scheme()` 側を空白に耐えさせるのは採らない——**domain の唯一の規則**を緩めると、入力の正規化・疑似ルート判定・未対応スキーム判定の意味が同時に変わる。

| 入口 | 落とすもの | 理由 |
| --- | --- | --- |
| アドレスバー Enter / 移動先ダイアログ（`KeyboardHandler::trim_location_input`） | **一律**に前後の空白（タブ・全角空白を含む） | 人が打つ・貼る文字列を受ける入口。先頭に空白を持つ名前は相対名としては入力できなくなるが、絶対パス（`C:\dir\ foo`）の空白は文字列の途中なので落ちない |
| argv / IPC（`single_instance::trim_non_physical_arg`） | 落とした結果が**物理パスでない形**（`is_non_physical_arg`）になるものだけ | シェルが渡す引数を受ける入口。先頭の空白はファイル名の一部という `repair_shell_quoted_paths` の契約（#1641）を壊さないため |

アドレスバーでは、落とすのが**ユーザー定義コマンドの打鍵即実行（#1538）の判定より後**である点も要件。詳細は [address_bar.md §10](../ui/address_bar.md#102-順序と入口)。

### 4.4 https:// URL のクエリ境界 — `split_https_url_query()`

「どこからがクエリか」を決める**唯一の規則**（#1795）。入力の正規化（§4.5 の
`normalize_https_url_for_input()`）・表示の復号（`decode_https_url_path_for_display()`）・
`file_name()` / `join()`・FS 境界パスの `join_child()` / `split_child()`（§6.1、#1804）が
これを共有する。

- **最初の生の `?` が境界**。名前の中の `?` は格納形でも表示形でも `%3F` のまま残る規約
  （#1779 / #1793）があるので、裸の `?` は必ずクエリ境界。末尾から探してはいけない
  （`?` はクエリの値の中に生のまま置ける）。
- **`#` では割らない**。3 サービスともフォルダー名に `#` を置けるため、`#` はパスの一部として
  扱い `%23` へエンコードする。フラグメントは扱わない。
- **クエリより先に割る**。host / path の分離より前にクエリを落とすので、クエリの中身は
  一切書き換わらない。

割り方を 3 バリアントで分けると、片方を直したときにもう片方が取り残される（#1753）。Dropbox は
格納時にクエリを落とす（#1788）ので本体しか来ないが、同じ規則を通す。

### 4.5 https:// URL の入力正規化 — `normalize_https_url_for_input()`

エンコード済み・未エンコードのどちらの入力も受け入れ、各パスセグメントを `decode → encode` の冪等変換で統一する。

```text
入力: "https://tenant.sharepoint.com/sites/Team/Shared Documents/Reports"
出力: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"

入力: "https://tenant.sharepoint.com/sites/Team/Shared%20Documents/Reports"
出力: (変化なし)
```

- クエリ文字列 (`?` 以降) はそのまま保持する。
- `#` はパス内フォルダー名として扱い `%23` にエンコードする（URLフラグメントとして分割しない）。

### 4.6 URL パスの `.` / `..` 正規化 — `normalize_url_path()`

SharePoint / OneDrive URL の item_path 部分に対して `.` と `..` を解決する。

```text
"Reports/./Q1"   →  "Reports/Q1"
"a/b/../c"       →  "a/c"
```

接続型サーバー（`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`）の `path` も同じ関数で正規化する。こちらは戻り値が
相対形になるため、`normalize()` 側で先頭 `/` を復元して絶対パスに戻す。

### 4.7 ポータル URL のクエリ解決 — `resolve_onedrive_id_query()`

OneDrive ポータルの `?id=` / `?viewid=` クエリパラメーターを正規のパス形式 URL に変換する。

```text
入力: "https://tenant-my.sharepoint.com/my?id=%2Fpersonal%2Fuser%2FDocuments%2FFolder1"
出力: "https://tenant-my.sharepoint.com/personal/user/Documents/Folder1"
```

`onedrive.live.com` の `viewid` パラメーターは Graph API アイテム ID のため、`https://onedrive.live.com/items/{viewid}` 形式に変換する。

### 4.8 Win32 へ渡す形 — `\\?\` 変換 (Issue #1198 / #1327)

ローカルパスを Win32 へ渡すとき、**API の系統によって扱いが正反対**になる。変換は `infrastructure::win32_path` に集約し、そこ以外では行わない。

| API 系統 | 例 | `MAX_PATH`(260) 超 | `\\?\` を付けると |
| --- | --- | --- | --- |
| kernel32 のファイル API | `FindFirstFileW` / `CreateFileW` / `GetFileAttributesW` / `SetFileAttributesW` / `GetLongPathNameW` | 通常形式では `ERROR_PATH_NOT_FOUND` | **通る**（マニフェスト・レジストリに依存しない） |
| シェル API | `SHCreateItemFromParsingName` / `SHParseDisplayName` / `ShellExecuteW` | マニフェスト宣言とレジストリ次第 | **長さに関係なく `E_INVALIDARG`** |
| `std::fs` | `File::open` / `read_dir` / `metadata` | std が内部で変換するので通る | （呼び出し側では何もしない） |

- ファイル API へは `win32_path::file_api_wide()`（アプリが手にしている実在項目なら `existing_item_wide()`、その列挙パターンは `existing_dir_enum_pattern()`。入口の選び分けは後述の §4.8）を通す。
- シェル API へは**通常形式のまま**渡す。「揃えよう」と変換を足すと短いパスの操作まで壊れる。この境界は `local_filesystem::long_path_tests::shell_api_rejects_verbatim_paths_at_any_length` が実測ごと固定している。
- `nextfiler.exe.manifest` の `<longPathAware>true</longPathAware>` はシェル API 側のためにある。効くのは OS 側の `HKLM\SYSTEM\CurrentControlSet\Control\FileSystem\LongPathsEnabled` が 1 のときだけで、**既定は 0**。何が壊れるかは次項。

#### 宣言が効かない機械で壊れるのは「作成」だけ (Issue #1705)

宣言を外したプローブ（＝レジストリ 0 の機械の再現。`RtlAreLongPathsEnabled()` が `false`、通常形式の `GetFileAttributesW` が `ERROR_PATH_NOT_FOUND` になることで対照を取った）で、ローカル NTFS の 260 超のパスを実測した（Windows 11 26200, 2026-08-16）。

| シェル経由の機能 | 呼び出し | 長パス非対応プロセスでの結果 |
| --- | --- | --- |
| リネーム / 削除（ごみ箱送りを含む）/ コピー / 移動 | `IFileOperation` の `RenameItem` / `DeleteItem` / `CopyItem` | 通る（実際に動く） |
| プロパティ・既定動作・コンテキストメニュー | `SHParseDisplayName` / `ILCreateFromPathW` / `IContextMenu` | 通る |
| アイコン・サムネイル・同期状態列 | `SHGetFileInfoW` / `IShellItemImageFactory` / `SHGetPropertyStoreFromParsingName` | 通る |
| **フォルダーの新規作成** | `IFileOperation::NewItem` | **`PerformOperations()` が `Ok` を返すのに作られない** |

そのため `local_filesystem::crud::create_dir` だけが `std::fs::create_dir` を使う（理由は同関数のドキュメントコメント）。作成系はこれで `create_file` と同じ系統に揃う。管理者の権限が要る場所でアクセス拒否になったときだけ `NewItem` で作り直して昇格させるが（#2344。[UAC 昇格 §7](../operations/elevation.md#7-新規フォルダー--新規ファイル)）、`MAX_PATH` 以上のパスはその経路へ回さない。

読み取り・リネーム・削除・転送が通るのは**実測であって契約ではない**。「8.3 短縮名へ退避しているから通る」でもない——8.3 短縮形が 314 文字になる（＝退避しても 260 を超える）深い木でも通り、シェルは長形のまま解決した。ドキュメントされた挙動ではないので**「長パス対応済み」とは書かない**。同時に、これを理由に `MoveFileExW` などの非シェル経路へ落とす改修（Undo #563・上書き確認 #576・シェル通知を失う）も**行わない**——支払う対価に見合う症状が実測で出ていない。

**変換した形は呼び出し口の中で閉じる。** `GetLongPathNameW` のようにパスを返す API は `\\?\` 付きのまま返してくるので、`win32_path::strip_verbatim_prefix()` で戻してから外へ出す。漏らすとアプリが持つパスの形が経路ごとに変わり、`transfer::match_key`（アプリ側のパス）とシェルの `SIGDN_FILESYSPATH`（通常形式）の突き合わせが 1 件も一致しなくなる。

**変換しないパスがある。** `\\?\` を付けると OS は一切正規化しないため、通常名前空間の解決に依存したパス——セグメントが `.` / `..` そのもの、または末尾がピリオド / スペース——は変換すると別のものを指す（`C:\foo.\bar` は通常なら `C:\foo\bar` に解決される）。これらは通常形式のまま渡す（`file_api_wide` の既定）。失うのはその種の名前での長パス対応だけ。

#### 異常名だけは「名前そのもの」を指す入口を使う (Issue #1706)

上の既定は**通常のパスを扱うためのもの**で、`foo.` という名前の項目そのものを操作したい呼び出しには合わない。両立はパス文字列だけでは決められない（`C:\dir\foo.` が「`foo`」なのか「`foo.`」なのかは文字列に書いていない）ので、**呼び出し側が意図として入口を選ぶ**。

| 入口 | 解決 | 使う場所 |
| --- | --- | --- |
| `win32_path::file_api_wide()` | 通常名前空間の解決を保つ | 既定。利用者が打った文字列をそのまま解決する経路 |
| `win32_path::existing_item_wide()` / `existing_dir_enum_pattern()` / `existing_item_path()` | アプリが手にしている**その項目**（異常名なら自動で exact へ倒す） | 一覧・照会・監視・容量・表示パスの正規化 (#1719)、属性 / 日時 / 署名検証 (#1727)。`existing_item_path()` は `std::fs` へ渡す `PathBuf` 版 |
| `win32_path::exact_wide()` / `exact_path()` | 名前そのものを指す（必ず verbatim 化） | `is_shell_addressable()` が偽の項目に対する操作だけ |

どの名前がその「異常名」かは実測で決まっている（Windows 11 26200 / ローカル NTFS, 2026-08-16）。

| 名前 | 一覧 (`FindFirstFileW`) | kernel32 通常形式 | kernel32 `\\?\` | シェル解析名 | 親のシェル列挙 + `IFileOperation` |
| --- | --- | --- | --- | --- | --- |
| `foo.` / `foo ` | 実表記で返る | `ERROR_FILE_NOT_FOUND` | OK | `0x80070002` | 子は列挙されるが **`aborted=true` で何もしない** |
| `CON` / `AUX` / `COM1`（裸） | 実表記で返る | OK（実体を指す） | OK | `0x800704B0` | リネーム・ごみ箱削除とも通る |
| `CON.txt` / `PRN.txt` | 実表記で返る | OK | OK | **OK** | OK |

読み方が 3 つある。

1. **拡張子が付くと普通のファイル。** `CON.txt` はどの API でも通る。判定を「語幹が予約名」で書くと、普通に扱える項目まで非シェル経路へ落ちて、ごみ箱送りもシェル通知も理由なく失われる。弾くのは**裸の**予約名だけ。
2. **シェルには他の入口も無い。** `ILCreateFromPathW` は `NULL`、`SHCreateItemFromRelativeName` は解析名と同じエラー、旧 `SHFileOperationW` は `rc=2`。`IShellItem` を作れるのは親フォルダーの列挙（`BHID_EnumItems`）経由だけで、そこから作った項目でも末尾ピリオド / スペースは動かない。よって**リネームも削除も非シェル経路で実装するしかない**。
3. **通常形式は「失敗する」とは限らず、別のものを指す。** `CON.` の通常形式は末尾を落として実在する `CON` に解決される。救済に失敗した実装はエラーにならず**利用者が選んでいない項目**を消す。検査は「狙った側が消えた」と「隣が残っている」を対で置くこと（`local_filesystem::abnormal_name_tests`）。

これを踏まえた実装:

- **リネーム**: 対象が異常名なら `MoveFileExW`（`MOVEFILE_REPLACE_EXISTING` は付けない＝衝突は `AlreadyExists`）。新しい名前の検証は緩めない——救済するのは「実在する異常名を直す」方向だけで、異常名を**作る**のは引き続き弾く。
- **削除**: ごみ箱はシェルの機能なので**原理的に送れない**。`DeleteMode::Trash` で来たら `AppError::UntrashableName` で返し、恒久削除へ黙って倒さない。UI はごみ箱送りの対象から外して残りを消し、外した分を `Shift+Delete` の案内ごとモーダルで知らせる（案内が当時のトーストの単一行に入らなかった。トーストは #2772 で折り返すようになったが、判断はモーダルのまま）。恒久削除は `std::fs`（リパースポイントは辿らない）。
- **コピー / 移動 / 複製** (Issue #1720): 救済はしないが、**シェルへ渡す前に外す**。`transfer_items` は `has_shell_unaddressable_component` で src を分け、外した分と実行時に落ちた分（`SHCreateItemFromParsingName` / `CopyItem` / `MoveItem` の失敗）をまとめて `AppError::ItemsNotTransferred` で返す。1 件も積めないときは `PerformOperations()` を呼ばない（空で呼ぶと `E_UNEXPECTED` になり理由が伝わらない）。複製（`duplicate_item`）も同じ判定を入口に置く。**宛先も同じ判定を通す**——葉は `validate_new_file_name` が止めるが、`dotdir.\sub` のように祖先だけが異常名だとそこを通り抜け、隣の `dotdir\sub` へ着地して `Ok` を返す（#1719 で入れるようになったため到達可能）。失敗しても**転送済みの実績は返す**（`copy_items_partial` / `move_items_partial`）——捨てるとジョブが履歴に何も載せられず、直後の Undo が一つ前の無関係な操作を取り消す。
- **検証**: `local_filesystem::validation` を「作成時」（`validate_new_file_name`）と「既存項目」（`validate_existing_path_component`）に分ける。実在する項目を名前の形で弾くと、一覧に見えているのに照会も操作もできない状態になる。
- **Undo の戻しだけは異常名へ改名できる**（#2366）。異常名を直した改名を Undo すると、戻し先は改名前に実在した異常名になる。`rename_batch` は `RenameIntent::RestoreName` のとき構文だけを検証し、戻し先がシェルで指せない名前なら `rename_without_shell` で戻す（シェルへ積むと末尾ピリオドが落ちて隣の名前に化けうる）。前向きの改名（`NewName`）は従来どおり異常名を作らせない。

`std::fs` も既定では通常名前空間を通る。`File::create(r"C:\dir\dot.")` は**成功する**が、できるのは `dot.` ではなく `dot`（実測）。`std::fs` へ渡す前に `exact_path()` を通すこと。

#### 異常名のフォルダーへ入る (Issue #1719)

**症状は「入れない」ではなく「隣の中身を見せる」だった。** 通常名前空間はセグメント末尾のピリオドを**途中のセグメントでも**落とすため、`C:\dir\dotdir.\*` の列挙は `C:\dir\dotdir\*` になる。隣に普通の `dotdir` が在れば `FindFirstFileW` は成功して**隣の中身を返し**、存在確認も「健在」と答える——エラーが出ないので、アプリからは正しく開けたようにしか見えない（実測, 2026-08-16）。

| 実在するもの | 既定の変換で `dotdir.` を一覧 | `existing_dir_enum_pattern()` |
| --- | --- | --- |
| `dotdir.` だけ | `ERROR_PATH_NOT_FOUND` | 自分の子 |
| `dotdir.` と `dotdir` | **`dotdir` の子**（無言） | 自分の子 |

**末尾スペースは途中のセグメントでは落ちない。** `C:\dir\spacedir \child.txt` は通常形式でも実体に届き、シェル解析名・アイコン・プロパティストアもすべて通る（実測）。壊れるのはパス末尾のセグメントだけ——つまり `spacedir ` の**一覧は元から通っていて**、入れなかったのは 1 秒周期の存在確認 (#552 / #1198) が `Missing` と答えて祖先へ飛ばしていたから。列挙だけ直しても入れない。

そのため #1719 は「実在する項目を指す」呼び出しを 5 か所まとめて `existing_item_wide()` へ載せ替えた: 列挙パターン・`path_presence()`・監視ハンドル (`ReadDirectoryChangesW` の `CreateFileW`)・`disk_free_total()`・`get_long_path_name()`。`get_item()` が #1706 で open-code していた同じ分岐もここへ畳んである。

**中に入った先で何が効かないか**（実測）。祖先が末尾ピリオドまたは裸の予約名だと、配下の項目はシェル API で指せない。

| 祖先 | 子への kernel32 通常形式 | 子へのシェル解析名 |
| --- | --- | --- |
| `dotdir.` | `ERROR_PATH_NOT_FOUND` | `0x80070002` |
| `spacedir ` | OK | **OK** |
| `AUX`（裸の予約名） | OK | `0x800704B0` |

- **アイコン / サムネイル**: `resolves_as_virtual()` が異常名を含むパスを virtual 扱いにし、種別＋拡張子ベースへ落とす。`SHGetFileInfoW` は失敗しても戻り値を見ない実装なのでゼロ値から**索引 0 のアイコンが一律に並ぶ**——`AUX` フォルダーの中身が実際にそうなっていた（#1706 で入れるようになった時点から）。末尾スペースの祖先を持つ項目だけは実アイコンも引けるが、同じ一覧の中で行によって経路が変わらないよう判定は 1 通りにしてある。
- **同期状態列**: `SHGetPropertyStoreFromParsingName` が失敗し「状態なし」（空セル）になる。0ms で返るのでブロックはしない。
- **開く / プロパティ / コンテキストメニュー / コピー / 移動**: シェル依存なので効かない（エラーで返る）。#1706 で `AUX` の配下について既に出荷済みの状態と同じ。
- **リネーム / 恒久削除は中からも通る**（#1706 の非シェル経路。`has_shell_unaddressable_component()` は祖先も見るため）。**入れるようにした目的はここ**——中の名前を直せば、そのフォルダーは普通のフォルダーに戻る。ごみ箱送りだけは原理的に不可で `UntrashableName` になる。

**転送では「解決に失敗する」を当てにできない** (Issue #1720)。上の読み方3 はコピー / 移動 / 複製でもそのまま出て、同じ親に `dot` が在れば `dot.` の転送要求は**隣の `dot`** を掴む——実測（2026-08-16）では copy が隣を宛先へ複製し、move は**利用者が選んでいない隣を移動し**、複製は `Ok` を返してできたファイルの中身が隣のものだった。隣が居ないときだけ `SHCreateItemFromParsingName` が失敗する（`0x80070002`）ので、「エラーになるか」で判別する実装は成り立たない。**名前の形で渡す前に外す**のが唯一の防ぎ方。

**項目単位の書き込みも「その項目」の入口を通す** (Issue #1727)。属性変更・日時変更・署名検証は #1719 の対象外として既定のまま残っていたが、これらも**アプリが一覧から手にしている実在項目**に対する呼び出しなので `existing_item_wide()` へ載せ替えた（`SetFileAttributesW` / `CreateFileW`+`SetFileTime` / `CreateFileW`+`WinVerifyTrust`）。既定のままだと隣が在るとき `Ok(())` を返して**隣の属性・日時を書き換え**、署名は**隣の署名をこの項目のものとして報告する**（実測: `set_attributes("dot.", HIDDEN)` で `dot=0x20→0x2`、`dot.` は `0x20` のまま）。削除・リネーム (#1706) と同型だが、**消えないぶん変わったことに気付けない**。

日時は**読み側 (`read_timestamps`) も対で載せ替える**。ここはダイアログの初期値と **Undo の旧値**の供給元なので、書き側だけ直すと「隣の旧日時を狙った項目へ書き戻す」新しい経路ができる（直す前は読み書きとも隣で往復だけは辻褄が合っていた）。`std::fs` へ渡す形は `existing_item_path()`。`WinVerifyTrust` が verbatim + 異常名で署名を読めることは `authenticode::tests::signature_verification_does_not_look_at_the_normalized_neighbour` が実測ごと固定している（署名済みの側を異常名に置く材料でないと、開けなかった場合も「未署名」に見えて合格する）。

**ストリーム (`open_read` / `open_write`) も同じ入口へ揃える** (Issue #1728)。ファイル検証の 1 行はハッシュを `open_read` から、署名と実体の目印を `SignatureVerifier` から取って並べる（`FileHashJob::hash_one`）。片方だけ載せ替えると、その行は**隣のハッシュとこの項目の署名**という、どのファイルにも対応しない行になる（`identity` は前後とも異常名側で一致するので、検証中の差し替えを見張るガードも素通りする）。書き側も同様で、宛先が `dot.` のとき通常形式のままだと**隣の `dot` を truncate して書く**。

**相対パスは cwd へアンカーしてから正規化する**（`crud::resolved_target`）。一覧はプレフィックスを持たない相対パス（`..\name`）をそのまま `FileItem.path` に載せる（`.` / `..` は cwd 基準という意味を持つため `list_directory` は正規化しない）。この形を `normalize_path_buf` へ通すと**先頭の `..` は空のバッファに対する `pop()` で黙って消え**、`..\name` が cwd 直下の `name` に化ける。一方 `exact_wide` は `.` / `..` を解決しない（verbatim では OS が正規化しない）ので、正規化を省くこともできない。cwd へアンカーしてから正規化すると両立し、相対パスでも異常名の救済が効く。

**まだ救済していないもの**: コピー / 移動 / 複製で異常名の項目**そのものを転送する**こと——非シェル経路（`CopyFileExW` / `MoveFileExW`）へ落とすと上書き確認（#576）・進捗・シェル通知・Undo の捕捉を自前で持ち直すことになるため、#1720 は取りこぼしを報告するところまで（シェル経由の転送に限る。FS 跨ぎのストリーミングコピーは上記の `open_read()` / `open_write()` で実体に届く）。

---

## 5. 共有リンクの扱い

SharePoint / OneDrive の共有リンクは通常の URL と構造が異なるため、特別扱いする。

**共有リンクの判定** — `is_sharepoint_sharing_url()`:

- ホストが `1drv.ms`（`is_onedrive_short_link()`。**部分文字列ではなくホストで判定する**——`1drv.ms` は項目名として実在しうる綴りのため）
- `/:X:/s/` または `/:X:/g/` のパスパターンを含む

**特別扱いの内容**:

- `from_string()` での URL 正規化（`normalize_https_url_for_input`）をスキップ。
- `normalize()` での `.`/`..` 解決をスキップ。
- クエリ文字列（`?e=xxx`）を保持する。トークンがそこに入っており、Graph の `GET /shares/{id}` が
  URL 全体を base64 したものを取るため落とせない。
- 表示（`address_bar_path()`）も**恒等写像**にする。入力側が恒等写像である以上、表示側も
  そうでないと無変更 Enter の往復が壊れる（#1793）。
- **名前はクエリを見ない**（§2.5、#1795）。`file_name()` はクエリを除いた本体の最終セグメントで、
  タブ・パンくずに `?e=…` が出ない。共有リンクの解決（`SharingUrlResolver`）はキャッシュ参照のみで
  キャッシュを埋めるのは一覧の後なので、**共有リンクを開いた初回は必ずこの形を通る**
  （未ログインなら常時）。

- **親も子も無い**（#1796 / #1808）。共有リンクは「その 1 個の項目への不透明な locator」で
  あって、階層のあるパスではない。`parent()` と `join()` はともに `None` を返す。判定は
  `is_opaque_sharing_location()`（`is_sharepoint_sharing_url()` のバリアント持ち上げ）を、
  構造を読む動詞の合流点で 1 回だけ引く。

> [!WARNING]
> **共有リンクの下へ子を連結してはいけない。** 連結した値は綴りが何であれ `is_sharing_url` の
> 判定に一致し続けるため、`list_directory` は**その文字列全体**を base64url 化して
> `/shares/{id}` へ渡す——つまり「別の共有 URL」として解決を試みる。Graph の契約でも
> `/shares/{id}` に渡すのは元の共有 URL そのもので、配下は解決後の item を基点に辿る。
>
> **トークンを落とす綴りへ変えるのは解ではない。** 判定が偽になり、解決できない URL が
> 「解決できる通常の項目パス」として API へ行く。直しは綴りを変えることではなく、**綴りを
> 作らないこと**——`join()` が `None` を返す（#1808）。#1795 以前の
> `…?e=abcd/a.txt`、#1795 の `…/a.txt?e=abcd` は、どちらも「綴りだけ変えた」段階の値だった。
>
> **「先に canonical な item へ解決してから連結する」も採れない。** 一覧が成功したタブのパスは
> `SharingUrlResolver` が正規 URL へ差し替える（#772）ので、`join()` に共有リンクが渡るのは
> **一覧が成功していないとき**だけ——`resolve_canonical_path` のキャッシュを埋めるのは
> `list_sharing_url` だけなので、そのとき解決材料は存在しない。
>
> `None` を受けた側の形は 2 通り:
>
> - **一覧の行から子を導く経路**（`child_for_listing_item` / `child_location_of`）は、
>   **行のパスをそのまま**ロケーションとして使う。共有リンク経由の一覧の行は Graph の
>   `webUrl`＝解決済みの正規 URL を持っており、それ自体が完全なロケーションになっている。
> - **名前だけから子を作る経路**は**拒否する**。当てはまるのは 2 つ——移動先（Goto）ダイアログ
>   （`L` / `IDM_NAV_GOTO`）へ相対名を入れたときと、「新規フォルダーへ選択を移動」（#1412）の
>   宛先合成。前者は `AppError::SharingLinkHasNoChildren` を出す——綴りが悪いのではないので
>   打ち直しても直らず、案内すべきは「共有リンクをまず開いて一覧から項目を選ぶ」。
>   （アドレスバーの Enter は相対名を `join` しない。`Physical` の相対パスのままローカル FS へ
>   落ちる別の経路で、そこは #1808 の対象外。）

> [!NOTE]
> 共有リンクの一覧は、`GraphFileSystem::list_directory_async` が `resolve_context`（ライブラリ名からのドライブ解決）より**先に**共有リンクを検出し、`GraphProvider::list_sharing_url`（`/shares/{id}/driveItem` で解決）へ振る。このため一覧の経路ではドライブ解決の「Drive not found」は出ない。解決結果は `sharing_url_cache` に載り、`resolve_canonical_path` が `SharingUrlResolver` へ正規 URL を返す。詳細は [SharePoint 仕様](sharepoint.md) の § 2.2「共有リンクへのアクセス」および § 3.6「共有リンクの正規パス解決」を参照。

---

## 6. パス操作 API

| メソッド | 動作 |
| -------- | ---- |
| `to_canonical_url()` | 永続化・シリアライズ用の正規 URL（`scheme://path`）を返す。`file://` / `archive://` / `shell://` / `https://` / `gdrive://` / `box://` / `sftp://` / `ftp://` / `ftps://` / `webdav://` / `davs://` / `s3://` / `s3http://` / `seafile://` / `seafilehttp://` / `tag://` / `search://`。`from_string()` との往復が保証される（base がクエリを持つ `search://` は `base=` への退避形式を使う — §2.9 / §3.1 と #1026） |
| `address_bar_path()` | アドレスバー表示用。ローカル/アーカイブ/シェルはネイティブ表記、リモートはデコード済み実 URL |
| `parent()` | 親パスを返す。ルートの場合は `None` またはシェルパス |
| `join(child)` | 子パスを連結。URL 系は `child` をエンコードしてから連結。**クエリを持つ URL（SharePoint / OneDrive）は本体へ足してクエリを末尾へ付け直す**（§2.5、#1795）。**配下を持たない場所（不透明な共有リンク）では `None`**（§5、#1808） |
| `file_name()` | 最後のパスセグメントを返す。URL 系はデコードして返す。**クエリは名前に含めない**（同上） |
| `normalize()` | `.` / `..` を解決して正規化した新インスタンスを返す |
| `is_in_archive()` / `is_shell()` / `is_sharepoint()` / `is_onedrive()` / `is_google_drive()` / `is_dropbox()` / `is_box()` / `is_sftp()` / `is_ftp()` / `is_webdav()` / `is_s3()` / `is_seafile()` / `is_tag_query()` / `is_search()` | バリアント単位の種別判定（`is_smb()` は `Physical` の UNC プレフィックス判定） |
| `is_connection()` | 接続型サーバー（`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`）か。`is_cloud()` と排他で、どちらも真になるバリアントは無い |
| `is_archive_root()` | `Archive` で `internal_path` が空か `"."`＝書庫ルート（圧縮ファイル自身）。`is_in_archive()` が「書庫の中」なら、こちらはその**天井**。`parent()` が FS 境界を跨ぐ（書庫ファイルの置き場所へ抜ける）唯一の場所で、判定は `parent()` の Archive 枝と共有する（#2174） |
| `is_cloud()` / `is_id_based()` / `service_type()` | 複数バリアントをまとめた構造的判別子 (#777)。「クラウドか」= SharePoint / OneDrive / GoogleDrive / Dropbox / Box、「ID ベースか」= GoogleDrive / Box の単一定義。いずれも全バリアント網羅 `match` で書かれており、新バリアント追加時に漏れがコンパイルエラーになる |
| `search_base()` | `Search` の場合のみ検索起点 `base` を返す。検索結果の「場所」列 (#653) が実体パスを base 基準の相対パスへ変換するのに使う |
| `as_physical_path()` | `Physical` の場合のみ `&PathBuf` を返す。それ以外は `None` |
| `to_path_buf()` | `PathBuf` への変換。`Physical` 以外はロッシー（URL 系クラウド・接続型・`Search` は `to_canonical_url()` 文字列、ID ベースは末尾セグメントの ID、`Shell` は parsing name、`Archive` は archive_path と internal_path の単純連結） |
| `fs_boundary_path()` | FS 境界へパス文字列として渡す形を返す。`SharePoint` は生 URL、`Archive` は `internal_path`、接続型（`Sftp` / `Ftp` / `WebDav` / `S3` / `Seafile`）はサーバー上の絶対パス（`S3` は `/バケット/キー`、`Seafile` は `/<repo_id>/…`）、それ以外は `to_path_buf()` に委譲（ID ベースは末尾セグメントの ID、`Shell` は parsing name、`OneDrive` / `Dropbox` / `Search` / `TagQuery` は正規 URL） |

> [!WARNING]
> `to_path_buf()` は `Physical` 以外のすべてのバリアントでロッシーな変換となる。FileSystem 操作で物理パスが必要な場合は `as_physical_path()` を使い、`None` の場合は適切にエラー処理すること。

### 6.1 FS 境界パスの連結と分解 — `join_child()` / `split_child()`

`fs_boundary_path()` が返した綴りに子を足す / 親と名前へ割り戻すのは `domain::fs_boundary_path`
の対（#1079 / #1804）。`VirtualPath` を通らない層なので、`join()` / `file_name()`（§6）とは
**別の関数**である点に注意。

| 関数 | 動作 |
| ---- | ---- |
| `join_child(dir, name)` | ローカル物理パス（`is_absolute()` が真）だけ `Path::join`、それ以外は `/` 連結。**https:// URL はクエリの手前へ足してクエリを付け直す** |
| `split_child(path)` | `join_child` の逆。https:// URL はクエリを外して最終セグメントを取り、**クエリは親へ戻す**。それ以外は `Path::parent()` / `Path::file_name()` |
| `is_plain_child_name(name)` | 渡してよい「1 セグメントの実名」か（空 / `.` / `..` / 区切り / `:` を弾く、#868） |

- **判別は「`https://` で始まるか」という形で行う**。「`?` を含むか」では決められない——SFTP /
  FTP / WebDAV / S3 の境界パスはセグメントが**復号済み**なので、そこでの `?` は名前の一文字
  （`Report?.txt`）であってクエリ境界ではない。クエリを持ちうるのは https:// URL の 3 サービス
  （SharePoint / OneDrive / Dropbox）だけで、残りは `/` 区切りのサーバー絶対パス・ID チェーン・
  ローカル物理パス。
- **連結と分解は対で使う。** 素で末尾へ足していたころは `…/My%20Work?role=personal/NewFolder`
  という綴りができ、`url::Url::path_segments()` から見て子がまるごとクエリの値になるので
  **item_path から子が消えていた**——copy / move の存在確認が宛先フォルダー自身を見て上書き
  可否（#1102）がそこで決まり、クロス FS コピーは書き込み先にフォルダー自身の URL を使い、
  新規作成の一意名解決（`resolve_unique_name`）は上限の無いループでどの候補にも「既にある」と
  答え続けた。一方 Graph の `create_dir` はその壊れた綴りから `Path::file_name()` /
  `Path::parent()` で**偶然正しく**名前と親を読めていたので、連結側だけ直すと今度はそちらが
  壊れる（#1804）。
- **そもそも割り戻さずに済むなら、そちらを選ぶ**（#1855）。`create_dir` は
  `(親, 名前)` を分けて受ける形になり、`split_child` を通らなくなった。連結してから割り戻す
  往復は、区切りが名前に現れうる FS では**規則を対にしても閉じない**——Google Drive は項目名に
  `/` と `\` を許すので、`join_child("PARENT_ID", "a/b")` の結果からは「名前が `a/b` だった」
  のか「`a` の下の `b` だった」のかを誰も復元できない。`split_child` が要るのは、境界パスを
  1 本しか持っていないところから親と名前を取り出す場合に限る。

> [!NOTE]
> **`join_child` にクエリが届く入口は限られる。** ペインの現在パスはナビゲーションのたびに
> `PathResolver::normalize()` を通り、非トークンのクエリ（`?role=` / `?x=`）はそこで落ちる
> （§2.5 の非対称）。届くのは **(a) 共有リンク**（`normalize()` がトークンを保持する）と
> **(b) `left_tabs` からのタブ復元**（`VirtualPath::from_string()` だけで normalize を通さない
> ため、一度設定に入ったクエリは以後のセッションでも残る）の 2 つ。(a) の配下は綴りが正しく
> なっても**まだ解決可能なロケーションにはならない**（不透明な識別子に子を連結しても場所に
> ならない、#1808）。上の規則が定めるのは「境界の綴りとして正しい形」だけで、**その綴りが
> 解決可能なロケーションかは別の話**。ロケーションとしての子は、ドメイン側の `join()` が
> `None` を返して作らせない（§5）。

---

## 7. SharePoint URL のビルド / 分解

### 7.1 分解 — `parse_sharepoint_url_parts(url)`

```rust
VirtualPath::parse_sharepoint_url_parts(url)
// → Some(("contoso.sharepoint.com/sites/Team", "Shared Documents", vec!["Reports", "Q1.xlsx"]))
//          site_url                              library_name         item_segments
```

戻り値は `Option<(String, String, Vec<String>)>`。パスセグメントは URLデコードして返し、アイテム側は 1 セグメント 1 要素の `Vec<String>`（#1794）。`sites` / `teams` / `personal` の接頭辞が無い URL は `(host, 先頭セグメント, 残り)` に分かれる。FS 境界で `/` 連結の `item_path` が要るときは `join_sharepoint_item_path()` で連結する（逆は `split_sharepoint_item_path()`）。

### 7.2 組み立て — `build_sharepoint_url(site_url, library, item_segments)`

```rust
VirtualPath::build_sharepoint_url("contoso.sharepoint.com/sites/Team", "Shared Documents", &["Reports".to_string()])
// → "https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports"
```

第 3 引数は `&[String]`（デコード済みのセグメント列）。`library` と各セグメントはパーセントエンコードして格納する。名前に含まれる `/` は `%2F` として 1 セグメントの中に収まり、階層に化けない（#1794）。
