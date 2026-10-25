# クラウドストレージプロバイダー — アーキテクチャと追加ガイド

> 新しい FileSystem を追加する前に、まず
> [`filesystem_requirements.md`](filesystem_requirements.md) の**基盤選択フロー**で「どの共通基盤に
> 乗せるか」を判断すること。本書は HTTP クラウド（① REST / ② Graph 基盤）に乗せる場合の具体手順。
> 接続型プロトコル（③ SFTP/FTP）は同ガイドと `infrastructure/connection_filesystem.rs` を参照。

## アーキテクチャ概要

NextFiler は SharePoint・OneDrive・Google Drive・Dropbox・Box・pCloud などのクラウドストレージを、
ローカルファイルシステムと同じ操作体系でナビゲートできる。

各サービスは独立した `FileSystem` 実装ではなく、**2 つの汎用ファイルシステム基盤**の
どちらかに **provider（trait 実装）を差し込んだ型**として提供される（親 #689 のリファクタで
共通化した）。両基盤は下層の**共通プリミティブ**を土台とする。

```text
                    ┌─────────────────────────────────────────────┐
                    │  共通プリミティブ下層（#752）                 │
                    │  cloud_primitives / chunk_uploader /         │
                    │  graph_api_utils                             │
                    └───────────────┬─────────────────────────────┘
             ┌──────────────────────┴───────────────────────┐
             ▼                                               ▼
┌──────────────────────────────┐          ┌──────────────────────────────┐
│  簡易REST クラスタ            │          │  Graph 双子 クラスタ          │
│  RestCloudFileSystem<P>       │          │  GraphFileSystem<P>           │
│  + trait CloudProvider        │          │  + trait GraphProvider        │
│                               │          │                               │
│  P = DropboxProvider          │          │  P = OneDriveProvider         │
│    / BoxProvider              │          │    / SharePointProvider       │
│    / GoogleDriveProvider      │          │                               │
└──────────────────────────────┘          └──────────────────────────────┘
```

- **簡易REST クラスタ**（Dropbox / Box / Google Drive / pCloud）: delete/copy/move が「1 件 1 リクエストの
  件数ベース逐次ループ」で、全ページ収集ループ・件数ベースの進捗構築まで一致する。共通ボディを
  `RestCloudFileSystem<P>` に集約し、provider 固有点だけを `CloudProvider` トレイトへ切り出す。
- **Graph 双子 クラスタ**（OneDrive / SharePoint）: いずれも Microsoft Graph API
  (`graph.microsoft.com`) を使う "ほぼ双子" で、`root:/{path}` 形式の URL・202 Accepted →
  monitor URL ポーリングによる非同期 copy・百分率代用の進捗を共有する。共通ボディを
  `GraphFileSystem<P>` に集約し、差分を `GraphProvider` トレイトへ切り出す。

いずれも **静的ディスパッチ**（ジェネリック `P`）で、最終的に `Arc<dyn FileSystem>` へ型消去される
ため、配線（`scheme_provider` の `make_fs`）は provider 種別に依存せず不変。

### レイヤー構成

```text
Domain
  FileSystem (trait)                  src/domain/file_system.rs
  WritableFileSystem (trait)          （copy/move/delete/create/open_write）
  VirtualPath (enum)                  src/domain/virtual_path.rs
  AppConfig (struct)                  src/domain/config.rs
  AuthConfig / ServiceType            src/domain/auth.rs

Infrastructure（共通プリミティブ下層 #752）
  cloud_primitives.rs                 CloudStreamingReader / spawn_streaming_download /
                                      check_rest_response / display_name_at
  chunk_uploader.rs                   ChunkUploader + trait ChunkUploadStrategy
                                        （Graph / GoogleDrive / Box の 3 戦略）
  graph_api_utils.rs                  Graph 双子専用: check_graph_response /
                                        build_graph_url / GraphItem 等の DTO

Infrastructure（簡易REST クラスタ）
  rest_cloud_filesystem.rs            RestCloudFileSystem<P> + trait CloudProvider + CloudHttp
  dropbox_filesystem.rs               type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>
    └── dropbox_filesystem/           provider.rs / models.rs / reader.rs / writer.rs
  box_filesystem.rs                   type BoxFileSystem = RestCloudFileSystem<BoxProvider>
    └── box_filesystem/               provider.rs / models.rs / reader.rs / writer.rs
  google_drive_filesystem.rs          type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>
    └── google_drive_filesystem/      provider.rs / models.rs / reader.rs / writer.rs
  pcloud_filesystem.rs                type PCloudFileSystem = RestCloudFileSystem<PCloudProvider>
    └── pcloud_filesystem/            provider.rs / models.rs / reader.rs / writer.rs / tests.rs

Infrastructure（Graph 双子 クラスタ）
  graph_filesystem.rs                 GraphFileSystem<P> + trait GraphProvider
    └── graph_filesystem/             download.rs / upload.rs / writer.rs（共通）
  onedrive_filesystem.rs              type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>
                                        （OneDriveProvider 実装はこのファイル内）
  sharepoint_filesystem.rs            type SharePointFileSystem = GraphFileSystem<SharePointProvider>
    └── sharepoint_filesystem/        sharing.rs / models.rs（SharePointProvider 実装は本体ファイル内）

Infrastructure（疑似ルート／セクション）
  section_root_filesystem.rs          SectionRootFileSystem — セクション見出しの疑似 FS 本体（共通。
                                      scheme_registry.rs の make_fs が各セクションの子供給関数を注いで生成する）
  cloud_root_filesystem.rs            CLOUD_ROOT_PATH 定数（cloud:// 見出し。記述子は scheme_registry へ集約 #777）
  drives_root_filesystem.rs           「ドライブ」セクション（DRIVES_ROOT_PATH と build_drives_children）
  pinned_root_filesystem.rs           「ピン留め」セクション（PINNED_ROOT_PATH と build_pinned_children）
  wsl_root_filesystem.rs              「WSL」セクション（wsl://。Lxss レジストリ列挙 #658。
                                      WSL_ROOT_PATH と build_wsl_children）
  home_root_filesystem.rs             「ホーム」セクション（home://。HOME_ROOT_PATH と build_home_children #681）
  tag_aggregate_filesystem.rs         「タグ」セクション（tag://。TAG_ROOT_PATH と build_tag_children）と、
                                      タグの横断集約 tag://{id} の疑似 FS（#1318）
  synced_folders_filesystem.rs        「クラウド同期フォルダー」セクション（sync://。SYNCED_ROOT_PATH と
                                      build_synced_children #1508）
  onedrive_root_filesystem.rs         OneDrive トップ（Personal/Business 合成ビュー #608）
  sharepoint_root_filesystem.rs       SharePoint トップ／サイト（合成ビュー #609）
  shell_filesystem.rs                 シェルネームスペース（PC / ごみ箱等）

Application
  navigator/filesystem_router.rs      FileSystemRouter — SchemeProvider レジストリへ委譲（#691）
  navigator/scheme_provider.rs        SchemeProvider trait + build_scheme_providers + CloudSchemeProvider
  navigator/scheme_registry.rs        scheme_descriptors() = セクション見出し＋クラウドサービスの統合単一ソース（#777、旧 SectionSpec #664 / CloudServiceSpec #656 を吸収。SectionSpec/CloudServiceSpec は射影ビューとして存続）
  auth_services.rs                    AuthServices — ServiceType → Arc<AuthService> レジストリ（#688）
  auth_service.rs                     AuthService — トークン取得・更新

Presentation
  windows/main_window_initializer.rs  build_tree_roots — クラウド子だけ cloud_services() から、セクション見出しは
                                      各 `*_ROOT_PATH` 定数で個別に組む（section_specs() は使わない）
  windows/window_state/tree_controller.rs  ノード展開時にサブフォルダーを動的取得
  components/cloud_status_icons.rs    ステータスバーの接続状態アイコン
  command_handler/network.rs          ログイン / ログアウトコマンド
  command_handler/auth_orchestrator.rs  AuthenticationOrchestrator::run_login（ServiceType 駆動 #687）
```

### データフロー

ツリービューでクラウドサービスのフォルダーを開いたとき:

1. ノード選択 → `treeview_notify_handler.rs` が `ILVN_TREE_SELECTION_CHANGED`（#480 G-3。ネイティブの
   `TVN_SELCHANGEDW` 相当）を受け、`item_map` から `VirtualPath` を取得する（未ログインのクラウドは
   ここでログイン確認に流れる）。
2. `NavigationController::navigate_to_path()`（`window_state/navigation_controller.rs`）が
   `Navigator::prepare_set_path()` で FS 解決まで行い、列挙は Concurrent レーンへ非同期に投入する。
3. `prepare_set_path` の中で `FileSystemRouter::resolve()` が登録済みの `SchemeProvider` を **先頭一致**で
   評価し、対応する provider に `FileSystem` の生成を委ねる（クラウドは `CloudSchemeProvider` が認証済みかつ
   未生成のときだけ遅延生成する）。
4. Concurrent レーンの列挙ジョブが `FileSystem::list_directory()` でファイル一覧を取得し、完了後にペインへ
   表示する。
5. アドレスバーは `VirtualPath::address_bar_path()` で人間が読める形式に変換して表示する。

---

## 共通プリミティブ下層（#752）

両クラスタが土台とする最小プリミティブ。**共通なのはこの層のみ**で、2 つのクラスタは互いに別物。

### `src/infrastructure/cloud_primitives.rs`

| 要素 | 役割 |
|------|------|
| `CloudStreamingReader` | バックグラウンドスレッドが供給するバイト列を同期的に読む `Read` 実装。`mpsc::Receiver` から受信し `read()` でブロックするため、呼び出し側（`cross_fs_copy_items` 等）が実ネットワーク遅延を体感でき正確な進捗を報告できる。 |
| `spawn_streaming_download<C, Fut, E>` | ダウンロードを専用スレッド＋自前の単一スレッド Tokio ランタイムで走らせ `Result<Box<dyn Read + Send>, AppError>` を返す。レスポンス検証は `check` クロージャで各 FS が差し込む。**両クラスタの `open_read` 実体**。**応答ヘッダーの検査までは待ってから返す**（#1864）——遅延のままだと読めない項目でも `open_read` が成功したように見え、`cross_fs_copy_items` が `open_write` を済ませたあとで落ちて**宛先に 0 バイトの器が残る**。**ただしこれと対で、ジョブ側が `create_file` を `open_read` の後ろへ置いていること**（#1878）まで揃って初めて器が残らない——フラット id 系（Box / Google Drive）の宛先は `open_write` に実 id が要るので、順序が逆だと FS がいくら早く失敗しても器は先にできている。`check` のエラー型は `E: Into<AppError>` で、`io::Error` を組み立てている側（S3 / WebDAV / Graph / Seafile）は `AppError::Io` へ落ち、`AppError` を返す側（簡易REST三種）は種別が保たれる。 |
| `spawn_streaming_download_sized<C, Fut, E>` | `spawn_streaming_download` に**応答が名乗った本文の長さ**（`Content-Length`）を添えて返す版（#1874）。一覧のメタデータが本体の量を表していないとき（Google Drive のネイティブ形式の書き出し）に、進捗の分母やアップロードのサイズヒントを実バイト数から取るために使う。チャンク転送でヘッダーが無ければ `None`（推測せず「総量不明」を伝える）。 |
| `relative_location` | サーバーサイド検索が返す所在を、起点からの相対表示パスにする（#1301 / #1303）。セグメント単位で照合し、照合は `NameEquivalence` に委ねる。起点の外の所在は切らずにそのまま返す。詳細は [search_backends.md](search_backends.md) の「場所」列の節。 |
| `check_rest_response<F, Fut>` | **簡易REST 三種専用**の HTTP レスポンス検証。成功はそのまま返し、401 は `AppError::Unauthorized`、それ以外は `on_error` クロージャで provider 固有メッセージへ整形。 |
| `display_name_at` | 進捗ダイアログ表示名。`names[i]` があればそれ、無ければ `fallback`（通常 item_id）。Box / Google Drive のフラット id 系が使う（#467）。 |

> Graph 側のレスポンス検証は別関数 `graph_api_utils::check_graph_response`。プリミティブ層には無い。

### `src/infrastructure/chunk_uploader.rs`

大容量アップロードのオーケストレーションを provider 非依存で担う汎用基盤。

- `trait ChunkUploadStrategy`（`pub(crate)`）— provider 固有のチャンク 1 件送信。
  `upload_chunk(chunk, offset, is_last, total_size)` と `finalize()`（既定 no-op。Box のみ commit で実装）。
- `struct UploadChunk`（`pub(crate)`）— チャネルの要素型 `{ data, is_last }`。**終端はデータと同じ
  メッセージに載せる**（チャネルの切断から推測しない。#1553）。writer は `> チャンクサイズ`（厳密大なり）
  でしか切り出さず、最終チャンクを取り置いて `flush()` で `is_last = true` として送る。
- `struct ChunkUploader<S>` — チャネル管理・キャンセル・進捗コールバック・ACK バックプレッシャーを担い、
  HTTP 送信は `S` に委譲する。`is_last` はメッセージの値をそのまま `S` へ渡す。
- 3 つの戦略実装:
  - `GraphApiChunkStrategy` — Graph 双子（`graph_filesystem/upload.rs`）が使う。
  - `GoogleDriveChunkStrategy` — Google Drive（`google_drive_filesystem/writer.rs`）。308 Resume Incomplete を成功扱い。
  - `BoxChunkStrategy` — Box（`box_filesystem/writer.rs`）。パートごと `Digest: sha=…`、`finalize` で全体 SHA-1 を commit。

> Dropbox は非チャンク方式（`dropbox_filesystem/writer.rs` が独自実装）。

### `src/infrastructure/graph_api_utils.rs`

**Graph 双子専用**の URL 組み立てと DTO 集約。

- DTO: `GraphResponse<T>`（`value` + `@odata.nextLink`）/ `GraphItem` / `GraphMonitorResponse`
- `encode_item_path_for_api` — パスセグメントを個別に URL エンコード
- `check_graph_response` — Graph 専用のレスポンス検証
- `build_graph_url` — `url_prefix` + `item_path` から結果 URL を組み立てる

---

## 簡易REST クラスタ（Dropbox / Box / Google Drive）

### 汎用本体 — `RestCloudFileSystem<P>`

`src/infrastructure/rest_cloud_filesystem.rs`。`FileSystem` / `WritableFileSystem` を実装し、共通ボディ
（全ページ収集ループ `list_all`・件数ベースの cancel/progress ループ `delete_all` / `copy_all` /
`move_all`・trait ブリッジ）を一手に担う。基底フィールドは `provider` / `auth_service` / `client` /
`base_url` / `sharing_url_cache`（共有リンク URL → 解決済みの正規パスの対応。#1806。列挙が埋め、UI スレッドから
呼ばれる `resolve_canonical_path` が往復なしで読む。`GraphFileSystem::sharing_url_cache` と同じ役割）。

- `CloudHttp<'a>` — 1 操作分の HTTP コンテキスト（`client` / `base_url` / `token`）。トークンは 1 操作
  1 回だけ取得し、delete/copy/move の各件ループへ使い回す。
- `sort_folders_first` — フォルダー優先＋名前順の共通ソート（provider の `finalize_listing` から使う）。

### `trait CloudProvider`

provider 固有点の最小インターフェース。provider は「1 ページ / 1 件」の単位操作と、わずかなポリシー
だけを実装すればよい。

| 区分 | メソッド | 備考 |
|------|---------|------|
| 生成・設定 | `create()` / `base_url()` | provider インスタンス生成と API ベース URL |
| データ面 | `list_page(http, parent, cursor)` | 1 ページ取得＋次カーソル返却（cursor+has_more / offset+total / pageToken の差異を吸収） |
| （1 ページ／1 件） | `get_metadata` / `create_dir` / `create_file` / `rename` / `delete_one` / `copy_one` / `move_one` / `update_modified_time` | 単一操作。`create_dir` / `create_file` は実パス／実 id を返す。**どちらも `(親, 名前)` を分けて受ける**（#1855）——フラット id 系は親 id と名前をそのまま body へ載せること。連結した綴りを割り戻すと、Google Drive が名前に許す `/` `\` で親 id が壊れる。`copy_one` / `move_one` の `new_name` は「両方残す」（#801）で別名にするときだけ `Some`。`copy_one` / `move_one` / `rename` の `modified` は名前を載せた要求で飛ぶ更新日時（#1835 / #1845。下記）。`update_modified_time` だけは既定が `Err(Unsupported)` で、**実装するかどうかを `timestamp_change_support()` の宣言と対にする**（#1846。#1828 が `ConnectionProvider` で採ったのと同じ規約。判定の基準は「API に書き込む口があるか」ではなく「この FS が更新日時として読んでいる値が動くか」） |
| 衝突検出 | `find_existing(http, dir, name)` | `dir` 直下の同名項目（#1153）。**非同期文脈から呼べることが要点**で、同期の `resolve_existing` は実装が `block_on_async` を使うため copy/move の中からは呼べない（ネストはハングする）。両方を持つ provider は `resolve_existing` をこのメソッドのラッパーにする |
| I/O 橋渡し | `open_read` / `open_write` | provider の薄い reader/writer へ橋渡し（`spawn_streaming_download` を再利用） |
| 必須のポリシー | `item_name` / `duplicate_parent` | **既定実装の無い必須メソッド**（`rest_cloud_filesystem.rs`。階層パス系の Dropbox も自前で実装する）。`item_name` は進捗表示名かつ `find_existing` へ渡す衝突検出のキー。`duplicate_parent` は複製先フォルダー（階層パスは `src.parent()`、フラット id は `dest_dir`） |
| ポリシー hook（既定あり） | `finalize_listing` / `requires_create_before_write` / `copies_folders` / `set_attributes` / `resolve_existing` / `resolve_virtual_path` | 既定値は Dropbox 系（＝階層パスの挙動）。フラット id 系は override する。`copies_folders` は `copy_one` がフォルダーを受け付けるかで、偽なら共通層が階層再現へ置き換える（#1844。下記） |
| 同一性・衝突 | `name_equivalence()` / `is_same_item(a, b)` | `name_equivalence` は既定 `IgnoreCase`（Box `IgnoreCaseAndAccents`・Google Drive `Exact`。下記「名前の同一性」）。`is_same_item`（#1153）は既定がパスの一致で、「同じフォルダーへの転送」で宛先に見つかった同名項目が転送元自身でないかの判定に使う。スキーム付きと裸 id が混在するフラット id 系（Box / Google Drive）が override する |
| 削除の性質 | `deletes_permanently()` / `trashes_restorably()` / `trash_one` / `untrash_one` / `remove_empty_dir` | `deletes_permanently`（#862）は既定 `false` で、`true` を返すのは Google Drive だけ（`WritableFileSystem::supports_permanent_delete` としてそのまま UI へ伝わる）。`trashes_restorably`（#2712 / #2713）は既定 `false` で、`true` を返すのは Google Drive・Box・Dropbox（Graph 系は `GraphProvider::trashes_restorably` で OneDrive 個人用・業務用・SharePoint。戻し方は `GraphProvider::restores_via_site_recycle_bin` で分かれ、これが真を返す業務用 OneDrive・SharePoint は `items/{id}/restore` が 400 `notSupported` なので、サイトの recycleBin（Graph **beta**）で戻す。recycleBin の項目は driveItem の id を持たないため、削除の前後の一覧の差から id を取って鍵に足す。取れなければ鍵なし＝その削除は `Z` で戻せない。#2750）。真なら `delete_items`（通常削除）が `delete_one` ではなく `trash_one` を呼ぶ。`trash_one` は `Result<Option<PathBuf>>` で、`Some(key)` は「ごみ箱へ送った。この鍵で戻せる」、`None` は「送ったが戻す鍵が無い」（控えの取れない Dropbox のフォルダー）。鍵は provider ごとに不透明（Google Drive / Box は入力パス、Dropbox はファイルなら `id:...`、フォルダーなら削除前に `list_folder {recursive}` で控えた配下 `dbxtree:{JSON}`。#2751）で、**1 件でも `None` があれば、その削除全体が取り消せない記録になる**（一部だけ記録すると戻せない項目が履歴から黙って消えるため）。復元は `WritableFileSystem::supports_trash_restore` / `restore_trashed(items: &[TrashedItem], ..)`（= `untrash_one(http, src, trash)`。`src` は削除前の元パスで衝突の事前確認用、`trash` は `trash_one` が返した鍵。実績は鍵で返す）で行う。**上書き・改名を勝手にする API（Dropbox は黙って上書き）は `untrash_one` が先に元のパスを確かめ、別の項目がいれば呼ばずに `AlreadyExists` を返す**。`trash_one` / `untrash_one` は宣言と対で実装する（既定は `Err(Unsupported)`）。完全削除（`delete_items_permanently`）と上書き・書き出し後始末の `delete_one` は宣言にかかわらず完全削除のまま。`remove_empty_dir`（#2029）は既定「持たない」で、実装するのは Box だけ（`recursive=true` を付けない `DELETE /folders/{id}`） |
| 排他的作成 | `supports_exclusive_create()` | 既定 `false`。`create_file` が既存の実体を変えないと保証できるときだけ `true`（#2627）。3 provider とも `true`（Dropbox は `strict_conflict: true` で 409 `path/conflict`、Box は 409 `item_name_in_use`、Google Drive は同名でも別 id の実体を作る）。実測は #2627 |
| 検索（#1301） | `supports_search(base, query)` / `search_page(http, base, query, cursor)` | 既定は `false` / 未実装エラー。真を返す provider は `RestCloudFileSystem` の `as_searchable()` 経由でサーバーサイド検索を引き受ける。詳細は [search_backends.md](search_backends.md) |
| 書き出し（#1874） | `export_plan(name, subkind)` / `open_export` | 既定は変換しない（`None`）/ `Err`。**対で実装する**。実装するのは Google Drive だけ（ネイティブ形式を変換して持ち出す） |
| 更新日時の宣言 | `timestamp_change_support()` / `server_side_ops_preserve_modified_time()` | 既定は `None` / `false`。`update_modified_time` の実装と対（下記「同一アカウント内 copy/move の衝突解決」の更新日時の節） |
| 外部オープン | `browser_url(fs, path)` | 実行（Enter / ダブルクリック）でブラウザーへ渡す URL（#858）。既定は「開く先が無い」。3 provider とも実装するが、デスクトップ Office 用の直リンクは持たないため実行は必ずブラウザー経路へ落ちる |
| 共有リンク | `is_sharing_url(url)` / `resolve_sharing_url(http, url)` | 既定は「共有リンクという概念を持たない」（#1806）。真を返す provider（Dropbox）では、列挙の入口（`list_all_on`）が**正規パスへの列挙へ差し替え**、対応を `sharing_url_cache` へ記録して `resolve_canonical_path` が往復なしで返せるようにする。**綴りの判定はドメイン側（`VirtualPath::is_dropbox_sharing_url`）と同じ 1 本を引くこと**——別に持つと、ドメインが「通常の項目」と読む URL を FS が共有リンク解決へ投げる食い違いになる |

### 3 provider の固有点

| provider | パス表現 | 固有点 |
|----------|---------|--------|
| `DropboxProvider` | 階層パス（`https://www.dropbox.com/home/…` → API パスへ変換） | `list_page` は cursor+has_more。`finalize_listing` で `sort_folders_first`。`duplicate_parent` は `src.parent()`。content API 用の追加ベース URL を保持。共有リンク（`/scl/fo/…` 等）を `resolve_sharing_url` で自分の正規パスへ解決する（#1806。`sharing/get_shared_link_metadata` → `files/get_metadata` の 2 往復。`path_lower` が無い＝他人のリンクは `SharingLinkNotInAccount`。要 `sharing.read` スコープ）。`supports_search` は共有リンク基点を降りる。 |
| `BoxProvider` | フラット id（`box://{id}`、ルート `"0"`） | id 単体で file/folder 判別不可 → `/folders`↔`/files` の 404 フォールバック。`requires_create_before_write` = `true`。`resolve_existing`（子列挙で実 id）/ `resolve_virtual_path`（`path_collection` で祖先チェーン、深さに依らず 1 往復）を override。ページングは offset+total_count。 |
| `PCloudProvider` | フラット id（`pcloud://d{folderid}` / `pcloud://f{fileid}`、ルート `d0`。**id は種別の接頭辞込み**で、`d`/`f` から file/folder が判る） | エラーは**常に HTTP 200**で本文の `result` が成否（`api_call` / `api_request` が唯一の口で 2094/1000 → `Unauthorized`、2009/2005 → `PathNotFound`、2004 → `AlreadyExists`、他 → `PCloudError`）。**リージョン（`api` / `eapi`）はトークンに持たせず**、未解決なら候補を順に実要求で試し 2094 なら次へ、解決後はトークン単位でキャッシュして以後そのホストだけへ。`list_page` はページング無し（カーソル常に `None`）。`requires_create_before_write` = `true`・`supports_exclusive_create` = `true`（`renameifexists=1` で別名に逃がし、別名になったら片付けて断る）・`copies_folders` = `false`（`copyfolder` は `toname` を無視して中身を混ぜる）。改名・移動・コピーは必ず `noover=1`（無いと黙って上書き）。`timestamp_change_support` = `ModifiedOnly`（自分自身への `copyfile` + `mtime`）。詳細は [pCloud 仕様](../specs/filesystem/pcloud.md)。 |
| `GoogleDriveProvider` | フラット id（`gdrive://{id}`、ルート `"root"`） | `mimeType == FOLDER_MIME` で判別可 → 取得は単一 `/files/{id}`。ページングは nextPageToken。move は複数親モデル（`addParents`/`removeParents` PATCH）。`copies_folders` = `false`（`files.copy` がフォルダーを 403 `cannotCopyFile` で拒む, #1844）。`size` は JSON 文字列。ネイティブ形式（`application/vnd.google-apps.*`）は本体バイトを持たず `?alt=media` が 403 `fileNotDownloadable` → `check_drive_response` が `AppError::GoogleDriveNotDownloadable` へ落とす（#1868。**種別を確かめる往復は要らない**——Box の `web_link` と違い、サーバーが理由を名乗る。ただし落ちたときだけ `fields=name` を 1 本撃って項目名を添える・PR#1876 レビュー P2）。書き出せる種別（document / spreadsheet / presentation / drawing / script / video）は `open_export`（`GET /files/{id}/export?mimeType=…`）で変換して持ち出せる（#1874。**通るのはコピーと外部への D&D／貼り付けだけ**で、ハッシュ検証・分割・重複走査は `open_read` の診断のまま）。書き出す形式は種別ごとに設定で選べ、選択は `ExportFormatCell` を FS が持つ形で 2 経路へ同時に届く（#1885）。`resolve_virtual_path` は `parents` が直親 id しか返さないため段の数だけ往復し、祖先を 60 秒覚える。 |

#### 祖先チェーンの補完（`resolve_virtual_path`, #1778）

単一セグメントのパス（アドレスバー直接入力・タグの付与キー `gdrive://{id}`）へ**ルートまでの祖先**を
API で補い、`go_up()` とタグ集約の「場所」列（`docs/dev/specs/ui/tags.md`）を成立させる。フラット id 系の
2 provider が override する。契約は 3 つ:

- **ルートまで揃うか、入力のまま返すか。** 部分的なチェーンは返さない——途中から始まる絶対所在は
  自己整合してしまい、受け取り側の照合では気付けない。失敗・上限（GD は 64 段）はどちらも素通しへ倒す。
  **「祖先が返ってきたこと」を「ルートまで揃ったこと」と読まない**（#1821）——Box の構造上の擬似ルートは
  `0` だけでなく**ごみ箱が id `1`** で、そちらを頭に持つ `path_collection` が同じ形で返る
  （`GET /{folders|files}/{id}/trash`）。判定はまさにその頭で行う。
- **ルートの表示名はアプリ側の綴りへ正規化する**（`Box` / `Google Drive`）。Box が `path_collection` で
  返すのは `All Files` で、そのまま載せるとツリー・アドレス欄と綴りが割れる。**ルート以外の擬似ルートには
  揃える相手が無い**ので、表示専用の頭（検索結果の絶対所在 `RelativeLocation::root`）では Box が返した
  名前をそのまま出す——ごみ箱を見せる UI がまだ無い以上、ここで綴りを決めると存在しない機能の文言を
  先に決めることになる（#1821）。
- **要求フィールドは一覧と分ける。** 祖先の材料（Box の `path_collection`）を一覧の fields に足すと、
  1 ページ 1000 件の応答が丸ごと膨らむ。

### 同一アカウント内 copy/move の衝突解決

`WritableFileSystem::supports_native_transfer()` の既定は `true` で `RestCloudFileSystem` はこれを
override しない。したがって**同一アカウント内**の copy/move はサーバーサイド転送（`copy_items` /
`move_items`）に乗り、共通層の `cross_fs_copy_items`（＝競合を尋ねる場所）を通らない。宛先の同名検出と
`ConflictResolver` の反映は `RestCloudFileSystem::prepare_transfer` の責務になる（`GraphFileSystem` /
`WebDavFileSystem` と同じ責務分担・#1153）。

| ユーザーの選択 | 実際の動き |
|---------------|-----------|
| 上書き | **①一時名（`foo.txt.nextfiler-replacing`）で転送 → ②置けたことを確認 → ③既存を `delete_one` → ④目的の名前へ `rename`（出所の更新日時を同じ要求に載せる。#1835 / #1845）** の 4 手。3 provider とも Graph の `@microsoft.graph.conflictBehavior=replace` に相当する指定を持たないための遠回りだが、**既存を消すのは転送が成功してから**でなければならない（下記）。削除は Dropbox / Box が trash 行き（復元可）、Google Drive は `delete_one` による完全削除（#862。通常削除の trash 送り〔#2712〕は通らない） |
| 上書き（フォルダー同士） | 投げる前に `AppError::OverwriteUnsupported`。既存フォルダーを中身ごと消すことになり、Explorer やクロス FS コピーの「マージして中のファイルごとに尋ねる」と結果が別物になるため（#1102 / #1124 と同じ判断） |
| スキップ | その項目を飛ばす（1 リクエストも投げない） |
| 両方残す | `application::unique_name::resolve_duplicate_name`（`foo.txt` → `foo~1.txt`）で決めた名前を `copy_one` / `move_one` の `new_name` に載せる。空き名の判定は宛先フォルダーを 1 度だけ列挙して行い、同一性は `provider.name_equivalence()` に従う（`rest_cloud_filesystem.rs` の `keep_both_name` / `replacement_name` / `taken_names`。Dropbox は `IgnoreCase`、Box は `IgnoreCaseAndAccents`、Google Drive は `Exact`） |
| キャンセル | `AppError::OperationCancelled` |

**上書きで既存を消す順序**は「転送が成功してから」で固定する。先に消すと、転送が認証切れ・通信
障害・quota で落ちたときに既存だけが失われる——上書きの承認は「転送に失敗したら消えてよい」の承認
ではない。とくに Google Drive の `delete_one` は trash を経由しない完全削除なので取り返しがつかない。この順序なら途中の
どの段階で失敗しても実体は残る（削除に失敗すれば新旧 2 つ、改名に失敗すれば新しい実体が一時名の
まま）。一時名から実体を引き直すのは、`copy_one` / `move_one` が生成物のパス / id を返さず、フラット
id 系では合成もできないため。

**サーバーサイドのコピーは新しいオブジェクトを作る**ので、指定しなければ宛先の更新日時はコピー時刻に
なる（#1835）。同一アカウント内の copy はネイティブ転送でストリーミングを通らず、#1827 の書き戻し
（`transfer_timestamps`）が走らない——ここで載せなければ日時は失われる。共通層（`copy_all` /
`duplicate_item`）が出所の更新日時を `copy_one` の `modified` へ渡し、**`timestamp_change_support()` が
`None` 以外の provider はそれを反映する**。`update_modified_time` で「変えられる」と宣言しながらコピー
でだけ黙って転送時刻になるのは、宣言と振る舞いが割れている状態（#1828 と同じ形）。

- 引くのは**日時を載せ直す必要があるときだけ**。判定は `needs_source_modified()` の 1 本に集め、
  値を集める腕（`declared_metadata` の往復・既に手元にある値を載せる `declared_modified`・
  コピーの `copy_source`）はすべてそこを通す。中で 2 つの宣言を見る——
  `timestamp_change_support()` と `server_side_ops_preserve_modified_time()`（#1847）。
  **この 2 つは別の軸**で、前者は「明示的に日時を変えられるか」、後者は「転送・改名が日時を壊すか」。
  - **`accepts_timestamps()` 側へ畳んではいけない。** あちらはクロス FS の書き戻し（#1827・
    `transfer_timestamps::dest_accepts_timestamps` と同じ規則）が見る宣言で、Box でも `true` で
    ある必要がある——ローカルから運んだバイトの日時は `update_timestamps` で書き戻すしかない。
  - **往復を払う provider は現状 Google Drive だけ。** `name` を載せた PATCH が `modifiedTime` を
    現在時刻へ進めるので、同じ body に載せ直す必要がある（#1835 / #1845）。
  - **Box は宣言が `ModifiedOnly` でも往復を払わない**（#1847）。`content_modified_at` は copy で元の値が
    自動継承され（body に別の日時を載せても無視される）、`PUT {name}` / `PUT {parent, name}` でも
    保たれる（実測 2026-08-24）。**渡しても反映されないのではなく、渡す必要が無い。**
  - **Dropbox は宣言が `None`。** `client_modified` を送れるのはアップロード時だけで、
    `update_modified_time` そのものが無い（#1846）。
  - `server_side_ops_preserve_modified_time()` に `true` を返すなら、**`copy_one` / `move_one` /
    `rename` が日時を載せないことまで含めて対**にすること。載せる実装を残したまま宣言だけ立てると、
    往復を省いた結果 `None` が送られて日時が消える。
- **フォルダーには渡さない。** 運んだフォルダーの更新日時は #1486 の `preserve_dir_timestamps` が扱う
  別の話で、そちらはサーバーサイド転送では宛先の実 id を持てないため意図的に外してある。
- **ベストエフォート。** 出所が読めない・日時を持たない場合は `None` を渡し、**現在時刻では埋めない**。
  日時の材料が揃わないことを理由に転送そのものを失敗させない。
- **移動も `modified` を受け取る。** 親の付け替えだけなら日時は動かない（実測: Drive の
  `addParents` / `removeParents` は `modifiedTime` を保つ）が、**`new_name` を伴う移動は改名でも
  ある**——「両方残す」の別名と、上書きが使う一時名がこれ。実測 2026-08-23: `name` を足した途端
  `modifiedTime` が現在時刻になり、同じ body に `modifiedTime` を足せば保たれた。だから
  `move_one` は `copy_one` と同じ契約で、**往復は増えない**。名前を変えない移動には `None` が渡り、
  出所を引く往復も走らない（`renamed_move_modified`）。
- **`rename` も同じ契約**（#1845）。名前を載せた要求で日時が動くなら、それは転送の中の改名でも
  利用者の F2 でも同じこと。共通層は改名の前に現在の値を引き、`rename` の `modified` へ渡す。
  - **上書きの後始末の改名でもう一度動く。** 上書きは「一時名で転送 → 既存を削除 → 目的の名前へ
    改名」の 3 手なので、最後の改名が**コピーで揃えた日時も、移動で運んできた日時も**上書きして
    しまう。`commit_replace` は出所の値を `rename` へそのまま渡す（#1845 より前は改名のあとに
    `update_modified_time` を撃つ 2 往復だった）。
  - **渡す値は転送より前に採ること。** 「改名の直前に置かれている実体を観測すればよい」は
    **移動では成り立たない**——一時名での移動は `move_one` が `name` を同じリクエストに載せる
    ＝改名でもあるので、**運び終えた時点でもう日時は飛んでいる**。実アカウントでの検証で上書き
    移動だけが転送時刻になって分かった（モックは自分が書いた日時を返すので、この食い違いは
    原理的に出ない）。移動そのものが日時を保つこととは別の話。
  - **利用者の改名（F2 / 一括リネーム）ではフォルダーも対象**（`rename_modified`）。転送側が
    フォルダーを外すのは宛先の実 id を持てないからで、改名は既存の実体をそのまま指すのでその
    制約が無い。実測 2026-08-23: フォルダーの `PATCH {name}` も日時を進め、`modifiedTime` を
    足せば保たれた。**転送の「フォルダーは対象外」をそのまま流用すると、この経路だけ直らない。**
  - 往復が増えるのは**現在値を引く GET 1 本**だけ（宣言が `None` 以外の provider のみ）。改名
    そのものは 1 リクエストのまま——**名前を据えてから日時を戻す 2 往復にはしない。**

#### フォルダーのコピー（#1844）

`copy_one` にフォルダーが渡らない provider がある。Google Drive の `POST /files/{id}/copy` は
**フォルダーを 403 `cannotCopyFile` で拒む**（実測 2026-08-23・実アカウント）。Box の
`/folders/{id}/copy` と Dropbox の `files/copy_v2` は受けるので、これは Google Drive 固有。

`CloudProvider::copies_folders()`（既定 `true`）を偽にすると、共通層がフォルダーのコピーを
**器の作成（`create_dir`）＋配下 1 件ずつのコピー**へ置き換える（`RestCloudFileSystem::copy_tree`）。
バイトはサーバー側に留まるので、ストリーミング経路（`cross_fs_copy_items`）へ落とすより速い。

- **既定が `true` なので、この本文を持たないこと自体が「受け付ける」の表明**になる。
- **移動は関係ない。** 3 者ともフォルダーの移動（Drive なら親の付け替え PATCH）は受け付ける。
  「転送」で一括りにして両方を置き換えると、動く経路まで往復の多い形へ落ちる。
- **`copy_one` にフォルダーが渡る経路は 3 つ**——コピー、上書きの一時名での転送、そして
  `duplicate_item`（複製）。**動詞で数えると 2 つに見える**ので、置き換えは 3 つが共有する
  `copy_item` の 1 か所に置く。
- 配下ファイルの更新日時は**列挙が返した値をそのまま載せる**ので、#1835 の契約を往復ゼロで満たす。
  **作った器自身には載せない**——それは #1486 の `preserve_dir_timestamps` の担当で、設定を見ずに
  ここで復元すると設定 OFF でも日時が戻る経路が 1 つだけできる。
- **器の `(実 id, 出所の更新日時)` は控えて返す**（#1854）。復元するかどうかは設定を見るジョブ層が
  決めるので、FS が返すのは**事実だけ**（`NativeCopyOutcome::reproduced_dir_times`）。返す先は
  `copy_items_partial` で、`copy_items` のほうは変えていない——ジョブ層が呼ぶのは前者だけ。
  往復は増えない（器を作るために元から引いているメタデータと、配下の列挙が返した値を使う）。
  **前走査（`transfer_timestamps::collect_source_dir_times`）とは併用にならない**——フラット id 系は
  `requires_create_before_write()` が真なので、そちらの関門で最初から弾かれている。
- **自分の配下へのコピーが終わるようにする。** アプリの規約では copy を自分の配下へ落とすのは
  許されている（`domain::drop_target::evaluate_drop` の self/child 制約は move 限定）。素朴に
  再帰すると、配下を列挙した時点でさっき作った複製が現れて**際限なくフォルダーが増え続ける**。
  フラット id 系ではパスの包含関係を持てず S3 のように入口で弾けないので、**この操作で作った器を
  控えて列挙から外す**（結果は開始時点のスナップショットになる）。
- 途中で失敗しても**巻き戻さない**。作った器と運べたぶんは残してエラーを返す——後始末のつもりの
  削除が、ごみ箱を経由しない FS では取り返しのつかない消失になる。
- **キャンセルはページ境界まで届ける。** フォルダー 1 つの列挙は 1 往復とは限らない（Drive の
  `pageSize` は 1,000）ので、子 1 件ごとに見るだけでは**その 1 回の列挙が終わるまで戻ってこない**
  ——押した「キャンセル」が進捗ダイアログの中で無反応になる。#1486 の `collect_source_dir_times`
  が同じ理由でトークンをバッチ境界まで渡しているのと同じ規則。
- 進捗は**宛先に作った項目**を数える（`total_items` はトップレベル件数のままで、超えうる）。
  「何件目の項目か」に固定すると、フォルダー 1 個のコピーが最後まで `processed_items == 0` の
  ままになり**進捗ダイアログが最後まで現れない**——表示の条件は
  `processed_items > 0 || total_bytes > 0` で、サーバーサイド転送にはバイトが無い。数え方は
  ストリーミング経路（`job_manager::copy_one_item`）が既に採っているものと同じ。

**名前の同一性**（どこまで同じ名前とみなすか）は `CloudProvider::name_equivalence()` の 1 箇所で決め、
衝突検出・「両方残す」の空き名判定・一時名の空き判定が共有する。ずれると片方が衝突を見落とし、確認を
出さないまま API の 409 で失敗する。Dropbox は既定の `IgnoreCase`、Box は大小に加えて分音記号も
区別しないので `IgnoreCaseAndAccents`（#1162。`Test.txt` と `tèst.txt` は共存できない）、Google Drive は
同一フォルダー内に同名を共存させられるので `Exact`。

**宣言を粗い側へ倒しすぎないこと。** 実態より粗く畳むと別物どうしが衝突と読まれ、上書きの後始末
（`commit_replace`）が**無関係なファイルを消す**。細かすぎる宣言の行き着く先は API の 409 で、実体は
失われない。迷ったら細かい側が安全。

比較材料（`ConflictInfo`、#801）は **`ConflictResolver::needs_conflict_info()`（`domain/job_ui.rs`）が真の
ときだけ**集める。宛先側は検出でもう手にしているので増えるのはコピー元の 1 往復だけだが、材料が要らない
ときにも集めると多数選択でその往復を件数ぶん無駄に払う。この述語は「尋ねるか」ではなく「材料が要るか」で、
無人モードの「新しい方を残す」（`KeepNewer`）は尋ねなくても両側の更新日時を比べるので集める。

衝突が無いときの追加コストは `find_existing` の 1 往復。Dropbox は `get_metadata`（合成パス）、
Box は子の列挙、Google Drive は name フィルタークエリ。**Google Drive は同一フォルダー内の同名を許す**
ため、検出しないと衝突はエラーにすらならず黙って同名が 2 つできる点に注意。

### メインファイル（型エイリアス）

各サービスのメインファイルは **型エイリアス + モジュール宣言**が中心:

```rust
// src/infrastructure/dropbox_filesystem.rs
pub type DropboxFileSystem = RestCloudFileSystem<DropboxProvider>;

// src/infrastructure/box_filesystem.rs
pub type BoxFileSystem = RestCloudFileSystem<BoxProvider>;

// src/infrastructure/google_drive_filesystem.rs
pub type GoogleDriveFileSystem = RestCloudFileSystem<GoogleDriveProvider>;
```

これにより既存の呼び出し（`DropboxFileSystem::new(auth)`）はそのまま維持される。

ただし **Google Drive の本番経路は `google_drive_filesystem(auth, export_formats)`**
（`google_drive_filesystem.rs`）で、書き出し形式のセル（#1885）を差し込んで FS を作る。素の
`GoogleDriveFileSystem::new(auth)` はテスト用で、既定の形式で固まるので設定を反映したい経路から呼んではいけない。
provider が共有状態を持つ場合は、このように型エイリアスの `new(auth)` とは別に構築関数が要る。

---

## Graph 双子 クラスタ（OneDrive / SharePoint）

### 汎用本体 — `GraphFileSystem<P>`

`src/infrastructure/graph_filesystem.rs`。`FileSystem` / `WritableFileSystem` を実装し、
list/get/exists/create/rename/delete と **copy（202 Accepted → monitor URL ポーリング、百分率代用
進捗）**・move の汎用ボディを担う。基底フィールドは `auth_service` / `client` / `base_url`（Graph v1.0
既定）/ `sharing_url_cache`（共有リンク → 正規 URL のキャッシュ、BackSpace ナビ用）/ `provider`。

サブモジュール（`graph_filesystem/`）:

| ファイル | 役割 |
|---------|------|
| `download.rs` | `open_read` — context 解決後 `cloud_primitives::spawn_streaming_download` へ委譲。 |
| `upload.rs` | アップロードの実体だけ——一括 PUT（`do_simple_put`）と、`create_upload_session` → `GraphApiChunkStrategy` + `ChunkUploader`。どちらを使うかの分岐はここではなく `graph_filesystem.rs` の `open_write`（`size_hint.is_none_or(...)`）にあり、`size_hint` が `SIMPLE_UPLOAD_LIMIT`（`upload_config.rs`、4 MiB）以下なら一括 PUT、超えるかサイズ不明ならセッション。 |
| `writer.rs` | `GraphUploadMode`（`SimplePut` / `UploadSession`）と `GraphWriter`（`impl Write`）。セッションは ACK バックプレッシャー。 |

### `trait GraphProvider`

OneDrive / SharePoint の差分を最小フックに切り出す。

| 種別 | 項目 |
|------|------|
| 関連型・定数 | `type Ctx`（パス解決済みコンテキスト）/ `const SERVICE_NAME` |
| フック | `make_error` / `should_refresh_on_unauthorized` / `is_sharing_url` / `resolve_context_impl` / `item_path` / `content_root` / `build_result_path` / `dest_parent_reference` / `list_sharing_url` / `supports_conflict_behavior` |
| 提供メソッド | `resolve_context` | **上書きしない唯一の入口**。全ての動詞が通り、名前に `/` を含むセグメントを弾く関門（`reject_name_containing_a_separator`、#1794）を通してから、プロバイダーが実装するフック `resolve_context_impl` へ委ねる。`resolve_context_impl` を直に呼ぶと関門を飛ばす |
| conflictBehavior（#1102 / #1124） | `supports_conflict_behavior()` | copy / move の `@microsoft.graph.conflictBehavior`（`replace`）を受け付けるか。既定 `true`。個人用 OneDrive は非対応（Graph のドキュメントが明記）で、OneDrive は Business のときだけ `true`（`onedrive_filesystem.rs`）。content PUT（`create_file`）の `conflictBehavior=fail` は個人用でも効くので、`create_file` はこの宣言を見ずに常に付ける（#2627） |
| 外部オープン（#858） | `document_url(fs, path)` / `browser_url(fs, path)` — 既定はどちらも項目パスそのもの（SharePoint / OneDrive for Business はこれで足りる）。個人用 OneDrive だけが両方を override する |

### 2 provider の固有点と定義場所

Graph 双子は provider を**メインファイル内に直接実装**しており、簡易REST 側の `provider.rs` に相当する
ファイルは無い（このクラスタは非対称）。

| provider | 定義場所 | 固有点 |
|----------|---------|--------|
| `OneDriveProvider` | `onedrive_filesystem.rs`（本体内 `impl GraphProvider`） | `/me/drive` ルート・3 系統のパス分解（Personal / Business / ポータル URL）・`1drv.ms` 共有リンク・`items/{id}` 正規化。`should_refresh_on_unauthorized` = `false`。種別（Personal/Business）を保持し、`supports_conflict_behavior` は Business のときだけ `true`。個人用は外部オープン URL を override し、CID（`GET /me/drive` から解決してキャッシュ）で `d.docs.live.net` の直リンクを組む（#858）。 |
| `SharePointProvider` | `sharepoint_filesystem.rs`（本体内 `impl GraphProvider`）＋ `sharepoint_filesystem/sharing.rs`（パス解析・drive 解決・共有リンク） | 全操作前に **site → drive の解決**（追加状態＋非同期 I/O）を要し `resolve_context` に吸収。`drive_id_cache` を **provider 内状態**として保持。`/drives/{drive_id}` ルート・parentReference の `{driveId, id}`・ドライブ跨ぎ copy/move 禁止。`should_refresh_on_unauthorized` = `true`。 |

型エイリアスは簡易REST と同様:

```rust
pub type OneDriveFileSystem = GraphFileSystem<OneDriveProvider>;
pub type SharePointFileSystem = GraphFileSystem<SharePointProvider>;
```

---

## スキーム解決（#691）— `SchemeProvider` レジストリ

`src/application/navigator/scheme_provider.rs`。`VirtualPath` バリアント → `FileSystem` の解決を
**登録制**にする（旧: `FileSystemRouter::resolve()` の巨大 match）。アーカイブの `ArchiveProvider` で
実証済みの「`Vec<Arc<dyn _>>` + `supports()` で先頭一致ディスパッチ」を横展開したもの。

```rust
pub(super) trait SchemeProvider: Send + Sync {
    fn supports(&self, path: &VirtualPath) -> bool;
    fn resolve(&self, path: &VirtualPath, ctx: &ResolveContext)
        -> Result<Arc<dyn FileSystem>, AppError>;
}
```

`FileSystemRouter` は `build_scheme_providers` が構築したベクタを保持し、`resolve()` はそれを
**先頭一致**で走査して最初に `supports` が真になった provider へ委ねるだけ。旧来の「各クラウド用
フィールド追加・resolve への分岐追加」は撤廃済み。

### クラウドの遅延生成 — `CloudSchemeProvider`

クラウド 7 インスタンス（SharePoint / Google Drive / Dropbox / Box / pCloud / OneDrive Personal / Business）は
同型の解決「slot が未投入かつ認証済みなら `make_fs` で生成して set、最後に slot を返す」を、スロット
get/set・FS 生成・エラー生成を**クロージャで注入**することで 1 実装に集約している。

```rust
// build_scheme_providers 内の登録（Dropbox の例）
Arc::new(CloudSchemeProvider {
    matches: Box::new(|p| matches!(p, VirtualPath::Dropbox { .. })),
    cloud_fs: cloud_fs.clone(),
    auth_service: auth_services.get(ServiceType::Dropbox),  // AuthServices レジストリから引く
    get_slot: Box::new(|c| c.dropbox()),
    set_slot: Box::new(|c, fs| c.set_dropbox(fs)),
    make_fs: Box::new(|auth| Arc::new(DropboxFileSystem::new(auth))),
    not_configured: Box::new(|| {
        AppError::DropboxError("Dropbox is not configured or not logged in".to_string())
    }),
}),
```

OneDrive は同じ `VirtualPath::OneDrive` バリアントを URL（`is_personal_onedrive_url`）で Personal /
Business に振り分ける 2 エントリを登録する。各クラウドの `AuthService` は `AuthServices` レジストリ
から `ServiceType` で引く（旧: 6 個の `Option<Arc<AuthService>>` 引数）。

> 評価は先頭一致のため、任意の `Physical` を受けるキャッチオール `LocalSchemeProvider` は、`Physical`
> を受けるものの中で末尾。直前に未対応スキームを止める `UnsupportedSchemeProvider`（#1302）が入り、
> 後ろに `Search` / `TagQuery` だけに一致する `SearchSchemeProvider` / `TagQuerySchemeProvider` が積まれる
> （`build_scheme_providers`）。疑似ルート（`onedrive-root://` 等の `://` 入り `Physical`）はそれより前で
> 先取りされる。

---

## 認証（#687 / #688）

### `ServiceType` と `AuthConfig`（`src/domain/auth.rs`）

```rust
pub enum ServiceType {
    SharePoint, OneDriveBusiness, OneDrivePersonal, GoogleDrive, Dropbox, Box, PCloud,
}
```

`AuthConfig`（`client_id` / `client_secret` / `tenant_id` / `scopes` / `service_type`）は
サービスごとのファクトリで生成する: `from_sharepoint_config` / `from_onedrive_business_config` /
`from_microsoft_business_config` / `from_onedrive_personal_config` / `for_google_drive` / `for_box` /
`from_dropbox_config` / `for_pcloud`。
スコープは `*_SCOPES` 定数として定義する。

> [!NOTE]
> **OAuth クライアント種別の分岐**。`OAuthTokenProvider` は PKCE の有無・`client_secret` の有無を
> サービスごとに切り替える。
>
> | サービス | PKCE | client_secret | リダイレクト | 備考 |
> | --- | --- | --- | --- | --- |
> | SharePoint / OneDrive | あり | 不要 | `127.0.0.1:0`（任意ポート） | `DEFAULT_CLIENT_ID` ＋ PKCE のパブリッククライアント |
> | Dropbox | あり | 不要 | `127.0.0.1:48484`（固定） | PKCE のパブリッククライアント。redirect 完全一致のため固定ポート |
> | Google Drive | あり | **必須** | `127.0.0.1:0`（任意ポート） | デスクトップアプリ型で PKCE 併用でも secret 必須。BYO credentials |
> | Box | **なし** | **必須** | `127.0.0.1:48485`（固定） | confidential client。PKCE 非対応で信頼を secret で担保。BYO credentials |
> | pCloud | **なし**（トークンフロー） | **不要** | `127.0.0.1:48486`（固定） | 埋め込みの公開 `client_id` だけで動く。リフレッシュトークン無し |
>
> `is_ready()` は Google Drive / Box のみ `client_id` ＋ `client_secret` の両方を要求する。
> BYO credentials 方式では公式 `client_secret` を同梱せず、各ユーザーが設定ダイアログから登録し
> DPAPI で保護する。詳細は [`docs/dev/specs/filesystem/box.md`](../specs/filesystem/box.md) を参照。
>
> **pCloud はトークン（implicit）フロー**という第 3 の形を取る。認可コードの交換（`oauth2_token`）が
> `client_secret` 必須で PKCE も無いため、`response_type=token` で `client_id` だけで完結させる。
> トークンは URL フラグメントで返るので、`127.0.0.1:48486` の受け口が中継ページでフラグメントを
> `/cb` のクエリへ移して受け取り、`state` が一致しないトークンは受け取らない。リフレッシュトークンは無く、
> 保存時の有効期限は 1 年の仮置き（失効は 2094 → `Unauthorized` → 再ログイン）。
> 詳細は [`docs/dev/specs/filesystem/pcloud.md`](../specs/filesystem/pcloud.md) と
> [`docs/dev/specs/auth/oauth.md`](../specs/auth/oauth.md)。

### `AuthServices` レジストリ（#688）— `src/application/auth_services.rs`

`ServiceType` をキーに各サービスの `AuthService` を保持する読み取り専用マップ
（`HashMap<ServiceType, Arc<AuthService>>`）。全層（ルーター／ペイン／タブ／ナビゲーター／
`WindowServices`）が単一の `Arc<AuthServices>` を共有するため、依存を 1 つ増やしても各層の
コンストラクタを貫通修正する必要がない（旧: 6 個の `Option<Arc<AuthService>>` を全層でバケツリレー）。

> SharePoint と OneDrive for Business は同一の Azure AD テナントで認証できるため、**単一の
> `AuthService` インスタンスを 2 キー（`ServiceType::SharePoint` と `OneDriveBusiness`）へ共有登録**する。

`src/main.rs` で構築する:

```rust
let mut auth_services = AuthServices::new();
auth_services.insert(ServiceType::SharePoint, ms_business_auth_service.clone());
auth_services.insert(ServiceType::OneDriveBusiness, ms_business_auth_service); // 同一 Arc を共有
auth_services.insert(ServiceType::OneDrivePersonal, odp_auth_service);
auth_services.insert(ServiceType::GoogleDrive, gd_auth_service);
auth_services.insert(ServiceType::Dropbox, db_auth_service);
auth_services.insert(ServiceType::Box, box_auth_service);
auth_services.insert(ServiceType::PCloud, pcloud_auth_service);
// 以降 auth_services.get(ServiceType::X).try_restore_session() でセッション復元
```

### 認証結果の通知（#687）

ログインフローは `AuthenticationOrchestrator::run_login(..., service: ServiceType)`
（`command_handler/auth_orchestrator.rs`）が担う。結果は `ServiceType` をペイロードに内包した
**4 バリアント**の `AppMessage`（`LoginSuccess` / `LoginError` / `TokenRefreshed` /
`TokenRefreshFailed`）へ集約されており、単一の `WM_APP_DISPATCH` で搬送される（旧: サービスごとに
個別の WM_APP メッセージ計 22 個へコピー展開していた）。

---

## 新プロバイダー追加ガイド

新しいクラウドサービスを追加する手順。まず**どちらのクラスタに属するか**を
判断し、該当 trait を実装した **provider を 1 ファイル**書いてレジストリへ登録するのが中核で、残りは
認証・VirtualPath・ツリー等の定型ステップ。

> **このガイドに乗らなかった実例**（乗る前提は「OAuth + ステートレス REST-JSON」）:
>
> - **S3（#407）**: 認証が OAuth ではなく **リクエストごとの SigV4 署名**で、`CloudHttp` の
>   「1 操作 1 トークン」に乗らない。3 基盤のいずれにも乗せず `FileSystem` を直接実装した
>   （[`filesystem_requirements.md`](filesystem_requirements.md) の「S3 / S3 互換の写像」）。
> - **WebDAV（#870）**: HTTP だが `PROPFIND` の XML マルチステータス／パスベース操作で、REST-JSON +
>   cursor ページングの `CloudProvider` と構造が合わない。3 基盤のいずれにも乗せず `FileSystem` を
>   直接実装した（[`filesystem_requirements.md`](filesystem_requirements.md#webdav870の写像)）。
> - **Seafile（#2537）**: REST-JSON だが OAuth ではなく、ユーザー名＋パスワード（＋2 段階認証）から
>   API トークンを得る方式で、同じく直接実装した
>   （[`filesystem_requirements.md`](filesystem_requirements.md#seafile2537の写像)）。
> - **iCloud Drive（#408・検討クローズ）**: サードパーティが使える**公開 API が存在しない**
>   （WebDAV / FTP は非公開、CloudKit は開発者自身のコンテナ限定、`icloud.com` の Web サービスは
>   リバースエンジニアリング品で Apple の変更で壊れる）。iCloud for Windows の同期フォルダー
>   （Cloud Files API の sync root）をローカル FS として扱う。自動検出は #1508。

### Step 0: クラスタを判断する

| 判断軸 | 簡易REST クラスタ | Graph 双子 クラスタ |
|--------|------------------|---------------------|
| API | サービス固有の REST | Microsoft Graph (`graph.microsoft.com`) |
| copy | 1 件 1 リクエストの件数ベース逐次 | **202 Accepted → monitor URL ポーリング**（`copy_item_async` のみ） |
| move / delete | 1 件 1 リクエストの件数ベース逐次 | 逐次（move=PATCH の応答をその場で検証、delete=DELETE を 1 件ずつ実行）。monitor ポーリングは使わない |
| 実装する trait | `CloudProvider` | `GraphProvider` |
| 差し込む本体 | `RestCloudFileSystem<P>` | `GraphFileSystem<P>` |

Microsoft Graph 以外のサービスは、認証が OAuth でステートレスな REST-JSON なら**簡易REST クラスタ**
（`CloudProvider`）で実装する（認証形態がこれと違うなら上の注記のとおり本ガイドの対象外）。
以下は簡易REST を例に説明する（Graph 双子の場合は Step 1 で `GraphProvider` を実装し、provider は
メインファイル内に置く）。

### Step 1: provider を実装する（1 ファイル + サブモジュール）

```text
src/infrastructure/
  my_service_filesystem.rs           # 型エイリアス + provider 構造体宣言 + モジュール宣言
  my_service_filesystem/
    provider.rs                      # impl CloudProvider for MyServiceProvider（中核）
    models.rs                        # レスポンスの JSON デシリアライズ構造体
    reader.rs                        # ダウンロード（open_read。spawn_streaming_download を再利用）
    writer.rs                        # アップロード（open_write。大容量は ChunkUploader を再利用）
    tests.rs                         # provider 単体テスト
```

メインファイル:

```rust
// src/infrastructure/my_service_filesystem.rs
use crate::infrastructure::rest_cloud_filesystem::RestCloudFileSystem;

pub mod models;
pub mod provider;
pub(crate) mod reader;
pub(crate) mod writer;
#[cfg(test)]
#[path = "my_service_filesystem/tests.rs"]
mod tests;

pub use provider::MyServiceProvider;

/// 既存の呼び出し（`MyServiceFileSystem::new(auth)`）を維持するための型エイリアス。
pub type MyServiceFileSystem = RestCloudFileSystem<MyServiceProvider>;
```

provider は [`CloudProvider`](#trait-cloudprovider) のデータ面・I/O 橋渡し・ポリシー hook を実装する。
既定値は Dropbox 系（階層パス）なので、フラット id 系なら `requires_create_before_write` /
`resolve_existing` / `resolve_virtual_path` / `is_same_item`（スキーム付きと裸 id が混在するため）を
override する（Box / Google Drive の provider が実例）。`item_name` / `duplicate_parent` は既定実装の無い
必須メソッドなので、階層パス系も含めて**必ず実装する**（階層パス系の Dropbox も自前で実装している）。
`find_existing`（衝突検出）も既定を持たないので**必ず実装する**——実装しないと同一アカウント内 copy/move が既存を無確認で壊す（[衝突解決](#同一アカウント内-copymove-の衝突解決) 参照）。`src/infrastructure.rs` に `pub mod my_service_filesystem;`
を追加する（本プロジェクトは `mod.rs` を使わない）。

### Step 2: `scheme_provider.rs` へ登録する

`build_scheme_providers` のクラウド節に [`CloudSchemeProvider`](#クラウドの遅延生成--cloudschemeprovider)
を 1 つ追加する。`matches` で自バリアントを判定し、`get_slot`/`set_slot` は `CloudFileSystems` の
スロット（下記 Step 5 で追加）、`make_fs` は `Arc::new(MyServiceFileSystem::new(auth))`
（provider が共有状態を持つなら、Google Drive の `google_drive_filesystem(auth, export_formats)` のように
構築関数を別に用意して、構築点すべてから同じものを渡す）。

### Step 3: 設定構造体を追加する（`src/domain/config.rs`）

```rust
#[derive(Serialize, Deserialize, Debug, Clone, Default)]
pub struct MyServiceConfig {
    pub client_id: Option<String>,      // 公開識別子。config.toml に平文で保存
    /// BYO credentials で必要なサービスのみ。DPAPI 保護のため config.toml へは
    /// 書き出さず（`skip_serializing`）、旧 toml の平文は読み取り時のみ受け取り起動時に移行する。
    #[serde(skip_serializing, default)]
    pub client_secret: Option<String>,
    #[serde(default)]
    pub enabled: Option<bool>,           // 左ペイン表示トグル（#639。未設定は無効）
}

// AppConfig に追加
pub struct AppConfig {
    // ...
    pub my_service: Option<MyServiceConfig>,
}

impl AppConfig {
    /// 未設定は無効扱い（既定オフ）。
    pub fn my_service_enabled(&self) -> bool {
        self.my_service.as_ref().and_then(|c| c.enabled).unwrap_or(false)
    }
}
```

さらに、この `enabled` トグルを**設定ダイアログから操作できるよう UI を配線する**。
`cloud_services()` は `enabled` でフィルターするため、UI 配線を怠ると新サービスは設定画面から有効化
できず、ユーザーが手で `config.toml` を編集しない限りツリーにも一覧にも現れない。

- **`src/presentation/dialogs/settings_dialog/category/panel_cloud.rs`** — サービス数が随所に固定で埋まっているため、
  次をすべて新サービス分だけ拡張する:
  - `ID_CHECK_*`（チェックボックスのコントロール ID）に定数を 1 つ追加
  - `CloudPanel` 構造体（`HWND` のフィールドをサービスごとに持つ）にフィールドを 1 つ追加
  - `create`（チェックボックス生成・`config.*_enabled()` での初期化）
  - `SettingsPanel::write_to_config`（各 `*Config.enabled` を直接書く。`config.my_service` を
    `unwrap_or_default()` で生成してから `enabled` を設定する）
  - `ALL_IDS`（現状 `[i32; 6]`。フォント適用対象の ID 配列）
  - `const ROW_Y: [i32; 5]`（各行の Y 座標。要素を 1 つ追加）
  - `reposition()` 内の `ids` 配列（`ROW_Y` と zip して DPI 変更時に再配置する。ここを拡張しないと
    新チェックボックスの配置・再配置がずれる）
  チェックボックスのラベルはツリー表示名（`tree-my-service`。Step 6 で追加）を流用する。
  `settings_dialog.rs` 側に `enabled` の適用処理は無い（パネルの `write_to_config` が書く）。

### Step 4: 認証を配線する

1. **`src/domain/auth.rs`** — `ServiceType` にバリアントを追加し、`AuthConfig::from_my_service_config`
   ファクトリと `MY_SERVICE_SCOPES` 定数を定義する。BYO credentials なら `is_ready()` に分岐を足す。
2. **`src/infrastructure/auth/dpapi_token_storage.rs`** — `STORAGE_KEY_MY_SERVICE` 定数を追加する
   （**トークン**の永続化キー）。
3. **`src/main.rs`** — `AuthConfig` → `AuthService` を生成し、`auth_services.insert(ServiceType::MyService, …)`
   で `AuthServices` レジストリへ登録、`try_restore_session()` でセッション復元する。

> [!IMPORTANT]
> **BYO credentials（`client_secret` 必須）のサービスは、secret 専用の DPAPI 配線も要る**。
> Step 2 の `STORAGE_KEY_*` は**トークン**用であり、`client_secret` はそれとは別に扱う。これを怠ると
> secret を取得できないか、`config.toml` へ平文で書く退行になる。Google Drive / Box が実例:
>
> - **`src/infrastructure/auth/dpapi_secret_store.rs`** — `SECRET_KEY_MY_SERVICE_CLIENT_SECRET` 定数と、
>   起動時に「DPAPI 優先・未保存なら旧 `config.toml` 平文 secret を DPAPI へ移行」する
>   `resolve_or_migrate_my_service_secret`（`resolve_or_migrate_google_drive_secret` に倣う）を追加。
> - **`src/main.rs`** — 起動時に `resolve_or_migrate_*` で secret を解決し（移行が起きたら config を
>   再保存して toml の平文を除去）、`AuthConfig::for_my_service(client_id, secret)` を組む。
> - **`src/presentation/dialogs/settings_dialog/category/panel_my_service.rs`** — `panel_box.rs` /
>   `panel_google_drive.rs` に倣った専用パネル（`client_id` と `client_secret` 入力欄。secret 欄は DPAPI
>   ストアの値で初期化）を新設する（`enabled` チェックボックスの `panel_cloud.rs` とは別）。
> - **`src/presentation/dialogs/settings_dialog/category.rs`** — 上のパネルを `pub mod panel_my_service;`
>   で宣言し、`CATEGORIES` へ `parent: Some("cloud")` のエントリを 1 つ足す。**これを怠るとパネルは
>   コンパイルされるがツリーに現れず、設定画面から資格情報を入力できない**（詳細は
>   [`specs/operations/configuration.md` 3.1](../specs/operations/configuration.md#31-全体構成)）。
> - 入力 secret の保存（`DpapiSecretStore` へ `save` / 空なら `clear`）は、この専用パネルの
>   `write_to_config` が行う（`panel_box.rs` / `panel_google_drive.rs` が実例）。`settings_dialog.rs` に
>   `DpapiSecretStore` の処理は無い。
> - **実行中 `AuthService` への反映** — `src/presentation/windows/main_window/app_messages.rs` は表駆動で、
>   `byo_credentials_specs()` の配列に `ByoCredentialsSpec`（`service` / `client_id_from_config` /
>   `secret_key` / `make_config`）を 1 件足す（戻り値 `[ByoCredentialsSpec; N]` の配列長も更新する）。
>   設定適用後、`apply_byo_credentials` が `client_id` と DPAPI の secret を読み直して
>   `auth.update_config(...)` を呼び、再起動なしで新しい資格情報を反映する（Google Drive / Box が実例）。

### Step 5: VirtualPath を追加する

1. **`src/domain/virtual_path.rs`** — バリアントと `is_my_service()` を追加する。パス表現は
   **URL ベース**（SharePoint/OneDrive/Dropbox 方式、`url: String`）か **ID チェーン**
   （Google Drive/Box 方式、`segments: Vec<(String, String)>`）を選ぶ（[パス形式の設計指針](#パス形式の設計指針)）。
   判別子 `is_cloud` / `is_connection` / `service_type` / `is_id_based` は `_ =>` を使わない網羅 `match`
   なので、新バリアントには**全部に腕が要る**（足し忘れるとコンパイルエラーになる）。
2. **`src/domain/virtual_path/display.rs`** — `to_canonical_url()`（永続化用の一意 URL）と
   `address_bar_path()`（人間が読める形式）に case を追加する。
3. **`src/domain/virtual_path/parser.rs`** — `from_string` にスキーム分岐を追加し、永続化文字列から
   バリアントを復元できるようにする（登録フォルダー・履歴の復元に必須）。
4. **`src/application/navigator/cloud_file_systems.rs`** — 遅延生成 FS のスロットを追加する（Step 2 の
   `get_slot`/`set_slot` が参照する）。3 か所に足す: `Slots` のフィールド、`cloud_slot_accessors!` の 1 行
   （`my_service()` / `set_my_service()` を生成する）、`fs_for_service` の `match` 腕（`ServiceType` の
   網羅 `match`）。

### Step 6: ツリー／一覧に出す（`scheme_registry.rs` 統合レジストリ #777）

`src/application/navigator/scheme_registry.rs` の `scheme_descriptors()` に `SchemeDescriptor` を 1 件
足すだけで、ツリーのクラウドセクション子・`cloud://` の合成リスティング・一覧アイコン適用・有効判定が
すべて揃う。射影ビュー `cloud_services()`（旧 `CloudServiceSpec` 単一ソース #656）はこのテーブルから
自動的に導出されるため、直接 `CloudServiceSpec` を書き足すのではなく統合テーブルへ記述子を足す。

```rust
// src/application/navigator/scheme_registry.rs の scheme_descriptors() クラウド節へ 1 件追加
SchemeDescriptor {
    root_path: "myservice://root",
    display_name: || crate::fl!("tree-my-service"),
    kind: SchemeKind::Cloud,
    service_type: Some(ServiceType::MyService), // Step 4 で追加するバリアント
    svg_res_id: Some(118),                      // resources.rc の ID（下記 Step 8。107-117 は使用済み）
    root_vpath: Some(|| VirtualPath::MyService { /* ルートの正規形 */ }),
    enabled: Some(AppConfig::my_service_enabled), // Step 3 のトグル
    make_fs: None,                              // クラウドは None（疑似 FS ファクトリはセクションのみ）
    // ─── ケイパビリティ列（消費側の分岐がここを引く）───
    is_cloud: true,
    is_section: false,
    id_based: false,       // ID チェーン方式（Google Drive / Box 方式）なら true
    requires_login: true,  // クラウドは全て要ログイン
},
```

**同じファイルのテストも更新する**（記述子を足すと赤になる／赤にならず古い期待が残る）:

- `test_cloud_services_are_five_in_order` — `cloud_services()` のルートパスを件数と順序で固定している。
  新サービスのルートパスを足す。
- `test_service_display_label_covers_all_service_types` — 全 `ServiceType` が表示ラベルを引けることの確認。
  `all` 配列と網羅 `match` に新バリアントを足す。
- `test_id_based_only_gdrive_and_box` — `id_based` の記述子がフラット id 系の 2 つだけであることを固定している。
  新サービスが ID チェーン方式（`id_based: true`）なら期待値に足す。

`main_window_initializer.rs` の `build_tree_roots` はこの記述子から導出した `cloud_services()` を
単一ソースとして読むため、ツリーノードを手書きで追加する必要はない。新しい**セクション見出し**そのものを
増やす場合は、同じ `scheme_descriptors()` に `kind: SchemeKind::Section` の記述子（疑似 FS ファクトリを
`make_fs: Some(...)` で与え、`svg_res_id` / `root_vpath` / `enabled` は `None`）を追加する（通常のサービス
追加では不要）。直近の実例は「WSL」セクション（#658）で、記述子のほかに必要だったのは
`icon_helper::section_header_icon` の見出しアイコン・`build_tree_roots` の子ノード投入・
`display.rs` の英語フォールバック名・i18n キーの 4 点だけ（ルート解決・ツリー展開・折りたたみ永続化・
一括適用の除外はレジストリ駆動なので無変更）。

### Step 7: ログイン / ログアウトのコマンドハンドラー

1. **`src/presentation/components/menu.rs`** — `define_menu_ids!` ブロック内に
   `IDM_NET_MYSERVICE_LOGIN` / `…_LOGOUT` を定義する（**値は書かない**。マクロが宣言順に
   採番する。#1158）。
2. **`src/presentation/command_handler/network.rs`** — ハンドラーを追加し、
   `state.services.auth_services.get(ServiceType::MyService)` で `AuthService` を引いて
   `AuthenticationOrchestrator::run_login(…, ServiceType::MyService)` を呼ぶ（既存サービスの
   `handle_*_login` / `handle_*_logout` が実例）。
3. **`src/presentation/components/cloud_status_icons.rs`** — ステータスバーのアイコンと接続状態
   チェックに新サービスを追加する。

### Step 8: i18n とアイコンリソース

1. **`assets/i18n/ja/nextfiler.ftl` / `en/nextfiler.ftl`** — `tree-my-service` / `menu-my-service-login` /
   `menu-my-service-logout` / `error-my-service` / `status-my-service-*` を追加する。
2. **`assets/icons/my_service.svg`** を配置し、**`resources.rc`** に登録する（クラウドロゴは 107〜 の
   連番。現在 107=SharePoint / 108=OneDrive / 109=Google Drive / 110=Microsoft 365 / 111=Dropbox /
   112=Box / 113=cloud / 114=pin / 115=linux / 116=tag / 117=cloud_sync / 118=pCloud を使用済み。空き番号は
   `resources.rc` を読んで確かめること）:

```rc
119 RCDATA "assets/icons/my_service.svg"
```

---

## 変更箇所チェックリスト

| Step | ファイル | 変更内容 |
|------|---------|---------|
| 1 | `src/infrastructure/my_service_filesystem.rs` + `my_service_filesystem/` | 型エイリアス + `provider.rs`（`CloudProvider` または `GraphProvider` 実装）+ models/reader/writer |
| 1 | `src/infrastructure.rs` | `pub mod my_service_filesystem;` を追加 |
| 2 | `src/application/navigator/scheme_provider.rs` | `build_scheme_providers` に `CloudSchemeProvider` を 1 件追加 |
| 3 | `src/domain/config.rs` | `MyServiceConfig`（`client_secret` に `#[serde(skip_serializing, default)]`・`enabled` 含む）+ `AppConfig` フィールド + `my_service_enabled()` |
| 3 | `src/presentation/dialogs/settings_dialog/category/panel_cloud.rs` | `ID_CHECK_*` / `CloudPanel` のフィールド / `create` / `write_to_config` / `ALL_IDS` / `ROW_Y` / `reposition()` の `ids` 配列を新サービス分拡張（有効トグルの UI。適用は `write_to_config` が `*Config.enabled` を直接書く） |
| 4 | `src/domain/auth.rs` | `ServiceType` バリアント + `from_my_service_config`（BYO なら `for_my_service`）+ `*_SCOPES`（BYO なら `is_ready()`） |
| 4 | `src/infrastructure/auth/dpapi_token_storage.rs` | `STORAGE_KEY_MY_SERVICE`（トークン用） |
| 4 | `src/main.rs` | `AuthService` 生成 + `auth_services.insert(ServiceType::…)` + `try_restore_session()`（BYO なら secret の `resolve_or_migrate_*` も） |
| 4（BYO のみ） | `src/infrastructure/auth/dpapi_secret_store.rs` | `SECRET_KEY_MY_SERVICE_CLIENT_SECRET` + `resolve_or_migrate_my_service_secret` |
| 4（BYO のみ） | `src/presentation/dialogs/settings_dialog/category/panel_my_service.rs` | 専用資格情報パネル（`client_id`/`client_secret`。secret は DPAPI ストアで初期化し、`write_to_config` で `save`／空なら `clear`） |
| 4（BYO のみ） | `src/presentation/dialogs/settings_dialog/category.rs` | 上のパネルの `pub mod` 宣言 + `CATEGORIES` へ `parent: Some("cloud")` のエントリを 1 件（**無いとツリーに現れない**） |
| 4（BYO のみ） | `src/presentation/windows/main_window/app_messages.rs` | `byo_credentials_specs()` に `ByoCredentialsSpec` を 1 件追加（配列長も更新）。`apply_byo_credentials` が設定適用後に `auth.update_config(for_my_service(...))` で実行中反映 |
| 5 | `src/domain/virtual_path.rs` | バリアント + `is_my_service()` + 網羅 `match` の判別子（`is_cloud` / `is_connection` / `service_type` / `is_id_based`）の腕 |
| 5 | `src/domain/virtual_path/display.rs` | `to_canonical_url()` / `address_bar_path()` に case |
| 5 | `src/domain/virtual_path/parser.rs` | `from_string` にスキーム分岐 |
| 5 | `src/application/navigator/cloud_file_systems.rs` | 遅延生成 FS のスロット get/set（`Slots` のフィールド・`cloud_slot_accessors!` の 1 行・`fs_for_service` の `match` 腕の 3 か所） |
| 6 | `src/application/navigator/scheme_registry.rs` | `scheme_descriptors()` に `SchemeDescriptor` を 1 件追加（ケイパビリティ列 `is_cloud`/`is_section`/`id_based`/`requires_login` 含む）+ 同ファイルのテスト（`test_cloud_services_are_five_in_order` / `test_service_display_label_covers_all_service_types` / `test_id_based_only_gdrive_and_box`）を更新 |
| 7 | `src/presentation/components/menu.rs` | ログイン/ログアウトのメニュー ID |
| 7 | `src/presentation/command_handler/network.rs` | ログイン/ログアウトハンドラー（`run_login` へ委譲） |
| 7 | `src/presentation/components/cloud_status_icons.rs` | ステータスバーのアイコン/接続状態 |
| 8 | `assets/i18n/ja/nextfiler.ftl`, `en/nextfiler.ftl` | i18n 文字列 |
| 8 | `assets/icons/`, `resources.rc` | SVG アイコンとリソース ID |

---

## パス形式の設計指針

### `to_canonical_url()` と `address_bar_path()` の役割

| メソッド | 用途 | 形式 |
|---------|------|------|
| `to_canonical_url()` | 履歴保存、登録フォルダー、内部比較 | `scheme://path` 形式の一意な正規 URL |
| `address_bar_path()` | アドレスバー、ユーザー向け表示 | 人間が読める形式 |

`to_canonical_url()` の形式はパース可能で一意でなければならないが、ユーザーが直接目にする必要はない。
`address_bar_path()` は必ず人間が読める形式にする（`gdrive://id:Name/…` のような形式をアドレスバーに
出すとユーザーが混乱する）。

### URL ベース vs. ID チェーン方式

| 方式 | 採用サービス | 特徴 |
|------|------------|------|
| URL ベース | SharePoint, OneDrive, Dropbox | API の URL がそのままパスになるため直感的。パーセントエンコードの扱いに注意。 |
| ID チェーン | Google Drive, Box, pCloud | `(item_id, display_name)` のペアをルートから順に保持。ID ベースなのでリネームに強く、表示名を別途保持できる。pCloud は **id が種別の接頭辞込み**（フォルダー `d<folderid>`・ファイル `f<fileid>`、ルート `d0`）で、id だけで file/folder が判る（[pCloud 仕様](../specs/filesystem/pcloud.md#2-virtualpathpcloud)）。 |

Google Drive は `id:encodedName` の形式でルートからのチェーンを `gdrive://` スキームで表現する:

```text
内部 (to_canonical_url): gdrive://root:Google%20Drive/abc123:%E3%83%95%E3%82%A9%E3%83%AB%E3%83%80%E3%83%BC1
表示 (address_bar_path): Google Drive/フォルダー1
```

SharePoint は API の URL をそのまま使用する:

```text
内部 (to_canonical_url): https://contoso.sharepoint.com/sites/Team/Shared%20Documents/Reports
表示 (address_bar_path): https://contoso.sharepoint.com/sites/Team/Shared Documents/Reports
```

ローカル（`file://`）/ アーカイブ（`archive://`）/ シェル（`shell://`）も同様に、正規 URL は
`scheme://` 形式、`address_bar_path()` はネイティブ表記（`C:\...` 等）を返す。

### 登録フォルダーと履歴の保存形式

登録フォルダー（`src/domain/config.rs`）と履歴（`src/application/history_manager.rs`）は
`to_canonical_url()` の形式で文字列として保存される。起動時に `VirtualPath` へ復元するパーサーが
`src/domain/virtual_path/parser.rs` にある。新しい `VirtualPath` バリアントを追加したら、このパーサーにも
case を追加すること。

---

## 前例

新プロバイダー実装時に参照するとよい既存コード:

| 前例 | 位置 | 何の実例か |
|------|------|-----------|
| `RestCloudFileSystem<P>` / `CloudProvider` | `infrastructure/rest_cloud_filesystem.rs` | 簡易REST クラスタの汎用本体と trait |
| `GraphFileSystem<P>` / `GraphProvider` | `infrastructure/graph_filesystem.rs` | Graph 双子クラスタの汎用本体と trait |
| `DropboxProvider` / `BoxProvider` / `GoogleDriveProvider` / `PCloudProvider` | 各 `*_filesystem/provider.rs` | 階層パス系 / フラット id 系の provider 実装 |
| `oauth_token_provider.rs` | `infrastructure/auth/` | PKCE・client_secret・リダイレクトのサービス別分岐 |
| `chunk_uploader.rs` | `infrastructure/` | 大容量アップロードの `ChunkUploadStrategy` 実装（Graph/GDrive/Box） |
| `SchemeDescriptor` / `scheme_descriptors()` | `application/navigator/scheme_registry.rs` | セクション見出し＋クラウドの統合単一ソース定義（ツリー/一覧/有効判定/アイコン/ケイパビリティ） |
| `CloudSchemeProvider` | `application/navigator/scheme_provider.rs` | 遅延生成クラウド FS のレジストリ登録 |

---

## 検証手順

1. `cargo check` — コンパイルエラーがないことを確認する。
2. `cargo clippy --all-targets -- -D warnings` — テストコードも含めて警告がないことを確認する。
3. `cargo test` — provider 単体テスト（`*_filesystem/tests.rs`）が通ることを確認する。
4. 設定で新サービスを `enabled = true` にし、アプリを起動してツリーの「クラウドドライブ」セクションに
   親ノードが表示されることを確認する。
5. ログイン → ノード展開でサブフォルダーが表示されることを確認する。
6. サブフォルダーを選択して、アドレスバーに人間が読める形式でパスが表示されることを確認する
   （ID や URL エンコード文字列が出ないこと）。
7. ファイルの list / open / copy / move / delete / アップロードが動作することを確認する。
8. ログアウト → ステータスバーのアイコンが消え、再ログインで表示されることを確認する。
