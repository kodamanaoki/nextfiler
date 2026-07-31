# ListView 仕様

## 1. 概要

ファイル一覧（リスト表示）は、Win32 ネイティブの `WC_LISTVIEW` ではなく、**オーナードローで統一実装したビュー** [`ItemListView`](../../../src/presentation/itemviews/item_list_view.rs) が担います。同一のビュー実装がリストモードとツリーモードの両方をカバーし、駆動側（`pane_controller` / `command_handler` / `keyboard` 等）は `ListViewOperation` トレイト越しに操作します。

- **実装ファイル:** [`src/presentation/itemviews/item_list_view.rs`](../../../src/presentation/itemviews/item_list_view.rs)（`controller.rs` / `layouter.rs` / `selection_manager.rs` に分割）
- **公開インターフェース:** `ListViewOperation` トレイト（[`src/presentation/components/specs.rs`](../../../src/presentation/components/specs.rs)）
- 名前・サイズ・種類・更新日時を既定とする列表示（切替可・#836／#1105）と、チェックによる複数選択をサポートします。

---

## 2. モジュール構成

| ファイル | 役割 |
| --- | --- |
| `itemviews/item_list_view.rs` | `ItemListView` 本体。オーナードロー描画・ウィンドウプロシージャ |
| `itemviews/controller.rs` | 入力イベント・状態制御 |
| `itemviews/layouter.rs` | 行・列のレイアウト計算 |
| `itemviews/selection_manager.rs` | 複数選択・選択状態の管理 |

---

## 3. データモデル（`ItemModel`）

行データは行単位の `add_item` ではなく、[`ItemModel`](../../../src/application/item_model.rs) を `set_model()` で渡してビューに所有させます（#480）。ビューはモデルから表示行を生成し、各行は **安定 ID（`source_id`）** を持ちます。差分更新や非同期アイコン解決で表示インデックスがずれても、安定 ID で正しい行へ反映できます（#548）。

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

なお、シェル由来のこのオーバーレイと、`RowDecorator` が `ItemRoles::overlays` へ積むアプリ独自の隅バッジ（#887 の拡張基盤、状態オーバーレイ #479 が載る予定）は**別の表示口**で、同時に描かれます。

### アイコン以外のロール解決（#1105）

ロール解決に載るのはアイコンだけではありません。1 アイテム単位の I/O が要る**列の値**も同じ経路で解決し、結果は `apply_resolved_cell_text(source_id, column, text)` でビュー側の `cell_overrides`（安定 ID × 列）へ格納されます。renderer は `effective_cell_text()` で、`ColumnDef.resolved_role` が `Some` の列だけこのサイドテーブルから引きます（`ItemRoles` は `FileItem` から同期的に導ける値専用）。現在の実例は「状態」列（クラウド同期状態）です。

ロール種別ごとに**ビュー単位の投入ゲート**があり、必要なビューでだけ投入します。`Icon` は常時、`Thumbnail` はグリッド表示のビューだけ（#534）、`SyncStatus` は詳細表示で「状態」列が可視のビューだけ（#1105）。ゲートはナビ完了・**ストリーミング列挙の初回バッチ**・列トグル・表示モード切替の 4 経路で追随させます。初回バッチを忘れると、旧フォルダーのゲートが列挙完了まで残ります。

### 解決を投入するタイミング（#1116 / #1121）

投入範囲は `viewport_range()`（＋前後 `DEFAULT_VIEWPORT_BUFFER` = 10 件）です。この範囲は次の経路でしか更新されません。

| 可視範囲が変わる操作 | 投入する場所 |
| --- | --- |
| ユーザーのスクロール（ホイール／スクロールバー／D&D 自動スクロール）・リサイズ・ビュー内のキー移動（矢印・PageUp/Down・End）・クリック | ビューが親へ送る `ILVN_VIEWPORT_CHANGED` → `RolesController::update_roles_viewport_for_active_tab` |
| 列挙完了・フィルタ・ソート・表示設定の変更 | `RolesController::seed_roles_updater_for_pane`（再 seed。スクロール後の `viewport_range()` を読む） |
| ストリーミング列挙の**初回**バッチ（`handle_list_dir_partial`） | `RolesController::seed_role_items_for_pane`（再 seed。表示設定は partial 側が適用済みなので、そこを含まない seed だけを呼ぶ） |
| ストリーミング列挙の**後続**バッチ | `RolesController::append_role_items_for_pane`（追記分を登録して投入。全件 seed し直すと解決済みの行まで取り消して再投入することになる） |
| コントローラからの `ensure_visible`（プログラム的スクロール） | **駆動側が明示的に** `update_roles_viewport_for_active_tab` を呼ぶ |

`ensure_visible` は親へ `ILVN_VIEWPORT_CHANGED` を**送りません**。コントローラが `&mut WindowState` を保持したまま呼ぶ経路があり、`SendMessage` で親ハンドラへ入ると `WindowState` の再借用になるためです。したがってインクリメンタルサーチのジャンプ・新規作成物へのカーソル移動・`Space` の送りなど、プログラム的にスクロールする経路は**駆動側で投入する責務を負います**。呼ばないと、現れた行はユーザーが手でスクロールするまで仮アイコン（グリッドでは空白のサムネイル枠）のまま残ります。

ストリーミング初回バッチの選択復帰（#1049）は例外的に明示呼び出しが不要です。その `ensure_visible` より**後で**上表の再 seed が走り、スクロール後の `viewport_range()` を読むためです。

解決層をモデルと同時に揃えることが要点です。`roles_updater` の items / in-flight / resolved を差し替えるのは `set_items`（＝再 seed）だけなので、モデルだけ差し替えて解決層を放置すると、`view_id` はタブ固有で不変なため旧フォルダーの解決結果が `mark_resolved` を通り、**安定 ID の一致する新しいモデルの無関係な行へ旧フォルダーのアイコンが載ります**。同時に、旧フォルダーで解決済みだった安定 ID は「解決済み」と見なされて投入が抑止され、遷移先では仮アイコンのまま固定されます（#1121）。

---

## 4. 列定義

列は固定スキーマではなく、レジストリ `columns::BUILTIN_COLUMNS`（#887）を単一の真実源として
構成されます（ヘッダーは `update_column_headers(theme)` で更新）。組み込み列:

| 列 | 既定表示 | 説明 |
| --- | --- | --- |
| 名前 | ✅（必須） | ファイル・フォルダ名（アイコン付き）。外せません |
| サイズ | ✅ | ファイルサイズ |
| 種類 | ✅ | ファイルの種類 |
| 更新日時 | ✅ | 最終更新日時 |
| 状態 | — | クラウド同期状態（#1105）。既定非表示で、ヘッダー右クリックから出します |
| 場所 | — | 検索結果（`search://`）でのみ自動で現れる別軸（#653）。可視カラム設定の対象外 |

表示する列はヘッダー右クリックのメニューで切り替え、フォルダー単位で
`ViewProperties.visible_columns` へ永続化されます（#836）。列順は常に上表の正準順です。
**トグル可否と既定表示は別軸**で、「状態」列はメニューに並ぶが既定では出ません（値の解決に
1 アイテムごとのシェル I/O を伴うため）。列の追加手順は
[columns_and_roles.md](../../development/columns_and_roles.md) を参照。

---

## 5. 選択の二系統

`ListViewOperation` は 2 種類の「選択」を区別します。

| 系統 | 意味 | 主なメソッド |
| --- | --- | --- |
| ハイライト選択／フォーカス | カーソル位置・反転表示 | `set_selected_item` / `get_selected_item_index(es)` / `get_focused_item_index` / `remove_selection_and_focus` / `clear_all_selection_and_focus` |
| チェック集合 | ファイル操作の対象 | `is_selected`（チェック判定）/ `toggle_selection` / `select_all` / `has_any_checked` |

---

## 6. `ListViewOperation` トレイト（公開 API）

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_visible(visible)` | 表示・非表示を切り替える |
| `set_columns(theme)` / `update_column_headers(theme)` | 列の初期化／ヘッダー更新 |
| `set_model(model)` | 表示するモデルを差し替える（ビューが所有） |
| `append_streaming_batch(items)` | ストリーミングバッチを末尾追記（#533、既定 no-op） |
| `apply_resolved_icon(source_id, icon)` | 解決済み実アイコン（`IconRef` = 索引＋シェルのオーバーレイ索引、#898）を 1 行へ反映 |
| `apply_diff(diff)` | 1 件の差分を反映し `Option<ListDiffApplied>` を返す（#548、既定 no-op） |
| `viewport_range()` | 現在の可視範囲を返す |
| `get_selected_item_index()` / `get_selected_item_indices()` | ハイライト選択のインデックス（単一／複数） |
| `get_focused_item_index()` | フォーカス中アイテムのインデックス |
| `ensure_visible(index)` | アイテムをビュー内へスクロール（**可視範囲変化通知は送らない**。#1116） |
| `set_selected_item(index)` | アイテムをハイライト選択 |
| `get_item_count()` | アイテム総数 |
| `is_selected(index)` | チェック状態を返す |
| `toggle_selection(index)` | チェックを切り替える |
| `select_all(select)` | 全チェック・全解除 |
| `remove_selection_and_focus(index)` | 特定アイテムのハイライト/フォーカスを解除 |
| `has_any_checked()` | チェック済みアイテムの有無 |
| `clear_all_selection_and_focus()` | 全アイテムのハイライト/フォーカスを解除 |
| `apply_theme(theme, font)` | テーマとフォントを適用 |

---

## 7. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `application/item_model.rs` | 表示データモデル（`ItemModel`） |
| `application/roles_updater.rs` | 可視範囲の非同期ロール（アイコン等）解決 |
| `window_state/tab.rs` | `Tab` 内で `Option<Box<dyn ListViewOperation>>` として保持 |
| `components/pane.rs` | `Pane` 経由で active tab にアクセス |
| `presentation/icon_helper` | シェルアイコン取得 |
| `presentation/theme` | カラー・DPI スケーリング |

---

## 8. リソース管理

- ビューの `HWND` は親ウィンドウ（`MainWindow`）の破棄に伴い自動破棄されます。`DestroyWindow` の明示的呼び出しは不要です。
- 描画に使うアイコンは `icon_helper` / イメージリスト経由で扱います。
