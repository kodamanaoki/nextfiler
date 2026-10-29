# Search Backends — アーキテクチャと追加ガイド

`search://` の検索実行を、単一のローカル再帰走査実装に固定するのをやめ、
`SearchBackendProvider` トレイトを中心とするプロバイダーパターンで差し替え可能にする仕組み（#886）。
アーカイブの [`ArchiveProvider`](archive_providers.md) と同型で、新バックエンドの追加は
「provider 実装 1 つ + レジストリ登録 1 行」で完結する。基底はローカルフォルダーに限らず、
クラウドフォルダー（Google Drive / OneDrive / SharePoint / Dropbox / Box）も受け（#652）、
接続型（SFTP / FTP / WebDAV / S3 / Seafile / MEGA）のフォルダーも受け（#1388）、ごみ箱（シェル名前空間）も
受ける（#1586）。

## アーキテクチャ概要

### レイヤー構成

```text
Domain
  SearchBackendProvider (trait)     src/domain/search_backend.rs
    └── supports(base, query) / create(base, query) -> Arc<dyn FileSystem>
  LocationFileSystemResolver (trait) src/domain/fs_resolver.rs
    └── resolve_location(location) / resolve_location_unverified(location) -> Arc<dyn FileSystem>。
        ロケーションの場所を読める FS を引く入口。検索のバックエンドは基底の解決に使う
        （タグ集約の項目・タグ掃除も同じ口を使う）。
  SearchQuery (struct)              src/domain/virtual_path/search_query.rs
    └── Omnibar の検索条件一式（名前・種類・日時・サイズ・属性・内容・空フォルダー・タグ・
        in/exclude・平坦化・メタデータ）と照合ロジック（matcher）

  SearchableFileSystem (trait)      src/domain/file_system.rs
    └── サーバーサイド検索 API を持つ FS の能力（#1301）。FileSystem::as_searchable() で公開。
        supports_search(base, query) / search(base, query, sink, cancel)
  SearchIndex (trait)               src/domain/search_backend.rs
    └── 外部索引の能力（#651）。supports_query(query)（静的）/ covers(base) /
        search(base, query, sink, cancel)（外部プロセスと往復）。

Infrastructure
  SearchFileSystem                  src/infrastructure/search_filesystem.rs
    └── 検索結果疑似 FS。集め方は 3 通り（再帰走査／基底 FS のサーバーサイド検索／外部索引）。
        基底 FS は Arc<dyn FileSystem> なのでローカルとは限らない。
  RecursiveWalkSearchBackend        src/infrastructure/search_filesystem.rs
    └── 既定バックエンド。絶対ローカル基底を受け、SearchFileSystem を生成。
  CloudSearchBackend                src/infrastructure/search_filesystem.rs
    └── クラウド基底（#652 / #1301）。LocationFileSystemResolver で基底 FS を引き、その能力宣言に
        従ってサーバーサイド検索と再帰走査を選ぶ。
  ConnectionSearchBackend           src/infrastructure/search_filesystem.rs
    └── 接続型基底（#1388）。LocationFileSystemResolver で基底 FS を引き、再帰走査だけで集める。
  RecycleBinSearchBackend           src/infrastructure/search_filesystem.rs
    └── ごみ箱基底（#1586）。ShellFileSystem の SearchableFileSystem に平坦な列挙を任せる。
  EverythingIndex / EverythingSearchBackend
                                    src/infrastructure/everything_search.rs
    └── 外部索引（Everything, #651）。SearchIndex を実装し、絶対ローカル基底の索引を先取り
        する。索引が基点を答えられなければ SearchFileSystem がその場で走査へ落ちる。
  build_search_backends()           src/infrastructure/search_filesystem.rs
    └── バックエンドの登録済みレジストリを構築する（★追加はここに 1 行）。

Application
  SearchSchemeProvider              src/application/navigator/scheme_provider.rs
    └── VirtualPath::Search を担当する SchemeProvider。
        backends レジストリを先頭一致で評価し、対応バックエンドの FS を返す。
  SchemeLocationResolver            src/application/navigator/scheme_provider.rs
    └── LocationFileSystemResolver の実装。検索とタグ集約（TagQuerySchemeProvider）を除いた
        SchemeProvider 一覧でロケーションを解決する。build_scheme_providers が検索とタグ集約の
        両方へ渡し、ルーターにも返す。
```

### データフロー

1. ユーザーが `search://{base}?q={term}...` へナビゲートすると、`FileSystemRouter` が
   `VirtualPath::Search` を `SearchSchemeProvider` に解決させる。
2. `SearchSchemeProvider` は `base` と `query` を取り出し、`backends` レジストリを
   **先頭一致**で評価して最初に `supports(base, query)` が真になったバックエンドを選ぶ。
3. 選んだバックエンドの `create(base, query)` が検索結果の `FileSystem` を生成する。
   どのバックエンドも基底を引き受けなければ「この場所では検索できません」の
   `AppError::SearchUnsupported` になる。
4. `Navigator` はその `FileSystem` を通じて検索結果を列挙・表示する。

**「この条件がこの場所では使えない」は `create` の中から返す。** 条件の可否は基底 FS の能力
宣言に尋ねないと分からず、その解決には認証が要る——`supports` で認証状態を見てはならない以上、
レジストリの段階では決められない。バックエンドは基底ごと引き受け、使えないと分かった時点で
条件側の `SearchUnsupported` を返す。判定点を 1 つに保つための分担で、呼び出し元が理由を
推測し直すと実装の宣言と二重管理になる。

### 能力宣言（supports）

各バックエンドは「対応する基底スキーム」（`base` の種別・絶対性）と「対応するクエリ条件」
（`query` の内容）を `supports(base, query)` で宣言する。レジストリは登録順の先頭一致で
評価するため、**より特殊なバックエンドを前に、汎用のフォールバックを後ろに**置く。

条件を `supports` で宣言できるのは、**基底 FS を解決しなくても可否が決まるときだけ**。
クラウドのように「その FS に聞かないと分からない」条件は `supports` では判定できない
（認証が要るため）。その場合は基底ごと引き受け、`create` の中で判定する（上記データフロー）。

`supports` で**認証状態を見てはならない**。未ログインのクラウドを「非対応」にすると
「この場所では検索できません」に化け、そのフォルダーを直接開いたときの「ログインしてください」と
案内が食い違う。認証は `create` が基底 FS を解決する時点で、通常のナビゲーションと同じエラーと
して現れる。

## 既定バックエンド

### RecursiveWalkSearchBackend

- **対応する基底**: 絶対ローカルフォルダー（`VirtualPath::Physical` かつ `is_absolute()`）のみ。
  `is_absolute()` は疑似ルート（`onedrive-root://` 等の `://` 入り `Physical`）と相対パス
  （CWD 依存になる）の両方を弾く。
- **対応するクエリ条件**: 全種別（`SearchQuery` の全条件）。対応可否は基底だけで決まる。
- **実装**: `SearchFileSystem` を生成し、base 配下を深さ優先で再帰走査する。

#### 複数起点（`in:`）と除外（`exclude:`, #1400）

`VirtualPath::Search { base }` は 1 つのまま、起点をクエリ（`SearchQuery::roots`）に載せた。
`base` は「上へ」の戻り先と「場所」列の基準として残り、走査の起点だけが `in:` で差し替わる。

- **起点の解決はローカル基底だけ**。`local_search_roots`（`search_filesystem.rs`）が
  `SearchQuery::resolve_local_roots` で相対・`D:`・`..` を字句的に解決し、配下の重複を除いて
  `SearchRoot { path, prefix }` を組む。`RecursiveWalkSearchBackend` と `EverythingSearchBackend`
  の `create` がこれを呼ぶ。`CloudSearchBackend` / `RecycleBinSearchBackend` は `in:` を
  `search-unsupported-in-location` で断る。起点がすべてローカルなら行の所在は行のパスから復元でき
  （`child_location_of` は `base.sibling_from_fs_path`）、「検索結果の項目の FS は基底 1 つ」という
  前提（`is_cross_fs_listing` の doc）も崩れない。
- **所在の前置き**。起点ごとの走査・索引の結果は起点から見た所在を持つので、`prefix`
  （base から見た起点の所在）を前に連結する（`RelativeLocation::under`）。base の外の起点は
  頭を `D:` → `D`、UNC → `server`, `share` の段に置き換える——`:` を含む段を作ると階層再現
  コピー（#1645）の宛先フォルダー名にできない。
- **除外の判定は 2 か所**。走査（`walk`）は名前で一致した項目を出さず降りもしない（祖先は
  降りないことで除ける）。索引・サーバー検索の行は祖先を辿らずに届くので、`FilteringSink` が
  名前と `relative_dir` の各段を見る。`FilteringSink` は前置きの**前**（`PrefixSink` の外側）に
  置く——前置きした段に掛けると、起点までの道のりの名前に誤一致する。クラウドのサーバー検索は
  祖先を確かめられない行を返しうるので、`exclude:` があれば再帰走査へ倒す（`content:` と併用なら
  走査でも引き受けられないので、`search-unsupported-cloud-exclude-content` を先に返す）。
- **除外した中身は「空」の根拠にしない**。`empty:folders` の後順判定では、除外した項目を
  非空のブロッカーとして数える（削除候補に出したフォルダーの中に見えていない中身があると困る）。
- **`ItemCondition::parse` は両方を `dropped` に落とす**。転送の展開（`expand_masked`）は名前しか
  見ないので、`exclude:` を効かせたつもりの配下が黙って運ばれる。条件付き操作は既存の断り
  （`filtered_transfer_refusal`）で止まる。

#### 表示から落ちるフォルダーの配下へ降りない（#2338）

一覧の表示の規則（隠し属性・常時非表示パターン。タブの隠しファイル表示トグル／パターンの
一時解除を含む）で一覧から落ちるフォルダーは、検索・平坦化表示（#1424）でも配下へ降りない
／配下を出さない。規則は列挙のたびに受け取り先（`ListingSink::visibility()`、
`src/domain/visibility_filter.rs` の `VisibilityFilter`）から引く——検索 FS 自体は規則を
保持しないので、トグルを切り替えても FS を作り直さず、次の列挙（再照合を含む）に新しい
規則がそのまま渡って降下が変わる。

経路ごとの扱いは次の 4 通り（実装は `search_filesystem.rs` の `ItemFilter` /
`VisibleAncestors`）。

- **走査（`Walk`）**: `walk` が子を辿る前に `ItemFilter::hidden_from_view` を見て、落ちる
  フォルダーそのものへ再帰しない。祖先は自分自身が降りてきた道なので、走査済みの段は
  常に表示の規則を満たしている——祖先まで遡って確かめ直す必要が無い。
  `empty:folders`（実質空判定）では、降りなかったフォルダーを「中身を確かめていない」
  非空のブロッカーとして扱う（それを含む親を空と言わない）。
- **Everything 索引（`Index`）**: 索引の答えは祖先を辿らずに直接届くため、`FilteringSink`
  が `VisibleAncestors::hides_any` で結果項目の祖先（`relative_dir` の各段）を確かめる。
  常時非表示パターンは段の名前で判定し、名前で落ちる段は stat しない。隠し属性は名前に
  表れないので、隠しファイル表示中でなければ残りの段を `FileSystem::get_item` で 1 回ずつ
  stat する（同じフォルダーの答えは `VisibleAncestors` の `memo` で使い回す）。隠しファイル
  表示中は属性を問わないので stat しない。**費用**は一致した行の祖先フォルダー数に比例する
  直列の stat（起点を `C:\` にした広い検索では秒の単位）で、取り消しが立ったら引くのをやめる。
- **サーバーサイド検索**: `search_via_server` は `ancestors(None, …)`（stat 無し）で祖先を
  確かめるため、祖先の判定は**名前だけ**（常時非表示パターン）になる。所在の段を持つ行を
  返すのはクラウド（隠し属性を立てない）だけで、同じ経路のごみ箱検索は行が平坦で所在の段を
  持たない——どちらも名前だけで規則を尽くせる。
- **ライブ追従（`rematch`、#2250）**: `rematch_added_or_modified` が親の段を 1 つずつ
  `VisibleAncestors::admits_dir` で確かめ、隠し祖先の配下の変更は配下ごと（`Remove { subtree:
  true }`）除く。フォルダー自身に隠し属性が付いた（`Modified`）ときも、それまで出ていた
  配下ごと除く。持ち込まれたフォルダー（`Added`）の配下を `walk` で辿るときも同じ規則が
  効き、隠しフォルダーの配下は持ち込まない。**制約**: 隠し属性を外したフォルダーの配下は
  `Modified` イベントだけでは戻らない——戻すには一覧を作り直す必要があり、次の再列挙
  （フォルダーを移り直す・`F5`）まで出てこない。

#### 起点配下の変更への追従（#2250）

走査（`Walk`）と索引（`Index`）の検索 FS は `as_live_search()` で `LiveSearchFileSystem` を名乗り、
起点ごとの再帰監視のイベントを `rematch` で検索条件に通して一覧へ足し引きする。**再照合は索引を
使わず走査と同じ `ItemFilter` で行う**ので、Everything 経路の一覧でも判定は同じになる。
サーバーサイド検索・空フォルダー条件は名乗らない。詳細は
[ディレクトリ監視 4.4](../architecture/directory_watcher.md#44-following-the-search-result-list-2250)。

#### 内容検索（content, #800）

内容検索は**別バックエンドではなく、このバックエンドの追加クエリ条件**として実装した。
Everything（#651）が検索エンジン自体を差し替えるのに対し、内容検索は同じローカル再帰走査に
「各ファイルの中身を読んで照合」を一段足すだけで、走査ロジック（reparse 除外 / ストリーミング /
キャンセル）を丸ごと共有できるためである。

クラウド基底（#652）はさらに別の切り口で、走査ロジックも `SearchQuery` の解釈も共有したまま、
**基底 FS だけを差し替える**（[クラウド基底のバックエンド](#クラウド基底のバックエンド)）。

`SearchFileSystem::walk` は、メタデータ条件（名前 / 種類 / 更新日時）を通過した項目に対して、
`SearchMatcher::content_needle()` が語を返すときだけ `content_matches()` を追加 AND として
適用する。中身照合は I/O を伴うため domain の `SearchMatcher` には置かず、基底 FS を持つ
infrastructure 側で行う。暴走防止として次を不一致（スキップ）扱いにする:

- ディレクトリ（中身を持たない）
- サイズが `MAX_CONTENT_SCAN_BYTES`（8 MiB）を超えるファイル
- NUL バイトを含むバイナリ
- 読み取りに失敗したファイル（アクセス拒否等）

照合は大文字小文字を区別しない literal 部分一致（正規表現は非対応）。ファイル読み取りが
走査の重い部分なので、内容照合の直前にファイルごとキャンセルを確認して即応する。

## クラウド基底のバックエンド

### CloudSearchBackend（#652 / #1301）

- **対応する基底**: `VirtualPath::is_cloud()` が真のもの（Google Drive / OneDrive /
  SharePoint / Dropbox / Box）。疑似ルート（`onedrive-root://` 等）は `Physical` なので
  ここには来ない — サービスをまたぐ合成ビューであり、走査の起点にならない。
- **対応するクエリ条件**: `supports` では全種別（上記「データフロー」参照）。
- **実装**: `LocationFileSystemResolver` で基底 FS を引き、**その FS の能力宣言だけで**集め方を選ぶ。
  1. `as_searchable()` が `Some` で `supports_search(base, query)` も真 →
     [サーバーサイド検索](#サーバーサイド検索1301)（`SearchFileSystem::with_server_search`）
  2. そうでなければ[再帰走査](#再帰走査へのフォールバック)（`SearchFileSystem::new`）。
     このとき `content:` は引き受けられないので `SearchUnsupported` を返す。`exclude:` と
     `content:` の併用は `search-unsupported-cloud-exclude-content` を先に返す
     （除外がサーバーサイド検索を塞いだ以上、理由を取り違えないため）。

### 再帰走査へのフォールバック

基底 FS がサーバーサイド検索を宣言しないとき（Google Drive のサブフォルダー起点、条件を
検索 API で表現できないとき）は、既定バックエンドと同じ `SearchFileSystem` を生成する。
走査ロジックは共通で、違うのは「どの FS を走査するか」だけ。

#### なぜクラウド FS でも同じ走査で足りるのか

`SearchFileSystem` の走査は `base_fs.list_directory(item.path)` の再帰でしかない。各クラウド
FS は、列挙で返した `FileItem.path` を**そのまま `list_directory` へ渡せる形**にしている
（フラット id 系は `gdrive://{id}` / `box://{id}` の接頭辞を provider 側が剥がす）ため、
再帰がそのまま繋がる。走査の起点だけは `base.to_fs_path()`（URL 系は URL、フラット id 系は
最終セグメントの裸 id）で与える。ここを正規 URL にすると実在しない id を引くことになり、
**型は通るのに結果が静かに 0 件になる**。

#### 内容検索（content:）を引き受けない理由

走査での内容照合は「名前・種類・更新日時の条件を通った全ファイルを 1 件ずつダウンロード
する」ことを意味し、条件次第でサブツリー全体の転送になる。クラウドの内容検索は各サービスの
サーバーサイド全文検索の領分なので、走査へ落ちた場合は引き受けない。条件を黙って落とさず
「クラウドでは内容検索を使えません」と説明する。

#### 速度特性

1 フォルダーにつき 1 往復の API 呼び出しになる。結果は `push_batch` で逐次表示され、
キャンセルはフォルダー境界ごとに効く。

#### 結果項目の「場所」（#1303）

`SearchFileSystem::walk` は、検索起点から降りてきた**フォルダー名のチェーン**を各結果項目の
`FileItem.relative_dir` に載せる。検索結果ビューの「場所」列（#653）はこの値をそのまま表示し、
モデル側（`ItemModel`）は列を出すかどうかだけを持つ。

**所在を項目の `path` から復元してはならない。** フラット id 系の `path` は `gdrive://{id}` /
`box://{id}` という単一セグメントの不透明な識別子で、そこから親へ遡る手段が無い。パス基準の
相対化は「ローカルと URL 系では出るが Google Drive / Box では列が消える」という、サービスで
挙動が変わる形になる。走査は降りてきた道を知っているので、そこで組めば全 FS で 1 本の経路に
なる。

起点直下の項目は `None`（＝列は空欄）。「所在を持つ項目が 1 つも無い」ことと「列を出さない」
ことは別で、前者は起点直下しかヒットしなかった検索として普通に起こる。

**階層の区切り文字は基底の種別で決まる**（`location_separator`）。ローカル基底は Windows の
`\`（`reports\2024`）、クラウド基底は URL の `/`（`Work/2024`）。パンくず・アドレスバーが
その場所を見せている書き方に合わせてあり、列だけ別の流儀にすると同じ階層が画面の場所によって
違う顔で出る。1 つの検索結果ビューの基底は 1 つなので、同じ列に 2 種類が混ざることはない。

#### 結果項目に対する操作

`SearchFileSystem` は書き込み・シェル・外部オープンの各能力を基底 FS へ委譲するので、検索結果の
クラウド項目はその場所で開いたときと同じように扱える。**`as_web_openable` の委譲を落とさない
こと。** 実行経路は現在地の FS へ `as_shell_actionable()` → `as_web_openable()` の順で尋ねるため、
ローカル基底では 1 つ目で決着して委譲漏れが露見せず、クラウド基底にした瞬間「開く先が無い」に
なる。

名前の同一視の規則（`name_equivalence()`）も基底 FS のものを返す（#2134）。既定の `IgnoreCase`
のままだと、大小を区別する基底（`sftp://` / `ftp://` / `s3://` / `webdav://`）の検索結果から
開いた一括リネームが `A.TXT` と `a.txt` を同名扱いし、存在しない名前を「既存」と断る。
ローカル基底では既定と一致して露見しない点は `as_web_openable` と同じ。

## サーバーサイド検索（#1301）

各クラウドは自前の検索エンドポイントを持ち、多くは本文も索引している。これを使えば
「1 フォルダーにつき 1 往復」が「1 リクエスト＋ページング」に変わり、同時に内容検索
（#800 がクラウド分を委譲した分）も成立する。

### 能力の宣言は FS 側にしか置かない

`SearchableFileSystem`（`src/domain/file_system.rs`）を実装した FS が
`FileSystem::as_searchable()` で公開し、`supports_search(base, query)` で引き受ける条件を
宣言する。**バックエンド側に「どのサービスが何に対応しているか」の表を置かないこと。**
実装の宣言と二重管理になって必ずドリフトする。`CloudSearchBackend` はこの答えにのみ従う。

`supports_search` が `base` も受け取るのは、配下限定検索の可否が起点に依存するサービスが
あるため（下記 Google Drive）。認証状態を見てはならないのは `SearchBackendProvider::supports`
と同じ。

### サーバーの答えをそのまま信じない

検索 API の語義は `SearchQuery` と一致しない（`type:` の拡張子グループを表現できない、
`after:` の粒度が違う、語の分かち書きが違う）。そのため `SearchFileSystem` は結果を
`SearchMatcher::matches` で**再照合してから**表示する（`FilteringSink`）。各 FS の実装は
「サーバーで絞れるだけ絞る」でよく、絞り切れなくてよい。

内容条件（`content:`）だけは再照合しない。中身の照合はサーバー側の全文索引が答えで、
確かめ直すと結局「全ファイルをダウンロードする」——サーバーサイド検索を使う理由が消える。
その代わり、名前が内容語に一致しただけの項目が混ざることがある（自由文 1 つに畳むサービス
では区別できない）。

タグ条件（`tag:`, #1319）は**どのバックエンドでも `SearchFileSystem` 自身が照合する**。
付与表はローカルの `tags.toml` にあり、サーバーへ送れる条件ではないため——引き受けない条件と
して落とすのではなく、走査でもサーバーサイド検索でも同じ 1 本の述語（`ItemFilter`）を通す。
判定を `SearchMatcher` でなく infrastructure に置くのは、項目 → 同一性キーの導出が application
層（`item_location`）の単一ソースにあり、domain から呼べないため。

メタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、#2572）も同じ
`ItemFilter::matches` → `metadata_matches` で後段照合する（`SearchMatcher::matches` は判定しない）。
サーバーへは送らない。値の読み取りに実ファイルの I/O が要るので、`item.path` が絶対パスでない基底
（クラウドのフラット ID や URL 形の FS 境界パス）では I/O をせず不一致＝その起点では 0 件になる。

照合キーは一覧のバッジと**同じ関数**（`item_identity_key`）から引く。そのために
`SearchFileSystem` は基点を `PathBuf`（FS 境界形）ではなく `VirtualPath` で保持する——
結果行の `path` は基底 FS の**境界パス**であって正規 URL ではないので、基点を知らないと
ロケーションへ戻せない（#1774。`base_path` と「場所」列の区切りはこの値から導く）。

### クエリの写像

| サービス | エンドポイント | 配下限定 | 名前 / 内容の分離 | ページング |
| --- | --- | --- | --- | --- |
| OneDrive / SharePoint | `…/root:/{path}:/search(q='…')`（`$select` 無し） | 可 | 不可（`q` 1 つ） | `@odata.nextLink` |
| Dropbox | `files/search_v2` → `files/search/continue_v2` | `options.path` | 不可（`query` 1 つ、`filename_only` で本文の可否だけ切替） | cursor |
| Box | `GET /2.0/search` | `ancestor_folder_ids` | 不可（`query` 1 つ、`content_types` で対象を切替） | offset（上限 10000） |
| Google Drive | **引き受けない**（再帰走査のまま） | — | — | — |

自由文が 1 つしかないサービスでは `SearchQuery::server_search_needle()` が送る語を 1 つ選ぶ。
**内容語を優先**する——名前条件は結果に対して `SearchMatcher` で正確に効かせられるが、内容は
サーバーに聞くしか確かめる術が無いため。語が 1 つも無い条件（`type:` だけ、`after:` だけ）は
引き受けない。空の検索語を受け付けるかどうかがサービスごとに違い、「全件返る」と「エラー」の
どちらにも転ぶためで、この場合は走査へ譲る。**名前がワイルドカードマスク（`is_mask`、#2217）
または正規表現（`is_regex`、`m/…/`、#1444）のときも名前は送らない**——サービスの自由文検索に
その語義が無いためで、この場合も走査へ落ちる。平坦化表示（`flatten=1`、#1424）も語を持たない
ので同じく走査へ落ちる。

空フォルダー条件（`empty:folders`, #941）はどのサービスの検索 API でも表現できないので、
`RestCloudFileSystem` / `GraphFileSystem` の双方が宣言の段階で落とす。

**共有リンクを基点にした検索は Graph（OneDrive / SharePoint）と Dropbox が引き受けず、走査へ回す**
（#1806。`graph_filesystem.rs` と `dropbox_filesystem/provider.rs` の `supports_search`）。列挙は共有リンクを
別経路で解決するが、検索 API の `options.path` / `root:/{path}` はそれを API パスへ剥がせないため。
走査へ譲れば、列挙側の解決がそのまま効いて正規パスの配下が検索される。

### サービス固有の事情

- **Graph（OneDrive / SharePoint）の結果パス組み立ては双子で挙動が違う**（実測 2026-08-08）。
  検索はドライブ内の任意の深さから項目を返すので親が要るが、検索応答の driveItem は簡略版で、
  通常の取得（`/items/{id}`）とは返るフィールドが揃っていない。

  | | `parentReference.path` | `webUrl` |
  | --- | --- | --- |
  | OneDrive 個人用 | **返る**（`/drive/root:`） | `…/?id=…&cid=…`（ポータル URL。パス形式ではない） |
  | SharePoint | **返らない**（`driveType`/`driveId`/`id`/`siteId` のみ） | `https://{site}/{library}/{path}` |

  そこで **`path` があればそれ、無ければ `parentReference.id` から `/items/{id}` を 1 回引く**
  （通常の取得なら `path` が入る）。解決結果はページをまたいでキャッシュするので、往復は
  「ヒットを含むフォルダーの数」で頭打ちになり、再帰走査（フォルダー数ぶん）より必ず少ない。

  **`webUrl` は使わない。** SharePoint はそのまま使える実 URL を返すこともあるが、拡張子を
  持たない項目などでは `…/Forms/AllItems.aspx?ID=137` というフォーム URL を返す。これを結果
  パスにすると、開けないうえに種類列が `ASPX?ID=137` になる（実機で確認）。

  **`$select` も付けない。** `$select=parentReference` を明示しても SharePoint は `path` を
  返さず、絞る意味が無いうえに材料を落とす危険だけが残る。親を解決できない項目は捨てる——
  推測でパスを組むと開けも消せもしない項目が並ぶ。
- **Google Drive はサーバーサイド検索を引き受けない**（`search://` は再帰走査のまま、
  `content:` も非対応）。理由は 2 つあり、どちらも実測で確定した:
  1. **配下限定検索ができない。** `q` の `'{id}' in parents` は**直下のみ**で、サブツリーを
     絞るにはヒットごとに祖先を辿るしかなく、それは高速化の目的を打ち消す。
  2. **ルート起点でも基底の外へ広がる。** 「マイドライブ全体なら限定が要らない」は誤りで、
     `files.list` が既定で見る `user` corpus はマイドライブに無い共有アイテム
     （Shared with me）も含む。通常の列挙も再帰走査も `'root' in parents` から辿るので、
     サーバーサイド検索だけが基底の外の項目を返す（実機で共有ファイルが 1 件現れた）。

  2 の絞り込みは成立しなかった。`q` に `sharedWithMe = false` を足すと **400 Bad Request**
  （ドキュメントは `=` / `!=` をサポートと書いているが受け付けない）。`'me' in owners` は
  200 になり共有ファイルは外れるが、「マイドライブ配下」と**厳密に一致しない**——他人所有で
  マイドライブに追加したファイルが逆に落ち、走査との不整合が別方向に生まれる。

  **保証できない絞り込みで宣言すると「速いが結果が信用できない検索」になる。** 再帰走査は
  遅いが基底の外を返さない。ここでは正しさを取る。
- **Dropbox の全文検索はプラン依存。** Professional / Business 以上でのみ本文が索引され、
  Basic では `filename_only: false` を送っても名前しか一致しない。プランは API から素直に
  取れず、取れたとしても「内容検索は使えない」と宣言すれば再帰走査へ落ちて全ファイルの
  ダウンロードになる——引き受けない理由そのもの。ここでは引き受け、Basic では結果が出ない
  ことを制約として受け入れる。
- **Box の offset は 10000 で頭打ち**（超えると 400）。そこで継続カーソルを止める。

### 「場所」列（#1303）はサーバーサイド検索でも出す

所在を決めるのは列挙する側という契約（`FileItem::relative_dir`）は、走査でもサーバーサイド
検索でも同じ。走査は「降りてきた道」を知っているが、検索は任意の深さから結果が返るので、
**各クラウド FS の `search` 実装が起点からの相対を載せる**。

| サービス | 所在の材料 |
| --- | --- |
| OneDrive / SharePoint | 親の item_path（`parentReference.path` か id 解決で得たもの） |
| Dropbox | `path_display` の親部分 |
| Box | `fields=path_collection`（id しか返らないため明示要求が要る）。**起点 id より後ろだけ**を繋ぐ |

相対化は `cloud_primitives::relative_location` に集約している。**境界まで見て切ること**——
単なる `strip_prefix` だと起点 `Work` が `Workshop` にも前方一致し、存在しない階層（`shop`）が
所在として出る。起点の外にある所在は切らずにそのまま出す（空にすると起点直下と区別が付かない）。

ここを実装し忘れると、**走査では出ていた列がサーバーサイド検索に切り替わった瞬間に空欄へ
戻る**。エラーにならないので、結果の件数だけを見ていると気付けない。

### ページ送りと逐次表示

`SearchableFileSystem::search` はページを 1 つ取るたびに `sink` へ流し、キャンセルを見る。
全ページ揃うまで溜めると逐次表示にならない——再帰走査（#652）が既に持っている性質で、
サーバーサイドへ移して失うわけにはいかない。

ページ送りを**同期側で回している**のは `ListingSink` が `Send` ではなく、`block_on_async` に
渡す future へ持ち込めないため。非同期側は「1 ページ取って返す」までを担う
（`GraphFileSystem::search_page_async` / `CloudProvider::search_page`）。

**Graph の 401 再試行は「そのページだけ」をやり直す。** `next_link` は失敗したページを指した
ままなので、既に流したページを取り直すことはなく、何ページ目で 401 を受けても重複しない。
検索全体を最初から実行し直す形（`list_directory` のように全件を溜めてから返す実装）なら重複
するが、ページ単位で進むこの形では起きない。

一度「まだ 1 件も流していないときだけ再試行する」というガードを入れたが、重複を防ぐ効果は無く
（そもそも重複しない）、長い検索の途中でトークンが切れた瞬間に refresh されなくなるだけだった。

#### 既知の制限

- **フラット id 系の結果から入るとパンくずが痩せる。** 検索結果項目のナビゲーションは
  `VirtualPath::from_string(item.path)` で復元するため、`gdrive://{id}` は単一セグメントに
  なる。開く・入るは id ベースなので機能するが、祖先チェーンは失われる。

## 接続型基底のバックエンド

### ConnectionSearchBackend（#1388）

- **対応する基底**: `VirtualPath::is_connection()` が真のもの（SFTP / FTP・FTPS / WebDAV /
  S3 / Seafile / MEGA）。`is_cloud()` とは別の述語で、両方が真になるバリアントは無い。
- **対応するクエリ条件**: `supports` では全種別。`in:`（複数起点）だけは `create` で
  `search-unsupported-in-location` を返す（`local_search_roots` がローカルの親子関係を前提に
  しているため。クラウド基底と同じ理由）。
- **実装**: `LocationFileSystemResolver` で基底 FS（SFTP / FTP は接続プール付きの
  `ConnectionFileSystem`、WebDAV は `WebDavFileSystem`、S3 は `S3FileSystem`、Seafile は `SeafileFileSystem`、MEGA は `MegaFileSystem`）を引き、`SearchFileSystem::new` で**再帰走査だけ**を行う。接続型 FS はどれも
  `as_searchable()` を持たない（SFTP / FTP にはサーバー側の検索 API が無く、WebDAV の
  `SEARCH`（RFC 5323）は実装するサーバーがほとんど無い）。

#### 走査が繋がる理由

走査の起点は `base.to_fs_path()`＝サーバー上の絶対パス（`/home/alice`、S3 は
`/バケット/キー`）で、各 FS が列挙で返す `FileItem.path` も同じ形なので、そのまま
`list_directory` へ渡せる。正規 URL（`sftp://…`）を起点にすると実在しないパスを引き、
**結果が静かに 0 件になる**（クラウドの裸 id と同じ罠。`connection_backend_walk_root_is_the_server_path`）。

「場所」列の区切りは `/`（`location_separator` が `is_cloud() || is_connection()` を見る）。
アドレスバーが `sftp://host/home/alice/sub` と見せている書き方に合わせる。

#### 内容検索（content:）を引き受ける理由

クラウドでは走査へ落ちたとき `content:` を断る（サービスの全文検索が本来の領分のため）。
接続型にはその代替が無く、断ると内容検索の手段そのものが無くなるので、ローカルと同じ
[内容照合](#内容検索content-800)をそのまま使う。**候補ファイルを 1 件ずつダウンロードして
読む**ことになるが、暴走は既存の上限で抑える:

- 列挙が返すサイズが `MAX_CONTENT_SCAN_BYTES`（8 MiB）を超えるファイルは開かない。
- サイズが陳腐化していても `open_read_bounded` が上限 + 1 バイトで打ち切る（接続型 FS は
  既定実装＝`open_read` + `take` で、読み口はストリームなので上限分しか転送しない）。
- 名前・種類・更新日時の条件を先に当てるので、条件で絞ってから使うほど転送は減る。

**費用はクラウドで断っている理由と同じ形で残る。** `content:` だけを指定すると上限以下の全ファイル
を転送し、従量課金の S3 では GET のリクエスト数と転送量がそのまま課金になる。UI での事前警告は
出さず、仕様（`features.md` / `commands.md`）で明示する。断らないのは、断っても利用者に別の手段が
無く、絞り込みで費用を下げられるため。

#### 速度・キャンセル・追従

- 1 フォルダーにつき 1 往復（FTP は制御チャネルが直列なのでさらに遅い）。結果は
  `push_batch` で逐次表示され、キャンセルはフォルダー境界と内容照合のファイルごとに効く。
- 配下フォルダーの列挙エラーのうち、**フォルダー固有のもの**（権限不足・不在など）は他の基底と
  同じく飛ばして続ける（中身を確かめられないので非空として扱う）。
- **接続そのものを失ったエラーは配下でも打ち切ってエラーにする**（`is_connection_lost`:
  切断系の `Io`・接続拒否・到達不能・認証失敗・`FileSystemRetired`）。飛ばして続けると、残りの
  フォルダーごとに再接続を試み（SFTP / FTP はプールが 1 回再接続し、その接続にタイムアウト
  30 秒がかかる。WebDAV / S3 は HTTP クライアントの接続タイムアウト）、長く止まった末に**欠けた
  結果が完了したように**出る。ローカル基底はこの打ち切りをせず従来どおり飛ばす（NAS の一時的な
  不調で検索全体を止めない）。`connection_walk_stops_when_the_connection_is_lost` /
  `local_walk_still_skips_a_disconnected_folder`。
- **内容照合（`content:`）の読み取りでも同じ規則**で、開く時点の接続喪失と、読み取り途中の
  切断（読み口はストリームなので `read` で初めて見える）をエラーとして返す。不一致に畳むと、
  サブフォルダーの無い場所ではその後に列挙が来ないので、欠けた結果のまま正常終了する
  （PR#2431 の指摘）。`connection_content_search_stops_when_open_loses_the_connection` /
  `connection_content_search_stops_when_the_read_loses_the_connection`。
- 接続型 FS は `as_watchable()` を持たないので、配下の変更への追従（#2250）は起きない
  （`as_live_search` が `None` を返す）。

#### 結果項目からの操作

行の `path` は境界パスなので、正規 URL が要る経路は `child_location_of` /
`VirtualPath::sibling_from_fs_path`（#1774）を通る（フォルダー行に入る・新しいタブ・タグ・
ピン留め・複製 #2261）。転送・改名・削除は `SearchFileSystem` が境界パスのまま基底 FS へ委譲する。
外部アプリで開く・ビューアー・シェルのコンテキストメニュー・プロパティは、その場所を直接
開いたときと同じく非ローカルとして止まる（WebDAV は `as_web_openable` の委譲でブラウザーで開ける）。

## ごみ箱基底のバックエンド

### RecycleBinSearchBackend（#1586）

- **対応する基底**: ごみ箱のシェル名前空間 `::{645FF040-…}` **そのものだけ**
  （`is_recycle_bin_root_parsing_name`）。**他のシェル名前空間（PC / ネットワーク /
  コントロールパネル）は引き受けない**——引き受けると、全ドライブをシェル越しに走査する
  検索が黙って走る。**ごみ箱の配下も引き受けない**（下記）。
- **対応するクエリ条件**: `content:` と `empty:folders` 以外。判定は `ShellFileSystem` の
  `supports_search`（`shell_filesystem.rs`）が持つ（バックエンド側に条件の表を書き写さない）。
- **実装**: `LocationFileSystemResolver` で `ShellFileSystem` を引き、その
  [サーバーサイド検索](#サーバーサイド検索1301)の枠組み（`SearchFileSystem::with_server_search`）
  へ載せる。「サーバー」と言っても実体はごみ箱を 1 段だけ列挙する COM 呼び出しで、
  枠組みだけを共有している。

レジストリでは**先頭**に積む。ごみ箱は `VirtualPath::Shell` なので他のバックエンド
（絶対ローカル 2 本・クラウド・接続型。登録は計 5 本）とは決して競合しないが、先頭一致の規約
（特殊なものを前へ）に従う。

#### 登録前は「検索そのもの」が成立していなかった

`Shell` を引き受けるバックエンドが 1 つも無く、ごみ箱で検索すると
`AppError::SearchUnsupported`＝「この場所では検索できません」で終わっていた。#1586 は
「検索結果に復元の導線が出ない」として起票されたが、実態は**検索結果が出ない**であり、
導線側（`VirtualPath::is_recycle_bin` の透過）だけ直しても届かない。

#### なぜ再帰せず平坦に列挙するのか

**復元できる単位はごみ箱直下の項目だけ。** `undelete` verb は削除された 1 エントリに対する
操作で、その中身のファイルには存在しない。削除されたフォルダーの中まで降りると「一覧に出るのに
戻せない」項目が並び、#1326 が潰した「押せるのに実らない」状態を作り直すことになる。
Explorer のごみ箱の検索も平坦。

#### 基点も同じ理由でルートに限る

再帰を止めるだけでは足りない。**基点を `::{645FF040-…}\DeletedFolder` へ下げれば、平坦に
列挙しても中身が並ぶ**——同じ「戻せないのに『元に戻す』が出る」状態へ、別の入口から到達する
（PR#1603 のレビュー指摘）。基点の判定は `is_recycle_bin_root_parsing_name`（ルート一致）を使う。

**ただし、この配下形は現状どこにも存在しない**（#1604 の実測, 2026-08-13）。

- `SHCreateItemFromParsingName` が `::{645FF040-…}\<名前>` を解決しない（`E_FAIL`。ごみ箱に
  実在する `$R…` 名を渡しても同じ）。`Shell.Application.NameSpace` でも `null`。
- 生成側にも無い。ごみ箱の子の解析名は `C:\$Recycle.Bin\{SID}\$R…` という絶対パス
  （`SIGDN_DESKTOPABSOLUTEPARSING`, #1564）なので、降りた先は `VirtualPath::Physical` になる。

つまりここで塞いでいるのは**到達可能な穴ではなく、将来シェルが配下の解析名を返すように
なったときの素通し**。前提そのものは `shell_filesystem.rs` の
`the_shell_does_not_resolve_a_path_below_the_bin` が実 API で固定してあり、落ちたときが
見直しの合図になる。

**3 つの述語は用途で使い分ける。**（3 つ目は入力の型が違う 2 つの入口を持つので、表は 4 行。）入力の型・`search://` の扱い・
真になる対象が異なる。

| 述語 | 入力 | `search://` | 用途 |
| --- | --- | --- | --- |
| `VirtualPath::is_recycle_bin()` | `VirtualPath` | **基点まで透過** | **文脈**（復元系コマンドの有効条件・コンテキストメニュー） |
| `is_recycle_bin_root_parsing_name()` | 生の解析名 | 透過しない | **検索基点として引き受けてよいか**（このバックエンドと `ShellFileSystem::supports_search`） |
| `VirtualPath::is_recycle_bin_internal()` | `VirtualPath` | **基点まで透過** | **遷移先として拒むか**（#1672。`Navigator::prepare_set_path`。転送元の解決 `operations.rs` も呼ぶ） |
| `is_recycle_bin_internal_path(&Path)`（自由関数） | 実パス | （`Path` なので無し） | **実行先として拒むか**（#1672。`FileExecuteController::open_file_item` ほか（`file_execute_controller.rs`）と `diff_controller.rs` が呼ぶ。`VirtualPath::is_recycle_bin_internal()` の `Physical` 腕もこれに委ねる） |

3 つ目（`is_recycle_bin_internal*`）は上の 2 つと**真になる対象が重ならない**。ごみ箱そのものは前 2 者が真でこれは偽、削除された項目（`C:\$Recycle.Bin\{SID}\$R…`）はこれだけが真。ごみ箱を基点にした検索 `search://shell://::{645FF040-…}?q=…` は基点まで透過して偽になるので、**この検索結果の一覧は従来どおり開ける**——塞ぐのは結果の項目を開いたときだけ。

基点の判定に透過する側を使ってはいけない。入れ子の `search://search://shell://…`（手打ちで
到達できる）を引き受けてしまい、解析名でない `search://…` をシェルへ渡すことになる。

#### なぜローカル FS の走査では代われないのか

ごみ箱の実体は `C:\$Recycle.Bin\{SID}\$R0AK2OO.txt` のような難読名で、**元の名前はシェルの
`SIGDN_PARENTRELATIVEFORUI` からしか得られない**（#1564 の実測表）。ローカル FS で
`$Recycle.Bin` を走査しても、目的のファイルは名前で見つけられない。ごみ箱がシェル名前空間の
中で唯一の例外扱いなのはこのため。

#### 引き受けない条件と、その理由

いずれも `create` の中で `AppError::SearchUnsupported`（「ごみ箱ではこの条件で検索できません」）
にする。**再帰走査へは落とさない**——クラウドと違い、ごみ箱には代替の集め方が無い。

| 条件 | 理由 |
| --- | --- |
| `content:` | シェル項目に読み取り経路（`open_read`）が無い |
| `empty:folders` | 「実質空」は配下の再帰的な構成を見ないと決まらない |

**答えを出せない条件を黙って引き受けてはいけない。** `SearchMatcher` は「条件を満たすと確認
できない項目」を除外するので、引き受けるとエラーも出さずに**必ず 0 件**になる。

`after:`（`modified_since`）は #1564 の時点ではこの表に載っていた——シェルの列挙が更新日時を
返さず `last_modified` が常に `None` だったため。#1571 で `PKEY_DateModified` から値が入るように
なり、拒否の根拠そのものが無くなったので引き受ける側へ移した。`shell_filesystem.rs` の
`the_matcher_keeps_items_that_carry_a_timestamp` が「日時があれば残り、無ければ落ちる」という
非対称を両方向で固定しており、これが判断の根拠そのものになっている。

#### 結果項目からの復元・完全削除

`SearchFileSystem` は `as_shell_actionable()` を基底 FS へ委譲するので、検索結果の項目も
ごみ箱の一覧と同じ経路（`ShellActionFileSystem::restore_items` /
`ShellActionFileSystem::delete_recycle_bin_items`）で復元・恒久削除できる。項目の `path` は
`SIGDN_DESKTOPABSOLUTEPARSING`＝ごみ箱内の実体パスで、一覧から操作するときとまったく同じ形。

導線（メニュー・パレットの有効条件、コンテキストメニューの出し分け）は
`VirtualPath::is_recycle_bin()` の 1 つに乗っており、これが `VirtualPath::Search` の基点を
透過する。**項目側からは判定できない**（実体パスは `C:\$Recycle.Bin\…` というローカルの
物理パスで、シェル名前空間ではない）ため、基点を見る以外に手がかりが無い。

## Everything バックエンド（#651）

voidtools Everything が常駐していれば、ローカルフォルダーの検索を NTFS の索引から先取りする。
索引が基点を答えられない・居ない場合は**同じ `SearchFileSystem` がその場で走査へ落ちる**——
結果の集合は変わらず、速さだけが変わる。実装は `src/infrastructure/everything_search.rs`
（`EverythingIndex` / `EverythingSearchBackend`）と `src/infrastructure/everything_search/ipc.rs`
（IPC クライアント）・`syntax.rs`（クエリの写像）・`coverage.rs`（索引が基底全体を覆っているかの被覆の判定）に分かれる。

### 経路の実測

SDK の DLL（`Everything64.dll`）は Everything 本体に同梱されておらず、HTTP サーバーも既定で
無効なので、常駐する `Everything.exe` と話せる経路は**`WM_COPYDATA` の QUERY2 だけ**である
（2026-09-14 開発機で実測）。依存を足さず、プロトコル（`Everything_IPC.h`）を直接組む。

往復は列挙ワーカーのスレッドで完結させる。自スレッドにメッセージ専用窓（`HWND_MESSAGE`）を
作って要求へ載せ、Everything はその窓へ `WM_COPYDATA` で結果を送り返す——返信は
`SendMessage` で届くので、受け取る側がメッセージポンプを回していなければならない
（`ReplyWindow::query` が締切とキャンセルを見ながら `PeekMessageW` を回す）。UI スレッドで
回すと、返信を待つ間に描画・入力など無関係なメッセージまで捌くことになる。

### `supports` と `covers` の分担

判定を 2 段に分けているのは呼ばれるスレッドが違うため。

- **`EverythingSearchBackend::supports`**（UI スレッド・レジストリの先頭一致）は
  「絶対ローカル基底」∧「`EverythingIndex::supports_query` が真」だけを見る**静的**な判定で、
  外部プロセスには触れない。設定のスイッチも見ない（下の `SearchStrategy::Index`）。
- **`EverythingIndex::covers`**（列挙ワーカー・`SearchFileSystem::list_directory` からだけ
  呼ぶ）は、検索文字列の先頭に置くのと同じ `"<base>\"` を 1 件・締切 3 秒で問い合わせ、
  1 件でも返れば「索引が基点にある」と見なす。Everything が居ない・索引対象外の場所
  （既定ではネットワークドライブ）・締切超過は、いずれも偽＝走査へ落ちる。
- **1 件あるだけでは足りない。** 基底の**一部**しか索引に無いと、索引はその部分を返さず、
  後段の再照合は無いものを回収できない（PR#2096 のレビュー指摘）。IPC 1.4 に「このパスは
  索引にあるか」を聞く手段は無いので、`coverage.rs` が Everything 自身の設定（`Everything.ini`）
  を読んで**基底全体の被覆**を 2 方向から確かめる:
  - **索引の範囲**: ボリュームの一覧（`ntfs_volume_paths` / `_roots` / `_includes` /
    `_include_onlys`、`refs_` も同じ）とフォルダー索引（`folders`）から「索引に入れるルート」を
    組み、基底を丸ごと含むルートが 1 つも無ければ覆っていない（`D:\share\public` だけを
    索引しているときの `D:\share`）。include-only を持つボリュームは範囲外扱い。
  - **除外**: 隠し/システムの除外・ファイル名パターンの除外／限定・基底と重なる（内側・祖先・
    ワイルドカード入りの）除外フォルダーのいずれかがあれば覆っていない。
  設定ファイルの場所は、まず IPC 窓のプロセスの**コマンドライン**（PEB から読む）の
  `-config <ini>`、無ければ実行ファイルの隣の `Everything.ini` の `app_data` で `%APPDATA%` 側か
  ポータブルかを決める（スイッチは `-` でも `/` でも始められる）。コマンドラインも設定
  ファイルも読めないときは走査へ倒す——既定を仮定して引き受けると、`-config` や除外を持つ
  運用でだけ静かに欠落する。引用カンマ形の一覧（`"a","b"`）は**引用の中の `,` を区切りに
  しない**（`C:\foo,bar` のようなフォルダー名を割ると重なりを見落とす）。
- **引き受けるのは 1.4.x だけ。** 1.5 alpha は設定が `Everything-1.5a.ini` で鍵の綴りも違い、
  被覆を証明できない。既定の窓（`…_(1.5a)`）は引かず、`alpha_instance=0` で 1.4 と同じ窓を
  出しているときは `WM_USER` の版問い合わせ（`is_supported_version`）で弾く。

### `SearchStrategy::Index` の落ち方

`SearchFileSystem` の戦略の 1 つ（`SearchStrategy::Index { index, toggle }`）として実装する。

- **設定のスイッチは列挙のたびに、ここだけで見る。** 検索 FS はタブに生きたまま再列挙（F5・
  タブの再表示）されるので、`supports`（生成時）で見ると、開いた後に設定を切ってもそのタブは
  索引を使い続ける（PR#2096 のレビュー指摘）。逆に `supports` でも見ると、オフの間に開いた
  タブが走査バックエンドの FS で固まり、オンに戻しても索引を使わない。列挙時の 1 か所なら
  両方向で既存のタブに効く。切られていれば索引に聞かず `walk` へ。
- `covers` が偽 → **同じ `SearchFileSystem` がそのまま `walk`**（既定バックエンドと同じ再帰
  走査）へ切り替える。呼び出し元からは区別が付かず、結果も変わらない。
- 索引に答えさせている途中で通信が途切れた（`EverythingIndex::search` が `Err` を返す）
  → **走査へは落とさない。** 既に流した行があるため、走査に切り替えると重複する。
  代わりに検索そのもののエラー（`search-everything-no-reply`）として見せる。

### クエリの写像

写像は 2026-09-14 に開発機の Everything 1.4.1.1032 へ IPC で直接投げて確定した
（`syntax.rs` のモジュール doc と同じ表）。マスクの写像は 2026-09-22 に追加で実測した:

| 条件 | Everything 構文 | 根拠 |
| --- | --- | --- |
| 基底配下 | `"C:\base\"`（末尾 `\` 付きの引用パス） | `\` を含む語は全パスに対して照合され、末尾 `\` で `C:\base2\` を弾ける |
| 名前の部分一致 | `"term"` | 引用内では `\|` `!` `:` `<` `>` `.` が**全部リテラル**になる |
| 名前のワイルドカードマスク | `"*.docx"` | 引用内でも `*` / `?` はワイルドカードで**全名一致**＝`NameMatcher` のマスクと同じ（`"*.rs"` 711 件 = 走査と同数、`?` は 1 コードポイント、大小無視は非 ASCII も。2026-09-22 実測） |
| `type:<群>` | `ext:a;b;c` | `;` 区切りの複数拡張子 |
| `type:folder` / `type:file` | `folder:` / `file:` | |
| `after:YYYY-MM-DD` | `dm:>=YYYY-MM-DD` | ローカル時刻の 0 時から（`SearchMatcher` と同じ） |

`size:` / `before:` / `attr:`（#1356）は索引へ送らない。索引が返すヒットはサイズ・更新日時・
属性を既に持っているため、`SearchFileSystem` の後段照合（`ItemFilter`）で `SearchMatcher::matches`
が絞る——索引には**超集合を返させて、絞り込みは後段に任せる**形（`tag:` と同じ分担）。

`tag:`（#1319）も索引へ送らず、`supports_query` は断らない（`syntax.rs`）。付与表はローカルの
`tags.toml` にあり、走査でも索引でも `SearchFileSystem` 自身が同じ述語（`ItemFilter`）で後段に絞る
（#1319 の規約）。メタデータ条件（`width:` `height:` `pages:` `taken:` `title:` `artist:` `album:`、
#2572）も同じで、`ItemFilter::matches` → `metadata_matches` が実ファイルを読んで後段で照合する
（Everything にもサーバー検索にも送らない）。

### 引き受けない条件とその理由

`EverythingIndex::supports_query` が偽を返すと、レジストリは次のバックエンド（再帰走査）へ
進む——黙って条件を落として「一致した」ことにはしない。

| 条件 | 理由 |
| --- | --- |
| マスク（`*` / `?` を含む語）のうち `;` か `[` を含む | 引用内で両方リテラルになり（`"*.rs;*.ftl"` 0 件・`"[s]earch_query.rs"` 0 件を実測）、`NameMatcher` の OR / 文字集合と答えが違う |
| 正規表現の語（`m/…/`） | Everything の正規表現モードは方言が別（`regex:` 接頭辞・構文が `regex` クレートと一致しない）ので、走査の `regex` クレートと答えが揃わない（#1444） |
| 前後に空白がある語 | `NameMatcher::parse` は trim するが、Everything の引用句は空白をリテラルに読むので超集合にならない |
| 語に `"` を含む | 引用を閉じてしまう（Windows のファイル名には置けない文字でもある） |
| `type:` の生の拡張子に `;` `\|` `!` `<` `>` `"` `*` `?` `:` 空白 `\` を含む | `ext:` の値は引用で守れず、`;` は複数拡張子の区切りに読まれる（`type:foo;bar` → 「`foo` または `bar`」で、走査なら一致する `x.foo;bar` が候補に来ない） |
| `content:` | Everything 1.4 の `content:` は索引でなく実読みで、走査と同じ速さにしかならない |
| `empty:folders` | 「実質空」は配下の再帰的な構成を見ないと決まらず、索引に無い |

`tag:` はこの表に載らない（`supports_query` が断らず、後段の `ItemFilter` で絞る。上の「クエリの写像」末尾の段落）。

### 実測で分かった落とし穴

- **ドライブ直下の項目は `PATH` が `C:`（`\` 無し）で返る。** `Path::join` すると
  `C:pagefile.sys`（ドライブ相対パス）になってしまうため、`FULL_PATH_AND_NAME` を要求して
  そちらを使う。
- **#2217 で検索の term もマスクを読むようになったので、いまは同じ意味＝索引で答える。**
  `;` と `[` だけ走査へ（上表）。
- **`index_attributes=0` の索引でも `ATTRIBUTES` / `DATE_CREATED` は返る**（Everything が
  ディスクから拾う。20000 件で +0.3 秒）。索引設定に関わらず属性・作成日時は使える。
- **`subst` 直後は Everything が新しいボリュームを索引化している最中で、返信が数秒遅れる**
  （7 秒を実測）。`covers` の締切（3 秒）はここで待ち切れなければ走査へ落ちるだけなので、
  短めにして「Everything を待つより走査したほうが速い」場面を切ってある。

### 設定

`[search] everything`（`SearchConfig::is_everything_enabled`、未設定は有効）で切り替える。
共有スイッチは `SearchIndexToggle`（`Arc<AtomicBool>` のハンドル）で、
`CloudFileSystems::everything_search()` / `set_everything_search_enabled()` 経由で持ち回る。
書き手は起動時（`shared_services.rs` の `SharedServices::new`。#798 以降、複数の窓が同じ保管庫を共有する）と設定適用時
（`main_window/app_messages.rs` の `on_settings_changed`）の 2 か所——`ExportFormatCell`
（Google ネイティブ形式の書き出し形式）と同じ形で、スイッチの中身を入れ替えるだけなので
タブごとのレジストリを組み直す必要はない（読み手は `SearchStrategy::Index` の列挙時の
1 か所で、開いたままのタブにも効く）。設定ダイアログは「検索 > 索引」
（`panel_search.rs`）で、常駐している Everything の版（`probe_version()`）も表示する。

### テスト

`src/infrastructure/everything_search/tests.rs` の
`live_everything_answers_for_the_repo_source_tree` は常駐する Everything へ実際に問い合わせる
実機テストで、CI には Everything が無いため `#[ignore]` 付き（`cargo test -- --ignored` で
開発機だけが走らせる）。

## 新しいバックエンドを追加する手順

Everything（#651）はこの手順で差し込んだ。索引が FS でない場合は `SearchIndex` を実装して
`SearchFileSystem::with_index` に載せる形も選べる（[上の節](#everything-バックエンド651)）。
検索エンジン自体を差し替えるバックエンドが対象で、内容検索（#800）のように既存走査へ条件を
足すだけの拡張は `SearchQuery` の条件追加で済ませる（[内容検索](#内容検索content-800)を参照）。

### 1. バックエンドを実装する

`SearchBackendProvider` を実装する。`supports` で対応する基底・クエリ条件を宣言し、
`create` で検索結果の `FileSystem` を返す。

```rust
struct MyBackend { /* 固有のハンドル等 */ }

impl SearchBackendProvider for MyBackend {
    fn supports(&self, base: &VirtualPath, query: &SearchQuery) -> bool {
        // 例: ローカル基底かつこのバックエンドが扱える条件のときだけ引き受ける
        matches!(base, VirtualPath::Physical(p) if p.is_absolute())
    }

    fn create(
        &self,
        base: &VirtualPath,
        query: &SearchQuery,
    ) -> Result<Arc<dyn FileSystem>, AppError> {
        // 対応する検索結果 FileSystem を生成して返す
    }
}
```

### 2. レジストリへ登録する（1 行）

`build_search_backends()`（`src/infrastructure/search_filesystem.rs`）のベクタへ追加する。
**より特殊なバックエンドを既定（`RecursiveWalkSearchBackend`）より前に置く**。実際の登録順
（[`RecycleBinSearchBackend`](#ごみ箱基底のバックエンド)・
[`EverythingSearchBackend`](#everything-バックエンド651)・`CloudSearchBackend`・
[`ConnectionSearchBackend`](#接続型基底のバックエンド)・
`RecursiveWalkSearchBackend`）:

```rust
pub fn build_search_backends(
    local_fs: Arc<dyn FileSystem>,
    base_resolver: Arc<dyn LocationFileSystemResolver>,
    tags: Arc<dyn TagStoreSource>,
    everything: SearchIndexToggle,
) -> Vec<Arc<dyn SearchBackendProvider>> {
    vec![
        Arc::new(RecycleBinSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(EverythingSearchBackend::new(
            Arc::new(EverythingIndex),
            local_fs.clone(),
            tags.clone(),
            everything,
        )), // ← Everything はこれで入った（#651。特殊は前へ）
        Arc::new(CloudSearchBackend::new(base_resolver.clone(), tags.clone())),
        Arc::new(ConnectionSearchBackend::new(base_resolver, tags.clone())),
        Arc::new(RecursiveWalkSearchBackend::new(local_fs, tags)),
    ]
}
```

基底の場所を読む FS が要るだけなら `LocationFileSystemResolver` を使う（クラウドの遅延生成・認証は
その先が持っている）。Cloud / Connection / RecycleBin の 3 つのバックエンドは
`resolver: Arc<dyn LocationFileSystemResolver>` を持つ。それ以外の依存が必要なら `build_search_backends()` の引数を増やし、
呼び出し元（`build_scheme_providers`、`scheme_provider.rs`）から渡す。

**検索プロバイダーは他のプロバイダーが揃ってから組む。** `build_scheme_providers` は
検索以外を先に並べ、その一覧を `SchemeLocationResolver` として `SearchSchemeProvider` と
タグ集約（`TagQuerySchemeProvider`）の両方へ渡し、ルーターにも返す。検索とタグ集約は一覧に含めない
ので基底の解決は循環しない（`search://` の基底が `search://` になることも
無い — Omnibar の再検索は base を引き継ぐ）。

### 3. 結果項目に所在を載せる

検索結果を返す `FileSystem` は、各項目の `FileItem.relative_dir` に**検索起点から見た所在
フォルダーの相対表示パス**を入れる（起点直下は `None`）。「場所」列（#653 / #1303）はこの値
だけを見る。埋め忘れても型は通り、列が全行空欄になるだけなので気づきにくい。

`SearchFileSystem` を使うバックエンドは**基点 `VirtualPath` をそのまま渡す**。区切り文字も
走査の起点（FS 境界形）も、コンストラクタがその値から導く——同じ材料から 2 度導く形にすると
片方だけ更新し忘れる（#1645 / #1774）。

### 4. テストを書く

`supports` の能力境界（対応/非対応の基底・条件）と、`create` が期待どおりの `FileSystem` を
返すことを検証する。既定バックエンドのテスト（`recursive_walk_backend_*`）が雛形。所在は
`results_carry_their_location_relative_to_the_base` /
`flat_id_cloud_results_carry_their_location` が雛形。

## サーバーサイド検索を新しい FS へ足す手順

既存の FS に検索エンドポイントを生やす場合はバックエンドを増やさない。

1. `SearchableFileSystem` を実装し、`FileSystem::as_searchable()` で公開する。
   `RestCloudFileSystem<P>` 配下（Dropbox / Box / Google Drive）はこれが済んでいるので、
   provider の `supports_search` / `search_page` を実装するだけでよい。
2. テストは `mockito` で **要求 URL / ボディにクエリが正しく写ること**まで固定する。応答側
   だけを見ると、配下限定のパラメーターを落としても「たまたま結果が同じ」で緑になる。ページング
   の継続と打ち切り条件も同様に、残件があると申告する応答で確かめる。
3. 実アカウントでの確認は別途必要。モックは「こちらが送る形」しか固定できず、サービスが
   その構文を受けるかも、**応答に何が入っているかも**分からない。#1301 では
   `parentReference.path` が返る前提で実装したところ、SharePoint だけが返さず
   `200 OK` のまま全件 0 件になった。ステータスと件数だけを見ていると気付けないので、
   最初の疎通では**応答の生ボディまで**見ること。

### 実機検証で分かること・分からないこと

起動時のタブ復元（`config.toml` の `left_tabs` に `search://…` を書く）で検索結果を開くと、
**`AppError::SearchUnsupported` はトーストにならず「一致する項目はありません」の 0 件表示**に
なる。バックエンドが引き受けない条件（クラウドの `content:` など）の通知を、この手順では
確認できない。これは検索に限らない起動時復元の挙動で、走査できない基底（相対パス）でも
同じ見え方になる。通知そのものは Omnibar から検索したときの経路で出る。

## 現行仕様との互換

既定の `RecursiveWalkSearchBackend` は従来 `SearchSchemeProvider` が直接生成していた
`SearchFileSystem` と同一挙動で、旧「絶対ローカル固定」判定はこのバックエンドの `supports` へ
移設した。検索の名前 / `type` / `modified_since`（ローカル基底）の挙動に回帰はない。
