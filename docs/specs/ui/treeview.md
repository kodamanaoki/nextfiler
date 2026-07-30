# TreeView 仕様

## 1. 概要

フォルダツリーは、Win32 ネイティブの `WC_TREEVIEWW` ではなく、リストビューと同じオーナードロー統一ビュー [`ItemListView`](../../../src/presentation/itemviews/item_list_view.rs) の **tree モード** が担います。ノードの展開・選択によりペインのナビゲーションと連動し、ダークモードに対応します。

- **実装ファイル:** [`src/presentation/itemviews/item_list_view.rs`](../../../src/presentation/itemviews/item_list_view.rs)（tree モード）
- **公開インターフェース:** `TreeViewOperation` トレイト（[`src/presentation/components/specs.rs`](../../../src/presentation/components/specs.rs)）
- **駆動側:** [`tree_controller.rs`](../../../src/presentation/windows/window_state/tree_controller.rs) / [`treeview_notify_handler.rs`](../../../src/presentation/windows/treeview_notify_handler.rs) / keyboard ハンドラ

---

## 2. ノードの識別 — 安定ハンドル

ネイティブ TreeView の `HTREEITEM` に代わり、**安定なノードハンドル**（`usize` ＝ [`TreeItemModel`](../../../src/application/tree_item_model.rs) のアリーナ index）でノードを識別します。展開／折りたたみ／ソートで表示順が変わってもハンドルは不変のため、駆動側（`tree_controller`）が node→`VirtualPath` 対応と非同期ロール解決の bookkeeping を安全に保持できます（リスト側の安定 ID と同じ責務配置）。

---

## 3. `TreeViewOperation` トレイト（公開 API）

### モデルとルート

| メソッド | 説明 |
| --- | --- |
| `set_model(model)` | ルート群を含むツリーモデルを差し替える（ビューが所有） |
| `root_nodes()` | ルートノードのハンドル列（表示順）。`set_model` 直後に root→`VirtualPath` を登録する |

### 子の遅延取得・差分更新

| メソッド | 説明 |
| --- | --- |
| `set_children(node, children)` | `node` へ遅延取得した子を取り付け、子ハンドル列を返す |
| `append_child(parent, item)` | 展開済み `parent` へ子を 1 件追加しハンドルを返す（既存子は保持） |
| `remove_child(parent, child)` | 子を取り除く（ツリー差分 REMOVED 用、#549） |
| `update_child(parent, child, item)` | 子の表示元データを差し替え再ソート（RENAMED 用、#549。展開状態・子は保持） |
| `node_children(node)` | `node` 直下の子ハンドル列（表示順） |
| `node_text(node)` | `node` の表示テキスト（`gdrive://{id}` 等パスと乖離する表示名も保持） |
| `node_parent(node)` | 親ハンドル（ルートは `None`）。所属セクションで決まる性質の判定に使う（#1050） |
| `is_node_loaded(node)` | 子取得済みか（未ロードのコンテナ展開時に遅延ロードが要る判定） |
| `reset_node_children(node)` | 「未展開・未ロード・子なし」へ戻す（クラウドルート refresh 用） |

### 展開・選択・可視

| メソッド | 説明 |
| --- | --- |
| `expand_node(node)` / `collapse_node(node)` | プログラム的な展開／折りたたみ |
| `is_node_expanded(node)` | 現在展開されているか（ツリー監視の対象収集、#537） |
| `is_node_visible(node)` | 可視ツリー上に存在するか（＝全祖先が展開済み） |
| `select_node(node)` | 単独選択・フォーカスし可視へスクロール（選択変化通知・可視範囲変化通知は送らない） |
| `selected_node()` | 現在ユーザー選択されているノードハンドル |
| `take_pending_expand()` | 展開され子取得待ちのノードを取り出す（`ILVN_EXPAND_NEEDED` 受信時） |
| `visible_nodes()` | 現在**ビューポート（スクロール範囲）内**にあるノードハンドル列（ロール解決の対象収集）。可視ツリー上にあっても窓の外の行は含まない |

### インラインリネーム（#1050）

| メソッド | 説明 |
| --- | --- |
| `begin_inline_rename_node(node)` | `node` の名前セルに `EDIT` を重ねてその場編集を始める。開始できたら `true` |
| `take_pending_rename_node()` | 確定した `(ノードハンドル, 新しい名前)` を取り出す（`ILVN_RENAME_COMMIT` 受信時） |

確定を**表示 index ではなくノードハンドルで返す**のが要点です。編集中にツリー差分（#549）や遅延ロードが走ると表示順は動きますが、ハンドルは不変なので別ノードを改名しません。表示順が動く操作（展開／折りたたみ・子の追加／除去／更新）では編集を畳みます。

改名してよいノードかの判断はビューではなく駆動側（`tree_controller::renamable_selected_tree_node`）が持ちます。ツリーには実ディレクトリのほかに疑似ノードが混ざり、いずれも改名できません。

| 弾く対象 | 判定 |
| --- | --- |
| セクション見出し（`pinned://` / `drives://` / `cloud://` / `wsl://`）・クラウドの疑似ルート | ノード自身が疑似ルート、またはルートノード |
| ドライブ（`C:\`）・クラウドサービスのルート（`gdrive://root` 等）・WSL ディストリビューション（`\\wsl.localhost\Ubuntu`） | `VirtualPath::parent()` がセクション見出し（#656 / #658） |
| ピン留め項目 | **ツリー上の親**が `pinned://`（実フォルダーのパスを持つためパスだけでは区別できない） |
| ごみ箱・ネットワーク（シェル名前空間）／アーカイブ内 | `is_shell()` / `is_in_archive()` |

弾いた場合は**空振り**します（`F2` でその場編集が始まらないだけでなく、リネームダイアログも開きません）。同じ判定を `R`（`IDM_EDIT_RENAME`）のダイアログ経路も通るため、入口によって対象が食い違うことはありません。特にピン留め項目は実フォルダーのパスを持つので、ダイアログ側を塞がないとピンの参照先そのものを改名できてしまいます。

対象ノードで**その場編集を開始できなかったとき**（折り畳みで可視でない等）だけ、`R` と同じダイアログ経路へフォールバックします。確定後の改名ジョブ投入と Undo 登録はダイアログ経路と共通（`submit_single_rename`）で、FS は**ノードのパスから解決**します（ツリーはアクティブペインと別の場所を指しうるため）。

### アイコン・テーマ

| メソッド | 説明 |
| --- | --- |
| `apply_resolved_icon_for_node(node, icon)` | 解決済み実アイコン（`IconRef` = 索引＋シェルのオーバーレイ索引、#898）を反映（ロール解決完了時） |
| `add_custom_icon(icon)` | カスタムアイコン（クラウドルートの SVG 等）をイメージリストへ追加し iIcon を返す（失敗時 -1） |
| `apply_theme(theme, font)` | テーマとフォントを適用（ダークモード対応） |

解決値はノードハンドルをキーに `TreeItemModel` が保持し、`data()` が仮アイコンへ優先適用します。シェルのオーバーレイ（ショートカットの矢印・ジャンクション等）は詳細表示と同じ経路で描かれます（[listview.md の「非同期アイコン解決」](listview.md) 参照）。カスタム（SVG）アイコンにオーバーレイは付きません。

`get_handle()` / `set_focus()` / `invalidate()` / `resize()` / `set_visible()` も提供します。

---

## 4. 非同期展開フロー

1. ユーザーがコンテナノードを展開 → ビューが展開待ちノードを保持し、`ILVN_EXPAND_NEEDED` を通知。
2. `treeview_notify_handler` → `tree_controller` が `take_pending_expand()` で対象ノードを取得し、`VirtualPath` を解決して子をバックグラウンドで取得。
3. 取得完了後、`AppMessage::TreeExpandComplete` を `post_app_message`（`PostMessageW`）で親ウィンドウへ通知。
4. 受信側が `set_children()` で子を取り付ける。

ノード選択時は `selected_node()`／選択変化通知から `VirtualPath` を解決し、`PaneController::set_path()` でペインのナビゲーションと連動します。

ローカルツリーの再帰監視（#537）は「可視ツリー上かつ展開中」のノードを対象に外部変更を検知し、`AppMessage::TreeFsChanged` で該当ノードを再取得します。

### アイコン解決を投入するタイミング（#1104）

仮アイコン（`file_type` 由来のフォルダーアイコン）から実アイコンへの差し替えは、**ビューポートに入っている未解決ノード**を単位に `TreeController::submit_role_resolves_for_visible_tree_nodes` が投入します。ビューが親へ送る `ILVN_VIEWPORT_CHANGED` はユーザーのスクロールとリサイズだけなので、**それ以外で可視集合が変わる操作のあとは駆動側が明示的に呼ぶ**必要があります。

| 可視集合が変わる操作 | 投入する場所 |
| --- | --- |
| ユーザーのスクロール／リサイズ | `ILVN_VIEWPORT_CHANGED` 通知 |
| 展開・折りたたみ（ロード済みノードの再展開・折りたたみでの繰り上がり） | `ILVN_TREE_EXPANSION_CHANGED` 通知 |
| 遅延 populate の子取り付け | `handle_tree_expansion_complete` |
| ナビゲーション追従（祖先の展開＋`select_node` のスクロール） | `sync_tree_with_current_path` |
| 監視差分の挿入／削除・`refresh_tree_path`・ドライブ／ピンの増減 | 各操作の完了時 |

「親直下かつ呼び出し時点で可視」の子だけを投入すると、同じ操作内であとからスクロールして現れた行や、他の行の増減で繰り上がった行が仮アイコンのまま残ります（#1104）。

---

## 5. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `application/tree_item_model.rs` | ツリーの表示データモデル（アリーナ） |
| `application/roles_updater.rs` | 可視ノードの非同期ロール（アイコン等）解決 |
| `presentation/theme` / `presentation/dark_mode` | カラー・DPI・ダークモード |
| `presentation/icon_helper` | シェルアイコン取得 |

---

## 6. リソース管理

- ビューの `HWND` は親ウィンドウの破棄に伴い自動破棄されます。
- node→`VirtualPath` 対応などの bookkeeping は駆動側（`tree_controller`）が安定ハンドルをキーに保持します。
