# pCloud アクセス機能 詳細仕様

NextFiler における pCloud ファイルシステムへのアクセス機能の詳細仕様（#2534）。

> [!IMPORTANT]
> pCloud は Box / Google Drive と同じ **ID ベース**のストレージだが、次の 3 点が他のクラウドと違う。
>
> 1. **エラーは常に HTTP 200 で返り、本文の `result`（0 = 成功）で成否が決まる。** HTTP ステータスだけで判定してはならない。
> 2. **アカウントごとにリージョン（`api.pcloud.com` / `eapi.pcloud.com`）の一方だけが通る。**
>    違うほうへ投げた正しいトークンも「不正なトークン」（2094）で返る。
> 3. **認証はトークン（implicit）フロー**で、利用者が資格情報を登録する必要がない（埋め込みの公開 `client_id` だけで動く）。

> 実測はすべて 2026-10-20、実アカウント（US リージョン）。文書と実際が食い違う箇所は
> [§8](#8-実測で分かった落とし穴) にまとめた。

---

## 1. ファイルシステムの構成要素

### 1.1 ドメインモデル

pCloud は簡易 REST クラスタ（Dropbox / Box / Google Drive）の共通基盤 `RestCloudFileSystem<P>` に載り、
`PCloudFileSystem` は**型エイリアス**である（`pcloud_filesystem.rs`）:

```rust
pub type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>;
```

| 型 | 所在 | 用途 |
| --- | --- | --- |
| `PCloudProvider` | `pcloud_filesystem/provider.rs` | `CloudProvider` 実装。API 呼び出しの唯一の口 `api_call` / `api_request`（リージョン解決とエラー写像）と、各単位操作・ポリシー hook を持つ |
| `PCloudEntry` ほか | `pcloud_filesystem/models.rs` | `listfolder` / `stat` / `uploadfile` / `getfilelink` の serde 型、`pcloud://` の組立・分解（`extract_id` / `parse_id` / `format_id`） |
| `open_read` | `pcloud_filesystem/reader.rs` | `getfilelink` が返した署名済み URL からのストリーミングダウンロード（認証ヘッダー無し） |
| `PCloudWriter` | `pcloud_filesystem/writer.rs` | アップロードの `Write` 実装。一時ファイルへ溜め、`flush` で長さ付きの 1 回の `PUT uploadfile` として送る |

### 1.2 ベース URL

| ホスト | リージョン |
| --- | --- |
| `https://api.pcloud.com` | US |
| `https://eapi.pcloud.com` | EU |

`PCloudProvider` は候補のベース URL の列 `hosts`（既定は上の 2 つ）を持つ。`base_url()` は**空文字**を返し
（＝固定なし）、`CloudHttp.base_url` は製品では使わない。空でない値が渡ったときだけそのホストに固定する
（テストの継ぎ目。共通契約ハーネスがモックサーバーの URL を渡す）。

---

## 2. VirtualPath::PCloud

### 2.1 パス表現

```rust
VirtualPath::PCloud { segments: Vec<(String, String)> }   // (id, 表示名)
```

**id は種別の接頭辞込み**で、`d<folderid>`（フォルダー）／`f<fileid>`（ファイル）。接頭辞だけで種別が判るので、
Box のように `files` → `folders` を順に試す必要が無い。

| 場所 | 例 |
| --- | --- |
| ルート | `[("d0", "pCloud")]` |
| フォルダー | `[("d0", "pCloud"), ("d123", "資料")]` |
| ファイル | `[("d0", "pCloud"), ("d123", "資料"), ("f456", "a.txt")]` |

`FileItem.path` と FS 境界へ渡す生パスは `pcloud://d123` / `pcloud://f456`（裸の `d123` も同義）。
`extract_id` が `pcloud://` を剥がして id にし、裸 id には no-op。

### 2.2 正規 URL 形式（`pcloud://`）

`pcloud://d0:pCloud/d123:%E8%B3%87%E6%96%99`（`id:URL エンコードした表示名` を `/` で連ねる）。`pcloud://` 単独、
および表示名を持たない `pcloud://d0` はルート（`pCloud`）へ補完される。同一性（`PartialEq`）は id チェーンだけで決まり、
表示名は無視される。

### 2.3 パス操作

| 操作 | 挙動 |
| --- | --- |
| `parent()` | 末尾セグメントを落とす。ルートの親は `cloud://`（ツリー階層と一致） |
| `is_root_location()` | 段数ではなく**ルート id（`d0`）との一致**で判定（一覧項目 `pcloud://f456` は単段でも子） |
| `to_fs_path()` / `fs_boundary_path()` | 末尾セグメントの id（`d123` / `f456`） |
| `service_type()` | `ServiceType::PCloud` |
| `is_cloud()` / `is_id_based()` | どちらも真 |
| `resolve_virtual_path` | 単一セグメントの `pcloud://f456` を、`parentfolderid` をルートまで 1 段ずつたどって `(id, 名前)` のチェーンに補完する。ルートまで揃わなければ組まずに入力のまま返す |

---

## 3. 認証（トークンフロー）

### 3.1 なぜ認可コードフローを使わないか

pCloud の認可コードフローは、コードの交換（`oauth2_token`）に **`client_secret` が必須**で、**PKCE も無い**。
公開リポジトリに secret は埋め込めず（[認証仕様](../auth/oauth.md)）、Box のように利用者に独自アプリの登録を
求めるのも避けたい。そこで **`client_id` だけで完結するトークン（implicit）フロー**を使う。

### 3.2 フロー

1. 埋め込みの公開 `client_id`（`PCLOUD_CLIENT_ID`、NextFiler 公式アプリ）で
   `https://my.pcloud.com/oauth2/authorize?client_id=…&response_type=token&redirect_uri=http://localhost:48486&state=…`
   をブラウザーで開く。アプリ登録側で「Allow implicit grant」と Redirect URI `http://localhost:48486` を許可してある。
2. `127.0.0.1:48486` で待ち受ける（ポートは Dropbox 48484 / Box 48485 の次で固定。pCloud も redirect URI の完全一致で照合する）。
3. **トークンは URL フラグメント（`#access_token=…`）で返る**ので、サーバーには届かない。リダイレクト直後の
   クエリの無い `GET /` には**中継ページ**を返し、ページのスクリプトがフラグメントを `/cb?…` のクエリへ移して読み直させる。
4. `/cb`（またはクエリ付きの `/`）で認可応答が決まる。`/favicon.ico` など認可応答でない接続は受け付けを続ける
   （認可コードフローが接続 1 本で終わるのと違い、リダイレクトと中継の 2 本以上を受ける）。
5. **`state` が一致しないトークンは失敗にする**（待ち受け中のポートへ別の誰かがトークンを送り込む CSRF 対策）。
   拒否（`error=access_denied`）とエラーは何も保存しないので `state` を問わない。
6. 締切は 120 秒（呼び出し側が外から掛ける）。

### 3.3 トークンの寿命

- pCloud のトークンに**リフレッシュトークンは無い**。応答にも有効期限が無いため、保存時の有効期限は **1 年の仮置き**
  （`PCLOUD_TOKEN_LIFETIME`）。
- 実際の失効はサーバー側で決まる。失効したトークンは 2094（不正なトークン）で返り `AppError::Unauthorized` になるので、
  利用者は再ログインする。
- 応答の `hostname`（`api` / `eapi`）は**保存しない**（§4）。
- ユーザー情報は `userinfo` を両ホストへ順に試し、`result: 0` のほうの `email` を採る（どちらも駄目なら空）。
  取得失敗はログインの失敗にしない。

### 3.4 保存

`STORAGE_KEY_PCLOUD = "pcloud_token"`（DPAPI 暗号化。`pcloud_token.dat`）。`config.toml` に資格情報は書かない
（`[pcloud]` は `enabled` だけ。[configuration.md](../operations/configuration.md)）。

---

## 4. リージョンの解決

アカウントごとに `api.pcloud.com`（US）か `eapi.pcloud.com`（EU）の一方だけが通る。**他方へ投げた正しいトークンも 2094 で返る**
ので、2094 だけでは「リージョン違い」か「本当に不正なトークン」か区別できない。

**ホストをトークンに持たせない。** `AuthToken` へサービス固有の欄を足さずに済ませ、保存形式を他のサービスと揃えるため、
リージョンは FS 側が実際の要求で決める。

`PCloudProvider::api_request`（`api_call` は `put_body = None` の薄いラッパー）が**唯一の口**で、読み取りも書き込みも
アップロードの小さな PUT も同じ規則を通る:

| 状況 | 動作 |
| --- | --- |
| `CloudHttp.base_url` が空でない | そのホストに固定（解決を通さない。テストの継ぎ目） |
| そのトークンのホストが解決済み | **そこだけ**へ投げる。2094 / 1000 は `Unauthorized`（再試行しない） |
| 未解決 | 候補を順に**実際の要求そのもの**で試す。2094 / 1000 なら次の候補へ。それ以外（成功・他のエラー）を返した候補を**トークン単位でキャッシュ**してその結果を返す |
| 全候補が 2094 / 1000 | `Unauthorized` |

リージョン違いは認証の段階で弾かれ副作用が無いので（実測）、`createfolder` のような作成系でもこの再試行は安全。
同期の `open_read` / `open_write` も同じ解決を使う（`block_on_async` で `api_call` を回す。`open_write` は先に `stat` で
リージョンを解決・キャッシュし、書き込み本体＝別スレッドはそのホストへ直接送る）。

---

## 5. エラーの写像

pCloud は失敗でも **HTTP 200** を返す。判定は本文の `result`（と文言 `error`）で行い、`map_api_error` の 1 関数に集約している。

| `result` | 意味 | `AppError` |
| --- | --- | --- |
| 0 | 成功 | — |
| 2094 | 不正なトークン（リージョン違いも同じ） | `Unauthorized` |
| 1000 | Log in required | `Unauthorized` |
| 2009 | File not found | `PathNotFound("pcloud://…")` |
| 2005 | Directory does not exist | `PathNotFound("pcloud://…")` |
| 2004 | File or folder already exists | `AlreadyExists(<衝突した名前>)` |
| 2006 | Folder is not empty | `PCloudError`（専用の `AppError` は無い。Box の `folder_not_empty` と同じ扱い） |
| 2001 | 不正な名前（`/` を含む等） | `PCloudError` |
| 2008 | 容量超過 | `PCloudError` |
| その他 | — | `PCloudError("<method>: <result> <error>")` |

- `AlreadyExists` に載せる文字列は、作成系の `create_dir` / `create_file`、`rename` / `move_one` / `copy_one` が
  衝突した**名前**へ差し替える（Box の `item_name_in_use` → `AlreadyExists(name)`、Dropbox の `path/conflict` と同じ写像）。
- HTTP 自体の失敗: 401 は `Unauthorized`、それ以外の非 200 と接続断は `PCloudError("<method>: HTTP … ")`。
- `AppError::PCloudError` の表示キーは `error-pcloud`（引数 `message`）。

---

## 6. ファイルシステムのブラウズ

| 項目 | 内容 |
| --- | --- |
| 一覧 | `GET /listfolder?folderid=<n>&timeformat=timestamp` → `metadata.contents[]`。**ページング無し**（全件一括）なのでカーソルは常に `None` |
| 要素 | `id`（`d…`/`f…`）, `name`, `isfolder`, `folderid`｜`fileid`, `parentfolderid`, `size`（ファイルのみ）, `modified`, `created`（`timeformat=timestamp` で Unix 秒の整数） |
| メタデータ | ファイルは `GET /stat?fileid=<n>`、フォルダーは `listfolder` に `nofiles=1`。ルートの名前（pCloud は `"/"`）はアプリ側の綴り `pCloud` へ揃える |
| 存在しない id | ファイル 2009、フォルダー 2005（どちらも `PathNotFound`） |
| 名前の同一性 | `NameEquivalence::Exact`（大文字小文字を区別。§8） |

---

## 7. ファイル操作

### 7.1 実装状況と使う API

すべて `GET`（`uploadfile` のみ `PUT`）で、`Authorization: Bearer <token>` を付ける。

| 操作 | メソッド | pCloud API |
| --- | --- | --- |
| 一覧 | `list_page` | `listfolder` |
| メタデータ | `get_metadata` | `stat`（ファイル）／`listfolder?nofiles=1`（フォルダー） |
| ダウンロード | `open_read` | `getfilelink?fileid=` → `https://<hosts[0]><path>` を**認証ヘッダー無し**で GET（`Range` に 206） |
| フォルダー作成 | `create_dir` | `createfolder?folderid=&name=` → `pcloud://d<folderid>` |
| ファイル作成 | `create_file` | `POST uploadfile?folderid=&nopartial=1&renameifexists=1`（0 バイトなので空のファイル部 1 つの multipart。§7.3）。返った名前が要求名と違えば別名ファイルを `deletefile` で消して `AlreadyExists` |
| アップロード（上書き） | `open_write` | `stat` で親と名前を得て `PUT uploadfile?folderid=<親>&filename=<名前>&nopartial=1`（同じ fileid へ上書き） |
| 改名 | `rename` | `renamefile?fileid=&toname=&noover=1`／`renamefolder?folderid=&toname=&noover=1` |
| 移動 | `move_one` | `renamefile?fileid=&tofolderid=&noover=1[&toname=]`／`renamefolder?folderid=&tofolderid=&noover=1[&toname=]` |
| コピー（ファイル） | `copy_one` | `copyfile?fileid=&tofolderid=&noover=1[&toname=][&mtime=]` |
| コピー（フォルダー） | 共通層の `copy_tree` | `createfolder` で器を作り、配下を `copyfile` で 1 件ずつ（`copyfolder` は使わない） |
| 削除 | `delete_one` | `deletefile?fileid=`／`deletefolderrecursive?folderid=`（どちらもごみ箱行き） |
| 空フォルダー削除 | `remove_empty_dir` | `deletefolder?folderid=`（空でなければ 2006） |
| 更新日時の変更 | `update_modified_time` | 自分自身への `copyfile`（`fileid`, `tofolderid=<親>`, `toname=<自分の名前>`, `mtime`, `ctime=<元の作成日時>`。親・名前・作成日時は `stat`。**`noover` は付けない**） |
| 属性変更 | `set_attributes` | ❌ 非サポート（`Unsupported`） |

### 7.2 衝突の扱い

衝突は**サーバーに任せず、必ず `noover=1` を付けて 2004 で止める**（`renamefile` / `copyfile` は付けないと黙って上書きする。§8）。
衝突解決（上書き・両方残す・スキップ）は共通基盤側の責務で、既存同名の判定は 2 つの口から入る:

- 同一アカウント内の copy/move — 非同期の `find_existing`（子を列挙して**大文字小文字を区別して**名前一致）。
- 別 FS からのコピー・新規作成の一意名の採番（`unique_name::name_exists`）・既存フォルダーへの降下（`ensure_dest_subdir`）—
  同期の `resolve_existing`。中身は `find_existing` の同期ラッパーで、見つかった項目の**実 id**（`d…` / `f…`）を返す。

`resolve_existing` は **override 必須**。既定の `Ok(None)` は `requires_create_before_write() == true` と組むと
「既存なし」と決め打ちされ、採番が効かず `createfolder` / `uploadfile` が 2004 で落ちる。

### 7.3 アップロード

- 本文は**ファイルの生バイト**（multipart でない）。`Content-Length` が必須で明示する
  （reqwest は本文の長さヘッダーを付けないことがある。#1077 / #1080）。
- **0 バイトだけは `PUT` で送らない。** 長さ 0 の `PUT uploadfile` はサーバーが**約 2 分応答を返さない**
  （ファイルはその後で作られる。実機検証で新規ファイル作成が 2 分固まり、その間 pCloud の後続ジョブも待たされて発覚）。
  本文の無い `POST` は即 200 だが何も作らない。**空のファイル部 1 つを持つ `multipart/form-data` の `POST`** なら
  0.7 秒以内に作られ、`renameifexists`・同名の上書き（同じ fileid のまま 0 バイト）・UTF-8 の名前も `PUT` と同じに振る舞う。
  名前は**ファイル部の `filename`** が使われ、クエリの `filename` は無視される（2026-10-20 実測）。
  `create_file` と、0 バイトへの上書き（`PCloudWriter` の `flush`）の両方がこの形で送る（`empty_upload_form`）。
- `PCloudWriter` は書き込みを一時ファイル（`tempfile::tempfile()`）へ溜め、**明示的な `flush`** で長さを確定して 1 回の PUT として送る。
  `size_hint` は当てにならず、チャンク転送は使えないため。進捗は送ったバイト数、キャンセルは 64KiB の塊の境界で確認する。
- **`Drop` では送らない**。書き込み前に中断された経路で空の本文を送ると、上書き対象の既存ファイルが 0 バイトになる。
- 分割アップロード（`upload_create` / `upload_write` / `upload_save`）は使わない（対象外、§9）。

### 7.4 ポリシー hook の宣言値

| hook | 値 | 理由 |
| --- | --- | --- |
| `requires_create_before_write` | `true` | ID 系。`{親}/{名前}` を綴っても有効な id にならないので、書き込み前に `create_file` で実 id を得る（`open_write` は既存 fileid への上書き） |
| `supports_exclusive_create` | `true` | `create_file` は `renameifexists=1` で別名に逃がし、別名になったら片付けて断るので、既存の実体を変えない（#2627） |
| `copies_folders` | `false` | `copyfolder` は `toname` を無視し同名フォルダーへ中身を混ぜる。共通層が器の作成＋配下 1 件ずつのコピーに置き換える |
| `deletes_permanently` | `false` | `deletefile` / `deletefolderrecursive` はごみ箱行き |
| `trashes_restorably` | `false` | ごみ箱の一覧・復元 API は OAuth トークンでは 1000 で使えない。`trash_one` / `untrash_one` は実装しない |
| `timestamp_change_support` | `ModifiedOnly` | 更新日時だけ変えられる（自己コピー）。作成日時を指定の値にする操作は宣言しない（自己コピーでは `stat` の作成日時を `ctime` で渡し直して保つだけ） |
| `server_side_ops_preserve_modified_time` | `false`（既定） | `copyfile` は `mtime` を載せないと modified がコピー時刻になるので、出所の日時を引いて載せる。改名・移動は日時を使わない（§8） |
| `set_attributes` | `Err(Unsupported)` | pCloud に属性の概念が無い |
| `name_equivalence` | `Exact` | 大文字小文字を区別する |
| `base_url()` | 空文字 | リージョンは `api_call` が決める（§1.2 / §4） |

### 7.5 非同期とスレッド

HTTP の async は Tokio で同期の `FileSystem` 契約へ橋渡しする。`open_read` / `open_write` / `resolve_virtual_path` の同期入口は
`block_on_async`、ダウンロードは `spawn_streaming_download`（専用スレッド＋自前の単一スレッド Tokio ランタイム）、アップロードの flush は
`block_on_async`。いずれも UI スレッドでは実行しない（ジョブスレッド）。

---

## 8. 実測で分かった落とし穴

2026-10-20、実アカウント（US）。文書や常識と異なるものを含む。

| 項目 | 実測 | 対処 |
| --- | --- | --- |
| エラーの返し方 | 常に HTTP 200。本文の `result` で判定 | `api_call` で `result` を見る。HTTP ステータスだけで判定しない（テスト `result_nonzero_on_http_200_is_error`） |
| リージョン違い | 正しいトークンでも他方のホストは 2094 | §4 の解決規則 |
| `renamefile` | **同名の既存ファイルを黙って上書きする**（応答に `deletedfileid`）。**`noover=1` を付けると 2004 で止まる**（文書に無いが実測で効く） | rename / move に常に `noover=1`（テスト `rename_sends_noover` / `move_sends_noover`） |
| `renamefolder` | 同名があると 2004（`noover=1` も付けておく） | 同上 |
| `copyfile` | `noover=1` で既存があれば 2004。付けないと上書き。`mtime` 無しのコピーは modified=今 | `noover=1` と、出所の更新日時を `mtime` で載せる |
| `copyfolder` | **`toname` を無視し、同名フォルダーがあると中身を混ぜる** | 使わない。`copies_folders() == false` で `copy_tree` に任せる |
| `uploadfile` | **同名があれば同じ fileid のまま上書き**（中身・modified・created が新しくなる）。`renameifexists=1` で上書きせず `a (2).txt` のような別名で作る。`mtime` を付けると modified（と created）がその値になる。応答の `metadata` / `fileids` は**配列** | `create_file` は `renameifexists=1`＋別名なら片付けて断る。`open_write` は同名上書きを利用して同じ fileid を保つ |
| 本文 | multipart でなく生バイト。`Content-Length` 必須。**長さ 0 の `PUT` は約 2 分応答が無い** → 0 バイトは空のファイル部の multipart `POST` | §7.3 |
| 名前 | **大文字小文字を区別する**（`a.txt` と `A.TXT`、`dirA` と `DIRA` が同じフォルダーに共存）。UTF-8 はそのまま往復。`/` は 2001、`:` `*` は通る | `NameEquivalence::Exact` |
| `listfolder` | ページング無し（全件一括）。存在しない folderid は 2005 | カーソルは常に `None` |
| `getfilelink` | `{hosts, path, expires}`。`https://<hosts[0]><path>` を**認証ヘッダー無し**で GET すると本体。`Range` に 206 | `reader.rs` |
| 自分自身への `copyfile` | `fileid=X&tofolderid=<親>&toname=<自分の名前>&mtime=T` で **modified を T に変えられる**（fileid は変わらない）。**`ctime` を渡さないと created が今になる** → `stat` で得た作成日時を `ctime` で渡し直すと保たれる（2026-10-21 実測。PR #2747 レビュー P2）。`noover` を付けると自分と衝突して 2004 | `update_modified_time` |
| 改名での modified | 改名で modified は変わらない | `rename` / `move_one` は `modified` 引数を使わない（`ModifiedOnly` 宣言で出所日時を引かれても無視する） |
| 削除 | `deletefile` / `deletefolderrecursive` はごみ箱行き（成功は result 0、再削除は 2009）。`deletefolder` は空でなければ 2006 | 削除は `deletes_permanently() == false` |
| ごみ箱 API | `trash_list` / `listtokens` などは **OAuth トークンでは 1000** で使えない | ごみ箱からの復元は対象外 |
| `userinfo` の項目 | 文書の `uid` は実際は `userid` | 表示には `email` のみ使う |
| ID | フォルダー `metadata.id = "d<folderid>"`、ファイル `"f<fileid>"`。ルートは `folderid=0`・`id="d0"`・`name="/"` | `pcloud://d…` / `pcloud://f…` |

---

## 9. 対象外

次は実装していない（または実機で使えない）。

- **Crypto**（暗号化フォルダー）
- **共有リンク**（`pcloud` の公開リンク・招待）
- **ごみ箱からの復元**（OAuth トークンではごみ箱 API が 1000 で使えない）
- **サーバー側検索**（`supports_search` は偽。再帰走査のまま）
- **ブラウザーで開く**（`browser_url`）、**クリップボードの Web URL**（`path_text` の Web URL 合成。pCloud の Web URL は未実測で、
  アドレスバー表記へのフォールバックのまま）
- **分割アップロード**（`upload_create` / `upload_write` / `upload_save`）。一時ファイルへ溜めて 1 回の PUT で送る

---

## 10. 設定

`config.toml` の `[pcloud]` は `enabled` だけ（既定は非表示）。ログインは［ネットワーク］メニューの「pCloud ログイン」から。
資格情報の設定は不要。詳細は [configuration.md](../operations/configuration.md)。
