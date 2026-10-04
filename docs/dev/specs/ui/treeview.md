# TreeView 仕様

## 1. 概要

フォルダーツリーは、Win32 ネイティブの `WC_TREEVIEWW` ではなく、リストビューと同じオーナードロー統一ビュー [`ItemListView`](../../../../src/presentation/itemviews/item_list_view.rs) の **tree モード** が担います。ノードの展開・選択によりペインのナビゲーションと連動し、ダークモードに対応します。

- **実装ファイル:** [`src/presentation/itemviews/item_list_view.rs`](../../../../src/presentation/itemviews/item_list_view.rs)（tree モード）と `item_list_view/` 配下の分割サブモジュール
  - [`ports.rs`](../../../../src/presentation/itemviews/item_list_view/ports.rs) — `TreeViewOperation` の本番実装（各メソッドは同名の inherent メソッドへ委譲）
  - [`node_ops.rs`](../../../../src/presentation/itemviews/item_list_view/node_ops.rs) — ノードハンドルの公開 API 本体
  - [`dnd.rs`](../../../../src/presentation/itemviews/item_list_view/dnd.rs) — 内部 D&D（#587）／ [`inline_edit.rs`](../../../../src/presentation/itemviews/item_list_view/inline_edit.rs) — その場編集（#1050）
- **公開インターフェース:** `TreeViewOperation` トレイト（[`src/presentation/components/specs.rs`](../../../../src/presentation/components/specs.rs)）
- **駆動側:** [`tree_controller.rs`](../../../../src/presentation/windows/window_state/tree_controller.rs) / [`treeview_notify_handler.rs`](../../../../src/presentation/windows/treeview_notify_handler.rs) / [`keyboard/handlers/tree_view.rs`](../../../../src/presentation/keyboard/handlers/tree_view.rs) / [`panels/tree_view_panel.rs`](../../../../src/presentation/panels/tree_view_panel.rs)（URL 追従）

---

## 2. ノードの識別 — 安定ハンドル

ネイティブ TreeView の `HTREEITEM` に代わり、**安定なノードハンドル**（`usize` ＝ [`TreeItemModel`](../../../../src/application/tree_item_model.rs) のアリーナ index）でノードを識別します。展開／折りたたみ／ソートで表示順が変わってもハンドルは不変のため、駆動側（`tree_controller`）が node→`VirtualPath` 対応と非同期ロール解決の bookkeeping を安全に保持できます（リスト側の安定 ID と同じ責務配置）。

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
| `set_children_ordered(node, children)` | `set_children` の固定順版（#656）。**与えた順序のまま**取り付け、以後もこのノードの子を並べ替えない |
| `append_child(parent, item)` | 展開済み `parent` へ子を 1 件追加しハンドルを返す（既存子は保持） |
| `remove_child(parent, child)` | 子を取り除く（ツリー差分 REMOVED 用、#549） |
| `update_child(parent, child, item)` | 子の表示元データを差し替え再ソート（RENAMED 用、#549。展開状態・子は保持） |
| `node_children(node)` | `node` 直下の子ハンドル列（表示順） |
| `node_text(node)` | `node` の表示テキスト（`gdrive://{id}` 等パスと乖離する表示名も保持） |
| `node_parent(node)` | 親ハンドル（ルートは `None`）。所属セクションで決まる性質の判定に使う（#1050） |
| `is_node_loaded(node)` | 子取得済みか（未ロードのコンテナ展開時に遅延ロードが要る判定） |
| `reset_node_children(node)` | 「未展開・未ロード・子なし」へ戻す（クラウドルート refresh 用） |
| `set_natural_sort(natural)` | 自然順ソート（#1357）の切り替えを全ノードの子へ適用（ルートは並べ替えない） |

子の名前順は一覧と同じ規則で、既定では**連番を数値として**比較します（#1357。`img1 / img2 / img10`）。規則と設定は [listview.md](listview.md) の「自然順ソート」を参照してください。一覧とツリーで別々に切り替えられるようにはしていません——同じフォルダーが左ペインと一覧で違う順に見えるためです。ツリー側は照合キーを持たず逐次比較（`name_sort::natural_cmp`）で並べます。兄弟単位の件数が小さくキャッシュの得が小さいのと、元々比較ごとに `to_lowercase()` していた（#540 の対象外）ためです。

`set_children_ordered()` はセクション見出し直下の**固定配置**のためにあります（#656）。ツリーのトップレベルはホーム（`home://`。カード型のホーム画面へ遷移する。子は持たない #681）・セクション見出し（`pinned://` / `tag://` / `drives://` / `cloud://` / `sync://` / `wsl://`。セクション疑似 FS の詳細は [architecture.md](../../architecture.md) を参照）・単独シェルノード（ネットワーク／ごみ箱）で構成され、`main_window_initializer::build_tree_roots` が起動時に見出しの子を展開済みで取り付けます。このうち **ピン留め（config の登録順、#657）・タグ（定義順＝作成順、#1318）・クラウド（SharePoint→OneDrive→Google Drive→Dropbox→Box の固定順、#656）・同期フォルダー（列挙側で表示名昇順に確定済み、#1508）・WSL（列挙側で名前昇順に確定済み、#658）** の 5 セクションが `set_children_ordered()` を使い、名前ソートで並びが崩れないようにします。ドライブセクションは通常どおり `set_children()`（モデルのソート基準＝既定は名前順で並べ替え）です。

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
| `viewport_range()` | 可視な表示順インデックスの半開区間（リスト側と同じ形。ツリーのロール解決は表示順に依存しない `visible_nodes()` を使う） |

### インラインリネーム（#1050）

| メソッド | 説明 |
| --- | --- |
| `begin_inline_rename_node(node)` | `node` の名前セルに `EDIT` を重ねてその場編集を始める。開始できたら `true` |
| `take_pending_rename_node()` | 確定した `(ノードハンドル, 新しい名前)` を取り出す（`ILVN_RENAME_COMMIT` 受信時） |

確定を**表示 index ではなくノードハンドルで返す**のが要点です。編集中にツリー差分（#549）や遅延ロードが走ると表示順は動きますが、ハンドルは不変なので別ノードを改名しません。表示順が動く操作（展開／折りたたみ・子の追加／除去／更新）では編集を畳みます。

改名してよいノードかの判断はビューではなく駆動側（`tree_controller::renamable_selected_tree_node`）が持ちます。ツリーには実ディレクトリのほかに疑似ノードが混ざり、いずれも改名できません。

| 弾く対象 | 判定 |
| --- | --- |
| セクション見出し（`pinned://` / `tag://` / `drives://` / `cloud://` / `sync://` / `wsl://`）・クラウドの疑似ルート | ノード自身が疑似ルート、またはルートノード |
| ドライブ（`C:\`）・クラウドサービスのルート（`gdrive://root` 等）・WSL ディストリビューション（`\\wsl.localhost\Ubuntu`） | `VirtualPath::parent()` がセクション見出し（#656 / #658） |
| ピン留め項目 | **ツリー上の親**が `pinned://`（実フォルダーのパスを持つためパスだけでは区別できない） |
| タグ項目（`tag://{id}`, #1318） | ノード自身が合成ビューのロケーション（実体を持たない） |
| ごみ箱・ネットワーク（シェル名前空間）／アーカイブ内／検索結果 | `is_shell()` / `is_in_archive()` / `is_search()` |

弾いた場合は**空振り**します（`F2` でその場編集が始まらないだけでなく、リネームダイアログも開きません）。同じ判定を `R`（`IDM_EDIT_RENAME`）のダイアログ経路と一括リネーム（`IDM_BATCH_RENAME`、メニューバー / `[keybindings]`）も通るため、入口によって対象が食い違うことはありません。門番はこれらの入口ではなく、対象と FS を決める合流点（`FileOperationController::rename_target`）にあります——入口ごとに置くと、`R` にはあって一括リネームには無い、が起きます（#2129）。特にピン留め項目は実フォルダーのパスを持つので、ダイアログ側を塞がないとピンの参照先そのものを改名できてしまいます。

対象ノードで**その場編集を開始できなかったとき**（折り畳みで可視でない等）だけ、`R` と同じダイアログ経路へフォールバックします。確定後の改名ジョブ投入と Undo 登録はダイアログ経路と共通（`submit_single_rename`）で、FS は**ノードのパスから解決**します（ツリーはアクティブペインと別の場所を指しうるため）。

### アイコン・テーマ

| メソッド | 説明 |
| --- | --- |
| `apply_resolved_icon_for_node(node, icon)` | 解決済み実アイコン（`IconRef` = 索引＋シェルのオーバーレイ索引、#898）を反映（ロール解決完了時） |
| `add_custom_icon(icon)` | `HICON` をカスタム用イメージリストへ追加し iIcon を返す（失敗時 -1） |
| `custom_icon_from_svg(res_id)` | SVG リソースをラスタライズしてカスタムアイコンとして登録し iIcon を返す（#656、失敗時 -1） |
| `apply_theme(theme, font)` | テーマを適用（ダークモード対応）。`font` はトレイト共通の引数で、tree モードでは使わずフォントは `Theme` から導出する |

解決値はノードハンドルをキーに `TreeItemModel` が保持し、`data()` が仮アイコンへ優先適用します。シェルのオーバーレイ（ショートカットの矢印・ジャンクション等）は詳細表示と同じ経路で描かれます（[listview.md の「非同期アイコン解決」](listview.md) 参照）。カスタム（SVG）アイコンにオーバーレイは付きません。

カスタムアイコンは**システムイメージリストとは別のイメージリスト**に持ち、返す iIcon に `CUSTOM_ICON_BASE` を加算して描画時にどちらのリストか判別します。システムイメージリストを複製すると、複製後にシェルへ登録された新しいファイル種別の索引が範囲外になり、その種別の行が空白描画になるためです（#656 レビュー）。

`custom_icon_from_svg()` はセクション見出し・クラウドサービスのルート・サービスを指すピン留め項目のブランドアイコン（#656 / #657）に使います。同じリソース ID はビュー内でキャッシュし 1 回だけ登録するため、`cloud://` の再表示やツリー再構築でイメージリストが際限なく成長しません。失敗（-1）もキャッシュします。SVG は `presentation/image_loader` でラスタライズします。

### 内部 D&D（#587）

| メソッド | 説明 |
| --- | --- |
| `node_at(x, y)` | クライアント座標のツリーノードハンドル（ノードが無ければ `None`）。ドロップ先の解決に使う |
| `node_half_at(x, y)` | クライアント座標の `(表示 index, ノードハンドル, 行の下半分か)`（#1899）。行と行の間へ落とすピン留めの並べ替えに使う |
| `move_child(parent, child, slot)` | `parent` の子 `child` を `slot` 番目の手前へ移す（#1899）。ノードを作り直さないので展開状態・子孫は残る |
| `take_pending_drop()` | 確定した `PendingDrop`（宛先ビューの `HWND`・その**宛先ビューの**クライアント座標・修飾キーによる操作種別）を取り出す（`ILVN_DROP` 受信時） |

ドラッグ**元**のビューがドロップ確定時に `ILVN_DROP` を送り、駆動側は通知元のビューから `take_pending_drop()` で確定情報を引き取ります（ツリーが元なら `treeview_notify_handler`、リストが元なら `listview_notify_handler`）。宛先はその中の `target` HWND で決まるため、ツリー→リスト・リスト→ツリーのどちらの向きも同じ経路で扱えます。宛先がツリーだったときに `FileOperationController::resolve_drop_target` が `node_at()` でカーソル下のノードを引き、`item_map` の `VirtualPath` から宛先ディレクトリと宛先 FS を解決します（リストはフォルダー行なら当該フォルダー、ファイル行・余白なら現在ディレクトリ）。

#### ピン留めセクション内の並べ替え（#1899）

ピン留めセクション（`pinned://`）**直下のピン行**を掴んだドラッグは、同じセクションの中では転送ではなく**並べ替え**になります。ピンは登録レコードであって参照先のフォルダーではないためで、ツリーのピンノードの `Delete` がピン留めの解除である（#1755）のと同じ語彙です。行の上半分が「その行の手前へ」、下半分が「その行の後ろへ」で、行の中央に「そのフォルダーへ転送」のゾーンは作りません——中央を転送にすると、並べ替えのつもりのドロップが実フォルダーの移動へ化ける事故が構造的に残ります。実体の移動は一覧ペインから行えます。

`resolve_drop_target` の戻り値 `ResolvedDrop` がこの返し分けを持ち（タグノードへの付与、#1770 も同じ列挙の 3 つ目の腕です）、可否カーソルと投入の 4 か所（`drop_effect_at` / `external_drop_effect_at` / `handle_internal_drop` / `handle_external_drop`）が網羅マッチで受けます。前置ガードを 4 つ並べる形にしないのは、入口が増えたときに片方だけ取り残されるためです。

判断には宛先だけでは足りません。**ローカルピンのドラッグは `CF_HDROP` の OLE ドラッグ**（`SHDoDragDrop`）なので、Explorer から同じフォルダーを持ってきたドラッグとデータだけでは区別が付きません。そのため `UiState::pinned_drag_source` にドラッグ開始点で「ツリーのピンを掴んだ」ことを記録し（`arm_pinned_drag`）、**ドラッグの終端で必ず畳みます**（OLE はモーダルから復帰した時点、手動内部 D&D は `finish_drag` / `cancel_drag`）。畳み損ねると、ピンを選んだままの外部ドラッグが並べ替えに化けます。右ボタンドラッグは武装しません——あちらはドロップ時にコピー / 移動 / ショートカットのメニューを出しますが、並べ替えにはその 3 択が無いためです。

ホバー先の判定は vpath ではなく**構造**（`TreeController::is_pinned_section_node`）で行います。ピンノードの `item_map` が持つのは参照先の実 vpath なので、同じフォルダーが実階層にも現れていると URL だけでは区別できません。

展開したピンの**中の子**（実フォルダーのノード）は並べ替えの対象外ですが、**転送の宛先にもしません**。ピンを掴んでいる間は `TreeController::is_within_pinned_section` が真になる行——見出し・ピン行・展開したピンの子孫すべて——を `resolve_drop_target` が拒否します（カーソルは禁止になり、離しても何も起きません）。ここを素通しすると、展開済みのピンを跨いで上下へ運ぶ途中で指を離しただけで**掴んだピンの参照先がその子フォルダーへ移動**し、「セクションの中では並べ替えしか起きない」という規約が展開しているときだけ破れます。武装していないドラッグ（外部からのファイル）には掛からないので、ピンの子フォルダーへの転送は従来どおりできます。

挿入位置は `PinnedFolderManager` の並びで数えた `slot`（`slot` 番目の手前。件数と等しければ末尾）で、`PinnedFolderManager::reorder` / `TreeItemModel::move_child` がどちらも「取り除く前の並び」で受けます。挿入線の描画（`DropHighlight::Insertion`）も同じ述語（`pinned_insertion_row`）を通るので、線が出ている位置と実際に入る位置が食い違いません。挿入線が出ている間はスプリング展開を止めます——ホバー先のピンが展開されると、カーソルの下で行がずれて狙った位置に落とせなくなるためです。

後始末（config 即保存・ジャンプリスト・ツリー差分・`pinned://` 一覧とホームの追従）はピンの増減と同じ 1 か所を共有します（`file_operation_controller::pin::reorder_pin`）。ツリーは全体を作り直さず `move_child` で並びだけを動かします——ピンは展開できて子を持つので、セクションごと作り直すと展開済みのピンの下が全部畳まれます。

#### タグノードへのドロップはタグの付与（#1770）

ツリーの「タグ」節のタグノード（`tag://{id}`、#1318）へ項目をドロップすると、転送でも並べ替えでもなく、そのタグの**付与**になります。`resolve_drop_target` は `ResolvedDrop` の 3 つ目の腕 `TagAssign(TagId)` としてこれを返し分け、可否カーソルと投入の同じ 4 か所（`drop_effect_at` / `external_drop_effect_at` / `handle_internal_drop` / `handle_external_drop`。外部ドロップの投入本体は `handle_external_drop` から呼ぶ `plan_external_drop` が受けます）が網羅マッチで受けます。可否カーソルは常に Link（キーを 1 つでも導けるとき）で、Ctrl / Shift の修飾キーは見ません。

セクションの見出し行（`tag://` 自身、`is_tag_root`）はどのタグに付けるか決まらないため `None` を返し、宛先にしません。

ピン留めセクション内で武装したドラッグ（#1899）であっても、放した先がセクションの外なら並べ替えの制約（`is_within_pinned_section`）は掛からず、タグノードへ落とせば通常どおり付与になります——**タグが付くのはピンの参照先フォルダー**で、ピンのレコード自体には付きません。

右ボタンドラッグでドロップ時メニュー（コピー / 移動 / ショートカット作成）を出す経路は、`drop_assigns_tag` が宛先を先に判定し、真ならメニューを出さずそのまま付与します。付与対象の同一性キーの導出・確認や履歴が無いことなど、付与そのものの詳細は [tags.md のサイドバーのタグノードへ D&D](tags.md#サイドバーのタグノードへ-dd1770) を参照してください。

ドラッグ中のビュー端でのオートスクロールと、フォルダー上滞留 700ms でのスプリングローディング（ツリーは自動展開 #590 / リストは画面遷移 #902）はビュー側に閉じています。ツリーは `ILVN_SPRING_NAVIGATE` を送らず、展開だけで完結します。詳細は [listview.md のスプリングローディング](listview.md#スプリングローディング590--902) を参照してください。

`get_handle()` / `set_focus()` / `invalidate()` / `set_visible()` も提供します。位置・サイズは `windows/main_window_layout.rs` が `get_handle()` を `DeferWindowPos` へ渡して与えます（#1194 でビュー側の `resize()` は廃止）。

---

## 4. ビューから駆動側への通知

ツリーはネイティブ TreeView の `TVN_*` / `NM_*` ではなく、`ItemListView` の独自 `WM_NOTIFY` 通知コード `ILVN_*` を親へ送ります（#480 Phase G-3）。`treeview_notify_handler` が受けるのは次の 10 種です。

| 通知 | 受信時の処理 |
| --- | --- |
| `ILVN_TREE_SELECTION_CHANGED` | 選択ノードへナビゲート（未ログインのクラウドルートはログイン確認のみ） |
| `ILVN_EXPAND_NEEDED` | 未ロードノードの子を遅延 populate |
| `ILVN_TREE_EXPANSION_CHANGED` | ツリー監視の再追従（#537）＋可視ノードのロール解決投入（#1104） |
| `ILVN_VIEWPORT_CHANGED` | 可視ノードのロール解決投入・範囲外の in-flight キャンセル |
| `ILVN_GOT_FOCUS` | 最後にフォーカスしたペインをツリーとして記録し、コマンドの可否を再計算 |
| `ILVN_DROP` | 内部 D&D の確定（#587） |
| `ILVN_RENAME_COMMIT` | その場編集の確定（#1050） |
| `ILVN_MIDDLE_CLICK` | 中クリックされたノードをバックグラウンドの新規タブで開く（#1418） |
| `ILVN_TREE_MODIFIER_CLICK` | 修飾キー付きクリックの行き先（#1468。下の「修飾キークリック」） |
| `ILVN_BACKSPACE` | 選択ノードの親へ移動（#656。`current_path` ではなく選択ノード基準） |

プログラム的な `select_node()` / `expand_node()` / `collapse_node()` では通知を送りません（ナビゲーションのループ防止）。そのぶん、可視集合の変化にどう追随するかは後述の #1104 の表のとおり駆動側の責務です。

### 修飾キークリック（#1468）

ツリーのノードは、押し方によって**開く場所**が変わります。

| 押し方 | 開く場所 | 合流点 |
| --- | --- | --- |
| 左クリック | アクティブペイン（通常のナビゲート） | `ILVN_TREE_SELECTION_CHANGED` |
| `Alt` + 左クリック | アクティブペインのバックグラウンド新規タブ | `tab_ops::open_path_in_background_tab` |
| 中クリック（#1418） | 同上 | 同上 |
| `Ctrl` + 左クリック | もう一方のペイン（単一ペイン表示なら 2 ペインにしてから開く、#1496） | `NavigationController::open_path_in_other_pane` |

**修飾キー付きのクリックは選択を動かしません。** 中クリックと同じ規約で、ハイライトを置いたまま何度でも送れます。そのため対象は選択ノードではなく**押されたノード**をビューが控えて渡します（選択から引くと、押していない場所が開きます）。

判定の粒度は中クリックに揃えて**行全体**です。展開トグル ▶ の上でも「開く」が優先され、展開/折りたたみにはなりません。修飾キー無しの左クリックだけが glyph の領域を見ます（`input::click_in_expander`）。#1418 の中クリックが既に同じ扱い（glyph の上でも新規タブが開く）なので、修飾キーの側だけ別規則にはしていません。

判定はビュー側の純関数 `modifier_click_action(ctrl, alt)` の 1 か所です。`Ctrl` と `Alt` の**同時押しは横取りしません**——どちらを優先しても片方の利用者には誤爆になるので、意図が確定しているときだけ奪って、曖昧なら通常のクリックへ落とします。`Shift` は見ません（ツリーに範囲選択が無いため意味を変えません）。

**差し込む位置は D&D の判定より後です。** `Ctrl` + ドラッグはシェル標準の「コピー」修飾で、`WM_LBUTTONDOWN` の `DragDetect` が閾値超えを拾って D&D へ入ります。判定を前へ出すと、ツリーからの `Ctrl` + ドラッグが「もう一方のペインで開く」に化けてコピーが始められなくなります。ここへ落ちてくるのは閾値未満で離された＝クリックだったときだけです。`Alt` は `wparam` の `MK_*` に載らない（`MK_CONTROL` / `MK_SHIFT` とボタンだけ）ので `GetKeyState(VK_MENU)` で読みます。

一覧・グリッドではこの分岐を持ちません。あちらの `Ctrl` + クリックは選択のトグル（複数選択）で、ツリーはそれを持たない（`input::handle_click` がツリー枝で `ctrl` / `shift` を捨てている）ため、**ツリーでだけ修飾キーが空いています**。

**どの押し方にも右クリックメニューの対応物があります**——「新しいタブで開く」（#1418）と「もう一方のペインで開く」（#1496）。修飾キーは画面から見えないので、対応物が無いと機能そのものが存在を知られません。合流点も同じなので、押し方が違うだけで結果は一致します。

### 右クリックメニュー

右クリックは `WM_CONTEXTMENU` として親へ上がり、`MainWindowActions::show_tree_context_menu` が組みます（一覧のどのペインでもなかった場合の枝）。**対象は押したノード**で、決めるのは `context_menu_target` の 1 か所です（#1742）。この関数は一覧と共有しています（#1753。規則が同型なので割ると片方だけ直る余地が残ります）。

| 出どころ | `lparam` | 対象 | 位置 |
| --- | --- | --- | --- |
| マウス | 押した点（スクリーン座標） | `node_at_point` のヒットテスト。**ノードの無い余白なら `None` ＝ 余白メニュー**（#1752） | 押した点 |
| キーボード（`Shift+F10`） | `(-1, -1)` | 選択ノード（無ければ余白メニュー） | 現在のカーソル位置 |

**選択ノードでは代用できません。** `WM_RBUTTONDOWN` はヒットテストが当たったときしか選択を動かさない（`hit_test` は最終行より下で `None`。`layouter` の `hit_test_below_last_row_is_none` がそれを規定）ため、余白を右クリックすると**離れた場所の選択ノード**向けのメニューが開きます。#1418 の「新しいタブで開く」だけだったころは誤操作が軽かったものの、#1735 で利用者の外部コマンドが同じメニューへ載ったことで、**押していないフォルダーを対象に外部プロセスが起動する**経路になりました。一覧が「押した点の下に行があるか」で項目/余白を分けている（#884、[listview 仕様](listview.md#右クリックの分岐)）のと同じ判定です。

`lparam` に載るのは**押した点**で、解放位置ではありません。右ボタンドラッグの保留（#590）を経て閾値未満で離された経路は `WM_CONTEXTMENU` を自前で送りますが、そこも押下点（`ViewState.dnd.rdrag` に控えた座標）を載せます。ここを解放位置にすると、選択されるのは押下行なのにメニューの中身は解放位置の行になり、**同じメニューの中で「ユーザーコマンドの対象」と「新しいタブで開く」の対象が分裂**します（行境界の近くで押して数 px 動かして離すと起きる。解放位置が余白ならメニューごと出ません）。

**マウスジェスチャ（#1436）が有効な右押下も同じ合流点を通ります。** 余白（`[mouse_gestures] on_items = "gesture"` ならノードの上も）の右押下は方向列の追跡へ回り、1 画も成立せずに離されたときだけ、右ドラッグ保留と同じ `open_context_menu_at_press` を経て押下点でメニューを出します。1 画以上動いて割り当てられたコマンドがあれば `WM_COMMAND` の投函だけで終わりメニューは出ず、割り当てが無ければ何も起きません。詳細は[設定仕様 1.34](../operations/configuration.md#134-マウスジェスチャmouse_gestures)。

**キーボード由来だけを選択ノードへ落とす**のは、打鍵とカーソル位置が無関係だからです。ここをヒットテストに揃えると「カーソルがたまたま余白にある間は `Shift+F10` が効かない」という別の穴が開きます（`Shift+F10` は `WM_SYSKEYDOWN` として届き、未割当なら `key_event_filter` が既定処理へ委ね、`DefWindowProc` が `WM_CONTEXTMENU` を生みます）。

#### ノードの上（項目メニュー）

| 項目 | 出る条件 |
| --- | --- |
| 新しいタブで開く（#1418） | 常に。ツリーは `item_map` に確定した `VirtualPath` を持つので、出せない種類が無い |
| もう一方のペインで開く（#1496） | 常に。同じノードを別の場所で開く 2 項目目なので新しいタブの真下に並ぶ。ペインが 1 枚なら実行時に 2 枚目を作る（[コマンド仕様](../operations/commands.md#もう一方のペインで開く)） |
| ピン留めを解除 | `pinned://` セクション直下のノード（判定は vpath ではなく**構造**——クラウドサービスルートをピン留めしても区別が付くように） |
| 接続先の管理 | クラウドサービスルート |
| ユーザーコマンド（#1735） | `[[user_commands]]` に `context_menus = ["tree"]` を書いた登録。区切り線のあと末尾へフラットに並ぶ |

ユーザーコマンドの掲載規約は一覧側（#1440、[listview 仕様](listview.md#ユーザーコマンドの掲載1440)）と同じで、違うのは**マクロの対象**だけです。ツリーからは `$F` / `$N` / `$D` / `$MF` が押したノードから埋まります（[コマンド仕様](../operations/commands.md#ユーザーコマンド)）。ノードと設定スナップショットは `PopupRequest` の `data` に載せて選択の確定まで持ち回り、動的帯の id は `WM_COMMAND` へ流さずその場で起動します——`WM_COMMAND` は id しか運べず、受信側が設定を読み直すと**開いている隙に並べ替わった別の外部プロセス**が起動するためです。

#### 余白（背景メニュー、#1752）

上の 4 つはどれもノードを対象に取るので、余白では 1 つも成り立ちません。そこで**場所に依らない項目だけ**を並べた別のメニューへ差し替えます。Explorer もナビゲーションウィンドウの余白では選択ノードに依存しない表示オプションだけを出しており（2026-08-17 に実測）、分け方は同じです。

| 項目 | コマンド名 | 動作 |
| --- | --- | --- |
| 現在のフォルダーまで展開 | `tree-reveal-current` | ツリーの展開・選択をアクティブペインの現在地へ揃え直す。**セクション見出しも開く** |
| すべて折りたたむ | `tree-collapse-all` | ルートから孫まで畳む。セクション見出しの折りたたみは保存時に `collapsed_tree_sections` へ載り、ノードの展開は `expanded_tree_nodes` が空になる（#659 / #1456） |
| 現在のフォルダー以外を折りたたむ | `tree-collapse-others` | 上の 2 つの合成（#1468）。畳んでから現在地まで開き直すので、現在地へ至る枝だけが残る |

「現在のフォルダーまで展開」は `TreeController::reveal_current_path` で、URL 追従の `sync_tree_with_current_path` とは**セクション見出しを開くかどうかだけ**が違います（実体は 1 本で、`SectionExpansion` で切り替えます）。追従の側がセクションを触らないのは、ナビゲーションのたびに折りたたみの設定を上書きしないためですが（#659）、この操作は利用者がまさにそれを求めて押したものなので開きます。**ここを分けないと「すべて折りたたむ」と対になりません**——実機では、畳んだ直後に追従の側を呼ぶと祖先の `C:\` / `C:\Windows` に展開の印は付くのに `drives://` が畳まれたままで、画面上は何も起きませんでした（ツリーの縦スクロールの `nMax` が 240 のまま動かない）。

「現在のフォルダー以外を折りたたむ」（#1468、Directory Opus の Collapse 相当）は `TreeController::collapse_to_current_path` で、**全部畳んでから現在地まで開き直す**ものです。畳んでも子は捨てない（`TreeItemModel::collapse_all` は可視状態だけを落とす）ので、開き直しは読み込み済みの枝なら同期で終わります。「畳まない枝」を別に数え直さないのは、祖先チェーンの列挙・セクション見出しの扱い・非同期ロードのリトライを `reveal_current_path` が既に持っており、二重に持つと同じ規則が 2 か所へ割れるためです。後始末（監視の再追従・ロール解決の投入）はビューを直に畳んで `reveal_current_path` の末尾へ 1 回だけ任せます——`collapse_all_nodes`（コントローラー側）は自分で `on_tree_expansion_changed` を呼ぶので、そちらを経由すると同じ後始末が 2 度走ります。

Explorer から移植できたのが上の 2 つだけなのは、**NextFiler にはセクション単位の表示トグルが 1 つも無い**ためです。Explorer の「この PC を表示」「ネットワークを表示」に当たるものを探すと、ドライブ / ネットワーク / ごみ箱は無条件表示、`cloud://` と `sync://` と `wsl://` は「子が空なら見出しごと出さない」自動判定、`tags` だけ設定を持ちますがそれは**タグ機能そのもの**のスイッチ（行のバッジもタグ列も消える）で、ツリーの表示トグルではありません。

**どの項目もコマンドレジストリに登録済みにします**（`tree-reveal-current` / `tree-collapse-all` / `tree-collapse-others`）。出どころがこのメニューだけだと、ツリーが行で埋まって余白が無いときに一生開けない項目になるためです（#1530 と同型）。登録してあればコマンドパレットからも `[keybindings]` からも届きます。既定のキー割当は持たせません（#1379 の決定）。

**`[[user_commands]]` の帯はここには並べません。** `context_menus` に「ツリーの背景」を足すと、マクロの対象になるノードが無いためアクティブペイン（＝押した場所とは別の場所）を指すしかなく、`$F` / `$D` が押していないフォルダーを指したまま外部プロセスが起動します——#1742 で塞いだ穴を逆向きに開けることになります。一覧の `background` スコープが同じ扱いにできるのは、そちらには「見ているフォルダー」という自然な対象があるからです。マクロを使わない登録だけ載せる規約も採りません（#1440 の「掲載時に起動できるかは見ず、実行時にトーストが理由を言う」と判定が 2 か所へ割れます）。

---

## 5. 非同期展開フロー

1. ユーザーがコンテナノードを展開 → ビューが展開待ちノードを保持し、`ILVN_EXPAND_NEEDED` を通知。
2. `treeview_notify_handler` → `tree_controller` が `take_pending_expand()` で対象ノードを取得し、`item_map` から `VirtualPath` を解決して `JobManager` の **Concurrent レーン**へ列挙ジョブを投入（`request_tree_expansion(…, ExpansionTarget::TreeNode(node), …)`）。同じノードに先行ジョブが残っていればキャンセルし、`in_flight_expansions` を新しい `JobId` で上書きする。
3. 取得完了後、`AppMessage::TreeExpandComplete` を `post_app_message`（`WM_APP_DISPATCH` を `PostMessageW`）で親ウィンドウへ通知。
4. 受信側が `ExpansionTarget` で宛先を振り分け、`TreeNode` なら `handle_tree_expansion_complete` が `JobId` を照合して古い completion を捨て、`set_children()` で子を取り付ける。

このジョブはパンくずのシェブロンフライアウト（#825）も使います（宛先 `ExpansionTarget::BreadcrumbFlyout`）。列挙の中身（フォルダーだけ・隠しと常時非表示パターン（#1457）は設定どおり・名前順）は共通で、違うのは結果の届け先だけです。

ノード選択時は `selected_node()`／選択変化通知（`ILVN_TREE_SELECTION_CHANGED`）でノードハンドルを取り、`item_map` から `VirtualPath` を引いて `NavigationController::navigate_to_path()` でペインのナビゲーションと連動します。`item_map` の値を直接使うため、パスと乖離する表示名（`gdrive://{id}` 等）もそのまま保たれます。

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

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `application/tree_item_model.rs` | ツリーの表示データモデル（アリーナ） |
| `application/roles_updater.rs` | 可視ノードの非同期ロール（アイコン等）解決 |
| `application/job_manager.rs` | 遅延展開（Concurrent レーン）・ロール解決ジョブの投入とキャンセル |
| `presentation/theme` / `presentation/dark_mode` | カラー・DPI・ダークモード |
| `presentation/icon_helper` | シェルアイコン取得・セクション見出しアイコンの単一ソース |
| `presentation/image_loader` | セクション見出し／クラウドのブランド SVG を `HICON` へラスタライズ（#656） |

---

## 7. リソース管理

- ビューの `HWND` は親ウィンドウの破棄に伴い自動破棄されます。
- カスタムアイコン用イメージリスト（`custom_icon_from_svg()` / `add_custom_icon()` が使う自前生成分）は破棄時に `ImageList_Destroy` します。システム共有のイメージリストは破棄しません。
- node→`VirtualPath` 対応などの bookkeeping は駆動側（`tree_controller`）が安定ハンドルをキーに保持します。子を差し替える前に `clear_tree_subtree_state()` で子孫の登録と in-flight ジョブを掃除し、古い「解決済み」フラグが新しいノードへ持ち越されないようにします。

## 展開状態の永続化（#1456）

ツリーで開いていたフォルダーノードは、終了時に config の `window.expanded_tree_nodes` へ
書き出し、次回起動で開き直します。セクション見出しの折りたたみ（`collapsed_tree_sections`、
#659）とは**別のキー**で、向きも逆です——見出しは「折りたたみ側」を、ノードは「展開側」を
持ちます。見出しは数が固定で既定が展開、ノードは数が可変で既定が未展開だからです。

### 何を保存するか

収集は `TreeController::collect_expanded_nodes`。述語は監視対象の収集
（`watchable_tree_nodes`）と同じ **「可視ツリー上にあり、かつ展開中」** です。
`is_node_expanded` だけで拾ってはいけません——畳んだ親の下のノードは expanded フラグを
保持したまま不可視になるので、親を畳んで終了したのに次回起動でその中身が開きます。

対象は `TreeController::is_persistable_expansion_path` が通したパスだけです。

| 除外するもの | 判定 | 理由 |
| --- | --- | --- |
| クラウド・接続型 FS・書庫 | `as_physical_path()` が `None` | 起動しただけで OAuth のリフレッシュや SFTP の接続が走る |
| ネットワーク（UNC・マップされたネットワークドライブ） | `is_network_path` | `\\wsl.localhost\<名前>` へ触ると 9P マウントが起きてディストリビューションが起動する（#658）。切断中の共有は列挙が長時間ブロックする |
| セクション見出しの疑似ルート | `is_absolute()` が false | 状態は `collapsed_tree_sections` が持つ。同じ状態を 2 か所で管理しない |

**この門は保存側と復元側で同じ関数を通します。** config は手で書けるので、保存側だけに
置いた門では塞げません。2 か所へ規則を写すと、片方だけ緩んでも気づけません。

並びは**浅い順**（同じ深さはパス順）で、上限は 200 件。切り落とすのは深い側なので、残った
枝の祖先は必ず一緒に残ります（祖先を失った枝は開き直せません）。同じ深さをパス順で
決定化するのは、`item_map` が `HashMap` で走査順が実行ごとに変わり、並べないと何も操作
していなくても保存のたびに config へ差分が出るためです。

**まだ開けていない前回分（`pending_expansions`）も一緒に書き出します。** ツリーの実状態
だけを見ると、復元の途中で終了したときに未復元の枝が「展開していない」として消えます
——深い枝の復元は 1 段ごとに非同期のラウンドトリップが要るので、起動してすぐ閉じるたびに
展開状態が段階的に痩せていきます。

### どう復元するか

起動時に `MainWindowInitializer::seed_pending_tree_expansions` が config から
`TreeViewState::pending_expansions` へ積み、`TreeController::apply_pending_expansions` が
祖先から順に消化します。積むのは `initialize` であって `build_tree_roots` ではありません
——あちらは設定変更やドライブ着脱の `rebuild_tree_roots` からも呼ばれるので、そこで積み
直すと「前回終了時の展開」が起動中に何度も蘇ります。

apply を呼ぶのは 2 か所です:

- `TreeController::start_pending_expansions` — 起動時の入口。**`notifier.set_hwnd` の後**に
  `main_window.rs` から 1 回だけ呼ぶ
- `handle_tree_expansion_complete` — 子が着いて次の段へ進めるようになった時

**URL 追随（`sync_tree_to_current`）からは呼びません。** あちらは `WM_CREATE` の初回列挙
からも走ります（`apply_initial_listing` → `apply_items_to_pane` → `PanelHost::url_changed`
→ `TreeViewPanel::on_url_changed`）。そこから子ロードを投入すると、完了通知の宛先がまだ
無いので **HWND=0 で破棄され**、しかも `in_flight_expansions` にエントリだけが残ります。
すると下記の「走行中は投げ直さない」ガードが以降の再投入を永久に塞ぎ、ツリーは**展開の印
だけ付いて子が 0 件**のまま止まります（実機で再現した不具合）。ロール解決・状態バッジ・
ディレクトリ監視・初回列挙の開き直し（#1956）が `main_window.rs` で撒き直されているのと
同じ制約で、同じ場所へ揃えてあります。

起動時の入口は、始める前に **`in_flight_expansions` を捨てます**。そこへ来た時点の台帳には
`WM_CREATE` 中に投入されて完了通知を失ったジョブしか入っていません（メッセージループはまだ
回っていない）。現在地が深い場所に復元されたセッションでは祖先チェーンの投入が先に台帳を
埋めており、残したまま始めるとその枝の復元がまるごと塞がれます。捨てても、遅れて届く
completion は `handle_tree_expansion_complete` の JobId 照合で破棄されるだけです。

プログラム的な展開は `ILVN_EXPAND_NEEDED` を飛ばさないので、**子のロードは自分で投げます**
（祖先チェーンを開く `sync_tree_to_current` と同じ事情）。投入の前に
`in_flight_expansions` を見て、走行中のジョブは投げ直しません——`submit_tree_expansion` は
先行ジョブを `request_cancel` して差し替えるので、同じ深さに待ち行列が複数あると（兄弟が
それぞれ展開されていた復元）走行中の列挙を互いに潰し合います。

**1 回の呼び出しで 1 巡だけです。** `item_map` は展開状態と無関係にツリー上の全ノードを
持つので、「今ツリーに居る」待ち行列の項目はその 1 巡で全部片づき、残るのは本当に子の
ロードを待つものだけになります。

### 止まり方

タイマーも回数上限も持ちません。待ち行列の 1 件は毎回かならず次のどれかへ落ちます:

| 状況 | 扱い |
| --- | --- |
| ノードが見つかった | 開いて待ち行列から外す。同じパスのノードが複数あれば**全部**開く（ピン留めセクションと実階層に同じフォルダーが載るため #657。片方だけ選ぶと、起動時にどちらが先にツリーへ現れたかで結果が変わる） |
| 親がロード済みなのに子が居ない | **消えたフォルダー**として捨てる |
| 親が未ロード | 子を取りに行かせて待つ（完了通知で戻ってくる） |
| 親がツリーにも無い | 持ち越したうえで、走査のあとの `prune_unreachable` が「親がツリーに居るか、親自身がまだ待ち行列に残っているか」で可否を決める |

到達可能性の判定を走査の中に置いてはいけません。判定材料が走査開始時のスナップショットになり、
**同じラウンドで親を捨てても子が残ります**。残った子は誰もロードを投げないので apply を呼ぶ
completion も来ず、待ち行列に永久に居座ります（`collect_expanded_nodes` が待ち行列ごと保存し直す
ため、config にも残り続けて上限 200 件の枠を食います）。`prune_unreachable` は**落ちなくなるまで
繰り返します**——1 巡だけだと、孫は「子がまだ待ち行列にいる」と見て残るためです。

ノードの照合は綴りの完全一致ではなく **Windows の同一性**（`path_identity::same_path`。序数・
大文字小文字非区別、#1502 / #1563）で行います。`expanded_tree_nodes` は手で書ける形で公開して
いるので `c:\work` と書かれることがあり、前回終了後に大文字小文字だけの改名が起きることも
あります。完全一致だとノードも親も見つからず、待ち行列から捨てられてその枝の展開が黙って
失われます。

ドライブルート（`path.parent()` が `None`）は `build_tree_roots` が**同期的に**取り付ける
ので、初回の apply で必ずツリーに居ます。ここが非同期だと `C:\` が 1 巡目で捨てられて
復元全体が壊れます。

### やらないこと

- **タブごとに別々の展開状態は持ちません。** ツリーはウィンドウに 1 本の共有ビューで、
  タブ切替が通るツリー側の入口（`TreeViewPanel::on_url_changed` →
  `sync_tree_with_current_path`）は祖先を開くだけで畳みません。つまり切り替えても開いた
  ままです。Directory Opus の「Remember expanded items for tabs」に当たる per-tab の
  記憶は別物で、共有ツリーの設計変更になります。
- `rebuild_tree_roots`（設定変更・ドライブ着脱）後の展開復元は行いません。
- 復元を無効化する設定トグルはありません。
