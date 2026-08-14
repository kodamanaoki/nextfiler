# ListView 仕様

## 1. 概要

ファイル一覧（リスト表示）は、Win32 ネイティブの `WC_LISTVIEW` ではなく、**オーナードローで統一実装したビュー** [`ItemListView`](../../../../src/presentation/itemviews/item_list_view.rs) が担います。同一のビュー実装が **詳細（List）／ツリー（Tree）／グリッド（Grid）の 3 モード**をカバーし、駆動側（`window_state` の各コントローラー / `command_handler` / `keyboard` 等）は `ListViewOperation`（ツリーモードは `TreeViewOperation`）トレイト越しに操作します。

- **実装ファイル:** [`src/presentation/itemviews/item_list_view.rs`](../../../../src/presentation/itemviews/item_list_view.rs) 本体と、その `item_list_view/` サブモジュール群。幾何・選択・入力変換は `itemviews/` 直下の `layouter.rs` / `selection_manager.rs` / `controller.rs` へ切り出してあります（いずれも Win32 非依存で単体テスト可能）。
- **公開インターフェース:** `ListViewOperation` トレイト（[`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs)）。本番実装は `item_list_view/ports.rs` のアダプタで、境界で `i32` ↔ `usize` を変換します。
- ウィンドウクラスは `NextFilerItemListView`（`CS_DBLCLKS`）。スタイルは `WS_CHILD | WS_VISIBLE | WS_VSCROLL | WS_CLIPSIBLINGS | WS_CLIPCHILDREN | WS_BORDER` で、`WS_CLIPCHILDREN` はインラインリネーム（#899）の `EDIT` を自前 `BitBlt` から守るために必須です。
- 生成は `ItemListView::new`（詳細）／`new_tree`（ツリー）／`new_with_mode`。生成時は外部 D&D（#588）用に `RegisterDragDrop` で `IDropTarget` を登録します。

描画は「モデルの参照のみ保持し、`WM_PAINT` で可視行だけ `ItemModel::data()` を引く」仮想スクロールで、オフスクリーン DC へ描いてから `BitBlt` する（ダブルバッファリング）方式です。DPI は `GetDpiForWindow` で取得してレイアウト・フォントをスケールします。

---

## 2. モジュール構成

### ビュー本体（`itemviews/item_list_view.rs` と `item_list_view/`）

| ファイル | 役割 |
| --- | --- |
| `item_list_view.rs` | `ItemListView` 本体。`ViewState`・配色 `Palette`・レイアウト定数・`ILVN_*` 通知コード・ウィンドウプロシージャ・列定義の組み立て（`build_metrics_for`） |
| `item_list_view/renderer.rs` | 描画一式（ヘッダー・行・グリッドセル・チェックボックス・展開トグル・ソートインジケータ・ドロップ先ハイライト） |
| `item_list_view/input.rs` | 入力ステートマシン（クリック／ダブルクリック／キー → 選択・展開状態） |
| `item_list_view/selection_ops.rs` | 選択・フォーカス・チェックの公開 API と選択サマリ（#680） |
| `item_list_view/view_ops.rs` | 列定義・可視カラム（#836）・列幅永続化（#834）・ソート（#540）・即時フィルター（#642）・行データ問い合わせ |
| `item_list_view/node_ops.rs` | ツリーノードの公開 API と、非同期解決アイコン／サムネイル／セルテキストの反映・リスト差分適用 |
| `item_list_view/dnd.rs` | 内部 D&D（#587）と、ドラッグ中の自動スクロール・スプリングローディング（#590 ツリー展開 / #902 リスト遷移） |
| `item_list_view/rubber_band.rs` | 余白ドラッグによる矩形（ラバーバンド）選択（#838）。開始判定・キャプチャ・追従・端の自動スクロール・確定/中断 |
| `item_list_view/inline_edit.rs` | インラインリネーム（#899 リスト/グリッド・#1050 ツリー）。名前セルへ `EDIT` を重ねる |
| `item_list_view/placeholder.rs` | 0 件時のビュー内プレースホルダー（#897）。`ViewPlaceholder` と判定の純関数 `resolve` |
| `item_list_view/ports.rs` | `ListViewOperation` / `TreeViewOperation` の本番実装（inherent API への委譲アダプタ） |

### 共有部品（`itemviews/` 直下）

| ファイル | 役割 |
| --- | --- |
| `layouter.rs` | インデックス ↔ ピクセル幾何（`Layouter` / `LayoutMetrics` / `ColumnSpec` / `LayoutMode` / `GridMetrics`）。ヒットテストと矩形交差（#838）も含む。Win32 非依存 |
| `selection_manager.rs` | ハイライト選択・フォーカス・チェック集合の純粋な集合演算（`epoch` 付き）と、状態一式の写し `SelectionSnapshot`（#838） |
| `controller.rs` | 入力（ヒットテスト済み index ＋ 修飾キー）を選択操作へ変換する `ItemListController`。`NavKey` / `InputOutcome` |
| `columns.rs` | 列レジストリ（#887）。`ColumnId` / `ColumnDef` / 組み込み列テーブル |
| `thumbnail_cache.rs` | ビュー側サムネイル LRU キャッシュ（#534。既定容量 256 枚） |
| `shell_binding.rs` | 選択ローカルパス群からシェル製 COM オブジェクトを得る共有ヘルパー |
| `shell_context_menu.rs` | シェルコンテキストメニュー統合（#797） |
| `drag_source.rs` | Nextfiler → 外部／別ペインへのドラッグ（#589・#590） |
| `external_drop_target.rs` | 外部（Explorer 等）→ Nextfiler ドロップ（#588）の `IDropTarget` |
| `virtual_data_object.rs` | クラウド／アーカイブ FS → 外部への遅延レンダリングドラッグ（#597。`virtual_data_object/collect.rs` にエントリ列の背景収集, #1521） |
| `clipboard.rs`（＋ `clipboard/`） | クリップボード連携（コピー/カット #872・貼り付け #873・仮想ファイル受け入れ #874・パス名テキスト #863） |

---

## 3. 表示モード（`ViewMode`）

| モード | 用途 | 幾何 |
| --- | --- | --- |
| `List` | コンテンツペインの詳細一覧 | ヘッダー（24px）＋複数列＋チェックボックス。行高 20px・アイコン 16px |
| `Tree` | 左ペインのツリー | ヘッダー無し・名前 1 列。1 階層 16px のインデント＋展開トグル。名前列幅はクライアント幅へ追従 |
| `Grid` | コンテンツペインの大アイコン／サムネイル表示（#535） | ヘッダー無し・列定義なし。セル寸法はアイコンサイズ段（下記）から導出・ラベルは 1 行で中間省略して拡張子を残す（#1554 / #1624） |

（数値はいずれも 96 DPI 基準の論理ピクセル。実値は DPI でスケールされます。）

- 幾何の切り替えは `Layouter` の `LayoutMode`（`Detail` / `Grid`）が担い、グリッドの 1 行あたり列数は `viewport_width / cell_width`（最低 1）で決まります。
- `set_view_mode()` が扱うのは **List ⇄ Grid だけ**です。`Tree` は左ペイン専用のため、引数が `Tree` の場合も現在モードが `Tree` の場合も何もしません。切替時は件数・選択・チェック・解決済みアイコン／サムネイルを保持し、スクロールは先頭へ戻します（幾何単位がモード間で異なり px 位置の保存が無意味なため）。
- サムネイル生成ゲート（`thumbnails_enabled`）と「状態」列の解決ゲートの ON/OFF、および再投入は**呼び出し側**（`ViewSettingsController::toggle_content_view_mode` / `set_display_ladder`）が行います。ビューは幾何と描画だけを切り替えます。
- 確定した表示モードは `ViewProperties.view_mode` へフォルダー単位で永続化されます（#478 経路）。config 上の安定文字列は `ViewMode::as_config_str` の `"details"` / `"grid"` で、`Tree` は対象外（`None`）です。

### アイコンサイズ段（#883）

グリッドの大きさは `IconSize` の 3 段で、セル寸法はサムネイル枠の一辺から導出します（枠のまわりの余白だけが定数）。

| 段 | config 文字列 | サムネイル枠 | セル幅 | セル高（既定フォント時） |
| --- | --- | --- | --- | --- |
| `Medium` | `"medium"` | 96px | 120px | 133px |
| `Large` | `"large"` | 144px | 168px | 181px |
| `ExtraLarge` | `"extra-large"` | 192px | 216px | 229px |

セル幅は #535 当時のハードコード値（`Medium` で 120px）と一致します。**セル高だけは 96 DPI 基準の定数を持ちません**（#1624）。内訳は「上余白 8 ＋ サムネイル枠 ＋ 間隔 4 ＋ ラベル 1 行 ＋ 下余白 6」で、ラベル 1 行は `GetTextMetrics` で実測した行高（`ViewState::label_line_height`）です。表の値はタイプランプの Body（`Segoe UI Variable Text` 14px・行高 19px）を 96 DPI で使った場合で、ユーザーがフォント（`Theme::font_family` / `font_size`）を変えれば行高ぶん伸縮します。

ラベル領域は段によらず 1 行で、枠だけが大きくなります。1 行なのは、折り返しても得が無いためです——`DT_WORDBREAK` が折るのは**空白と日本語だけ**で、`_`/`-`/`.`/キャメルで区切られた長い名前は折れずに横へはみ出します（実測）。名前列（#1470）と同じ「1 行＋拡張子を残す中間省略（#1554）」へ揃えることで、どの名前でも同じ規則になります。

> かつてはラベル領域を「2 行相当」として 34px 固定にしていました。これは #535 当時のフォント（`Segoe UI` 12px・行高 15px）の 2 行分で、タイプランプが Body 14px（行高 19px）になった時点で 2 行（38px）が入らなくなり、折り返す名前は 2 行目が枠の下端で縦に切り取られたまま描かれていました（#1624 で解消）。

「小アイコン」に当たる段はありません——詳細表示（`List`）が 16px アイコン＋1 行で Explorer の小アイコン相当を担っています。

- `set_icon_size(size)` は幾何を作り直し、**枠の一辺が変わるときサムネイル LRU を破棄して、破棄した安定 ID を返します**。旧サイズのビットマップを残すと、新サイズの生成が届くまで拡大表示されて滲みます。呼び出し側はその ID を解決層で未解決へ戻して再投入します（実際には `seed_role_items_for_pane` が `set_items` で解決状態ごと作り直すため、戻り値を使わない経路もあります）。
- スクロールは、**モードが変わるときだけ**先頭へ戻します。アイコンサイズだけ変わるときは上端に見えていた項目を上端に保ちます（Ctrl+ホイールは 1 段ごとにここを通るため、先頭へ戻すと拡大のたびに見ていた場所を失う）。
- 段は `ViewProperties.icon_size` へフォルダー単位で永続化されます（#478 経路）。未知の文字列は `IconSize::from_config_str` が `None` を返し、既定＝中サイズへ落ちます。
- `Ladder`（`Details` → `Grid(Medium)` → `Grid(Large)` → `Grid(ExtraLarge)`）は Ctrl+ホイールが辿る一直線の段で、表示モードとアイコンサイズを 1 本の順序へ畳んだものです。両端ではクランプします（巡回しません）。詳細段まで下げてもアイコンサイズは保持され、上げ直すと元の段へ戻ります。
- 表示メニューの「中/大/特大アイコン」は**ラジオ**（常にちょうど 1 つがチェック）で、#1266 の `Command::checked` 経路に乗ります。`CommandContext.icon_size` は 3 つの bool ではなく 1 つの値なので、同時に 2 つチェックが付く状態を型で作れません。表示モードとは独立なので、詳細表示中でも現在の段にチェックが付きます（＝次にグリッドにしたときのサイズ）。
- 入力は `WM_MOUSEWHEEL` の `MK_CONTROL` で分岐します。Ctrl 付きは**スクロールせず**段を 1 つ動かし、段が実際に動いたときだけ親へ `ILVN_ICON_SIZE_CHANGED` を送ります（両端では送りません）。Ctrl 無しは従来どおりスクロールします。ツリーモードは `Ladder::of` が `None` を返すため対象外です。

---

## 4. データモデル（`ItemModel`）

行データは行単位の `add_item` ではなく、[`ItemModel`](../../../../src/application/item_model.rs) を `set_model()` で渡してビューに所有させます（#480）。ビューはモデルから表示行を生成し、各行は **安定 ID（`source_id`）** を持ちます。差分更新や非同期解決で表示インデックスがずれても、安定 ID で正しい行へ反映できます（#548）。

`set_model()` は新規一覧の表示として、スクロールを先頭へ戻し、解決済みアイコン・セルテキスト・サムネイル・ソートのトグル基準・フィルターの選択バックアップ・hover / インフォチップをすべて破棄します。List / Grid モードでは先頭行へ選択とフォーカスを作り、Tree モードでは既定選択を作りません（無関係なルートが選択されて見えるのを避けるため）。

### ストリーミング列挙（#533）

巨大ディレクトリのスキャン途中で到着したバッチを `append_streaming_batch()` で到着順のまま末尾へ追記し、スクロール・選択を保持したまま件数だけ増やします（フラットモデル以外では no-op）。

初回バッチは `set_model()` でモデルを遷移先フォルダーへ差し替えるため、**同じタイミングで `roles_updater` も新しいモデルで seed し直します**（#1121）。`set_items` が遷移元フォルダーの in-flight ジョブをキャンセルし `resolved` をクリアするので、これを欠くと列挙完了まで解決層が遷移元を指したままになります（下の「解決を投入するタイミング」参照）。後続バッチは追記分だけを `insert_role_item` で足します。

### 差分更新（#548）

ファイル監視イベントを正規化した [`FileItem`] 単位の変更を `apply_diff(ListDiff)` で反映します。`ListDiff` の操作種別:

| 種別 | 内容 |
| --- | --- |
| `Insert(FileItem)` | ソート順を保って挿入 |
| `Remove(String)` | 名前で特定して削除 |
| `Update { name, item }` | 名前は不変、サイズ/更新日時のみ更新 |
| `Rename { old_name, item }` | `old_name` を新名/パスへ |

戻り値 `ListDiffApplied`（`old_pos` / `new_pos` / `source_id`）は、受信側が `roles_updater` を増分更新するために使います。

### 非同期アイコン解決

実アイコンは可視範囲に対する **ロール解決ジョブ**（`roles_updater`）で非同期に解決され、`AppMessage::RoleResolved` 受信時に `apply_resolved_icon(source_id, icon)` で 1 行へ反映されます。可視範囲は `viewport_range()` で取得します。

解決値は `IconRef { index, overlay }`（#898）で、`index` はイメージリストのアイコン索引、`overlay` はシェルのオーバーレイ索引（ショートカットの矢印・ジャンクション等。0 はオーバーレイ無し）です。renderer は `index` のアイコンを描いた上へ、`IImageList::GetOverlayImage` で引いたオーバーレイ画像を重ねます（詳細表示はアイコンと同じ枠、グリッドはサムネイル/大アイコンの左下）。

シェル API の制約として、**`SHGFI_OVERLAYINDEX` は `SHGFI_ICON` と併用しないとオーバーレイ索引を返しません**（`infrastructure/system_icon.rs` の `ICON_QUERY_FLAGS`）。副産物の `HICON` は取得直後に破棄します。

クラウドルート等の SVG リソースは `custom_icon_from_svg(res_id)` で専用イメージリストへ登録し、返る iIcon を `apply_resolved_icon` で行へ設定します。iIcon が `CUSTOM_ICON_BASE`（`1 << 24`）以上ならシステムイメージリストではなくこの専用リストを引きます。同一リソースはビュー内でキャッシュされ、再表示のたびにリストが成長することはありません（#656）。

なお、シェル由来のこのオーバーレイと、`RowDecorator` が `ItemRoles::overlays` へ積むアプリ独自の隅バッジ（#887 の拡張基盤、状態オーバーレイ #479 が載る予定）は**別の表示口**で、同時に描かれます。

### サムネイル解決（#534 / #535）

グリッド表示ではアイコンの代わりにサムネイルを解決し、`apply_resolved_thumbnail(source_id, thumb)` でビュー側の LRU キャッシュ（`ThumbnailCache`・既定 256 枚）へ格納します。`HBITMAP` の所有権はキャッシュが持ち、容量超過・`set_model`・ビュー破棄で退避され、`Box<dyn ThumbBitmap>` の drop が `DeleteObject` します。

このメソッドは**容量超過で退避された安定 ID の一覧を返す**のが要点です。呼び出し側はそれを解決層の `resolved` から外し、再び可視になったときに再投入できるようにします。返り値を捨てると、退避された行はサムネイル無しのまま二度と再解決されません。`ThumbnailCache::clear()` も同じ理由で破棄したキーを返します（アイコンサイズ変更の経路で使う、#883）。

**要求サイズはキャッシュのキーではありません。** キャッシュは常に「今の段のサイズで生成したもの」だけを保持し、段が変わったら全件破棄します（`set_icon_size`）。サイズ別に持つと、旧サイズのビットマップが LRU を占め続けます。**DPI が変わったときも同じ理由で破棄します**（`apply_theme`）——実ピクセルが変わるので、旧 DPI のビットマップは新しい枠に対して小さすぎます。再投入は呼び出し側（`LayoutController::apply_theme_all`）が DPI の変化を見て再 seed します。

**完了通知はジョブ ID で照合します。** `RoleResolvedPayload.job_id` が in-flight のジョブと一致した結果だけを `mark_resolved` が受け入れます。`(view_id, index, kind)` だけで判定すると、取り消したジョブが「取り消し確認の通過後・通知の送信前」で止まっていた場合に、同じキーで投入し直した新ジョブのエントリを食い潰します（古い値が適用され、後から届く本物の結果は in-flight が消えているため stale として捨てられる）。サイズ変更は同じキーを cancel 直後に再投入するため、この窓に最も入りやすい経路です。
要求サイズ自体は `RoleItem.thumb_size`（DPI 換算後の実ピクセル）として **1 件ごとに**解決層へ渡します。リゾルバ（`Arc<dyn RoleResolver>`）はビュー間で共有されているため、そちらにサイズを持たせると 2 ペインが別サイズのときワーカースレッド側で取り違えます。`0` 以下は未指定で、`ThumbnailResolver` の既定サイズ（96px）へ落ちます（ツリーのアイコン解決など段を持たない呼び出し元）。

### アイコン以外のロール解決（#1105）

ロール解決に載るのはアイコンだけではありません。1 アイテム単位の I/O が要る**列の値**も同じ経路で解決し、結果は `apply_resolved_cell_text(source_id, column, text)` でビュー側の `cell_overrides`（安定 ID × 列）へ格納されます。renderer は `effective_cell_text()` でこのサイドテーブルを**どの列でも先に見ます**。値が無いときだけ、`ColumnDef.resolved_role` が `Some` の列は空セル、`None` の列は `ItemRoles` から引きます。実例は「状態」列（クラウド同期状態、#1105）と、サイズ列に載るフォルダーサイズ計算の結果（#39）です。後者は行データが常に ` <dir>` なので、行データ優先のままでは出す先がありません。

ロール種別ごとに**ビュー単位の投入ゲート**があり、必要なビューでだけ投入します。`Icon` は常時、`Thumbnail` はグリッド表示のビューだけ（#534）、`SyncStatus` は詳細表示で「状態」列が可視のビューだけ（#1105）。ゲートはナビ完了・**ストリーミング列挙の初回バッチ**・列トグル・表示モード切替の 4 経路で追随させます。初回バッチを忘れると、旧フォルダーのゲートが列挙完了まで残ります。

### 解決を投入するタイミング（#1116 / #1121）

投入範囲は `viewport_range()`（＋前後 `DEFAULT_VIEWPORT_BUFFER` = 10 件）です。この範囲は次の経路でしか更新されません。

| 可視範囲が変わる操作 | 投入する場所 |
| --- | --- |
| ユーザーのスクロール（ホイール／スクロールバー／D&D 自動スクロール）・リサイズ・ビュー内のキー移動（矢印・PageUp/Down・End）・クリック | ビューが親へ送る `ILVN_VIEWPORT_CHANGED` → `RolesController::update_roles_viewport_for_active_tab` |
| 列挙完了・フィルター・ソート・表示設定の変更 | `RolesController::seed_roles_updater_for_pane`（再 seed。スクロール後の `viewport_range()` を読む） |
| ストリーミング列挙の**初回**バッチ（`handle_list_dir_partial`） | `RolesController::seed_role_items_for_pane`（再 seed。表示設定は partial 側が適用済みなので、そこを含まない seed だけを呼ぶ） |
| ストリーミング列挙の**後続**バッチ | `RolesController::append_role_items_for_pane`（追記分を登録して投入。全件 seed し直すと解決済みの行まで取り消して再投入することになる） |
| コントローラからの `ensure_visible`（プログラム的スクロール） | **駆動側が明示的に** `update_roles_viewport_for_active_tab` を呼ぶ |

`ensure_visible` は親へ `ILVN_VIEWPORT_CHANGED` を**送りません**。コントローラが `&mut WindowState` を保持したまま呼ぶ経路があり、`SendMessage` で親ハンドラへ入ると `WindowState` の再借用になるためです。したがってインクリメンタルサーチのジャンプ・新規作成物へのカーソル移動・`Space` の送りなど、プログラム的にスクロールする経路は**駆動側で投入する責務を負います**。呼ばないと、現れた行はユーザーが手でスクロールするまで仮アイコン（グリッドでは空白のサムネイル枠）のまま残ります。

ストリーミング初回バッチの選択復帰（#1049）は例外的に明示呼び出しが不要です。その `ensure_visible` より**後で**上表の再 seed が走り、スクロール後の `viewport_range()` を読むためです。

解決層をモデルと同時に揃えることが要点です。`roles_updater` の items / in-flight / resolved を差し替えるのは `set_items`（＝再 seed）だけなので、モデルだけ差し替えて解決層を放置すると、`view_id` はタブ固有で不変なため旧フォルダーの解決結果が `mark_resolved` を通り、**安定 ID の一致する新しいモデルの無関係な行へ旧フォルダーのアイコンが載ります**。同時に、旧フォルダーで解決済みだった安定 ID は「解決済み」と見なされて投入が抑止され、遷移先では仮アイコンのまま固定されます（#1121）。

---

## 5. 列定義

列は固定スキーマではなく、レジストリ `columns.rs`（#887）を単一の真実源として構成されます（ヘッダーは `update_column_headers()` で更新）。組み込み列:

| 列 | 既定表示 | ソート | 説明 |
| --- | --- | --- | --- |
| 名前 | ✅（必須） | ✅ | ファイル・フォルダー名（アイコン付き）。外せません |
| サイズ | ✅ | ✅ | ファイルサイズ（右寄せ） |
| 種類 | ✅ | ✅ | ファイルの種類 |
| 更新日時 | ✅ | ✅ | 最終更新日時 |
| 状態 | — | — | クラウド同期状態（#1105）。既定非表示で、ヘッダー右クリックから出します |
| 場所 | — | — | 検索結果（`search://`）でのみ自動で現れる別軸（#653）。可視カラム設定の対象外 |

表示する列はヘッダー右クリックのメニューで切り替え、フォルダー単位で `ViewProperties.visible_columns` へ永続化されます（#836）。列順は常に上表の正準順です。
**トグル可否と既定表示は別軸**で、「状態」列はメニューに並ぶが既定では出ません（値の解決に 1 アイテムごとのシェル I/O を伴うため）。列の追加手順は [columns_and_roles.md](../../development/columns_and_roles.md) を参照。

「名前」列を外せないのは 2 段で担保されています。ビュー側の `normalize_visible_columns()` が集合に含まれなくても必ず Name を先頭へ入れ直し、`ViewSettingsController::toggle_column()` も Name なら即 return します。ヘッダーメニューでは「チェック済みかつ無効」で提示されます。

### 列幅（#834）

列右端から 5px 以内をドラッグすると列幅を変更でき（下限 40px）、確定時に親へ `ILVN_COLUMN_RESIZED` を送ります。親は `take_pending_column_widths()` で列幅マップ（列 config キー → **96 DPI 論理 px**）を引き取り、`ViewProperties.column_widths` へ保存します。

ビュー側は上書き値を `ColumnState.widths` に保持し、列を作り直す全経路（可視カラム切替・表示モード切替・DPI 変更・テーマ再適用）で `apply_width_overrides()` が現在の DPI へ換算して再適用します。したがって幅はモード切替や DPI 変更をまたいで維持されます。「場所」列は検索専用の別軸のため、保存も復元もしません。

### グループ表示（#880）

詳細（`List`）表示とグリッド（`Grid`）表示（#1291）で、名前（頭文字）/ 種類 / 更新日時 / サイズ帯でグループ見出しを挟めます。基準は表示メニューの 5 項目（「グループ化しない」を含むラジオ）で切り替え、フォルダー単位で `ViewProperties.group_role` へ永続化されます（#478 経路）。

設計は 2 段に分かれます。

- **折りたたみはモデル側で可視 index から項目を落とす。** `FileItemModel` は `order` → 即時フィルター → グループのバケット安定分配 という射影で `view` を作り、畳んだグループの項目をそこから外します。可視 index 空間に「隠れた index」が現れないので、選択・チェック・キーボード移動・矩形選択・インクリメンタルサーチ・ステータスバーの件数といった index を扱う消費側は**一切変更が要りません**。
- **見出しはビュー（`Layouter`）だけが知る追加行。** `GroupLayout` が可視 index ↔ 行番号の写像を持ち、`row_rect` / `hit_test` / `visible_range` / `indices_in_rect` / `offset_to_reveal` / `content_height` は今までどおり**モデルの可視 index 空間**で話します。見出し行を指すヒットテストは `hit_test` では `None`、`hit_test_group_header` で拾えます。

グリッドの幾何だけは別立てです（`layouter/grid_groups.rs`）。詳細表示は「1 行 = 1 アイテム、見出しも 1 行」の等高モデルなので行番号 → y が一次式で済みますが、グリッドは 1 セル行に `列数` 件が載り、見出し帯の高さもセル高と違うため一次式が成立しません。そこで「先頭の非グループブロック（`..`）→ グループごとに『見出し帯 + `ceil(件数 / 列数)` セル行』」を積んだ**ブロック列**を前計算し、上端 y を持たせます。列数・セル寸法・グループ構成が変わる `Layouter` の setter は必ずこの前計算を組み直します（組み直しを落とすと、リサイズ直後だけ古い列数のブロックが残って当たり判定がずれます）。

`GroupLayout` はグリッドでも保持され、そこでの役割は**読み上げ順**（見出しとアイテムを 1 列に並べた順）です。支援技術へ公開する木の形は両モードで同じで、違うのは画面上の配置だけです。

並び順の規約:

- **ソート本体（`key_cmp` / `order`）には触りません。** グループ化は整列済みの表示順を安定に再分配する後段の射影なので、グループ内の並びは現在のソートのまま残ります。`order` の「現在のソートロールで整列済み」という不変条件には差分挿入の二分探索（#538）と背景ソート（#540）が依存しています。
- **`..`（`ParentDir`）はどのグループにも属さず**、可視 index 0 の単独行として先頭に残ります。`..` をチェック対象から外す規約（`controller::is_protected`）が「表示 index 0 かつ名前が `..`」で判定しているためです。
- バケット順は**昇順で定義し、降順ソートではグループの並びごと反転**します。しないと「見出しは A→Z なのに中身は Z→A」という非単調な並びになります。
- 日時バケットの基準時刻は射影を作るたびに **1 回だけ**捕まえて全件へ渡します。1 件ずつ現在時刻を取ると、真夜中をまたいだ瞬間に同じ再構築の中で「今日」と「昨日」へ分かれます。
- グループキーは**ロケール非依存**（並び順の番号＋小文字テキスト）で、表示ラベルだけがロケール依存です。折りたたみはキーで同定するので、言語を切り替えても畳んだままになります。

実装上の注意:

- 件数とグループ行構成は `sync_model_layout()` で**必ず同時に**同期します。件数だけ更新して行構成を入れ忘れると、見出し行のぶんだけ行がずれ「クリックした行と選択される行が 1 つずれる」形で表面化します。
- 見出しのクリック処理はラバーバンド（#838）の開始判定より**前**に置きます。見出し行は「行の無い余白」ではないため、後ろに置くと見出しからのドラッグで矩形選択が始まります。
- 見出しの当たり判定は **x を見ません**。見出しはクライアント幅いっぱいに描くので、列の合計幅より右の余白をクリックしても折りたたみが効きます。
- 0 件プレースホルダー（#897）の件数は**畳んだぶんを含む総件数**で数えます。可視件数だと、全グループを畳んだ瞬間に「このフォルダーは空です」が出ます。
- 折りたたみ状態は保存しません。ウォッチャーの差分更新をまたいでは保たれますが、`F5` 更新やフォルダーの開き直しで全展開に戻ります。

#### キーボードと支援技術（#1292）

詳細表示のグループ表示中は **←** で「フォーカス行が属するグループ」を畳み、**→** で畳んだグループを展開できます。畳むとフォーカスは**見出しへ移り**（1px の枠で示します）、そこから **→** / **Enter** / **Space** で展開、**↑** / **↓** で隣のアイテム行へ抜けます。

**グリッドでは ← が水平移動なので奪えません**（#1291）。代わりに**見出しが上下移動の停留点**になります。↑ でブロックの先頭セル行から自分の見出しへ乗り、↓ でブロックの末尾セル行から次のグループの見出しへ乗ります。見出しに乗った後の ← / → / Enter / Space は詳細表示と共通です。

**見出しの上でも上下はグリッドの幾何で解きます。** 可視 index 空間の算術（詳細表示の規則）へ落とすと、畳んだグループの見出しから ↓ を押したときに**次の見出しを飛ばして**その先のセルへ移り、さらに**全グループを畳むと可視アイテムが尽きて 1 つ目の見出しから先へ進めなくなります**。畳んだグループの ↓ は次のグループの見出しへ、展開中のグループの ↓ は自分の先頭セルへ、↑ は直前のブロックの末尾アイテム（そのブロックも畳んでいればその見出し）へ向かいます。

**Shift での範囲拡張中は見出しを踏みません**——選択できない要素で止まると「Shift+↓ を押し続けても選択が伸びない」になるためです。見出しにフォーカスがある状態で Shift+↑ / Shift+↓ を押した場合も、単独選択へ落とさず**アンカーを保ったまま**跨いだ先のアイテムまで範囲を伸ばします（この扱いは詳細表示でも同じです）。PageUp / PageDown も同じ理由で見出しを跨ぎます（1 画面ぶん飛ぶ操作の途中でグループの切れ目に引っかかると、押した回数と進んだ量が対応しなくなります）。

- **見出しにフォーカスがある状態が要る**のは往復させるためです。畳んだ瞬間にその行は可視 index から消えて `SelectionManager::current()` が `None` になるので、これが無いと「← で畳めても → で戻せない」片道になります。
- 見出しのフォーカスは `ViewState::focus_group` がビュー内だけで持ちます。`SelectionManager` は無改修で、可視 index 空間の規約（上記 2 段の設計）も変わりません。読み出しは `group_focus::focused` を通し、現在のグループ数と幾何で検証して範囲外を落とします（並べ替えやグループ基準の変更のたびに入口ごとのクリアを撒かずに済ませるため）。
- **見出しフォーカスへ入れるのはキーボードだけ**です。マウスを押した時点で必ず外れ、#880 のマウス挙動は変わりません。
- 支援技術（MSAA / UIA）へは見出しを**行の兄弟**として公開し、名前（ラベルと件数）・展開状態・折りたたみ/展開の実行を出します。詳細は `docs/dev/development/accessibility.md`。

---

## 6. 選択の二系統

`ListViewOperation` は 2 種類の「選択」を区別します。

| 系統 | 意味 | 主なメソッド |
| --- | --- | --- |
| ハイライト選択／フォーカス | カーソル位置・反転表示 | `set_selected_item` / `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` / `clear_all_selection_and_focus` |
| チェック集合 | ファイル操作の対象 | `is_selected`（チェック判定）/ `toggle_selection` / `select_all` / `has_any_checked` |

`..`（親フォルダー・表示順 0）は **チェック対象から除外**されます（`controller.rs` の `is_protected`）。

### 一括マーク

チェック集合はパターンや比較結果でまとめて操作できます。

| メソッド | 機能 |
| --- | --- |
| `mark_by_pattern(pattern)` | パターン該当行をまとめてチェック（既存のチェックは保持, #860） |
| `toggle_mark_by_pattern(pattern)` | 該当行が全てチェック済みなら解除、そうでなければ付与（#860） |
| `invert_checks()` | `..` を除く全行のチェックを反転（#860） |
| `mark_by_compare(other, criteria)` | 逆ペインの索引と突き合わせて該当行をチェック（#861） |

照合規則は即時フィルター（#642）と共通の `NameMatcher` です。

### 矩形（ラバーバンド）選択（#838）

List / Grid の**行が無い余白**で左ボタンを押してドラッグすると選択矩形が伸び、交差した項目が選択されます（詳細表示では列幅より右の余白も開始点になります）。ツリーは単独選択のビューなので対象外です。

- 内部 D&D との切り分けは**押下位置**です。行の上なら D&D、余白ならラバーバンド。どちらも `DragDetect` で閾値超えを待つため、閾値未満で離した場合は従来どおり余白クリック（選択とチェックの全解除）になります。
- 無修飾は矩形の内容で**置き換え**、`Ctrl` 併用はドラッグ開始時点の選択への**加算**です。矩形は移動のたびに「開始時点 + 現在の矩形」で作り直すため、矩形を縮めて外れた行は開始時点の状態へ戻ります。
- **チェック（ファイル操作の対象）も連動**します。Shift / Ctrl クリック（#600）と同じ規約で、連動させないと矩形で囲んだ行が選択表示されているのにコピー・削除の対象にならないためです。`..` は連動でもチェックしません。
- 交差判定は `Layouter::indices_in_rect`。**詳細表示は y 方向だけ**で判定し（行は横一杯を占める見た目のため）、グリッドはセル矩形との交差です。
- ドラッグの起点は**コンテンツ座標**で保持するため、端ホバーの自動スクロール（D&D と同じ `AUTOSCROLL_TIMER_ID` を共有。同時には起きません）で内容が動いても掴んだ位置は項目に対して固定されます。ビュー外へ引っ張ったままでもスクロールは続きます。
- `Esc` とキャプチャ喪失で中断し、開始時点の選択・チェック・フォーカス・アンカーへ戻します（`SelectionManager::snapshot` / `restore`）。`Esc` を実際に解決するのは**キーフィルター側**（`keyboard::navigation`）で、進行中はプロセスグローバルの `is_rubber_band_in_progress()` を見て**終了確認を出さずに**キャプチャを解放します（内部 D&D の `is_drag_in_progress()` と同じ仕組み）。フィルターはビューの `WM_KEYDOWN` より前に走るため、ビュー内の `Esc` 分岐だけでは終了確認を止められません。
- **ドラッグ中に一覧の並びが変わったら矩形を打ち切ります**（現在の選択はそのまま残す）。写しが持つのは表示 index なので、行の挿入・削除・並べ替え（監視の差分適用・一覧の差し替え・ソート）が起きると別の項目を指すためです。live selection のほうは安定 ID で再マップされるので触りません。検出は `SelectionManager::structure_epoch`（#802）で、構造を変える側に「ラバーバンドを覚える」責務を持たせずに済みます。
- 初回の矩形は押下点ではなく **`DragDetect` から戻った時点のカーソル位置**で作り、確定時にも離した座標を反映します。`DragDetect` は閾値を越えるまで待ってから戻るため、押下点のままだと閾値超え直後に離されたケース（追従の `WM_MOUSEMOVE` が 1 度も来ない）で横切った行を取りこぼします。

### 選択サマリ（#680）

`selection_summary()` はステータスバー向けに「件数 / ファイルのみのサイズ合計 / ファイルを含むか」を返します。選択変更のたびに呼ばれるため、`SelectionManager::epoch`（選択集合への書き込みで進むカウンタ）をキーにキャッシュし、フォーカスが動いただけの通知では再集計しません。集計は `FileItem` を複製せずモデル上で行い、走査量は選択件数に留めます（一覧の総件数に依存させない）。

---

## 7. 親への通知（`ILVN_*`）

ネイティブ ListView / TreeView の `LVN_*` / `TVN_*` / `NM_*` に代わり、ビューは `WM_NOTIFY` へ独自コードを載せて親へ送ります。システムの `NM_*` / `LVN_*` は `0xFFFFFE00` 以上のため、低位の独自値（`0x1B00` 台）と衝突しません。親は `NMHDR.code` で分岐し、`NMHDR.idFrom` で送信元ペインを識別します。

下表の「処理するハンドラ」は**受け側がどちらで分岐を持つか**であり、送出側の表示モードとは一致しません（後述）。

| コード | 意味 | 処理するハンドラ |
| --- | --- | --- |
| `ILVN_SCROLL_BEGIN` | スクロール開始。新規ロール解決の投入を止める | list |
| `ILVN_SCROLL_END` | スクロール停止（最終操作から 120ms）。現在の可視範囲で再投入 | list |
| `ILVN_VIEWPORT_CHANGED` | 可視範囲の変化（スクロール中・リサイズ）。`update_viewport` する | list / tree |
| `ILVN_EXPAND_NEEDED` | ツリーで展開されたが子が未ロード。`take_pending_expand` で引き取る | tree |
| `ILVN_GOT_FOCUS` | このビューがフォーカスを得た。アクティブペインを切り替える | list / tree |
| `ILVN_ITEM_ACTIVATED` | フォーカス行の活性化（ダブルクリック / Enter）。進入・実行へ | list |
| `ILVN_BACKSPACE` | Backspace。検索中はクエリ末尾を削り、それ以外は親フォルダーへ | list / tree |
| `ILVN_TREE_SELECTION_CHANGED` | ツリーの選択ノードがユーザー操作で変わった（プログラム的 `select_node` では送らない） | tree |
| `ILVN_TREE_EXPANSION_CHANGED` | ツリーの展開/折りたたみがユーザー操作で変わった。監視の追従に使う（#537） | tree |
| `ILVN_DROP` | 内部 D&D のドロップ確定。`take_pending_drop` で引き取る（#587） | list / tree |
| `ILVN_HEADER_CLICK` | 列ヘッダークリックのソート要求。`take_pending_sort` で引き取る（#540） | list |
| `ILVN_COMMAND_TARGET_CHANGED` | コマンドの操作対象が変わった（#677）。可否・ステータス・プレビューを追随 | list |
| `ILVN_COLUMN_RESIZED` | 列幅の変更確定。`take_pending_column_widths` で引き取る（#834） | list |
| `ILVN_ICON_SIZE_CHANGED` | Ctrl+ホイールでの表示段の変更確定。`take_pending_icon_size` で引き取る（#883） | list |
| `ILVN_RENAME_COMMIT` | インラインリネームの確定。`take_pending_rename(_node)` で引き取る（#899 / #1050） | list / tree |
| `ILVN_SPRING_NAVIGATE` | ドラッグ滞留によるフォルダー進入。`take_pending_spring` で引き取る（#902） | list |

受け側は `listview_notify_handler.rs`（12 コード）と `treeview_notify_handler.rs`（8 コード）に分かれ、`ILVN_VIEWPORT_CHANGED` など両方が分岐を持つコードは送信元 ID で振り分けられます。

**送出は表示モードで分かれていません。** ビューは 3 モード共通の `wnd_proc` を持ち、送出側にモードガードがあるのは一部だけです。結果として、ツリーモードのビューが送るが `treeview_notify_handler.rs` に分岐が無く素通りするコードが 3 つあります。

| コード | ツリーからも送る理由 | 素通りしてよい理由 |
| --- | --- | --- |
| `ILVN_SCROLL_BEGIN` / `ILVN_SCROLL_END` | `WM_VSCROLL` / `WM_MOUSEWHEEL` の `on_scroll_activity` にモードガードが無い | ツリーのロール解決は pause/resume せず `ILVN_VIEWPORT_CHANGED` だけで追随する |
| `ILVN_COMMAND_TARGET_CHANGED` | `wnd_proc` が `dispatch` の後に**毎メッセージ** `notify_command_target_if_changed` を呼ぶ。ツリーのクリック・矢印キーでも `SelectionManager` の要約が変わる | コマンド可否・ステータス・プレビューはコンテンツペインの選択で決まる |
| `ILVN_ITEM_ACTIVATED` | `WM_KEYDOWN` の `VK_RETURN` 経路にモードガードが無い（`WM_LBUTTONDBLCLK` 側だけが `List` / `Grid` に絞っている） | ツリーの進入はノード選択（`ILVN_TREE_SELECTION_CHANGED`）が担う |

`ILVN_HEADER_CLICK` / `ILVN_COLUMN_RESIZED` はツリーではヘッダー高が 0 で当たり判定が成立しないため、実際には送られません。

`ILVN_COMMAND_TARGET_CHANGED` は「選択が変わるたび」ではなく「操作対象の要約が変わったとき」だけ送ります。要約（`CommandTargetSummary`）はチェックの有無・フォーカスの有無・一覧の空否・フォーカス行・ハイライト選択件数の 5 値で、毎メッセージ後に `ViewState` から導出して前回と比べます。送出側が状態を覚えないため、**同じ一覧の中で**選択を変える経路が増えても通知漏れは起きません。10 万件を選択しても比較は O(1) です。

**要約は「どの一覧か」を持ちません（#1569）。** フォーカス行は表示 index なので、`IDM_NAV_UP` のように移動前後でカーソルの index が一致するフォルダー移動では要約が変わらず、通知が 1 度も飛びません。比較は `wnd_proc` の出口 1 箇所で行われ、`set_model`（カーソルを 0 へ）→ 選択の復帰はどちらもビュー外からの直接呼び出しなので、その間にウィンドウメッセージは走らない＝**中間状態は観測されず、最終状態が一致すれば通知は起きない**、という形です。したがって**一覧の差し替えに追随したい相手は、この通知に頼らず移動の確定点から更新する**必要があります（プレビューは `DirectoryListingController` の `apply_items_to_pane` とストリーミング初回バッチから `PreviewController::update_for_selection` を呼び、出すものが変わったときだけ描き直します）。

ビュー間の私的メッセージ（`WM_USER` 域）もあります。`ILVM_DRAG_OVER` / `ILVM_DRAG_LEAVE` は内部・外部 D&D 共通のドロップ先ハイライト駆動に、`ILVM_INLINE_FINISH` はインラインリネームの `EDIT` を自身のメッセージハンドラ内で破棄しないための緩衝に使います。

---

## 8. 操作と対話

### ソート（#540）

列ヘッダーのクリックで `(SortRole, descending)` を確定し `ILVN_HEADER_CLICK` を送ります。親は件数で経路を選びます。

- **50,000 件未満**: `set_sort()` で同期ソート。
- **50,000 件以上**: `sort_snapshot()` でキーと表示順のスナップショットを取り `SortJob`（Concurrent レーン）へ投入し、完了通知で `apply_sorted_order()` を適用します。スナップショットを取れない（非フラットモデル）／`JobManager` 不在なら同期へフォールバックします。再クリックで進行中のジョブはキャンセルされます。

背景ソートは完了までモデルの sort 状態を更新しないため、昇順/降順のトグル判定は**モデルではなくビューが保持する最後の要求値**（`SortRequest.requested`）を基準にします。これを怠ると、完了前の再クリックで向きが正しく切り替わりません。基準は `set_model()`（新規一覧）でリセットされます。

いずれの経路も選択・チェック・フォーカス・アンカーを**安定 ID で再マップ**し、スクロール offset を保ちます（`reorder_with_selection`）。ソート対象外の列（場所・状態）はヘッダーをクリックしても要求を出しません。

### 自然順ソート（#1357）

名前の比較は**連番を数値として**行い、`img1 / img2 / img10` の順に並べます（既定 ON。Explorer が `StrCmpLogicalW` による自然順を既定にしているのに合わせています）。設定は `[sort] natural`（[configuration.md](../operations/configuration.md) 参照）で、設定ダイアログの「一般 › 表示」から切り替えます。off にすると `img1 / img10 / img2` の素の辞書順へ戻ります。

規則は [`application::name_sort`](../../../../src/application/name_sort.rs) が持ちます。

| 場面 | 並び |
| --- | --- |
| 数字ラン同士 | 数値として比較（`2 < 10`） |
| 数値が等しい | 先行ゼロが多い方が先（`001 < 01 < 1`） |
| 数字ランと非数字 | 数字が `'0'..='9'` の序数帯を占めるものとして比較（`a! < a1 < ab`） |
| 大文字小文字 | 従来どおり区別しない |
| 全角数字・漢数字 | 数字として扱わない（普通の文字） |

`StrCmpLogicalW` を比較のたびに呼ぶことはしません。100 万件のソートは 2000 万回規模の比較になり、#540 が事前計算済みキーで削ったコストを丸ごと失うためです。代わりに**バイト列の辞書順が自然順に一致する照合キー**を 1 アイテムにつき 1 回だけ作り（`SortKey.name_natural`）、比較そのものは `memcmp` 相当に保ちます。数字ランだけが違う名前同士では実 API と一致することを、`StrCmpLogicalW` を参照実装にしたテストで担保しています。

**非数字部分の順序は Explorer と一致しません。** `StrCmpLogicalW` は数字以外を Windows の言語的照合で比べる（`file1 < file-1`、全角 `１０ < a`）のに対し、NextFiler の名前比較は #1357 の前後を通じてコードポイント順です。#1357 が変えるのは数字ランの扱いだけで、ここを合わせるのは全ロケール照合の導入という別の話になります。

有効/無効は**プロセス全体で 1 つ**のフラグに持ちます。列挙ワーカーの `sort_in_display_order` と UI スレッドのモデル構築が別々にフラグを受け取ると、食い違ったときに差分挿入の二分探索の前提（`order` が現在の比較関数で整列済み）が静かに壊れるためです。個々のモデルは**構築時のモード**を保持し続けるので、設定変更の反映は `set_natural_sort()`（一覧・ツリーの両方に効く）で明示的に行います。off のときは照合キーを作らないため、並びもキーのメモリ量も #1357 以前と完全に一致します。

### 即時フィルター（#642）

`set_filter(query)` で非該当行を隠します。並べ替えと違い項目が「隠れる」ため、選択は表示 index の再マップだけでは保てません。フィルター中は「フィルターが無いものとした全選択」を安定 ID で `filter_sel_backup` に保ち、解除時に全件へ復元します。バックアップは「前回バックアップのうち現在不可視のもの」＋「現在の可視選択」の和で更新するため、隠れた選択の保持・フィルター中の新規選択・可視項目の選択解除がすべて両立します。

`filter_active()` と `total_item_count()`（`..` を除くフィルター無視の全件数）はステータスバーの「N / M」表示に使います。`filter_active()` は「上へ」を 2 段階にするか（#1442、設定 `[filter] clear_on_go_up`）の判定でも読みます——**行が隠れているか**で決めるので、`/` を押しただけで照合語が空の状態は対象外です。フィルター 0 件のプレースホルダーは、コントローラーからの通知ではなくモデルの `is_filtered()` からビュー側で導出します。

### インラインリネーム（#899 / #1050）

`begin_inline_rename(index)`（ツリーは `begin_inline_rename_node(node)`）で名前セルの矩形へ `EDIT` を重ね、拡張子を除く basename を選択した状態でフォーカスを移します。開始できなければ `false` を返し、呼び出し側は従来のリネームダイアログへフォールバックします。確定時に `ILVN_RENAME_COMMIT` を送り、親は `take_pending_rename()` で `(表示 index, 新しい名前)` を引き取って既存の改名ジョブ経路（Undo 登録込み）へ流します。無変更・空入力・`Esc` では送りません。

ツリーは表示 index ではなく**安定なノードハンドル**で返します（`take_pending_rename_node()`）。編集中の差分適用・遅延ロードで表示順が動くためです。**改名してよいノードかの判断は呼び出し側の責務**で、ビューは FS もセクション構成も知りません。

編集中の表示 index が別項目を指す恐れのある操作——`set_model` / `apply_diff` / ソート / フィルター / 表示モード切替 / `apply_theme`——は、いずれも先に編集を畳みます。

### ドラッグ＆ドロップ

| 方向 | 実装 | 備考 |
| --- | --- | --- |
| ビュー間（リスト ⇄ ツリー・ペイン間） | `item_list_view/dnd.rs`（#587） | 修飾キーで `DropEffectKind` を決め、`take_pending_drop()` で `PendingDrop`（宛先ビュー・座標・操作種別）を引き渡す |
| Nextfiler → 外部（ローカル） | `drag_source.rs`（#589 / #590） | シェル製 `IDataObject` を `SHDoDragDrop` へ。OS 標準のドラッグ画像が出る |
| Nextfiler → 外部（クラウド／アーカイブ） | `virtual_data_object.rs`（#597 / #1521） | 遅延レンダリング。ドロップ先が要求した瞬間に `open_read` で供給。**渡す項目の一覧（フォルダーなら配下の再帰列挙）も背景スレッドで用意**し、記述子を要求したドロップ先のスレッドが待ち合わせる（ドラッグ開始で UI スレッドを止めない） |
| 外部 → Nextfiler | `external_drop_target.rs`（#588） | `RegisterDragDrop` で各ビューへ登録。内部 D&D と同じ `evaluate_drop` → `submit_transfer` に合流 |

`DropEffectKind::Default`（修飾なし）は宛先解決後に親が「同一ボリュームなら move・別ボリュームなら copy」へ確定します。`Ctrl+Shift`（`Link`）はローカル宛先限定です。ドラッグ中はビュー端ホバーでの自動スクロール（80ms 間隔）が働きます（#590）。

ドロップ先の判定は `folder_index_at(x, y)`（リスト）／`node_at(x, y)`（ツリー）で、ファイル行と余白はどちらも「現在ディレクトリへのドロップ」＝ `None` です。

可否判定（カーソル表示・`drop_effect_at`）と実際の投入（`handle_internal_drop`）は**同じソース FS**を見ます（#1252）。導出は `transfer_source_fs` に一本化されていて、`pinned://` 一覧のローカルピンは共有ローカル FS へ付け替え（#657。セクション疑似 FS は読み取り専用なので、そのままでは move もショートカット作成もできません）、クラウドピンを含む場合は「転送元にできない」＝ copy も含めて不可になります。片方だけが別の FS を見ると、禁止カーソルのまま移動が走る／許可カーソルを出した後に無反応、のどちらかになります。

#### スプリングローディング（#590 / #902）

ドラッグしたままフォルダー上に 700ms 留まると、ドロップせずにその中へ入れます。対象はモードで排他に決まり、ツリー（#590）は**折り畳み中のノードを展開**、List / Grid（#902）は**そのフォルダーへ画面遷移**します。判定は `dnd.rs` の純関数 `spring_target_for(mode, armed, index, roles)` に一本化されていて、ヒットテストの結果を渡すだけの薄いラッパがビュー側にあります。

- 候補が変わるたびタイマーを張り直し、フォルダーから外れたら `KillTimer` します。自動スクロール中もカーソル直下へ候補を追従させます。
- リストは `..` も遷移対象です。含めないとスプリングで潜る一方になり、ドラッグを中止せずに戻る手段がなくなります（ツリーは親ノードが見えているのでこの穴がありません）。
- 展開したノードの自動クローズは行いません。
- **遷移の発火後は、遷移先の一覧が届く（`set_model`）まで再武装しません。** 遷移は列挙ジョブなので非同期で、このガードが無いと遷移前の古い一覧の上で連続発火します。ビューから離脱（`ILVM_DRAG_LEAVE`）したときも再武装を戻します。
- 疑似ルートの合成リスティング（`cloud://` / `pinned://` / `onedrive-root://` / `sharepoint-*`）と検索結果では遷移しません。前者は未ログインサービスのログイン確認（モーダル）へ落ちる経路があり、ドラッグ中にモーダルを出すと操作が詰まります。判定は活性化（ダブルクリック / Enter）と共有の `synthetic_listing()` です。
- 遷移では**アクティブペインを切り替えません**。選択由来ソースのドラッグ（#597 の仮想ドラッグ・手動内部 D&D）はドロップ時にアクティブペインの選択をソースとして読むためです。同じ理由で、遷移の直前に `FileOperationController::freeze_drag_source` がソース一式（対象・ソース FS・ルート含有・Undo 戻し先）を凍結し、`drop_effect_at` / `handle_internal_drop` はそちらを優先して読みます。凍結はドラッグ開始時に必ず捨てるのでドラッグ境界を跨ぎません。`CF_HDROP` 由来のドラッグ（ローカル・外部）はドラッグ開始時点でソースが確定しているため凍結を読みません。

### シェルコンテキストメニュー（#797）

ローカル（SMB/UNC 含む）選択項目に対し、シェルの `IContextMenu`（「プログラムから開く」「送る」・7-Zip / Git 等のシェル拡張）を取得して独自ポップアップへ合成します。シェル項目のコマンド ID は `0x8000..=0xFFFF` に割り当て、独自 `IDM_*`（すべて `< 0x8000`）と衝突させません（`menu_ids_stay_below_shell_band` テストが全 ID を検査, #1015）。「送る」等のサブメニュー遅延生成には `WM_INITMENUPOPUP` / `WM_DRAWITEM` / `WM_MEASUREITEM` / `WM_MENUCHAR` の `IContextMenu2/3` への転送が要るため、アクティブなメニューを `WindowState` に保持してメインウィンドウの WndProc から転送します。クラウド／アーカイブ／疑似 FS は非ローカルのため対象外です。

**この「その他」サブメニューだけは標準メニュー（`TrackPopupMenu`）で開きます**（#853）。上記の転送が要るメッセージはメニューモーダルループが配るもので、自前ポップアップ（[popup_menu.md](popup_menu.md)）では供給できないためです。Windows 11 自身も「その他のオプションを表示」で従来メニューへ落とします。

右クリックの分岐は 2 段です。まず `point_in_header()` が真なら「表示する列」メニューを出して終わり（#836）。そうでなければ `index_at_point()` で行の有無を見て、項目向けとフォルダー向け（新規作成・貼り付け）を切り替えます（#884）。**フォーカス行の有無では代用できません**——一覧には列挙直後から必ずフォーカス行があり、余白を右クリックしてもそれは動かないためです。

### プレースホルダーとインフォチップ

- **プレースホルダー（#897）**: 行が 1 件も無いときだけ、Fluent グリフ＋一行メッセージを中央へ描きます。コントローラーが列挙のライフサイクルに応じて `set_placeholder()` で `Loading` / `EmptyFolder` / `NoSearchResults` / `Error(要因)` を伝え、フィルター 0 件だけはビューがモデルから導出します。優先順位は「1 件でもあれば描かない → `Loading` → `Error` → フィルター 0 件 → 確定した空」。列挙中に「該当なし」と言い切らず、フィルターで隠しているだけのフォルダーを「空です」と説明しないための順序です。
- **インフォチップ（#896）**: List / Grid モードで行に 500ms 滞留すると名前・種類・サイズ・更新日時を出し、8 秒で自動的に畳みます。チップは最前面のポップアップで、マウスが動かない限り `WM_MOUSELEAVE` は来ないため、ネイティブツールチップと同じく時間でも閉じます。ツリーモードは対象外です。

---

## 9. 描画

- **行の背景**（#675 / #731）: 選択・hover は角丸（半径 2px）のバックプレートを行の左右から 2px 内側へ詰めて描きます。Fluent の `ControlCornerRadius`（4）は行高 40px の WinUI ListView 向けで行高 20px には強すぎ、Explorer 実測の 1px では丸みが消えるため、中間を採っています。配色は選択（フォーカスあり／なし）・選択 hover・非選択 hover をそれぞれ独立のトークンで持ち、リストとツリーでも別系統です。**選択してもテキスト色は変えません**（ハイコントラストのみ `COLOR_HIGHLIGHTTEXT` へ分岐）。
- **ハイコントラスト**（#905）: `Palette.high_contrast` が真のとき、バックプレートの角丸を落とし、未選択行の hover は塗らずに 1px 枠（`hover_stroke`）で示します。ラバーバンド（#838）の矩形も同じ理由で塗りを出さず、アクセント色の 1px 枠だけになります。
- **hover のフェード**（#682）: hover の出入りは即時ではなく、地と hover 色（選択行なら選択面と選択 hover 面）の間を補間して繋ぎます（入場 167ms / 退場 83ms）。動くのは常に**入場中と退場中の 2 項目だけ**で、その 2 つを部分再描画します（`invalidate_item`）。大量の行を抱えるので、他コントロールのような窓全体の再描画は使いません。ハイコントラストとシステムのアニメーション無効設定では 1 コマも回さず即時切替へ戻ります。詳細は[テーマ 5.5](theme.md)。
- **ラバーバンドの矩形**（#838）: 行の上（ヘッダーと同じクリップの内側）へ、アクセント色を `RUBBER_BAND_FILL_ALPHA`（48/255）で乗せた塗りと不透明の 1px 枠で描きます。GDI の `FillRect` は半透明を扱えないため、単色で埋めたメモリ DC を `AlphaBlend` します。
- **ソートインジケータ**（#540）: アクティブ列のヘッダー右端へ ▲/▼ を描き、その分（12px）だけテキスト右端を内側へ詰めます。
- **名前の色の上書き**（#887 / #865）: `ItemRoles.text_color` が `Some` ならその色で名前を描き、`None` なら既定パレット（選択行は `sel_text`）を使います。**効くのは名前だけ**で、サイズ・種類・更新日時の各列とチェックボックス／展開トグルは既定色のままです（行全体を染めると一覧が読みにくく、操作部品の状態も誤って伝わるため）。グリッド表示はラベルが名前そのものなので、そのまま色が乗ります。値を入れるのは `RowDecorator` で、拡張子別の色分け（#865）がここへ色を、隠しファイルと切り取り中（#872）が `dimmed` を立てます。`dimmed` は行の状態なので**全列とグリフに一律で効き**、文字を背景へ 50% 寄せてアイコン／サムネイルを半透明のゴーストで描きます。装飾器は**1 つではなく複数並べられる**（`FileItemModel::set_decorators`）ので、色と薄表示は同時に効きます。ハイコントラストでは色分けを行わないため、上書きは常に `None` になります。
- **名前の切り詰め**（#1470 / #1554）: **名前列とグリッド表示のラベル**は、幅に収まらないファイル名を**語幹側で中間省略して拡張子を残します**（`長いファイル名….txt`）。幅が狭まった途端に何のファイルか分からなくなるのを避けるためで、他の列・列ヘッダー・グループ見出しは従来どおり `DT_END_ELLIPSIS` の末尾省略です。詰めるのは文字列だけで矩形は動かしません（名前セルもグリッドのラベル枠もインラインリネームの `EDIT` と共有しているため）。規則は `presentation/text_ellipsis` の `fit_with_extension`（幅の実測を注入する Win32 非依存の純関数）にあり、次の場合は末尾省略へ倒れます: **フォルダー**（`v1.2` のようなフォルダー名を拡張子扱いしない）／拡張子が無い（`README` / `.gitignore` / `trailing.`）／`…拡張子` だけで使える幅の**半分を超える**（`monthly-report.2026summary` のような長い拡張子もどきで語幹が消えるのを防ぐ）／語幹を 1 文字も残せない。拡張子の境界は `domain::file_name::split_stem_ext` で、一括リネーム（#43）の「拡張子を残す」と同じ規則です。幅の実測は描画と同じ `DrawTextW` の `DT_CALCRECT`（`text_draw::measure_width`）です——別の API で測ると丸めがずれ、幅ぴったりに組み立てた文字列の末尾＝残したはずの拡張子を `DT_END_ELLIPSIS` が食います。その `DT_END_ELLIPSIS` は付けたままで、万一はみ出しても切れるのではなく省略へ倒れます。省略なしの全文はインフォチップ（#896）で読めます。グリッドのラベルも**名前列と同じ単一行**で描き（#1624）、判定も同じ「単一行の幅」です。折り返し（`DT_WORDBREAK`）を使わないのは、折るのが空白と日本語だけで `_`/`-`/`.`/キャメル区切りの長い名前には効かず、規則が名前によって変わるだけだからです。フラグは `renderer::grid_label_format` の 1 か所にあり、テストが**同じ関数で**実フォントの必要高さを測って「枠 1 行に収まる」ことを固定します（自前で `DT_*` を並べると、実装から `DT_SINGLELINE` が消えても検査は緑のままになります）。行数を測る案（折り返し込みの `DT_CALCRECT`）は、日本語 1 回で 0.8ms 級（フォントリンク）になり二分探索を掛けると 1 セルで数 ms に達するため採っていません。
- **非アクティブペインの減光**（#1429、オプトイン）: `set_inactive_dim(alpha)` で減光量を受けたビューは、中身を描き終えたバックバッファへ地色（`Palette.bg`）のベールを 1 枚乗せてから `BitBlt` します。文字・アイコン・サムネイル・選択面へ個別に不透明度を織り込まないのは、**描画の種類ごとに減光を実装しなくて済む**ためです（アイコンは色を焼き込み済みの `HICON`、サムネイルは `HBITMAP` で、前景色を差し替える口がありません）。**列ヘッダーは対象外**——ラベルは「どの列か」を読む部品で、暗くしても操作対象がどちらのペインかは伝わりません。既定（`alpha == 0`）では `fill_translucent` が即座に返るため、減光しない構成に描画コストは足されません。ハイコントラストでは減光しません（[テーマ 2.5.1](theme.md)）。縦スクロールバーは非クライアント領域（`WS_VSCROLL`）で OS が描くため、ここでも対象外です。
- 「自分がアクティブか」は**ビューには分かりません**。フォーカスの有無（`GetFocus`）では代用できず——アプリが非アクティブ化されると両ペインが失い、ツリーも同じビュー実装を使っています——値は `PaneManager` が代入口 1 か所から配ります（[設定 1.11](../operations/configuration.md#111-ペインの見せ方panes)）。選択色の淡色化（`sel_bg_inactive`）だけは従来どおりフォーカスで切り替えます（ネイティブ ListView と同じ挙動）。
- 配色はすべて `presentation/theme` の `ColorTokens` から `Palette::from_tokens()` で導出し、`apply_theme()` で作り直します。フォントもビューが `theme` から自前生成・破棄します。

---

## 10. `ListViewOperation` トレイト（公開 API）

既定実装を持つメソッドは、対応する機能を持たないビュー（テストモック等）で no-op / 空値へ縮退します。

### ウィンドウ・表示

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す。位置・サイズは駆動側がこのハンドルを `DeferWindowPos` へ渡して与える（`windows/pane_layout/{dual,single}.rs` の 1 バッチ配置。#1194 でビュー側の `resize()` は廃止） |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `set_visible(visible)` | 表示・非表示を切り替える |
| `apply_theme(theme, font)` | テーマを適用する。**`font` は使われません**（ビューが `theme` から自前生成・破棄する） |
| `set_inactive_dim(alpha)` | 非アクティブペインの減光量（地色ベールの不透明度、0 は減光なし）を設定する。値が変わったときだけ再描画する（#1429） |
| `view_mode()` / `set_view_mode(mode)` | 表示モードの取得／List ⇄ Grid の切替（#535） |
| `icon_size()` / `set_icon_size(size)` | グリッドのアイコンサイズ段の取得／設定。設定は破棄したサムネイルの安定 ID を返す（#883） |
| `take_pending_icon_size()` | Ctrl+ホイールで確定した `(ViewMode, IconSize)` を引き取る（#883） |
| `group_role()` / `set_group_role(role)` | グループ表示の基準の取得／設定。`None` で解除（#880） |
| `dpi()` | レイアウトに使っている DPI。論理 px の設定値を実ピクセルへ換算する呼び出し側が使う（#883） |
| `set_placeholder(placeholder)` | 0 件時に描く理由を設定する（#897） |

### モデルとデータ

| メソッド | 説明 |
| --- | --- |
| `set_model(model)` | 表示するモデルを差し替える（ビューが所有） |
| `append_streaming_batch(items)` | ストリーミングバッチを末尾追記（#533） |
| `apply_diff(diff)` | 1 件の差分を反映し `Option<ListDiffApplied>` を返す（#548） |
| `item_at(index)` | 表示順 `index` のアイテムを複製して返す（#625） |
| `for_each_item(f)` | 全アイテムを `(表示 index, 安定 ID, &FileItem)` で走査（#625） |
| `for_each_unfiltered_item(f)` | 即時フィルターを無視して走査（#861 の比較相手用） |
| `stable_id(index)` | 表示順 `index` の安定 ID（#540） |
| `get_item_count()` | 表示中のアイテム総数 |
| `total_item_count()` | フィルター無視・`..` 除外の全件数（#642） |

### ロール解決

| メソッド | 説明 |
| --- | --- |
| `viewport_range()` | 現在の可視範囲を返す |
| `apply_resolved_icon(source_id, icon)` | 解決済み実アイコン（`IconRef` = 索引＋シェルのオーバーレイ索引, #898）を 1 行へ反映 |
| `apply_resolved_thumbnail(source_id, thumb)` | サムネイルを LRU へ格納し、**退避された安定 ID の一覧を返す**（#534） |
| `apply_resolved_cell_text(source_id, column, text)` | 後から求めたセルテキストを 1 行 1 列へ反映（#1105 / #39）。どの列でも行データより優先される |
| `custom_icon_from_svg(res_id)` | SVG リソースをカスタムアイコンとして登録し iIcon を返す（#656） |

### 列

| メソッド | 説明 |
| --- | --- |
| `set_columns(theme)` / `update_column_headers(theme)` | 列の作り直し／ヘッダーラベルの更新。**`theme` は使われません**（DPI とロケールから作る） |
| `set_visible_columns(columns)` / `visible_columns()` | 可視カラムの適用／取得（正準順・Name 必須, #836） |
| `point_in_header(screen_x, screen_y)` | 座標が List モードのヘッダー帯の内側か（#836） |
| `apply_saved_column_widths(widths)` | 保存済み列幅（96dpi 論理 px）を適用（#834） |
| `take_pending_column_widths()` | 確定した列幅マップを取り出す（#834） |

### 選択・フォーカス・チェック

| メソッド | 説明 |
| --- | --- |
| `get_selected_item_index()` / `get_selected_item_indices()` | ハイライト選択のインデックス（単一／複数） |
| `get_focused_item_index()` | フォーカス中アイテムのインデックス |
| `set_selected_item(index)` | アイテムをハイライト選択 |
| `remove_selection_and_focus(index)` / `clear_all_selection_and_focus()` | ハイライト/フォーカスの解除（個別／全体） |
| `ensure_visible(index)` | アイテムをビュー内へスクロール（**可視範囲変化通知は送らない**。#1116） |
| `is_selected(index)` | チェック状態を返す |
| `toggle_selection(index)` / `select_all(select)` / `has_any_checked()` | チェックの切替／全チェック・全解除／有無 |
| `mark_by_pattern` / `toggle_mark_by_pattern` / `invert_checks` | パターン一括マークとチェック反転（#860） |
| `mark_by_compare(other, criteria)` | フォルダー比較マーク（#861） |
| `selection_summary()` | 選択の件数・サイズ合計・ファイル有無（#680） |

### ソート・フィルター・対話

| メソッド | 説明 |
| --- | --- |
| `take_pending_sort()` | ヘッダークリックで確定したソート要求を取り出す（#540） |
| `set_sort(role, descending)` | 同期ソートを適用（#540） |
| `sort_snapshot()` / `apply_sorted_order(role, descending, order)` | 背景ソートのスナップショット取得／結果適用（#540） |
| `set_filter(query)` / `filter_active()` | 即時フィルターの適用／有効判定（#642） |
| `index_at_point(screen_x, screen_y)` | 座標の下にある行の表示 index（#884。余白は `None`） |
| `folder_index_at(x, y)` | ドロップ可能なフォルダー行の表示 index（#587） |
| `take_pending_drop()` | 確定したドロップ情報を取り出す（#587） |
| `begin_inline_rename(index)` / `take_pending_rename()` | インラインリネームの開始／確定値の取り出し（#899） |

ツリーモードのノード操作（`set_children` / `expand_node` / `take_pending_expand` 等）は別トレイト `TreeViewOperation` にあります。詳細は [treeview.md](treeview.md) を参照。

---

## 11. 依存関係

### ビューが依存するもの

| 依存先 | 用途 |
| --- | --- |
| `application/item_model.rs` | 表示データモデル（`ItemModel` / `ItemRoles` / `IconRef` / `SortRole`） |
| `application/roles_updater.rs` | 可視範囲の非同期ロール解決（`ViewportRange` / `ThumbBitmap`） |
| `application/folder_compare.rs` | フォルダー比較マーク（`FolderIndex` / `CompareCriteria`, #861） |
| `application/name_matcher.rs` | 即時フィルター・パターンマークの照合（#642 / #860） |
| `components/specs.rs` | ポート定義（`ListViewOperation` / `TreeViewOperation` / `ListDiff` / `PendingDrop`） |
| `components/info_tip.rs` | hover 滞留のインフォチップ（#896） |
| `presentation/theme` | カラートークン（`ColorTokens`）・タイポグラフィ・DPI スケーリング |
| `presentation/gdiplus` | アンチエイリアス描画（角丸バックプレート等） |
| `presentation/glyph_icon` | プレースホルダーの Fluent グリフ（#897） |
| `presentation/icon_helper` | システムイメージリスト・シェルアイコン取得 |
| `presentation/text_ellipsis.rs` | 名前列とグリッドのラベルの中間省略（`fit_with_extension`, #1470 / #1554） |
| `presentation/utils.rs` | 選択サマリの集計（`SelectionSummary` / `summarize_selection`, #680） |

### ビューを保持・駆動するもの

| 呼び出し側 | 関係 |
| --- | --- |
| `window_state/tab.rs` | `Tab` 内で `Option<Box<dyn ListViewOperation>>` として保持 |
| `components/pane.rs` | `Pane` 経由で active tab にアクセス |
| `windows/listview_notify_handler.rs` | `ILVN_*` 通知の受け側（詳細/グリッド） |
| `window_state/roles_controller.rs` | ロール解決の seed / 投入 / pause / resume |
| `window_state/view_settings_controller.rs` | 表示モード・可視カラム・隠しファイル表示のトグル |

---

## 12. リソース管理

- ビューの `HWND` は親ウィンドウ（`MainWindow`）の破棄に伴い自動破棄されます。`DestroyWindow` の明示的呼び出しは不要です。
- `ViewState` は `GWLP_USERDATA` に `Box` で格納され、`WM_DESTROY` で解放されます。同時に 5 本のタイマー（スクロール停止・自動スクロール・スプリングローディング・インフォチップの表示待ちと自動消去）を `KillTimer` し、`RevokeDragDrop` で `IDropTarget` を、`DeleteObject` で描画フォント（`HFONT`）とカスタムイメージリストを解放します。
- 編集中に破棄された場合の `EDIT` 背景ブラシ（#899）も明示解放が要ります。子ウィンドウ自体は親の破棄で消えますが、GDI ブラシはそれでは解放されません。
- システムイメージリストは**共有ハンドルなので破棄しません**。カスタムアイコン用のリストだけがビューの所有物です（システムリストの複製にすると、複製後にシェルへ登録されたアイコン index が範囲外になり空白描画になるため独立させています）。
- サムネイルの `HBITMAP` は `ThumbnailCache` が所有し、容量超過・`set_model`・ビュー破棄で `Box<dyn ThumbBitmap>` の drop を通じて `DeleteObject` されます。
