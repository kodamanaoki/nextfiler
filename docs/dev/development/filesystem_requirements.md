# 新しい FileSystem 実装の最低要件と基盤選択ガイド

NextFiler に**新しい種類のファイルシステム**（クラウド・接続型プロトコル・疑似ルート等）を
追加するときの、**最低要件チェックリスト**と、**どの共通基盤に乗せるかの判断フロー**をまとめる。

- クラウド（HTTP）を追加する具体手順は
  [`cloud_storage_providers.md`](cloud_storage_providers.md) を参照（本書はその上位の判断ガイド）。
- アーカイブ形式の追加は [`archive_providers.md`](archive_providers.md) を参照。

---

## 1. どの基盤に乗せるか（判断フロー）

新 FS は、まず既存の**汎用基盤**に乗るかを検討する。乗るなら「provider（trait 実装）を差し込む」
だけで `FileSystem` / `WritableFileSystem` を得られ、列挙・進捗・cancel・エラー整形などの共通ボディを
再利用できる。3 基盤のいずれにも乗らない場合のみ、`FileSystem` を 1 から実装する。

```text
新しいストレージ/プロトコルを追加したい
│
├─ HTTP ベースか？
│   ├─ Yes ─ OAuth + ステートレス REST（件数ベースの逐次 delete/copy/move・
│   │        cursor / offset / pageToken ページング）か？
│   │        ├─ Yes → ① RestCloudFileSystem<P> + trait CloudProvider
│   │        │         （例: Dropbox / Box / Google Drive）
│   │        └─ Microsoft Graph（root:/{path}・202+monitor ポーリング）か？
│   │            └─ Yes → ② GraphFileSystem<P> + trait GraphProvider
│   │                      （例: OneDrive / SharePoint）
│   │        ※ WebDAV（PROPFIND/XML マルチステータス）は HTTP だが REST-JSON/cursor と
│   │           構造が異なり ①② に乗らない → FileSystem を直接実装（§4 の写像を参照）。
│   │        ※ S3（SigV4 署名 + XML）も同様。認証がリクエストごとの署名で、①の
│   │           「1 操作 1 トークン」に乗らない → FileSystem を直接実装（§4）。
│   │        ※ Seafile（Web API + 固定トークン）も同様。OAuth ではなく、衝突時に
│   │           サーバーが黙って改名するため事前確認を FS が持つ → 直接実装（§4）。
│   │        ※ MEGA（独自 API + エンドツーエンド暗号）も同様。名前も内容もクライアントで復号し、
│   │           ツリーを丸ごと持つ必要があるため ①② に乗らない → 直接実装（§4）。
│   └─ No ── ステートフルな接続型プロトコル（セッション確立・接続維持・再接続が要る）か？
│            └─ Yes → ③ ConnectionFileSystem<P> + trait ConnectionProvider
│                      （例: SFTP / FTP・FTPS。ネットワークでなくても、セッションを開いて
│                        使うデバイス API は乗る——WPD（MTP/PTP）、§4）
│
└─ いずれの汎用基盤にも当てはまらない
   （合成/疑似ルート・アーカイブ・OS 委譲など）
   → FileSystem を直接実装する（§3 の最低要件を満たす）
      例: SectionRootFileSystem / ArchiveFileSystem（物理書庫の ZIP は `as_writable` も返す。
          書き込みバッチと `backing_file`、#1477。§3.2 / §3.4）/ LocalFileSystem /
          ShellFileSystem / SmbConnectionManager（OS の UNC マウントへ委譲）
```

### 3 つの汎用基盤の要約

| 基盤 | trait | 位置 | 適するプロトコル | 特徴 |
|------|-------|------|------------------|------|
| ① `RestCloudFileSystem<P>` | `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | Dropbox / Box / Google Drive | OAuth + ステートレス HTTP。async(reqwest) を `block_on_async` で同期橋渡し。cursor ページング。 |
| ② `GraphFileSystem<P>` | `GraphProvider` | `infrastructure/graph_filesystem.rs` | OneDrive / SharePoint | Microsoft Graph 双子。202+monitor ポーリング。 |
| ③ `ConnectionFileSystem<P>` | `ConnectionProvider` | `infrastructure/connection_filesystem.rs` | SFTP / FTP・FTPS / WPD | ステートフル接続。セッション/プール/再接続/タイムアウトを共通化。**同期実装**（tokio 不要）。 |

> **SMB は基盤に乗らない例外**: SMB はファイル操作を Windows の UNC マウント
> （`WNetAddConnection2W`）経由で `LocalFileSystem` に委譲するため、ユーザー空間で
> プロトコルを喋る ③ とは別物。接続管理だけを `SmbConnectionManager` が担う。

---

## 2. `FileSystem` / `WritableFileSystem` トレイトの全体像

`src/domain/file_system.rs` を参照。`FileSystem` はパスの**読み取り面**、`WritableFileSystem` は
**変更面**で、書き込み可能な FS は `as_writable()` で後者を返す。

---

## 3. 最低要件チェックリスト（`FileSystem` を直接実装する場合）

汎用基盤に乗せる場合は provider trait 側（§1 の表）が大半を肩代わりするため、ここは
**基盤に乗らず 1 から実装する**ときの必須項目。

### 3.1 必須メソッド（デフォルト実装なし ＝ 実装必須）

| メソッド | 役割 | 最低限の実装 |
|----------|------|--------------|
| `list_directory(path, sink, cancel)` | ディレクトリ列挙 | 得られた項目を `sink.push_batch()` へ 1 回以上のバッチで渡す。`cancel` がセットされたら `Err(AppError::OperationCancelled)` を返してよい。 |
| `exists(path)` | 存在判定 | 真偽を返す（`get_item` の成否で代用可）。**失敗の型を持つ FS（通信・認証を伴う）は `try_exists` も上書きし**、`get_item` / `stat` の `Result` を `exists_from_lookup` に通して `PathNotFound` だけ `Ok(false)`、他は `Err` にする（`exists` はその `unwrap_or(false)`、#2139）。既定の `try_exists` は `exists` を `Ok` で包むので、失敗が「確かに無い」に化けてタグ掃除の恒久削除の根拠になる。 |
| `list_drives()` | ドライブ一覧 | 概念が無ければ `Ok(vec![])`。 |
| `get_item(path)` | 単一項目のメタデータ | `FileItem`（name/path/file_type/size/last_modified/attributes）を返す。 |

**作成日時（`FileItem::created`、#1500）は任意**。`FileItem::new` の引数ではなく後付けの
`with_created()` で載せる形なので、供給できない FS は**何も書かなくてよい**（`None` が既定で、
「作成日時」列は `----` になる）。

載せる条件は「列挙のコストが目に見えて増えないこと」で、**判断は実測で行う**。ローカル FS は
`WIN32_FIND_DATAW.ftCreationTime` が既に手元にあり追加コストゼロ。`ShellFileSystem` は既に開いて
いるプロパティストアへの `GetValue` が 1 回増えるが、547 件の `list_directory` で 19.30ms →
19.34ms（実行間のばらつき 19.3〜21.4ms に埋もれる。2026-08-17 実測）。逆に、**項目ごとの往復や
API 呼び出しを新たに増やしてまで載せてはならない**——列は既定非表示なので、払ったコストが
誰にも使われないフォルダーのほうが多い。

クラウド FS（#1748）は**既に投げている要求のフィールドを 1 つ増やすだけ**なので、この条件を
満たす。Graph（OneDrive / SharePoint）は `createdDateTime` が driveItem の既定プロパティで、
`$select` を付けていないため要求すら増えない。Google Drive は `fields=` に `createdTime`、Box は
`fields=` に `created_at`、WebDAV は PROPFIND の要求プロパティに `DAV:creationdate` を足す。
往復の回数はどれも変わらない。

**供給しない FS はそう決まっている理由まで書く。** 「まだ実装していない」と「概念が無い」は
どちらも列が `----` になるので、コードだけ見ても区別が付かない。

| FS | 作成日時 | 理由 |
| --- | --- | --- |
| ローカル / SMB | ✅ | `WIN32_FIND_DATAW.ftCreationTime`（追加 I/O ゼロ） |
| シェル名前空間 | ✅ | 既に開いているプロパティストアの `PKEY_DateCreated` |
| OneDrive / SharePoint | ✅ | `createdDateTime`（driveItem の既定プロパティ） |
| Google Drive | ✅ | `createdTime` |
| Box | ✅ | `created_at`（`content_created_at` ではない。あちらは任意申告） |
| WebDAV | ✅ | `DAV:creationdate`（RFC 4918 の**任意**プロパティ。未対応サーバーは 404 propstat で返すので `None`。**値に Unix エポックを詰めてくるサーバーがある**——Nextcloud 33 はコレクションがそれで、番兵として捨てないと全フォルダーが「1970/01/01」と表示される） |
| S3 | ❌ | オブジェクトに作成日時の概念が無い（`LastModified` のみ） |
| Seafile | ❌ | Web API の一覧・詳細が返すのは `mtime` だけ |
| MEGA | ✅ | `f` のノードの `ts`（ノードが作られた時刻）。更新日時は属性 `c` があればそれ、無ければ `ts` |
| SFTP / FTP | ❌ | POSIX に作成日時が無い |
| 書庫 | ❌ | 大半の形式が格納していない（`ArchiveEntry` にも無い） |
| Dropbox | ❌ | メタデータに相当する項目が無い（`client_modified` は**クライアント側の更新日時**であって作成日時ではない） |

**`FileItem::attributes` は Win32 の `FILE_ATTRIBUTE_*` のビット集合**である。相当する概念が無い
FS は 0 を入れる。**FS 固有のフラグを生で載せてはならない**。シェルの `SFGAO_*` は
`SFGAO_CANMOVE == FILE_ATTRIBUTE_HIDDEN == 0x2` のようにビット値が衝突しており、生で載せると
`FileItem::is_hidden()` / `is_reparse_point()` が誤判定する。実際、`ShellFileSystem` が SFGAO を
そのまま載せていたためにごみ箱の項目が全件「隠しファイル」と判定され、隠しファイル非表示（#835）の
フィルターで一覧が常に 0 項目になっていた（#1564）。変換は各 FS 実装の責任。

**実属性を別経路から取る FS では、名前空間側の答えと衝突する**（#1571）。`ShellFileSystem` は
サイズ・更新日時・実ファイル属性を `IShellItem2::GetPropertyStore(GPS_FASTPROPERTIESONLY)` +
`PKEY_Size` / `PKEY_DateModified` / `PKEY_FileAttributes` から取るが、実属性をそのまま載せては
ならない。ボリュームのルートの実属性は隠し＋システム（`C:` は実測 `0x16`）で、載せると隠し
ファイル非表示のときに PC からドライブが消える。取得に失敗したドライブは `0xFFFFFFFF`
（`INVALID_FILE_ATTRIBUTES`）を返し、載せると全ビットが立つ。`DIRECTORY` / `HIDDEN` / `SYSTEM` は
名前空間側（`SFGAO_*`）の答えを正とし、実属性からは `READONLY` や `REPARSE_POINT` のように
`SFGAO_*` では表せないビットだけを取る。

> `GPS_DEFAULT` を選んではならない。値を持たない項目に対して実体へ問い合わせに行くため、
> 到達できないネットワークドライブ 1 件で **513ms** ブロックした（実測）。`get_item` は UI
> スレッドからも呼ばれる。

### 3.2 よく上書きするデフォルトありメソッド

- `open_read(path)` — 読み取りストリーム。既定は `Unsupported` エラー。**読めるなら実装必須**。
- `open_read_bounded(path, limit, cancel)` — 先頭 `limit` バイトまでの読み取りストリーム（#1091）。既定は
  `open_read()` + `take(limit)` で、**遅延ストリームを返す FS はこのままでよい**（途中で drop すれば
  以降の転送は起きない）。`cancel` は読み口が止められる FS へ届けるための口（#2108）——書庫は
  `ArchiveProvider::read_entry_bounded()` へ渡して NAS の一過性エラーからの再開待ちと tar 系の
  エントリ境界で効かせ、provider の失敗はキャンセル済みなら `OperationCancelled` へ畳む
  （`list_directory` と同じ規則）。既定実装はトークンを見ない。上書きが要るのは次の 2 種類:
  - **`open_read()` が実体を丸ごと構築してから返す FS** — `ArchiveFileSystem` は
    `ArchiveProvider::read_entry()` でエントリ全体を `Vec<u8>` へ展開してから `Cursor` を返すため、
    読み側で打ち切っても戻ってきた時点で手遅れ。`ArchiveProvider::read_entry_bounded()` へ委譲して
    展開量そのものを抑える。
  - **`open_read()` を他 FS へ委譲する FS** — `SearchFileSystem` のように委譲するなら
    `open_read_bounded()` も同じ相手へ `cancel` ごと転送する。既定のままだと委譲先の上書きが呼ばれず、防御が
    黙って無効になる。

  「サイズを見てから読む」形の事前ガードだけでは足りない。`FileItem::size` は FS 由来の**申告値**で、
  実際に読めるバイト数の上限を保証しない（zip はヘッダーの申告を見ずに読み切り、`.gz` の ISIZE は
  2^32 の剰余、単体圧縮の `.bz2` / `.xz` / `.zst` / `.lz4` は列挙サイズが `0`）。先頭 N バイトだけ要る
  呼び出し側（プレビュー・リンクファイル解決・内容検索）は必ずこの入口を使う。
- `read_many_bounded(paths, limit, cancel, on_entry)` — 複数のパスを先頭 `limit` バイトずつまとめて読み、
  1 件ずつ `on_entry(添字, 結果)` へ届ける（#2636。各添字にちょうど 1 回、順は任意）。既定は各件
  `open_read_bounded()` を読み切る繰り返し。`ArchiveFileSystem` は `ArchiveProvider::read_entries_bounded()`
  へ委譲し、ソリッド 7z を 1 パスで復号する（1 件ずつだと N 件で O(N²)）。使うのは書庫内画像の
  サムネイル（`thumbnail.rs` の `ArchiveReadCoordinator`）。**他 FS へ委譲する FS は転送しなくても
  正しい**——既定実装は自分の `open_read_bounded()` を呼ぶので、そちらの転送がそのまま効く。
- **`open_read()` を他 FS へ委譲する FS（`SearchFileSystem` など）が `open_read_bounded()` と同じく転送すべき
  読み口が、あと 3 つある**。既定はどれも `open_read()` 相当で、転送しないと委譲先の上書きが呼ばれず黙って
  無効になる。
  - `open_read_for_verify(path)`（#1387）— コピー後の検証で、書いたばかりの宛先を読み直す口。キャッシュを
    迂回できる FS（ローカル）が上書きする。
  - `open_read_with_password(path, source)`（#2187）— 暗号化書庫の鍵を調達しながら開ける版。尋ねてよいのは
    利用者が明示的に始めた経路（コピー／移動ジョブ）だけで、プレビュー・内容検索・ネスト進入は呼ばない。
    転送しないと、検索結果・タグ一覧を出所にしたコピーだけ鍵を尋ねなくなる。
  - `file_identity(path)` — 実体の識別子（ボリュームのシリアル番号と FileId）。取れなければ `None`
    （`None` は「別物」の意味ではない）。ハンドルを開くので UI スレッドから呼ばない。
- `preserves_listing_order()` — 合成リスティングで表示順を固定したいとき `true`。
- `name_equivalence()` — 名前をどこまで同一視する FS か（#970 / #1162）。パスの大小を区別するなら
  `NameEquivalence::Exact`。既定は `IgnoreCase`（Windows ローカル FS の挙動）。一括リネームの衝突検出が
  この宣言でキーの正規化を切り替えるため、区別するサーバー（`sftp://` / `ftp://` / `webdav://`）は
  必ず宣言する。書庫（`ArchiveFileSystem`、#1477）も `Exact`（provider の照合が厳密一致のため）。宣言し忘れると `readme.txt` → `README.TXT` が「自分自身への改名」と誤認され、既存
  ファイルとの衝突を検出できない（サーバー次第では黙って上書きになる）。OneDrive / SharePoint /
  Dropbox は既定のままでよい。Box は大小に加えて分音記号も区別しないので `IgnoreCaseAndAccents`
  （#1162）。Google Drive は同名共存を許すためパスキーでは扱えず、能力ベースの一意名解決
  （`resolve_existing`）の領分なので `Exact`。
  **粗い側へ倒しすぎないこと**: 実態より粗く畳むと別物が衝突と読まれ、クラウド転送の上書きが
  無関係なファイルを消す。細かすぎる宣言は 409 で止まるだけで実体は失われない。
- `get_display_name(path)` — この場所の表示名（タブのキャプション）。既定は
  `Path::file_name()` で、**境界パスの最終セグメントがそのまま見せられる FS だけ**が既定のままで
  よい。上書きが要るのは 2 種類:
  - **パスを見ても分からない名前を持つ FS** — シェル（COM 由来の `ごみ箱`）・検索
    （`検索: report type:image`）・タグ集約（定義表が持つタグ名）・Seafile（ライブラリ `/<repo_id>` は
    ライブラリ名。控え済みのときだけ答え、それ以外は `None`）・MEGA（区間が常にノードハンドルなので、
    取得済みのツリーから名前を引く。ルートはログイン名。未取得ならハンドルのまま）。
    疑似ルート（OneDrive / SharePoint / セクション見出し / サーバー共有のホスト名）やローカル
    （既知フォルダーのローカライズ名、#2320）も上書きする。書庫も上書きするが、返すのは既定と同じ
    最終セグメント。上書きする FS の網羅は `fn get_display_name` の grep を正典とする。
  - **境界パスの綴りが表示名でない FS** — URL 系クラウド（セグメントがパーセントエンコード
    済み）とフラット ID のクラウド（`to_fs_path()` が返すのは裸の id）。この場合は
    **`None` を返す**。呼び出し元（`Navigator::get_display_name`）は
    `FS → VirtualPath::file_name() → address_bar_path()` の順で名前を探すので、`None` で
    ドメイン側の復号済みの綴り・セグメント表示名へ落ちる。ここで既定のまま放置すると
    タブだけが `%E6%97%A5%E6%9C%AC%E8%AA%9E` になる（#1791。REST / Graph の両基盤で宣言済み
    なので、その上に乗る新サービスは何もしなくてよい）。**呼び出し元にサービス名の分岐を
    足して回らないこと** — 許可リストは次のサービスで必ず取りこぼす。
- `parent(path)` / `canonicalize_path(path)` / `resolve_canonical_path(path)` — 必要に応じて。
- `resolve_virtual_path(path)` — **祖先を持たないロケーション表現を持つ FS だけ**（既定は素通し）。
  フラット ID のクラウド（`gdrive://{id}` / `box://{id}`）がこれで、単一セグメントのパスへ
  **ルートまでの**チェーンを API で補う。`go_up()` と、タグ集約の「場所」列（#1778）が
  この 1 つの口を共有する。**部分的なチェーンは返さない**——途中から始まる絶対所在は自己整合して
  しまい、受け取り側の照合では気付けない。揃わないなら入力のまま返して空欄へ倒す。
- `unresolved_cause()` — **新しい FS は実装しない**（既定 `None`）。実装するのは
  `UnresolvedFileSystem` だけで、「まだ解決できていない場所」の埋め草であることを名乗る
  （#1802）。タブは必ず何らかの `FileSystem` を持つため、ログイン・接続の前に復元された
  クラウド／接続型のタブを**ローカル FS で埋めていた**のが元の欠陥——そのタブだけ名前が
  境界パスの綴りになり、列挙・転送は URL をローカルパスとして受けて「無効なファイル名です」に
  なる。`Navigator::prepare_refresh` はこれを唯一の根拠に FS を引き直すので、ログイン後は
  タブ切替・再列挙で復帰する。埋め草の `exists` は `false`（一意名の解決が「空いているか」を
  尋ねる用途）だが、`try_exists` は理由ごと `Err`（#2163）——既定の `Ok(false)` は「確かに
  無い」の契約に反する。現状の消費側（タグ掃除は resolver 経由・Undo の破棄は
  `as_shell_actionable` の関門）には埋め草が届かないが、タブの `current_fs` から `try_exists`
  を引く消費側が増えた時点で未ログインのタブが恒久削除の根拠になるので、先に塞いである。
- `retire()`（#1593、既定 no-op）— **このインスタンスを以後使わせない**。ホルダーがキャッシュから外すのと
  同じ場所で呼ぶ。`Arc<dyn FileSystem>` は既にタブ・実行中ジョブへ配られており、外しても配った先には届かない
  ので、これが配った先ごと無効化する唯一の手段（以後の操作は `AppError::FileSystemRetired` で失敗させる）。
  **資格情報やセッションを自分で保持している FS は実装が必須**（接続型 FS・WebDAV・S3・Seafile・MEGA）。クラウド FS
  は資格情報が共有の `AuthService` 側にあり、ログアウトでトークンが消えるので実装しない。retire したインスタンスは
  復活せず、開き直すとホルダーが保存済みプロファイルから新しいインスタンスを作る。
- `resource_key(path)`（#1475）— 並列実行の可否を決める資源キー。`None` は「FS インスタンスそのものが
  キー」（クラウド / 接続型の既定）。**ローカルと書庫だけが上書きする**。
- `backing_file()`（#1477）— この FS 全体が載っている物理ファイル（物理書庫の書庫 FS なら書庫ファイル）。
  既定 `None`。書庫 FS はペインごとに別インスタンスで、ポインター比較（`is_same_filesystem`）では同じ書庫を
  2 つのペインで開いても「別の FS」になるため、`is_same_store`（`backing_file` が一致する別インスタンスも
  同一とみなす）が自己転送・冗長転送の判定に使う。書庫の自己移動を断る `refuse_archive_self_move`
  （`application/job_manager/jobs.rs`）と D&D の判定（`domain/drop_target.rs`）がこの口を読む。
  ネストした書庫（一時コピー）は `None`。
- `filesystem_location(path)`（#2299）— 場所が実フォルダーに対応するなら、その絶対パス。対応しなければ
  `None`（Shell の名前空間ルートも `None`）。
- `namespace_parsing_name(path)`（#2416）— `path` が名前空間の場所の別名なら正規の解析名（Shell の
  `shell:RecycleBinFolder` → `::{645FF040-…}` など）。正規化が要らなければ `None`。

### 3.3 ケイパビリティ・アクセサ（既定 `None` ＝ 非対応）

- `as_writable()` → `Option<&dyn WritableFileSystem>`（変更操作に対応するなら `Some(self)`）
- `as_compressible()` → 圧縮/展開
- `as_shell_actionable()` → OS シェルの実行/プロパティ
- `as_web_openable()` → 外部オープン用 Web URL の提供（#857 / #858）
- `as_watchable()` → 外部変更監視（#693）
- `as_searchable()` → サーバーサイド検索 API（#1301）。`Some` を返すとバックエンドは 1 リクエストの検索へ
  切り替える（無ければ `list_directory` の再帰走査）。実装するのはクラウド FS と `ShellFileSystem`（S3 など実装しない FS は走査になる）
- `as_live_search()` → 検索結果一覧を起点フォルダーの監視イベントで追従させる口（#2250）。`SearchFileSystem` が、
  走査で結果を集めていて基底 FS が `as_watchable()` を持ち、条件が空でなく、空フォルダー検索（`empty:folders`）でない場合だけ `Some`
- `as_exportable()` → 本体バイトを持たない項目の**変換書き出し**（#1874）。`Some(self)` は「必ず変換する」ではなく、変換するかは項目ごとに `export_plan` が答える。**見に行くのはコピーと外部への D&D／貼り付けだけ**で、ハッシュ検証・ファイル分割・重複走査は `open_read` を直に呼ぶ

**これらを別の FS インスタンスへ丸ごと委譲するなら、`delegation_base()` で基底 FS を名乗ること**
（#1763）。同一性判定（`is_same_filesystem`）はインスタンスの番地で答えるので、名乗らないと
「読み書きも OS シェル操作も基底が行うのに、基底とは別の FS」という状態になる。冗長（no-op）
ガード・自己/子孫への move 拒否・D&D の既定 move・ネイティブ転送の振り分けが**その FS を出所に
した途端に軒並み効かなくなる**——検索結果（`SearchFileSystem`）で実際に起きた。名乗るのは自分の
1 段下だけでよく、入れ子は `is_same_filesystem` 側が剥がし切る。書き忘れは
`tests/filesystem_delegation_identity_test.rs` が落とす。

`as_shell_actionable()` と `as_web_openable()` は**実行（Enter / ダブルクリック）の受け皿**で、
`FileExecuteController::open_file_item` がアクティブペインの FS に対して
シェル能力 → Web URL 能力 の順に評価する。どちらも `None` の FS では開く先が無いため
`ExternalOpenUnavailable` をトーストで知らせる（無反応にはしない）。OS シェルで直接開けない
FS（クラウド）は `as_web_openable()` を実装すること。

この評価の**前段**に、リンクファイル（`.lnk` / `.url`）の参照先解決が入る（#1054 / #1055 /
#1062）。投入は FS 種別に依らず、`ShortcutResolveJob` が同じ `as_shell_actionable()` で解決の
入口を選ぶ:

| 置き場所の FS | 入口 | 読み方 |
| --- | --- | --- |
| シェル能力あり（ローカル / シェル名前空間 / 検索） | `ShortcutResolver::resolve` | パスをそのままシェル API へ渡す |
| シェル能力なし（クラウド / WebDAV / S3 / Seafile / MEGA / FTP / SFTP / アーカイブ） | `ShortcutResolver::resolve_remote` | `open_read()` → 一時ファイル → 同じ解釈 |

そのため**リンクファイルを載せうる FS は `get_item()` と `open_read()` を実装していること**
（読めない・上限超過なら `Unresolved` として上表の従来経路へフォールバックし、無反応にはしない）。
サイズ上限は 2 段で効かせる: **`get_item()` のサイズで事前に弾く**（ダウンロードも展開も起こさない
速い経路）のに加え、実際の読み取りは **`open_read_bounded()` に上限を渡す**（#1091）。申告サイズは
実際より小さいことがあり（zip の嘘ヘッダー・`.gz` の ISIZE の剰余）、前者だけでは素通りする。
**サイズ 0（＝「不明」の代用値。単体圧縮の `.bz2` / `.xz` 等は `0` で列挙される）は拒否しない** —
展開量は後者が抑えるので読みに行ってよい。

リモート上のリンクファイルは、参照先の**開き方**も変わる:

- `.lnk` の参照先がファイル → リンクファイル自体をシェルへ渡せないので解決後のローカルパスを
  実行する（`ShortcutTarget::LocalFile`。引数・作業ディレクトリは失われる）
- `.url` の参照先が一般 Web URL → 解析した URL を `ShortcutTarget::WebUrl` で運びブラウザーへ渡す
  （ローカルのように `.url` 自体をシェルへ委ねると、リンクファイルその物が開いてしまう）。
  直接渡すのは `http` / `https` に限る

`WebOpenableFileSystem` は用途別に 2 メソッドを持つ（#858）。同じ項目でもデスクトップ
Office に渡すべき URL とブラウザーに渡すべき URL が別物になるサービスがあるため:

| メソッド | 必須 | 返すもの |
| --- | --- | --- |
| `browser_url(path)` | ✅ | 既定ブラウザーで表示するための URL |
| `document_url(path)` | 既定 `Err` | デスクトップ Office で開くための**ドキュメント直リンク** |

実行時は「Office 対象拡張子かつ `document_url()` が直リンクを返す」ときだけ Office URI
（`ms-excel:ofe|u|{url}` 等）へ包み、それ以外は `browser_url()` をブラウザーへ渡す。直リンクを
持たないサービス（Google Drive / Dropbox / Box）は `document_url()` を既定の `Err` のままに
しておけばよい。

この振り分けは `application/web_open.rs` の `web_open_uri()` に集約してある。ペイン内の実行
（`FileExecuteController::open_file_item`）と、`.url` のリンク先がクラウド上のファイルだった
場合（`ShortcutResolveJob`、#1063）の両方がこの関数を通るため、経路によって開き方が
食い違わない。

拡張子の判定（`office_uri::is_office_document`）は `document_url()` を**呼ぶ前**に行う。
直リンクの取得に API 往復を要する FS があるため、結果を捨てると分かっている呼び出しで
UI スレッドを待たせないこと。

### 3.4 `WritableFileSystem`（`as_writable` で `Some` を返すなら）

`create_dir_impl` / `create_file` / `rename` / `delete_items` / `copy_items` / `move_items` /
`duplicate_item` / `update_timestamps` / `set_attributes` を実装する
（`create_dir` は関門つきの提供メソッドで、実装するのは `create_dir_impl` のほう。後述）。
`open_write` は既定実装（`Unsupported`）があるので必須ではない（書き込める FS は実装する）。
`requires_create_before_write` / `supports_native_transfer` / `resolve_existing` は
デフォルトありで、id ベースや非ネイティブ転送の FS が上書きする。

**`supports_native_transfer` の既定は `true`**（`WritableFileSystem`）。§4 の
`ConnectionProvider::supports_native_transfer` の既定は `false` で、**逆**である。ネイティブ転送を
持たない `WritableFileSystem` は `false` を返して、同一インスタンスの copy / move も
`cross_fs_copy_items`（ストリーミング）へ流す。

デフォルトありで、必要な FS だけが上書きする宣言・口（網羅は `WritableFileSystem` の定義を正典とする）:

- `supports_exclusive_create()`（#1391 / #2627、既定 `false`）— `create_file` が**既存の実体を変えない**
  ことの宣言。既存に触らず `AlreadyExists` を返すか、既存とは別の新しい実体を作って返せるときだけ `true`。
  宣言するのは Local / SFTP / WebDAV / S3 / Seafile / MEGA / Graph（OneDrive / SharePoint）/ Box / Dropbox /
  Google Drive で、FTP と書庫は既定の `false`（2026-10 時点で実装を grep して全数確認）。偽の FS では
  チェックサムファイルのように「作ったものだけを自分の物として後始末する」処理が成り立たない。
- `reports_landed_identity()` / `landed_identity(written)`（#2763、既定 `false` / `None`）— 境界パスの
  区間が表示名でなく同一性（ノードハンドル）の FS の宣言と、書き込みで着いた項目の境界パスを引き直す口。
  ジョブ層は新規ファイルを `親/名前` の合成パスで `open_write` へ渡すが、その形は一覧の行のキーにならない。
  真の FS へのストリーミング転送（`copy_one_item`）は、ファイルの着地を `landed_identity` で引き直して
  実績（頂点・配下）に載せ、配下の着地も控え、`create_dir` の失敗を伝播する（合成パスは親にできない）。
  `landed_identity` は**通信しない**（書き込みの直後に手元の状態から引く）・**名前では引かない**。宣言するのは
  MEGA だけ。タグ追従はこの実績から宛先キーを組む。
- `supports_permanent_delete()`（#862、既定 `false`）— ごみ箱を経由しない恒久削除を保証できるか。
  通常の削除がサーバー側のごみ箱送りになる FS は `false` のままにする。
- `supports_trash_restore()` / `restore_trashed(items: &[TrashedItem], names, ..)`（#2712 / #2713 / #2756、既定
  `false` / 未対応エラー）— 通常削除でサーバー側ごみ箱へ送った項目を Undo で元へ戻せるか。宣言してよい
  のは、ごみ箱送りの結果から**戻す鍵（`TrashedItem::trash`）を得られる** FS だけ（Google Drive・Box・
  OneDrive 個人用・Dropbox・MEGA。業務用 OneDrive / SharePoint は `items/{id}/restore` が 400 `notSupported` なので、
  サイトの recycleBin（Graph beta）で戻す。削除の前後の一覧の差から鍵を取れた削除だけが Undo でき、取れなければ
  その削除は鍵なし＝Undo 不可。#2750。Dropbox のフォルダーは `files/restore` が rev 必須で削除後は中身を列挙できないため、削除前に
  控えた配下を鍵にする（#2751）。控えが取れない（大きすぎる・列挙に失敗した）フォルダーは鍵なし）。
  宣言した FS は `delete_items` が `TrashedItem{src: 元パス, trash: 鍵}` を返す（鍵が元パスと同じとは限らない。
  **消せた全項目が鍵を持つときだけ**返し、1 件でも鍵が無ければ材料なし）。`restore_trashed` の `src` は
  復元前に元の場所の衝突を確かめるためのもので、実績（`TrashRestoreOutcome`）は**鍵で**返す。上書きや
  改名を勝手にするサービスでは、別の項目がいれば復元を呼ばずに `AlreadyExists` で止める。
  完全削除（`delete_items_permanently`）はこの経路に乗せない。
  `can_move_to_trash(path)`（#1706、既定は真）は**項目ごと**の宣言で、ローカルでは名前の形
  （末尾ピリオド / スペース・裸の予約デバイス名）でごみ箱へ送れない項目を偽にする。
- `native_move_rewrites_data(srcs, dest)`（#2621、既定 `false`）— ネイティブ move が実質
  「コピーして消す」になるか。真だと検証つき移動は「コピー → 検証 → 一致した出所だけ削除」へ回る。
  ローカルは出所のどれかが宛先と別ボリュームのとき真。迷うときは真（遅くなるだけで出所は失わない）。
- `rename_batch(items, intent, owner, cancel, progress)`（#2346）— 一括リネームの口。既定は項目ごとの
  `rename` を逐次実行し、最初の失敗で止まる（自動ロールバックしない）。
- `set_attributes_masked(path, attributes, mask)`（#1464）— `mask` のビットだけを変える。既定は
  `set_attributes` へ委ねる。`set_attributes` の値は全ビットの絶対値で、ローカルでは圧縮 `C` / 暗号化 `E`
  の差分が実処理（解凍・復号）になるため、一覧や記録の値から書くときはこちらを使う。
- `open_overwrite_existing(path)`（#1369）— 既存ファイルの中身だけを置き換える書き込み口（作らない・
  属性を変えない）。既定は `open_write`。
- `begin_write_batch()` / `commit_write_batch()`（#1477）— 転送ジョブ 1 回ぶんの書き込みを挟む対の口。
  既定は何もしない。全体を書き直す形式（書庫）だけが、間の書き込みを仮置きして commit でまとめて確定する。
  `Err` の commit は仮置きが 1 件も確定していない契約で、呼び出し側は成功と報告した項目を失敗へ戻す。
  `backing_file()` を使う自己転送ガードは §3.2。
- タイムスタンプ・ゾーン系の宣言と口（`timestamp_change_support` / `read_timestamps` /
  `supports_attribute_change` / `supports_zone_identifier_removal` / `remove_zone_identifier`）— 既定は
  いずれも非対応。`timestamp_change_support` に FS 名は並べない（#1862。文書側の表は
  `docs/dev/specs/ui/dialogs/properties.md` の §4.3 だけ）。

- **作成・改名は `(親, 名前)` で受ける**（#1855）。`create_dir(parent, name, owner)` /
  `create_file(parent_path, base_name, owner)` / `rename(target, new_name, owner)` /
  `resolve_existing(dir, name)` はいずれも名前を別引数で取り、**呼び出し側が連結しない**。
  連結してから `Path::file_name()` / `Path::parent()` で割り戻す形は、**名前に区切りを
  持てる FS で壊れる**——Google Drive は項目名に `/` と `\` を許すので、`a/b` が名前 `b`・
  親「存在しない id」に割れる。パスベースの FS は実装側で `join_child`（ローカルは
  `Path::join`）して構わない。区切りを含む名前を弾くかは**サーバーが決める**ことで、
  境界の入口で一律に落とさない。

- **`create_dir` の `name` は空でない**（#1871）。実装するのは `create_dir_impl` のほうで、
  同名の提供メソッド `create_dir` が空を `InvalidPath` で弾いてから委譲する（`resolve_context`
  と同じ形, #1794）。**`create_dir_impl` を直に呼ばないこと。** 空を素通しすると落ち方が FS
  ごとに割れるうえ、S3 だけは落ちない——`join_key` が空を吸収してマーカーのキーがバケット
  直下では `/` だけ・キー配下では**親自身のキー**になり、前者は `/` という名前の実体を残し、
  後者は何も増えないのに成功として報告される。区切りと違って**空はどの FS にも存在し得ない**
  ので、受け付けるかをサーバーへ委ねる余地が無い。

- `copy_items` / `move_items` は**トップレベル項目ごと**に `TransferDest`（実宛先・上書き有無）を返す。
  実宛先を捕捉できない FS（クラウド/接続型）は空 `Vec` を返し、呼び出し側はそれを非可逆
  （Undo 対象外）として扱う。`delete_items` も同様に `TrashedItem`（ごみ箱内パス）を返す。
- **`copy_items` / `move_items` の `dest_names` は「宛先で名乗る名前」**（#1479）。`srcs` と同順で、
  列ごと `None`（改名しない呼び出し）でも要素ごと `None`（この項目は出所の名前のまま）でも従来の
  挙動になる。集中複写 / 集中移動だけがここを埋める。各要素は `file_name::is_generatable_name` を
  満たすことが呼び出し側で保証済みなので、**受け取った側で名前を検証し直す必要はない**。
  `is_plain_child_name` より条件が厳しい——あちらは既にある名前を宛先の 1 段として指せるかだが、
  こちらは**新しい名前を作る**ので、Windows が許さない綴り（`* ? " < > |`・制御文字・末尾の
  ドット / スペース・予約デバイス名・255 UTF-16 単位超え）を作らない側へ倒してある。予約名の
  判定はローカル FS の入力検査（`validate_new_file_name`）と `file_name::is_reserved_device_name`
  を共有する——別々に持つと、**片方だけが通す綴り**ができる（区切りを `.` にしたときの
  `CON.txt` が実際にそうだった）。
  - **改名して置くのはトップレベル項目だけ。** フォルダーを渡しても中身の名前は変わらない。
  - **宛先の同名検出はこの名前で行うこと。** 出所の名前で探すと、置く名前とは別の項目の有無を
    尋ねることになり、衝突を見落とす / 無関係な項目の上書き確認を出す。「両方残す」の別名も
    この名前から採る。読むのは `domain::file_system::dest_name_at` /
    `dest_rename_at`（3 分岐を 6 つの FS で書き下ろさないための窓口）。
- **1 回の呼び出しで途中まで進める FS は `*_partial` を上書きすること**（#1720 / #1764）。
  `copy_items_partial` / `move_items_partial` / `delete_items_partial` /
  `delete_items_permanently_partial` は「失敗しても実績を返す」版で、ジョブ層はこちらを呼ぶ。
  既定は非 partial 版への委譲（成功＝全件・失敗＝実績なし）なので、**1 件ずつ独立に成否が
  決まる FS だけ**が上書きすればよい。`Result` は「成功」と「実績」を同じ枠に載せているため、
  `Err` にすると実際に転送/削除できた分がジョブ層へ届かず、履歴に何も載らないまま直後の Undo が
  **一つ前の無関係な操作**を取り消す。
  - 転送の実績は `NativeCopyOutcome`（`copy_items_partial` / `move_items_partial` の戻り値は
    `(NativeCopyOutcome, Result<(), AppError>)`。#1904）。Undo 用の実宛先（`TransferDest`）とは別に、
    その転送が再現したフォルダーの更新日時（#1854）と運ばれなかった項目も運ぶ。`copy_items_partial` だけが
    末尾に `collect_verify_pairs: bool` を取り、真のときだけファイル単位の着地
    （`NativeCopyOutcome::verify_pairs`）を組む（#1387。組むには捕捉した全件の帰属計算が要るので、
    検証しない転送には払わせない）。
  - 削除の実績は `DeleteOutcome` で、`trashed`（**復元の材料**）・`deleted`（**消えたものの
    同一性**）・`deleted_any`（**実変更の印**）を分けて持つ。ごみ箱内パスを捕捉できない FS でも
    `deleted` と `deleted_any` は埋めること——材料が無いことは「消えなかった」ではない。
    件数から導くと、成功したクラウド削除が「何も起きなかった」に化ける
    （`DeleteOutcome::from_progress` が規則を 1 か所に置いている）。
  - `deleted` は**控えめ**に、`deleted_any` は**強気**に。前者は消費者が「この項目に触って
    よい」と読む枠（実在する項目を載せるとそのタグが黙って消える）、後者は「履歴を飛び越え
    させない」ための枠（名指しできないだけで実体は失われていることがある）。**兼ねると
    どちらかの側で必ず嘘になる。**
  - `delete_items_permanently_partial` の既定は `delete_items_permanently` へ委譲する。
    `delete_items_partial` へ委譲してはいけない——恒久削除だけを別実装で持つ FS
    （ローカルの `FOF_ALLOWUNDO` を外す経路）では、それだとごみ箱送りに化ける。
- **`supports_native_transfer` が `true` なら、`copy_items` / `move_items` は渡された
  `ConflictResolver` を必ず使うこと**（#1153）。この経路はジョブ層の `cross_fs_copy_items`
  （＝競合を尋ねる場所）を通らないので、宛先の同名検出と `Overwrite` / `Skip` / `KeepBoth` /
  `Cancel` の反映は FS 側の責務になる。無視すると既存を無確認で壊す。OS のネイティブ確認 UI を
  持つ FS（ローカル）だけが例外だが、その場合も**リゾルバから 2 つの値を読む義務がある**——
  `ConflictResolver::is_preapproved()` で二重確認を抑止し（#940）、
  `ConflictResolver::unattended()` で無人モードの既定動作を自前の UI の代わりに適用する
  （#1448）。どちらも読まないと、応答する者のいない確認ダイアログで操作が止まる。
  無人モードの 4 方針（上書き / スキップ / 両方残す / 新しい方を残す）は、**既存フォルダーへは
  マージして衝突したファイル単位で適用する**——`cross_fs_copy_items` がそうしているので、
  トップレベルごと落としたり別名にしたりすると、同じ設定・同じ操作が宛先の種類で別物になる。
  OS のシェル任せにすると粒度が揃わないことがある（ローカルの `FOF_RENAMEONCOLLISION` は
  フォルダーをマージせず丸ごと別名にする。実測）ので、**フラグに預けきりにせず粒度を実 FS で
  測ること**。
- **「空のときだけ消す」削除は `remove_empty_dir` で、空でなければ必ず `Err` を返すこと**
  （#2029）。降下集約（#1984）の移動が運び終えたあとに開いた出所フォルダーを深い順に始末する
  原語で、サブフォルダー内容の引き上げ（#1439）も同じ原語で器を消す。**子を消す実装は禁止**
  （`remove_dir_all` 相当）。「空か」を先に列挙して確かめてから再帰削除を呼ぶ形も禁止——確認と
  削除の間に競争が入り、列挙が返さなかった子・方針どおりスキップした子・運べなかった子が
  残っていても消える。成立するのは削除そのものが空でないと失敗する原語か、削除が子に一切
  触れない構造だけで、**既定は「持たない」＝何もしない**（消せないことは失うことではない）。
  再帰削除しか無い API の FS は override しない（`delete_one` を呼び直す実装を書かない）。
  対応の現状:
  - ローカル: `std::fs::remove_dir`（`crud::remove_empty_dir`。reparse point は
    `symlink_metadata` で見て拒む——ジャンクションはリンク先が空でなくても消える）
  - SFTP: `SSH_FXP_RMDIR`（空でないと `SSH_FX_FAILURE`）／ FTP: `RMD`（主要サーバーは
    `rmdir(2)` 相当で空でないと 550）。`ConnectionProvider::remove_empty_dir` の既定は
    「持たない」
  - Box: `recursive=true` を**付けない** `DELETE /folders/{id}`（空でないと 409
    `folder_not_empty`）。`CloudProvider::remove_empty_dir` の既定は「持たない」
  - pCloud: `deletefolder`（`deletefolderrecursive` でない方。空でないと 2006）
  - WPD（MTP/PTP）: 子を列挙して 1 つでもあれば拒み、そのうえで再帰の旗を付けない
    `IPortableDeviceContent::Delete`。列挙のあとに子が増えても削除自体が非再帰なので巻き込まない
    （先に列挙して再帰削除する禁止形とはここが違う）
  - S3: フォルダーはマーカーキー + `CommonPrefixes` で、マーカーの `DeleteObject` は子に触れない。
    契約の「空でなければ失敗する」は配下の列挙 1 往復で満たす（競争があっても失うものが無い
    構造だから許される例外）
  - **持たない**: Google Drive（`DELETE /files/{id}` は再帰）／ Dropbox（`files/delete_v2` は
    再帰）／ Graph = OneDrive・SharePoint（`DELETE driveItem` は再帰）／ WebDAV（RFC 4918 の
    `DELETE` はコレクションごと）／ Seafile（ディレクトリの `DELETE` は再帰）／ MEGA（`d` もごみ箱への
    `m` も配下ごと動く。#2785）
- **リンクを持つ FS では、`delete_items` / `delete_items_permanently` / `update_timestamps` /
  `read_timestamps` はリンク自体を対象にし、リンク先を辿らないこと**（#1402）。辿るとリンク先の
  実データを壊す（削除なら中身が消え、タイムスタンプ変更ならリンク先の日時が書き換わる）。
  Windows ローカル FS では `CreateFileW` に `FILE_FLAG_OPEN_REPARSE_POINT` を渡し、メタデータの
  読み取りは `symlink_metadata` を使う（`std::fs::metadata` は辿る）。SFTP も同じ理由で
  `symlink_metadata` の種別判定を経てから削除する（`sftp_filesystem/provider.rs` の
  `delete_recursive`）。読み書きで対象が食い違うと、Undo がリンク先の旧値をリンク自体へ書く。
- **改名で昇格の確認・UAC を出しうる FS は `rename_without_elevation` を override し、確認を出さずに
  権限不足で失敗させること**（#2347）。既定は `rename`（owner なし）で、昇格の UI を持たない FS は
  override しない。ローカル FS は `rename` がシェル経由（保護された場所で確認と UAC を出す）なので、
  `MoveFileExW` の直接改名（`crud::rename_without_shell`）で override している。呼び出し側は、後続の
  書き込みが昇格できない手順（リンクで置き換えるときの退避と戻し）でこちらを使う。
  恒久削除も同じで、**削除で昇格の確認・UAC を出しうる FS は `delete_permanently_without_elevation` を
  override すること**（#2368）。既定は `delete_items_permanently`（owner なし）。ローカル FS は
  アクセス拒否で残った項目を昇格確認つきで再試行する（#1450）ので、その再試行だけを省いた削除
  （`crud::delete_items_permanently_without_elevation`）で override している。呼び出し側はリンクで
  置き換えるときの退避の削除と、巻き戻しで作ったリンクの撤去でこちらを使う。
- **アクセス権（ACL）・所有者を、転送そのものの中で書き換えないこと**（#1476 / #1583）。ローカル
  FS は `IFileOperation` の `CopyItem` / `MoveItem` へ丸投げし、その最中はセキュリティ記述子に
  触らない。結果として Explorer と同じ規則になる——コピー / 複製は宛先の継承だけを持つ新しい
  オブジェクトを作り、同一ボリュームの移動は明示 ACE と `SE_DACL_PROTECTED`（継承の遮断）ごと
  同じオブジェクトを付け替える。**この差は「見えないところで権限が変わる」形の事故なので、実測を
  `local_filesystem/acl_tests.rs` で固定してある**。所有者はどの経路でも付け替えない。
- **DACL を書き直すのは転送が終わったあとの 1 本だけ**（#1583）。入口は
  `WritableFileSystem::adjust_transfer_acl`（既定は何もしない実装で、ACL を持つ FS だけが
  override する）で、実体は `local_filesystem/acl.rs`。ジョブ層は FS の種類を判定せず、設定から
  解いた指示（`crate::domain::acl::AclAction`）をそのまま渡す。新しい FS を足すときにここへ
  実装を足す必要は無い——ACL を持たない FS（クラウド / 接続型、ACL を保存しない SMB 共有）は
  既定のままでよい。決めてある扱いは次のとおり:
  - 触るのは**転送したトップレベル項目**だけで、配下へは降りない（継承 ACE の伝播は OS が行う）。
    `TransferDest` が捕捉できるのはトップレベルぶんだけなので、配下まで書き換えようとすると
    フォルダーマージでスキップ / 改名された既存項目を相対パスで引き当ててしまう。
  - `TransferDest::overwrote` が立った項目は**対象外**。宛先が「この転送が作ったもの」ではない。
  - **出所と宛先が同一のローカルボリューム**で、そこがアクセス権を保存する場合だけ触る。判定は
    ボリューム GUID の一致（`GetVolumeNameForVolumeMountPointW`）で、「アクセス権を保存するか」
    だけを見ると **NTFS を backing に持つ SMB 共有**が素通りする——利用者へ約束した範囲
    （設定の説明・`commands.md`）より広く動くうえ、別ボリューム間は #1476 の実測範囲の外
    （#1589）。**範囲を広げるなら UI とユーザー文書の契約を先に合わせること。**
  - **部分失敗は実績を返す**——`(スナップショット, Result)` の対で返し、途中で失敗しても
    そこまでに書き換えたぶんは呼び出し側へ届ける（`copy_items_partial` と同じ形）。転送そのものの
    エラーを優先して伝播し、権限だけの失敗は `AppError::AclNotAdjusted` で「転送は済んでいる」と
    分かる形にする。
  - **Undo の整合は移動だけの問題**。移動は同じオブジェクトの付け替えなので、調整前の DACL を
    `TransferUndoInfo::acl_snapshots` → `OperationRecord::Move` と運び、戻し転送のジョブへ
    `AclAction::Restore` として渡して書き戻す。コピー / 複製は Undo が宛先ごとごみ箱へ送るので
    記録しない。
- `supports_link_creation` / `create_link(dest_dir, name, target, kind)` はデフォルトあり
  （既定は非対応）。リンクを作れる FS（現状ローカルのみ）が両方を上書きし、`create_link` は
  `create_dir` と同じく**実際に作った場所**を返す。`LinkKind::Symbolic { relative: true }` の
  相対形への変換は実装側の責務（`domain::link::relative_link_target`、変換できなければ絶対の
  まま）。#1342。

### 3.5 配線・横断要件

- **`VirtualPath` バリアント**（`src/domain/virtual_path.rs`）: 新スキームを表す enum バリアントを追加
  （ローカル物理パスで表せるなら `Physical` を流用）。
- **スキーム登録**（`src/application/navigator/scheme_provider.rs`）: `SchemeProvider` を実装し
  `build_scheme_providers()` に登録する（先頭一致ディスパッチ。キャッチオールの `LocalSchemeProvider`
  より前に置く）。クラウド/セクションは `scheme_registry.rs` の統合テーブルへも記述子を足す。
- **エラー**: すべて `AppError`（`src/domain/error.rs`）へ写像し、`?` で伝播する。
- **i18n**: ユーザー可視文字列は Fluent（`assets/i18n/{en,ja}/nextfiler.ftl`）へ。
- **モジュール構成**: `module.rs` + `module/` サブディレクトリ（`mod.rs` 禁止）。
- **テスト**: ドメイン/アプリは `MockFileSystem`、インフラは `tempfile`。CI は `windows-latest` のみ。

---

## 4. 接続型プロトコルを ③ `ConnectionProvider` へ写像する

`ConnectionFileSystem<P>` は接続ライフサイクル
（[`ConnectionPool`] が担う遅延接続・セッション再利用・切断検出＋1 回再接続・タイムアウト）と
`FileSystem` / `WritableFileSystem` ブリッジ（列挙・open_read/open_write・件数ベース進捗・cancel）を
実装済み。新プロトコルは **`ConnectionProvider` trait の実装 1 つ + スキーム登録**に還元される。

`ConnectionProvider`（`src/domain/connection_provider.rs`）の要点:

- `type Session` — 確立済みライブ接続。プールが `&Session` を貸し出し、転送（read/write）では
  `SessionLease` で **1 本を占有**する（FTP のようにデータ転送中は制御チャネルへ他コマンドを送れ
  ないプロトコルでも安全）。
- `scheme()` / `default_port()` — URL スキーム名と、プロファイルのポートが `None` のときの既定ポート
  （既定実装なし）。
- `connect(profile, credential, timeout)` — #885 の [`Credential`] からセッションを確立する。
- 単位操作 — `list_dir` / `stat` / `create_dir` / `create_file` / `rename` / `delete_one` /
  `remove_empty_dir`（#2029。既定は「持たない」）/ `copy_one` / `move_one` /
  `update_modified_time`（既定は `Err`。`timestamp_change_support` の宣言と対にする）/
  `open_read` / `open_write`。
- `is_fatal_disconnect(err)` — セッション断の判定。既定の `is_disconnect_io_error`（ソケット由来の
  `ConnectionReset` / `BrokenPipe` / `UnexpectedEof` / `TimedOut` 等）をそのまま使える。
- ポリシー hook — `finalize_listing` / `progress_name` / `requires_create_before_write` /
  `supports_native_transfer` / `name_equivalence` / `timestamp_change_support`（既定 `None`）/
  `supports_exclusive_create`（既定 `false`。SFTP は `true`、FTP は既定のまま）。
- `name_equivalence()` — **既定は `Exact`**（接続型プロトコルの相手は POSIX 系サーバーが大半で
  `readme.txt` と `README.TXT` が共存しうる、#970）。`ConnectionFileSystem` がこの宣言を
  `FileSystem::name_equivalence` としてそのまま公開する。非区別のサーバー（Windows 上の FTP
  サーバー等）で宣言がずれても、衝突判定がディレクトリ列挙の実表記と突き合わせる限り
  （一括リネームの通常経路）大小のみ変える改名は従来どおり通る。誤検出に出るのは 1 件ずつ
  サーバーへ存在確認するフォールバック経路だけで、見逃して既存ファイルを失う側より安全。

**基盤が保証する契約（provider が前提にしてよい点）:**

- **切断時の自動再試行は読み取りのみ**。`ConnectionPool` は冪等な**読み取り**（`list_dir` / `stat`）を
  切断時に 1 回だけ再接続して再試行するが（`with_session_read`）、**副作用を伴う操作**（`create_*` /
  `rename` / `delete_one` / `copy_one` / `move_one`）は自動再実行しない（`with_session_write`）。
  「サーバー側で確定した直後に応答だけ切断」された場合の二重コピー・偽 `AlreadyExists` /
  `PathNotFound` を避けるため。書き込みの再試行が要る場合は呼び出し側（ジョブ）が明示的に行う。
- **転送セッションはプールへ返る**。`open_read` / `open_write` は `SessionLease` を受け取り、返した
  リーダー／ライターがそれを保持する。転送が健全に終わってリースが drop されるとセッションは
  プールへ戻り、次の転送で再利用される（複数ファイル転送で毎回 SSH/FTP 再接続・再認証しない）。
  I/O が失敗しセッションが壊れた場合は、リーダー／ライター内で **`SessionLease::poison()` を呼んで
  返却を抑止する**こと。
- **`ConnectionProvider::supports_native_transfer` の既定は `false`**（`WritableFileSystem::supports_native_transfer`
  の既定は `true` で逆。§3.4）。`copy_one` / `move_one` の既定は `Unsupported` で、
  既定のまま（native 非対応）だと同一 FS の copy/move はクロス FS ストリーミングへフォールバック
  する。サーバーサイド操作を持つ provider は、**`copy_one` と `move_one` の双方を実装したうえで**
  `true` を返して opt-in する。

### SFTP（#539）の写像

実装済み（`infrastructure/sftp_filesystem/`）。async な `russh` を provider が所有する tokio
ランタイム上で `block_on` して同期契約へ橋渡しする。下の表は他の接続型と並べた写像の要約で、
認証・ホスト鍵 TOFU・保存先・タイムアウト・リンクの扱いを含む仕様は
[SFTP 仕様書](../specs/filesystem/sftp.md)にある。

| 要素 | 実装 |
|------|----------|
| クレート | `russh` 0.64.1 + `russh-sftp` 3.0.1（純 Rust・async・既存 `ring` を再利用し新規 C 依存なし） |
| `Session` | SSH 接続ハンドル + 開いた `SftpSession` サブシステム |
| `connect` | `Credential::PrivateKey`（鍵+パスフレーズ）/ `UsernamePassword` / `SshAgent`（#949）で認証。ホスト鍵は known_hosts で TOFU 検証。`timeout` を接続確立に適用（SSH トランス層は keepalive で上限化） |
| エージェント認証（#949） | `sftp_filesystem::agent` が `SSH_AUTH_SOCK` → OpenSSH の既定パイプ `\\.\pipe\openssh-ssh-agent` → Pageant の順に接続。`AgentClient` は russh の `Signer` 実装のため `authenticate_publickey_with` へそのまま渡す。サーバーがどの鍵を受け入れるかは事前に分からないため、`ssh` と同じくエージェントが返す順に 1 本ずつ試す。秘密鍵はプロセスに入らない（署名はエージェント側） |
| `list_dir` / `stat` | `SftpSession::read_dir` / `metadata` |
| `open_read` | `SftpSession::open` の `File` を `SftpReader`（`Read`）で包み `SessionLease` で 1 本占有（健全終了でプール返却／I/O 失敗時 `lease.poison()`） |
| `open_write` | `SftpSession::create`（`CREATE\|TRUNCATE\|WRITE`）の `File` を `SftpWriter`（`Write`）で包む。`flush` は書き込み応答（ack）を待ってサーバー側のエラーを検出するためのもので、データの耐久性はこれに依らない（WRITE は `CLOSE` より前に送信キューへ入る）。キャンセルは `ErrorKind::Other`（`write_all` が再試行する `Interrupted` は不可）で中断し `poison` |
| `create_dir` / `create_file` / `rename` | `create_dir` / `open_with_flags` の `CREATE\|EXCLUDE\|WRITE`（O_EXCL。空ファイルを残して閉じる。既存は切り詰めず失敗させる、#2627）/ POSIX `rename`（同一ディレクトリ内改名） |
| `delete_one` | `symlink_metadata` で種別判定。ディレクトリは配下を再帰削除後 `remove_dir`、それ以外は `remove_file`（シンボリックリンクは辿らずリンク自体を削除） |
| `copy_one` / native | 素の SFTP にサーバーサイド copy は無い。capability フラグは copy/move 一体のため、`supports_native_transfer` は**既定 `false` のまま**にして copy/move をストリーミング（copy=download+upload、move=copy+delete）へ流す。POSIX `rename` を使った同一サーバー move のネイティブ最適化は後続 Issue で検討 |
| `is_fatal_disconnect` | 既定（ソケット断） |

### FTP / FTPS（#871）の写像

実装済み（`infrastructure/ftp_filesystem/`）。`suppaftp` の**同期** API を使うため tokio ランタイムは
挟まず、`&Session` → `&mut FtpStream` は `RefCell` の内部可変性で橋渡しする（プールが 1 セッションを
同時に 1 スレッド・1 操作しか貸さないため実行時借用は衝突しない）。

| 要素 | 実装 |
|------|----------|
| クレート | `suppaftp` 12（純 Rust・同期・`rustls-ring` feature で既存 `ring` を再利用し新規 C 依存なし） |
| `Session` | 制御コネクション 1 本（`RustlsFtpStream`）。`ftp://`（平文）と `ftps://`（Explicit TLS）を**単一型**で扱う（`into_secure` を呼ばなければ内部 `DataStream::Tcp` で平文動作）。データ転送は都度データコネクションを張る（**2 チャネル**）。既定 **EPSV**（拡張パッシブ、単一ポート・IPv6 対応で NAT 越えが安定） |
| `connect` | `Credential::UsernamePassword`（匿名は user=`anonymous`）。`ftps://` は AUTH TLS で昇格し、サーバー証明書を**指紋 TOFU**（`infrastructure::cert_tofu`、公的 CA チェーン検証でなく SHA256 指紋を信頼ストアと照合。自己署名・社内 CA サーバーにも接続可能） |
| `list_dir` / `stat` | `LIST` を `suppaftp::list::ListParser`（POSIX→DOS フォールバック）で解析。単一 stat コマンドが無いため `stat` は親を LIST して名前一致で引く。名前が無いとき、解析できない行が 1 行でもあれば `PathNotFound` に倒さず `Io`（「分からない」）で、全行が解析できたときだけ `PathNotFound`（空行は無視。先頭の `ls -l` 要約 `total N` は同じ一覧に POSIX 行があるときだけ除外し、無ければ裸の名前 `total 12` と区別できないので `Io`。#2162） |
| `open_read` | `RETR`（`retr_as_stream`）の `TransferStream` を `FtpReader`（`Read`）で包み `SessionLease` で 1 本占有。EOF で `TransferStream::finish`（データ接続を閉じ制御チャネルの 226 を読む）、途中終了は両ソケットを `shutdown` してから捨てて `poison`（`TransferStream` は drop でも応答を待つため、そのまま落とすと `op_timeout` まで止まる。#2767） |
| `open_write` | `STOR`（`put_with_stream`）の `TransferStream` を `FtpWriter`（`Write`）で包む。`flush`/drop で `TransferStream::finish` により転送確定＋エラー検出。キャンセルは `ErrorKind::Other`（`write_all` が再試行する `Interrupted` は不可）で中断し、`open_read` の途中終了と同じく応答を待たずに捨てて `poison` |
| `create_dir` / `create_file` / `rename` | `MKD` / 空バイト列を `STOR`（touch 相当）/ `RNFR`+`RNTO`（同一ディレクトリ内改名） |
| `delete_one` | まず `DELE`（ファイル削除）を試し、失敗したらディレクトリとして配下を再帰削除後 `RMD`。「`LIST <path>` 成功＝ディレクトリ」判定は不可（vsftpd/proftpd は `LIST <file>` にファイル自身の行を返し誤判定するため） |
| `copy_one` / native | サーバーサイド copy 無し。capability フラグは copy/move 一体のため、`supports_native_transfer` は**既定 `false` のまま**にして copy/move をストリーミング（copy=download+upload、move=copy+delete）へ流す |
| `is_fatal_disconnect` | 既定（ソケット断） |

証明書 TOFU の資産は SFTP のホスト鍵 TOFU（`sftp_filesystem::host_key`）を証明書向けに写像したもの
（`infrastructure::cert_tofu`、rustls 非依存で単体テスト可）。公的 CA 検証（webpki-roots 等）は採らず、
あらゆる FTPS サーバー（自己署名含む）へ TOFU で接続できることを優先した。非 UTF-8 ファイル名・
アクティブモード（PORT）・FXP・REST レジュームは初回スコープ外（必要時に別 Issue）。

### WebDAV（#870）の写像

実装済み（`infrastructure/webdav_filesystem/`）。**3 基盤のいずれにも乗せず `FileSystem` /
`WritableFileSystem` を直接実装**した。理由は 2 つ:

- ③ の接続型基盤は「非 HTTP のステートフル接続を同期クレートで喋る」前提（**tokio 非依存**が
  設計原則）で、HTTP の WebDAV を乗せると provider 経由で tokio を持ち込むことになる。
- ① の `CloudProvider` は「OAuth + REST-JSON + cursor ページング」前提で、`PROPFIND` の
  XML マルチステータス／パスベース操作とは構造が合わない。

非同期 reqwest は `block_on_async` で同期契約へ橋渡しする（① と同じ async→sync 方式）。
HTTP 接続の再利用は reqwest の内部プールが担うため、接続プール層は持たない。

| 要素 | 実装 |
|------|----------|
| クレート | 既存の `reqwest`（rustls）+ `quick-xml`（PROPFIND 解析）。WebDAV 高水準クレートは使わない（証明書 TOFU 用のカスタム `ClientConfig` 適用とストリーミング制御の自由度を優先） |
| 接続単位 | `WebDavClient`（オリジン + 資格情報 + 学習済み Digest チャレンジ）。エンドポイント同一性は **(scheme, host, port)**（`webdav://` と `davs://` は別） |
| 認証 | Basic / Digest（`Credential::UsernamePassword`）。資格情報なしなら `Authorization` を送らない（匿名）。**方式はサーバーの提示に従って自動選択**する: まず Basic で送り、`401` + `WWW-Authenticate: Digest` を受けたらチャレンジを学習して 1 回だけ再送する（#961）。Digest は MD5 / SHA-256 / SHA-512-256 と各 `-sess`、`qop=auth` と qop 無し（RFC 2069）に対応。`auth-int` はストリーミング `PUT` のボディハッシュを払えないため採用しない |
| TLS | `davs://` はサーバー証明書を**指紋 TOFU**（`infrastructure::cert_tofu`、FTPS と共用）で検証。`use_preconfigured_tls` で rustls の `ClientConfig` を差し込む |
| `list_directory` / `get_item` | `PROPFIND`（Depth:1 / Depth:0）。名前空間接頭辞は無視しローカル名で判定、**2xx の propstat のプロパティだけ**採用（404 側の空値で潰さない）。表示名は `displayname` ではなく href から導く（パスの一貫性を優先） |
| `open_read` | `GET` を共通の `spawn_streaming_download`（クラウドと同じヘルパー）でストリーミング。ストリーミングは 401 を受けても再送できないため、転送前に `OPTIONS` で認証を整える（Digest 利用時は nonce の取り直し、まだ一度も認証を通せていないときは方式の確定。Basic で通ると分かっているサーバーと匿名では往復ゼロ） |
| `open_write` | `PUT`。素の WebDAV にチャンクアップロードセッションは無い（Nextcloud 固有拡張はスコープ外）ため 1 回の `PUT` で送るが、有界チャンネル + `Body::wrap_stream` で**全体をメモリに載せない**。`size_hint` 既知なら `Content-Length` を明示（chunked 非対応サーバー対策）。`flush` でサーバー応答を検査（FTP のライターと同じ契約）。`open_read` と同じく転送前に認証を整える |
| `create_dir` / `create_file` / `rename` | `MKCOL` / 空ボディの `PUT` に `If-None-Match: *` を付ける（既存なら 412 → `AlreadyExists`、中身は変わらない、#2627）/ `MOVE`（同一ディレクトリ内） |
| `delete_one` | `DELETE`。コレクションは RFC 4918 §9.6 によりサーバー側で再帰削除される |
| `copy_one` / native | **`COPY` / `MOVE` の双方をサーバーサイドで実装**し `supports_native_transfer = true` で opt-in。同一サーバー内のコピー・移動が download+upload なしに完結する（FTP が `false` だった点と対照的） |
| 往復回数 | 削除・コピー・移動・改名・複製は**対象 1 件につき 1 リクエスト**（#960）。対象がコレクションかは調べない（`Depth` を送らず RFC 4918 §9.8.3 / §9.9.2 の既定 infinity に委ね、末尾 `/` はリダイレクト再試行で補う）。宛先の存在も先に確かめず、`Overwrite: F` の 412 で検出して衝突時だけ上書き再送する |
| リダイレクト | 自動追従を**無効化**（reqwest 既定はメソッドを GET へ落とし `PROPFIND` が壊れる）。末尾 `/` を補って 1 回だけ再試行する。`DELETE` / `COPY` / `MOVE` はこの再試行に依存する（種別を調べないため） |
| `name_equivalence` | `Exact`（#970）。リソースパスの大小を区別する前提で、一括リネームが「大小のみ変わる新名」を既存リソースと突き合わせる |
| 外部オープン | `as_web_openable()` を実装（#1030）。項目 URL `https://{host}[:{port}]/{path}` が**拡張子で終わる直リンク**なので `browser_url` と `document_url` は同じ値（SharePoint と同型）。URL 合成は `domain::cloud_web_url::webdav_web_url`（パスコピー #863 と共用。既定ポートは省き、資格情報は載せない）。**NextFiler の資格情報・TOFU で受理した証明書は Office / ブラウザーへ引き継がれない**うえ、`ShellExecuteW` は URI を渡した時点で成功を返すので**失敗を検出できない**（空の Office が起動して終わる）。そこで `document_url` は**匿名接続のときだけ**返し（HTTPS ではさらに「Windows が検証できる証明書」であることを要求）、他はブラウザーへ倒す（ブラウザーは 401 なら認証を尋ね、証明書が怪しければ警告する）。実機で確かめた表: 平文 + 匿名 = 開く／平文 + Basic・Digest = 401 のまま諦める／HTTPS（検証できる証明書）+ 匿名 = 開く（#1035）／HTTPS（同）+ Basic = TLS は越えるが `Authorization` を一度も送らず諦める（#1035。Windows に資格情報がキャッシュ済みでも同じで、`net use` なら同一サーバーへ Basic で入れるため、原因は Office の `ofe|u|` 経路が資格情報を尋ねないこと）／HTTPS + TOFU でだけ受理した証明書 = TLS ハンドシェイクで切断。HTTPS を判別できるのは、指紋 TOFU とは別に **Windows 証明書ストアでの連鎖検証をハンドシェイク中に**済ませているため（#1035、`infrastructure::cert_tofu::platform_trust`。Office / schannel と同じストアを見るので判定が食い違わない。`CERT_CHAIN_POLICY_SSL` でホスト名も照合する＝TOFU が名前を見ないぶんをここで埋める。AIA 取得・失効確認はハンドシェイクを待たせないため行わず、判定できなければブラウザー経路へ倒す） |
| タイムアウト | リクエスト全体の上限は置かない（大きな転送を打ち切らないため）。`connect_timeout` と `read_timeout`（無通信時間）のみ |

ロック（`LOCK`/`UNLOCK`）・版管理（DeltaV）・Nextcloud 固有拡張（共有 API・チャンクアップロード）・
サーバー側変更監視は初回スコープ外（必要時に別 Issue）。

### S3 / S3 互換（#407）の写像

実装済み（`infrastructure/s3_filesystem/`）。**3 基盤のいずれにも乗せず `FileSystem` /
`WritableFileSystem` を直接実装**した。理由は WebDAV と同型で、加えて認証方式が決定的:

- ① の `CloudProvider` は「**OAuth + REST-JSON + cursor ページング**」前提で、`CloudHttp` が
  1 操作分のベアラートークンを持ち回る。S3 は **AWS Signature Version 4 でリクエストごとに
  署名**するため、この形に乗らない（`OAuthTokenProvider` も流用できない）。
- ③ の接続型基盤は tokio 非依存が設計原則で、HTTP の S3 は乗らない。

AWS SDK（`aws-sdk-s3`）は採らず、既存の reqwest + rustls + quick-xml の上に SigV4 を自前実装した
（`reqwest_dav` を採らなかった WebDAV と同じ判断）。SDK は独自の HTTP スタックと TLS backend
（既定は aws-lc-rs 系＝`russh` / `suppaftp` で明示的に避けてきた C 依存）を持ち込むのに対し、
自前実装は **Cargo.lock に新規クレートを 1 つも増やさない**（`hmac` は `zip`、`hex` は `ssh-key`
が同じバージョンを既に引いている）。

| 要素 | 実装 |
|------|----------|
| クレート | 既存の `reqwest`（rustls）+ `quick-xml`（応答 XML）+ `hmac` / `sha2` / `hex`（SigV4） |
| 接続単位 | `S3Client`（エンドポイント + アクセスキー）。エンドポイント同一性は **(scheme, host, port, アクセスキー ID)** — WebDAV と違いアクセスキーも含めるのは、同じエンドポイントを複数アカウントで使い分けるのが S3 では普通のため |
| スキーム | **`s3://` が HTTPS**、`s3http://` が平文 HTTP（FTP / WebDAV とは割り当てが逆。`s3://` が AWS のツール群で実サービスを指す綴りとして定着しているため） |
| 認証 | `Credential::AccessKey`（アクセスキー ID + シークレット + **リージョン**）。リージョンは署名の資格情報スコープに入るので秘密鍵と 1 組で DPAPI 保存する。匿名接続は扱わない（署名なしではバケット一覧すら取れない）。接続時の事前検証は **`ListBuckets` に固定しない** — それは `s3:ListAllMyBuckets` という別アクションで、特定バケットにだけ権限を与えた最小権限キーが登録すらできなくなる。開始パスにバケットがあればそのバケットの列挙で検証する |
| 署名 | `sigv4.rs`（HTTP 非依存）。期待値は **AWS 公式テストスイート**（`aws-sig-v4-test-suite`）の実ファイルから取った。S3 固有として **URI パスを正規化しない**（キーに `..` を含められるため）・`x-amz-content-sha256` が必須 |
| アドレス指定 | path-style（`https://host/bucket/key`）と virtual-hosted-style（`https://bucket.host/key`）を**ホスト名から自動判定**（`*.amazonaws.com` と IP 直指定以外は path-style）。どちらを選ぶかは正規 URI と `host` ヘッダーの**両方**に効く。さらに **virtual-hosted は「バケット名が DNS 名にできる」ときだけ**で、そうでなければリクエスト単位で path-style へ落とす — ドットを含むバケット（`logs.example.com`）は `logs.example.com.s3.amazonaws.com` が wildcard 証明書 `*.s3.amazonaws.com` に一致せず HTTPS で繋げないため（落とさないと**一覧には出るのに開けないバケット**ができる）。大文字・アンダースコアのレガシーバケットも同じ扱い。**キーがちょうど `soap` のときも path-style**（AWS の [Naming Amazon S3 objects](https://docs.aws.amazon.com/AmazonS3/latest/userguide/object-keys.html) が virtual-hosted-style 非対応と明記。SOAP API の EOL とは別で、キー値に対するアドレス指定制約）。`host` とパスは**同じ判定から導く**こと（片方だけ落とすと署名と実際の要求が食い違う） |
| TLS | 通常の証明書検証（FTPS / WebDAV のような指紋 TOFU は持たない）。対象が公的 CA の証明書を持つサービスで、自己署名の開発サーバーは平文 `s3http://` を使えるため |
| 階層の見せ方 | S3 のキー空間はフラット。`ListObjectsV2` に `delimiter=/` を渡したときの `CommonPrefixes` をフォルダー、`Contents` をファイルとして見せる。ルート（`/`）は **`ListBuckets`** ＝ バケット一覧で、**全ページを取る**（AWS はバケット quota が 10,000 を超えるアカウントで unpaginated 要求を拒否する。継続トークンの要素名は `<ContinuationToken>` で `ListObjectsV2` の `<NextContinuationToken>` とは違う） |
| object と同名 prefix | S3 は `foo` オブジェクトと `foo/bar.txt` を**同時に持てる**。一覧では両方が出るが FS 境界のパスはどちらも `/バケット/foo` で区別が付かない。表示（`get_item`）はオブジェクトを優先し、**破壊的操作の入口（`expand_source`）は衝突を検出して投げる前に止める** — 「フォルダーを消したつもりでファイルが消える」を防ぐため |
| キーの前後空白 | 応答 XML の `Key` / `CommonPrefixes/Prefix` は **trim しない**。`" report.txt"` と `"report.txt"` は別オブジェクトで、畳むと一覧から得たパスで別物を操作し本物へ辿り着けなくなる。trim するのは数値・真偽・トークン・エラーコードなど空白が意味を持たない値だけ |
| フォルダー | 明示（`key/` の 0 バイトマーカー）と暗黙（配下にキーがあるだけ）の 2 種類を同じフォルダーとして扱う。マーカーは一覧では**隠す**（出すと自分自身が子として並ぶ）。`create_dir` はマーカーを `PUT` する |
| `create_file` | 空の `PutObject` に `If-None-Match: *` を付ける（`put_object_if_absent`）。既存なら 412、同時の条件付き書き込みとの衝突は 409 のうち `ConditionalRequestConflict` のときだけ `AlreadyExists`（#2627） |
| `get_item` | 最大 2 往復（`HeadObject` → 失敗なら `prefix={key}/` で 1 件だけ列挙）。マーカーはプレフィックス列挙に含まれるので専用の往復は要らない |
| `open_read` | `GetObject` を共通の `spawn_streaming_download` でストリーミング（WebDAV と同じヘルパー） |
| `open_write` | **パート単位でバッファしてから実ハッシュを付ける**（`UNSIGNED-PAYLOAD` は使わない。平文 HTTP の互換サーバーで拒否されうるうえ本文が署名で守られない）。1 チャンクに収まれば `PutObject` 1 本、超えたらマルチパートへ切り替え。パートサイズは `ceil(size/10000)` を下限に取り 10,000 パートの上限に当たらないようにする（8 MiB 固定だと 80 GiB で頭打ち）。0 バイトでも実体を作る。**`Drop` では確定せず中断する** — 共通層はキャンセルや読み込み失敗で `flush()` を呼ばずに return するので、そこで確定すると S3 の無条件上書きが既存の宛先を 0 バイトや途中までの内容へ壊す（#1080 と同型） |
| `copy_one` / native | `CopyObject` があるので `supports_native_transfer = true`。**代償として衝突解決が FS の責務**になる（#1153）。ただし WebDAV の `Overwrite: F` に当たる仕組みが S3 には無く（`PutObject` も `CopyObject` も無条件に上書きする）、**転送前に宛先の存在を確かめる**（1 往復増える）。この確認は**「確認できなかった」を「存在しない」に潰さない** — 403 やタイムアウトを不在と読むと無確認の上書きになるため、判定できないときは転送を止める。フォルダー同士の上書きは投げる前に `OverwriteUnsupported`（#1102 / #1124 と同じ判断）。自分自身・自分の配下への転送も手前で弾く（move は「コピーしてから消す」ので実体を失う） |
| 大容量コピー | 5 GiB を超えるオブジェクトは単一 `CopyObject` では扱えない（S3 の仕様）。`UploadPartCopy` の連なりへ切り替えて**サーバー内で完結させる**（ダウンロード＋アップロードへ落とさない）。サイズは一覧の応答に元から入っているので判定に追加の往復は要らない |
| 移動・改名 | S3 に move / rename は無い。**コピーしてから消す**（先に消すと失敗時に実体を失う） |
| 再帰操作 | フォルダーのコピー・削除は `delimiter` 無しの `ListObjectsV2` で配下のキーを全部集め、1 件ずつ処理する（`DeleteObjects` のバッチ削除は未使用。件数ベースの進捗とキャンセルを他 FS と揃えるため） |
| `name_equivalence` | `Exact`（S3 のキーはバイト列として比較され大小を区別する） |
| バケットの作成・削除 | **対象外**。ルート直下の作成・削除・転送は理由の分かるエラーで手前から止める（誤操作でバケットが消えない） |
| 外部オープン | `as_web_openable()` を実装しない。S3 のオブジェクト URL は既定で非公開なのでブラウザーへ渡しても 403 になる（署名付き URL は別 Issue） |
| サーバーサイド検索 | 非対応（`as_searchable()` を実装しない）。S3 の一覧はプレフィックス前方一致しかできず、`SearchQuery` を表現できない（#652 の「表現できない条件では偽を返す」に従う） |

IAM ロール / STS AssumeRole / インスタンスプロファイル・ストレージクラス操作・バケットポリシー /
ACL・バージョニング・署名付き URL・自己署名証明書の HTTPS エンドポイントは初回スコープ外
（必要時に別 Issue）。

### Seafile（#2537）の写像

実装済み（`infrastructure/seafile_filesystem/`）。WebDAV・S3 と同じく**3 基盤のいずれにも乗せず
`FileSystem` / `WritableFileSystem` を直接実装**した。① の `CloudProvider` は OAuth 前提で、Seafile の
認証は**利用者ごとに 1 本の固定 API トークン**（`Authorization: Token …`）。③ は tokio 非依存が原則で
HTTP は乗らない。新規クレートは無い（reqwest の `json` / `multipart` / `stream` と serde_json）。

挙動はすべて Seafile CE 13.0.28 を Docker で立てて実測した（下表の「実測」）。

| 要素 | 実装 |
|------|----------|
| スキーム | **`seafile://` が HTTPS**、`seafilehttp://` が平文 HTTP（S3 と同じ割り当て） |
| 接続単位 | `SeafileClient`（オリジン + API トークン）。エンドポイント同一性は **(scheme, host, port, ユーザー名)**。S3 と同じく `ConnectionProfile.path` にもユーザー名を入れる（`credential_key` が path からしか作られないため） |
| 認証 | `POST /api2/auth-token/` にパスワードを渡してトークンを得る。**保存するのは `Credential::ApiToken` だけ**でパスワードは保存しない（2 段階認証では再利用できない。トークンはログインのたびに同じ値＝実測）。2 段階認証で OTP が無いと **400 + レスポンスヘッダー `X-Seafile-OTP: required`**（実測）→ ダイアログを開き直してコードを求める。接続の削除でトークンは失効させない（他クライアントもログアウトする） |
| TLS | 通常の証明書検証（TOFU は持たない。自己署名の開発サーバーは平文 `seafilehttp://`） |
| 階層の見せ方 | ルート `/` はライブラリ一覧（`GET /api2/repos/`、id で重複排除）。境界パスは **`/<repo_id>/<ライブラリ内パス>`**——**同名のライブラリが並ぶ**（自分で同名を作れる・共有された物が同名で出る、実測）ので名前では識別できない。表示名（行名・タブ名）はライブラリ名、アドレスバーには ID が出る |
| 暗号化ライブラリ | 未解錠のまま列挙すると **200 で空配列**（実測）→ 空のフォルダーに化けるので、ライブラリ情報の `encrypted` で先に拒否する。一覧では `FILE_ATTRIBUTE_ENCRYPTED` を付けて区別する。解錠は対象外 |
| 読み取り専用 | 共有の permission `r` は `FILE_ATTRIBUTE_READONLY`。書き込みは 403 |
| `get_item` | 最大 2 往復（`file/detail` → 404 なら `dir/detail`）。`dir/detail` はルート `/` に 400 を返す（実測）のでライブラリ自身はライブラリ情報から作る |
| `open_read` | `GET /api2/repos/{id}/file/?p=` でダウンロードリンクを得て `spawn_streaming_download`。**リンクは 1 回で失効**（実測）。リンクには Authorization を付けない |
| `open_write` | アップロードリンク（親フォルダー単位）→ multipart POST（`replace=1`）。長さ不明でも chunked で通る（実測）。**`Drop` では確定しない**——途中で切った POST は既存の中身を壊さない（実測） |
| 作成・改名 | **衝突しても失敗せず `x (1)` に改名して成功する**（mkdir・作成・改名・コピー・移動すべて、実測）。そこで宛先の存在を先に確かめ（「確認できなかった」を「無い」に潰さない）、送信後に応答の `obj_name` が要求と違えば競争として `AlreadyExists` を返す |
| `copy_one` / native | `supports_native_transfer = true`。`sync-batch-copy/move-item` は**使わない**（出所が無くても成功を返す・着地名を返さない、実測）。トップレベル 1 件ずつ `POST /api2/repos/{id}/fileops/{copy,move}/`（着地名を返す。ライブラリ跨ぎ可）。**`file_names` は `:` で分割される**（実測）ので `:` を含む名前は送らない。自分自身・配下への転送は手前で弾く（サーバーは `sync-batch-move` で配下へ移動すると 500、`fileops/{copy,move}` では 520。実測） |
| 衝突解決 | FS の責務（#1153）。KeepBoth と `dest_names` は「着地 → 目的名へ改名」。ファイルの上書きは「別名で着地 → 古い宛先を削除 → 改名」の順（どこで失敗しても中身を失わない）。フォルダーの上書きは `OverwriteUnsupported`（S3 と同じ判断）。実宛先は返さない（Undo 対象外。他のクラウド FS と同じ） |
| 削除 | `DELETE /api/v2.1/repos/{id}/{file,dir}/`。ライブラリのごみ箱に入る（単一項目の恒久削除 API は無い）ので `supports_permanent_delete` は偽。`remove_empty_dir` は持たない（再帰削除しか無い） |
| `name_equivalence` | `Exact`（`a.txt` と `A.txt` が共存する、実測） |
| 外部オープン | `as_web_openable()` の `browser_url`（ファイル `/lib/{id}/file{path}`、フォルダー `/library/{id}/{名前}{path}`。未ログインならログイン画面を経由） |
| ライブラリの作成・削除・改名 | **対象外**。ルート直下への操作は理由の分かるエラーで止める |

日時の変更（アップロードの `last_modify` はあるが `open_write` が元の日時を受け取らない）・暗号化
ライブラリの解錠・サブパス配下に置いた Seafile（`SITE_ROOT`）・サーバー検索・名前に `\` を含む項目は
初回スコープ外。

### MEGA（#2536）の写像

実装済み（`infrastructure/mega_filesystem/`）。Seafile・S3・WebDAV と同じく**3 基盤のいずれにも乗せず
`FileSystem` / `WritableFileSystem` を直接実装**した。MEGA はエンドツーエンド暗号で、サーバーは名前・
属性・内容のどれも平文で持たない。一覧も転送もクライアントが鍵を解く必要があり、① の `CloudProvider`
（OAuth + REST-JSON + cursor ページング）の形に乗らない。直接依存に足したのは暗号部品（`aes` / `ctr` / `cbc` / `pbkdf2` / `num-bigint`）だけで、いずれも既存の依存が同じ版を引いており `Cargo.lock` に新しいクレートは増えていない。
仕様の一次資料は MEGA SDK（C++）で、期待値は SDK の公式単体テストから取った。

挙動は実アカウントで測った（2026-10-21。下表の「実測」）。

| 要素 | 実装 |
|------|----------|
| スキーム | **`mega://` のみ**（HTTPS 固定。接続先は `g.api.mega.co.nz` 固定なので host / port を持たない）。**authority 全体がログイン名**（大文字小文字を区別しない正規形＝trim + 小文字） |
| 接続単位 | `MegaClient`（セッション）+ ノードツリー。エンドポイント同一性は**ログイン名**。`ConnectionProfile.path` にもログイン名を入れる（`credential_key` が path からしか作られないため） |
| 認証 | `us` でログイン（v1 / v2。RSA 秘密鍵の生復号で `sid` を得る。2 段階認証は `mfa`）。**保存するのは `Credential::MegaSession`（`0x01 \|\| ECB(sek, master) \|\| sid`）だけ**でパスワードは保存しない。保存したセッションは再開しても `sek` は回らない（実測: 8 回再開しても通る）。**セッションはログインごとに別物**なので、接続の削除で `sml` してサーバー側も閉じる（バックグラウンドで送り、待たない）。**スキームの解決（UI スレッド）では再開しない**——保存済みセッションを持つだけの FS を返し、最初の操作（ワーカー）で `us` を送る。最初の操作で**失効**と分かった FS は印を持ち、次の解決でキャッシュから外れて `Unauthorized`（通信しない）＝アドレスバーは接続ダイアログへ案内する。接続ダイアログのログインと直後の確かめは待ちの上限を締めた方針（接続失敗の再送 3 回・PoW 1 ラウンド 30 秒）で、FS が持ち続けるクライアントは既定の方針。ログイン・通常操作のいずれでも 402 / `X-Hashcash` は出なかった（実測。実装は PoW に対応済み） |
| TLS | 通常の証明書検証（TOFU は持たない） |
| 階層の見せ方 | ルート `/` は Cloud Drive のルート。境界パスは **`/<ハンドル>/<ハンドル>/…`**——**同じ親に同名のフォルダー・ファイルを作れる**（サーバーは拒まない、実測）ので名前では識別できない。表示名と区間が**全階層で**食い違う（Seafile はルート直下だけ）ので、名前で子の場所を組む合流点（`child_for_listing_item` / `child_location_of` / 補完 / エイリアスの継ぎ足し）は行の境界パスから組む。ごみ箱・Vault の配下は境界パスに載らない |
| ノードツリー | `f` で全ノードを一度に取って `MegaTree` にする（フォルダー単位の取得 API が無い）。以後は**差分で追う**（#2757）: 最後に追いつこうとしてから 10 秒（`DEFAULT_SC_POLL_INTERVAL`）を過ぎたアクセスで、`f` の応答の `sn` を起点に `POST /sc?sn=<sn>&sid=<sid>`（本文は空）を引き、アクションパケットを適用して `sn` を進める。全量の取り直しは退避路で、`sc` が `-6`（`sn` が古すぎる）を返したときと、通信の失敗が続いて最後に追いついてから TTL（30 秒）を過ぎたときだけ（TTL 内の失敗は手元のツリーで進む）。`-15` はセッション失効の印を付ける。自分の操作は応答でツリーへ直接反映するので、`sc` を待たずに一覧へ出る。**`f` に `ca:1` を付けない**（直前に作ったノードが載らない古いツリーが返る、実測） |
| `sc` の実測（2026-10-25） | 応答は `{"a":[…],"sn":…}`、出し切ると `{"w":"<待ち URL>"}`（`sn` 無し）が**待たずに**返る（約 0.9 秒。`w` へは行かない）。パケットのある応答に `w` は付かず、`w` は**次の要求**で返る。出し切りの判定は SDK と同じく「`ir: 1` の無い応答を適用し終えた」ことで、通常のアクセスは `w` を待たない。復元の直前の確認（厳格）だけは `w` を受け取るまで引き、上限（8 応答）まで出し切れなければ `f` で取り直す。作成は `t`（`t.f`）、改名は `u`（`at`）、**移動は `d`（`m:1`）の直後に移した部分木全体の `t`**、ごみ箱送りも同じ形、恒久削除は `d`（`m` 無し）。**上書き（`ov`）は旧ノードの `d`（`m:1`, `v`）と、新ノードの `t.f` ＋旧ノードを新ファイルの子にした版の `t.f2`**（旧ハンドルは消えずに版として残る——親がファイルなので一覧にも境界パスの直接一致にも当たらず、後継の表で新ノードへ読み替わる）。**自分の操作もすべてエコーとして届く**（`i` での除外は `m` 以外に効かない。SDK `notself`）ので、適用は冪等: 既知のハンドルの `t` は親の付け替えだけで属性を上書きしない、`d` は一束の終わりまで遅らせて同じ束の `t` で復活させる。応答待ちの間に自分の操作がツリーへ書き込まれたら 1 回だけ引き直す（待っていた応答は操作より前の状態）。`ua` / `fa` / `ph` / `s2` などツリーに関わらないパケットは読み飛ばす |
| 大規模アカウント（実測 2026-10-25、`--release`） | フォルダー数を変えて `f`（通信と JSON の解釈）と復号を測った: 73 ノードで 1.3 秒 / 0.3〜1 ms、1 万ノードで 3.3 秒 / 14 ms、5 万ノードで 7.6 秒 / 60 ms。**重いのは通信と解釈で、復号は無視できる**。`sc` は変更が無ければ規模によらず約 0.9 秒、1 万件の作成を取り込む応答で 3.5 秒（適用 25 ms）、5 万件で 5.2 秒（適用 105 ms）、5 万件の恒久削除は `d` 1 つで 0.9 秒。以前の TTL 方式は 30 秒ごとに `f` を丸ごと取り直していた（5 万ノードで毎回 7.6 秒） |
| `get_item` / `resolve_existing` | ツリーだけを引く（通信は取得時のみ）。`resolve_existing` は名前一致の**先頭**（同名が複数ありうる）。`name_equivalence` は `Exact` |
| `open_read` | `g`（`v` 無しで URL 1 本）→ 範囲 GET `0-(size-1)` を `spawn_streaming_download` し、AES-128-CTR で復号。**読み切ったときだけ condensed MAC をノード鍵と照合**し、不一致は読み出しエラー（実測: 一致）。範囲読みは照合しない。0 バイトは通信しない |
| `open_write` | `u`（総サイズを先に要求。不明なら一時ファイルへ溜める）→ チャンク（最大 1 MiB。境界は SDK の規則）ごとに MAC + CTR 暗号化して `POST <url>/<offset>`。最後のチャンクの応答（36 文字）が完了トークンで、`flush` が `p` でノード化する。チャンク途中の応答は空・`?d=` 無しで通る（実測）。0 バイトは `u`(s=0) → 空 POST `<url>/0` → `p`。**`p` に `v:4` を付けない**（応答が `{"e":[],"fh":[]}` になり新ノードが返らない、実測）。**`Drop` では確定しない**（完了トークンは `p` でノード化するまで何も現れない） |
| 上書き | `p` の `ov` で**新ノード**ができ、旧ノードは `f` の一覧から消える（実測）。**上書き後はハンドルが変わる**ので、呼び出し側が書き込み前に組んだ境界パス（ジョブ層の `親の連鎖/名前`・リモート編集が掴んだ旧ハンドル）は無効になりうる。そこで**最後の区間だけはハンドル → 後継（上書きで置き換わった旧ハンドルの表。ツリーを取り直しても引き継ぐ）→ 名前（親の子の完全一致、同名は先頭）の順に解く**（`path::resolve` / `resolve_for_write`。名前一致は既存への上書き。ハンドルの形をした未知の文字列は名前として扱うので、後継の表に無い消えたハンドルは新規作成になりうる）。コピー後検証・Undo・リモート編集の繰り返し書き戻しが同じパスで通る（PR#2754 レビュー） |
| 作成・改名 | **サーバーは同名を拒まない**ので、宛先の同名を先にツリーで確かめ、あれば `AlreadyExists`。`requires_create_before_write = false`（空ノードを作ってから書けない。ジョブ層が新規ファイルを `親の連鎖/名前` で合成して `open_write` に渡す）。`create_file` は `ov` を使わない 0 バイトのアップロードなので `supports_exclusive_create = true` |
| `copy_items` / native | `supports_native_transfer = true`。同一アカウント内は**サーバー側のコピー**（`p` に既存 `h` + 付け直した `a` / `k`）・移動（`m`）・改名（`a`）で済む（実測: すべて成功）。衝突は競合ダイアログ（#1153）に委ねる。ファイルの上書きは**先に着地させてから古い宛先をごみ箱へ**移す順（どこで失敗しても内容を失わない）。フォルダーが絡む上書きは `OverwriteUnsupported`。**移動は実宛先を返す**（#2755）: `m` はノードのハンドルを変えないので、実宛先は `/<宛先の連鎖>/<元のハンドル>` と確定する。着地した時点で積むので、後段（改名・古い宛先のごみ箱送り）が失敗しても実績に載る。同一 FS のクラウドの移動なので記録は Undo 対象外のまま（`build_transfer_record`）。コピーは実宛先を返さない（配下まで新しいハンドルになる）。**タグ**: 境界パスがハンドルの連鎖なので MEGA 内の移動でもキーが変わる。同じ FS インスタンス内のネイティブ移動だけ、実宛先から宛先キーを組んで追従する（`natively_moved_identity_key`。配下はハンドルが変わらないので接頭辞の差し替えで移る）。別の FS（別インスタンスを含む）から MEGA へのストリーミング転送も追従する（#2763）: `open_write` は作ったノードのハンドルを控え、ジョブ層が書き込み後に `landed_identity` で `/<連鎖>/<新ハンドル>` へ引き直して実績に載せる（フォルダーは `create_dir` の戻り値）。頂点も配下も新しいハンドルなので、配下は接頭辞の差し替えでなく控えた着地から 1 件ずつ組む。MEGA 内のコピーは追従しない（配下の着地が分からない。既知の制限） |
| 削除 | 通常は**ごみ箱（Rubbish Bin）への `m`**（実測: 成功）。`delete_items` は `TrashedItem{src: 入力パス, trash: 鍵}` を返す（#2756）。鍵は削除時の正規の境界パス `/<連鎖>/<ハンドル>`で、`m` はハンドルを変えないので末尾がノード、その手前（無ければルート）が元の親。恒久削除（`d`）は鍵を返さない。`supports_trash_restore = true`。`restore_trashed` は**間隔を問わずサーバーに必ず追いついてから**（`sc`。追いつけなければ `f` で取り直す。#2757）項目ごとに判定する（属性 `rr` には依存しない。実測: 素の `m` でごみ箱へ送ったノードの属性は `n` だけで、`rr` は付かない——Web 版などのクライアントが自分で付ける属性）: (1) ノードが無い／ごみ箱の外の別の場所にある／元の親が無い／元の親がごみ箱以外（Vault 等）へ移された → `PathNotFound`（もう戻せない＝記録から外す）、(2) 既に元の場所（鍵と同じ連鎖）にある → 成功（`m` を送らない）、(3) 元の親がごみ箱の配下に居る、または元の親（の祖先）が Cloud Drive の中で別の階層へ移された（現在の連鎖が鍵と食い違う。移動先へ戻すと履歴の元パスとずれて `Y` が解けない、PR#2770 レビュー）→ 失敗で記録は残る（親を戻した後の `Z` で戻せる）、(4) 元の親の直下に同名の別ノード → `AlreadyExists`（`m` を送らない。MEGA は同名を拒まないので事前確認）、(5) それ以外は元の親へ `m`。`supports_permanent_delete = true`（`d`。ごみ箱を経由しない）。`delete_items_partial` と `delete_items_permanently_partial` を対で override（#1764）。`remove_empty_dir`（#2029）は持たない——`d` もごみ箱への `m` も配下ごと動くので、階層を畳んで移動で空になった出所フォルダーは残る（#2785） |
| ケイパビリティ | 日時の変更は**非対応**（`timestamp_change_support` は既定の `None`）。`as_web_openable()` は持たない（共有リンクの発行は対象外）。`as_searchable()` も持たない（検索は `ConnectionSearchBackend` の再帰走査） |
| エラー写像 | API の負数コード・HTTP ステータス・reqwest エラーを `AppError` へ（`mega_filesystem/error.rs` の表が正典）。`-3`（EAGAIN）は指数バックオフ、`-4`（ERATELIMIT）は待って再送。リトライでは同じ `id`・同じ本文を再送する（サーバーが `id` で冪等性を保つ） |

初回スコープ外: ごみ箱・Vault の閲覧（復元は #2756 で `Z` に対応）、共有（フォルダーの共有・リンク）、日時の変更、サーバー検索、
フォルダーの上書き、他アカウントのノードへの転送。

### WPD（MTP/PTP、#1401）の写像

実装済み（`infrastructure/wpd_filesystem/`）。USB でつないだスマホ・デジタルカメラを `wpd://<デバイス名>/<ストレージ>/…` として扱う。
**③ `ConnectionFileSystem<WpdProvider>` に載せた**——セッション（デバイスを開いたもの）を持ち、プール・切断検出・
1 回再接続・`SessionLease` をそのまま使える。ネットワークではないが「開いて使う」点が接続型と同じ。
シェル名前空間経由にしなかったのは、シェル項目から中身を読み書きする経路が `ShellFileSystem` に無く、MTP の解析名（`\\?\usb#…`）が `\` を含んで親の計算も崩れるため。
詳細: [`specs/filesystem/wpd.md`](../specs/filesystem/wpd.md)。

| 要素 | 実装 |
|------|----------|
| スキーム・パス | `wpd://<デバイス名>/<ストレージ>/…`（`VirtualPath::Wpd { device, path }`）。ポートも認証も無いので **`REMOTE_SCHEMES` には入れない**（`parse_wpd` が独自の接頭辞として解析）。`ConnectionFileSystem::item_location` は `"wpd"` を `Wpd` へ写す |
| 接続単位 | 1 プロバイダー（`WpdProvider`）＝ 1 デバイス（PnP ID）。資格情報・保存接続は無い（`connect` は `profile` / `credential` を使わない）。共有ホルダー `WpdDevices` が解決のたびにデバイスを列挙して名前で引き、PnP ID ごとに `ConnectionFileSystem` を使い回す。`connect` で開けない（抜かれた後の PnP ID）ときは `AppError::DeviceNotConnected` へ寄せる（`PathNotFound` のままだと `try_exists` が「その場所は無い」と表明してしまう）。占有中・応答なし（`ERROR_BUSY`（やり直しの後） / `ERROR_DEVICE_UNREACHABLE` / `E_WPD_DEVICE_IS_HUNG` / `ERROR_SEM_TIMEOUT`）は `AppError::DeviceUnresponsive`（#2760）。`Open` と読み取り系（一覧・メタデータ・ダウンロード開始）は `ERROR_BUSY`（同時要求）で拒まれたら 200ms × 5 回までやり直す。開いた後の読み取り系がそれでも拒まれれば `AppError::DeviceBusy`（転送中の案内、#2759） |
| ID 解決 | WPD のオブジェクトは**パスでなく ID で指す**。ルート（`DEVICE`）から 1 段ずつ子を列挙して名前で照合し、結果を `ObjectIdCache`（パス→ID）に溜める。列挙済みフォルダーに無い名前は列挙し直さず `PathNotFound`。`list_dir` は**常に列挙し直して記録を差し替える**。古い ID（`PathNotFound`）は 1 回だけ引き直す（`with_object`）。**`connect`（デバイスを開き直したとき）に記録をすべて捨てる**——MTP のハンドルはセッションをまたいで保たれる保証が無く、古い ID が実在する別のオブジェクトを指しうる（その場合は操作が成功して引き直しの合図が出ない） |
| 階層 | ルート直下は機能オブジェクト（ストレージ）だけを見せる。ストレージ直下（デバイスのルート）には作成できない（`Unsupported`）。ストレージそのものは削除できない |
| `open_read` | `IPortableDeviceResources::GetStream`（既定リソース `WPD_RESOURCE_DEFAULT`）のストリームを `WpdReader`（`Read`）で包み `SessionLease` で 1 本占有。切断（`NotConnected`）なら `lease.poison()` |
| `open_write` | `WpdWriter`。`size_hint` があればその長さで作成を始めて直接書く。無ければ（エクスポート経路）一時ファイルへ溜め、`flush` の時点で長さを確定させてから送る。**`flush` で確定し、`flush` 無しの drop は破棄する**（作りかけを残さない。FTP の `FtpWriter` とは逆） |
| 上書き | MTP に「中身の差し替え」は無く、端末によっては同名のオブジェクトを作らせない（Android で実測）。**旧オブジェクトを退避名へ改名 → 本来の名前で書いて確定 → 退避を削除**（失敗・キャンセルなら退避を元の名前へ戻す）。改名を拒む端末では「同名で作って確定してから旧を削除」に降りる。どちらの道でも新しい中身の確定前に元を消さない。**同名がフォルダー・ストレージなら書く前に `AlreadyExists`**（旧の削除は再帰削除なので、通すとフォルダーの中身ごと消える） |
| `create_dir` / `create_file` / `rename` | `create_dir` と `rename` は既存の同名で `AlreadyExists`（MTP は同名を並べて作れるので先に止める）。`create_file` は既存のファイルを空ファイルに置き換え、同名がフォルダーなら `AlreadyExists`。改名は `WPD_OBJECT_ORIGINAL_FILE_NAME` の書き換えで、デバイスが拒めば `Unsupported` |
| `delete_one` | デバイスにごみ箱は無い（`supports_permanent_delete` は真）。フォルダーは再帰削除。`ConnectionFileSystem` の既定どおり通常の削除は仮想ごみ箱へ退避される。`remove_empty_dir` は子があれば消さない |
| `copy_one` / native | **opt-in しない**（`supports_native_transfer` は既定 `false`）。`IPortableDeviceContent::Copy` / `Move` に対応するデバイスは少なく Android の MTP は受け付けないため、同一デバイス内も共通層のクロス FS ストリーミング（copy=download+upload、move=copy+delete）に任せる |
| 日時変更 | 非対応（`timestamp_change_support` は既定の `None`） |
| `is_fatal_disconnect` | 既定（`NotConnected` は `io_error_of` が切断 HRESULT から付ける。`is_disconnect_io_error` に乗る） |
| COM | デバイスは **`PortableDeviceFTM`**（free-threaded marshaler 集約）で生成する。`WpdSession` を別スレッドへ貸し出してよい（`PortableDevice` だと作ったアパートメント以外から `RPC_E_WRONG_THREAD`）。オブジェクトは**プロセスの MTA** に住まわせる（`CoIncrementMTAUsage` で保持し、デバイスは MTA のスレッドで開く。入口は `ComScope::new_mta`）。呼び出しごとに STA を取って外す形は、作業スレッドで開いた直後にアパートメントが畳まれ、実機で `E_INVALIDARG` になった |
| タイムアウト・プール | **WPD の操作に上限は掛かっていない**（`Open` にタイムアウトを渡す口が無く、`connect` はプールの `timeout` を使わない。応答しない端末を待つのはドライバー任せ）。プールに残すセッションは 2 本（MTP は 1 デバイスへの要求を直列に処理する） |
| テスト | COM に触らない層を fake で回す: `ObjectSource`（偽のツリーで ID 解決・キャッシュ・不在・古い ID の引き直し）と `UploadDevice` / `UploadStream`（偽のデバイスで確定・破棄・上書き・キャンセル）。HRESULT の写像は純関数で検査する。**実機（実際のスマホ・カメラ）の動作は手動検証** |

接続管理ダイアログ・サムネイル・ネイティブ Copy/Move・日時変更は初回スコープ外。抜き差しの自動反映は #2758 で対応済み（[WPD](../specs/filesystem/wpd.md) §3.1）。

---

## 5. 前例（参照するとよい既存コード）

| 前例 | 位置 | 何の実例か |
|------|------|-----------|
| `ConnectionProvider` | `domain/connection_provider.rs` | 接続型プロトコル固有点の trait |
| `ConnectionFileSystem<P>` / `ConnectionPool<P>` | `infrastructure/connection_filesystem.rs`, `.../connection_filesystem/pool.rs` | 接続型の汎用本体・接続プール |
| `MockConnectionProvider` | `infrastructure/connection_filesystem/mock.rs` | provider 実装＋切断注入テストの雛形 |
| `RestCloudFileSystem<P>` / `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | HTTP-REST 汎用本体と trait |
| `Credential` / `ConnectionProfile` | `domain/credential.rs`, `domain/connection_profile.rs` | 資格情報・接続プロファイルの共通抽象（#885） |
| `DpapiCredentialStore` / `JsonConnectionProfileStore` | `infrastructure/credential/` | 資格情報の DPAPI 保護保存・プロファイル JSON 永続化 |
| `SchemeProvider` / `build_scheme_providers()` | `application/navigator/scheme_provider.rs` | スキーム→FS 解決の登録制ディスパッチ |
| `SeafileFileSystem` | `infrastructure/seafile_filesystem/` | 3 基盤に乗せない Web API 型 FS（衝突を事前確認・表示名≠境界パス区間）。ライブ検証 `live_server_test.rs` の雛形 |
| `MegaFileSystem` | `infrastructure/mega_filesystem/` | エンドツーエンド暗号の FS（ツリー丸ごと取得・`sc` の差分で追う・TTL は退避路・全階層で区間がハンドル・セッションだけの保存）。ライブ検証は保存済みセッションを再開する |

---

## 6. 検証手順

1. `cargo check` — コンパイルエラーがないこと。
2. `cargo clippy --all-targets -- -D warnings` — テストコードも含めて警告がないこと。
3. `cargo test` — provider / 基盤の単体テストが通ること。
4. （実プロトコルを配線した場合）スキームでアクセスし、list / open / copy / move / delete /
   アップロードと、接続断からの自動再接続が動作すること。

[`ConnectionPool`]: ../../../src/infrastructure/connection_filesystem/pool.rs
[`Credential`]: ../../../src/domain/credential.rs
