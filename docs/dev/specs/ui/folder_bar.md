# フォルダーバー（登録フォルダー常設バー）仕様

## 1. 概要

`FolderBar` は登録フォルダー（[登録フォルダー](../operations/registered_folders.md)）を **1 件 1 ボタン**で常時並べる自前描画コントロールです（#1431）。ヘッダー帯（Mica、#822）の**コマンドバー行の下に足す 3 行目**で、クリックでアクティブペインを移動し、ファイルのドロップでそのフォルダーへコピー / 移動します。

- **ウィンドウクラス:** 自前登録 `NextFilerFolderBar`（`WS_CHILD | WS_CLIPSIBLINGS`。既定は非表示で、`layout_header` が表示状態を見て可視にする）
- **親:** メインウィンドウの**直接の子**。ドロップの受け口（`ExternalDropTarget`）が `GetParent` の `GWLP_USERDATA` から `WindowState` を引くため、帯の内側の子にしない
- **実装ファイル:** `src/presentation/components/folder_bar.rs` ＋ `folder_bar/{state,renderer,event_handler,accessible}.rs`（`accessible.rs` は支援技術への公開。[アクセシビリティ](../../development/accessibility.md)）
- **コントローラー:** `src/presentation/windows/window_state/folder_bar_controller.rs`（`FolderBarController`。一覧の同期とバーからの要求の処理）

描画・hover・親への通知はパンくず（#676）とコマンドバー（#677）の流儀に揃えてあります。

| 操作 | 結果 |
| --- | --- |
| 左クリック | アクティブペインでそのフォルダーへ移動 |
| 中クリック | 新しいタブで開く（`open_path_in_background_tab`。設定 `new_tab_find_existing` も効く） |
| 右クリック / `Shift+F10` / アプリケーションキー | ポップアップ［開く・新しいタブで開く・もう一方のペインで開く］ |
| 「»」のクリック | 入りきらなかった登録フォルダーのポップアップ一覧。選ぶとアクティブペインで移動 |
| ファイルのドロップ | そのフォルダーへコピー / 移動（§7） |

---

## 2. 表示・非表示

既定は**非表示**です（`window.show_folder_bar = false`）。入口は 3 つです。

| 入口 | 内容 |
| --- | --- |
| 表示メニュー「フォルダーバー(&6)」 | `IDM_VIEW_FOLDER_BAR`。チェック付き。表示メニューの英字キーは尽きているので、空いていた数字の `6` をニーモニックにしている |
| コマンドパレット | `toggle-folder-bar`（別名 `folder-bar` / `bookmark-bar`）。既定キーは配らない（`[keybindings]` で割り当て可能。[コマンド仕様](../operations/commands.md)） |
| 設定ダイアログ「登録フォルダー」パネル | 「フォルダーバーを表示する」チェックボックス（`ID_BM_SHOW_FOLDER_BAR`）。表示パネル（`panel_display`）は満杯のため、登録フォルダーの置き場であるこちらに置く |

状態は `LayoutState::show_folder_bar` が持ち、`window.show_folder_bar` へ永続化します（[設定・構成](../operations/configuration.md)）。切り替えの入口は必ず `LayoutController::apply_bar_visibility` を通します（Mica の延長量・トーストの下端余白・レイアウトの引き直しをまとめた合流点。[レイアウト 2.3](layout.md#23-ヘッダー帯omnibar-行--コマンドバー行--フォルダーバー行)）。

- 隠すと `Tab` 巡回の立ち寄り先からも外れます（`TabCycle::of` が `show_folder_bar` を見る）。隠す時点で帯にフォーカスがあれば、`rescue_focus_from_hidden_bar` がアクティブペインへ戻します。
- 帯の高さは行の高さと行間の 2 項がまとめて足し引きされます。コマンドバーを隠していても、フォルダーバーだけを出せます（アドレスバー行の直下に詰まる）。

---

## 3. 構造体

```rust
pub struct FolderBar {
    handle: HWND,
    state: Box<FolderBarState>,
    tooltip: Option<Tooltip>,
    tooltip_capacity: usize,
    parent: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | 自前ウィンドウクラス `NextFilerFolderBar` のハンドル |
| `state` | `Box<FolderBarState>` | `GWLP_USERDATA` 経由で `wnd_proc` と共有する可変状態 |
| `tooltip` | `Option<Tooltip>` | ボタン + 「»」ぶんのツールを持つツールチップ（§9） |

`FolderBarState` は登録の一覧（`items`）と**その世代**（`generation: Option<u64>`。まだ一度も受け取っていなければ `None`）、並べたボタンの矩形（`layouts`）、「»」の矩形（`chevron_rect`）、0 件のヒント文の矩形（`hint_rect`）、hover フェード（`hover`）、左 / 中 / 右ボタンの押下位置（`pressed` / `middle_pressed` / `right_pressed`。別々に持つ）、キーボードフォーカス（`focused`）、ファイルのドラッグが指しているボタン（`drag_hover`）、配色・フォント・DPI・Mica 可否を保持します。

`HitZone` は `Button(index)`（値は**登録の index**で配置の添字ではない）と `Chevron` の 2 種です。

### トレイト `FolderBarOperation`（`components/specs.rs`）

`WindowState` は `Option<Box<dyn FolderBarOperation>>`（`UiComponents::folder_bar`）として持ち、テストでは `MockFolderBar` に差し替えます。

| メソッド | 説明 |
| --- | --- |
| `set_folders(generation, folders)` | 並べる登録フォルダー（`FolderBarItem { label, path }`）とその世代を渡す。世代も中身も同じなら何もしない。項目が入れ替わったら押下・hover・ドラッグの指し先を捨てる |
| `generation()` | いま並べている一覧の世代 |
| `hidden_indices()` | 入りきらず「»」へ回った登録の index |
| `resize(x, y, w, h)` / `set_visible(visible)` | 配置と表示 |
| `apply_theme(theme, font, dpi)` / `set_mica_active(active)` | 配色・フォント・DPI と Mica 可否の反映 |
| `apply_accessible_name()` | 支援技術向けの名前を現在のロケールで載せ直す（`acc-name-folder-bar`） |
| `invalidate()` | 再描画 |

---

## 4. レイアウト

行の高さは `constants::layout::FOLDER_BAR_HEIGHT`（28、96dpi）、上の行との間は `HEADER_ROW_GAP`。配置は `MainWindowLayout::layout_header` が決めます（コマンドバーを出していないときはその行ごと詰める）。ウィンドウ ID は `constants::id::FOLDER_BAR`。

ボタン列は `recompute_layout` が組み直します（幅・登録・フォント・DPI が変わるたび）。

| 項目 | 値（96dpi） |
| --- | --- |
| 左右余白 `SIDE_PADDING` | 4 |
| ボタン間 `BUTTON_GAP` | 2 |
| ボタン内余白 `BUTTON_PADDING` | 6 |
| グリフ `ICON_SIZE` ＋ 文字との間 `ICON_TEXT_GAP` | 16 ＋ 4 |
| ボタンの最大幅 `BUTTON_MAX_WIDTH` | 200（超えるラベルは省略記号で切る） |
| 「»」の幅 `CHEVRON_WIDTH` | 28 |
| 縦の内側余白 `VERTICAL_INSET` / 角丸 `CORNER_RADIUS` | 2 / 4 |

1 ボタンの幅は「余白 + グリフ + 間 + ラベルの実測幅 + 余白」を最大幅で頭打ちにしたものです。

### 入りきらないとき（`fit_count`）

純関数 `fit_count(widths, avail, gap, chevron_w)` が「何個置けるか」と「『»』を置くか」を返します。

- 全部入るなら「»」は置かない。
- 入らないときは「»」の幅（と手前の間隔）を**先に確保**して、残りに入るところまで先頭から並べる（はみ出して描くより落とす。コマンドバーと同じ規則）。
- 1 個も入らなくても「»」は置く（入りきらなかった全部への入口になる）。
- 登録順は利用者が並べ替えた優先順位なので、**後ろから溢れさせる**。

「»」は `FolderBarController::on_overflow_requested` でポップアップを開き、`hidden_indices()` の項目だけを並べます。

### 0 件のとき

ボタンも「»」も置かず、淡色のヒント文 `folder-bar-empty-hint`（「登録フォルダーはありません。フォルダーを登録するとここに並びます。」）を左寄せで描きます。キー名は書きません（`register-folder` は `[keybindings]` で付け替えられるので、固定のキーを案内すると付け替えた利用者に誤った案内になる）。

---

## 5. 描画

`renderer.rs` の `paint` がダブルバッファで描きます。通常時はボタンの枠も塗りも描かず帯と一体にし、hover / pressed / ドラッグの指し先のときだけ角丸バックプレートを敷きます（コマンドバーの `draw_button` と同じ規則）。

- **Mica 有効時（#822）:** 32bpp DIB（`GlassBuffer`）へ描き、ラベルは `TextTheme`（`DrawThemeTextEx` の `DTT_COMPOSITED`）でアルファ付きに載せる。GDI の `DrawTextW` はアルファ 0 で消える。バックプレートは `AaCanvas`（GDI+）、グリフは 32bpp の `DrawIconEx`。帯の地は塗らず Mica を透かす（背景は親の `WM_PAINT` が**アルファ 0 へ塗り戻す**。[レイアウト 2.3](layout.md#23-ヘッダー帯omnibar-行--コマンドバー行--フォルダーバー行)・[テーマ](theme.md)）。
- **Mica 無効時:** DDB ＋ 不透明の帯地 `bar_bg` へフォールバックする。
- **グリフ:** フォルダーのグリフ（`glyph::FOLDER`）を現在の色・DPI で `HICON` に焼いて持つ（`rebuild_icon`。テーマ・DPI 変更で焼き直す）。
- **配色:** コマンドバーの `CommandBarColors` を借り、ラベル色はパンくずの文字色、ヒント文はパンくずのシェブロン色（一段弱い）。
- **hover:** フェード（#682、入場 167ms / 退場 83ms）。`WM_TIMER`（ID 1）でコマ送り。
- **ハイコントラスト（#905）:** 塗らずに 1px 枠、角丸 0。
- **ドラッグの指し先:** 押下と同じ濃さのバックプレートで強調する（`drag_hover`）。フォーカス枠は状態に依らず描く。
- 「»」は UI フォントで `»` を描く（コマンドバーの「…」はコマンドの溢れで意味が違うので形を分けている）。

---

## 6. 入力

`event_handler.rs`。動作はすべて親への**投函**（`post_app_message`）で渡します。移動やポップアップは親の `WindowState` を書き換え、ポップアップはモーダルループを回すので、`wnd_proc` が握っている `&mut FolderBarState` の内側で走らせないためです（パンくずのフライアウトと同じ理由、#825 / #1714）。

| 入力 | 動作 |
| --- | --- |
| 左ボタン | 押下でフォーカスを取りキャプチャ。押下と離上が**同じ項目**だったときだけ `activate`（`same_zone`） |
| 中ボタン | 同上で新しいタブ（`new_tab = true`）。「»」では何もしない |
| 右ボタン | 押下と離上が同じ**ボタン**のときだけコンテキストメニュー（`context_menu_target`。「»」は対象のフォルダーを持たない） |
| `←` `→` | フォーカス移動。端で止まる（巡回しない）。順序は「ボタン群 → 『»』」（`focus_order`） |
| `Space` / `Enter` | フォーカス項目を開く（対になる `WM_CHAR` を捨てる。ポップアップのニーモニック不一致の警告音を防ぐ） |
| `Shift+F10` / アプリケーションキー | フォーカス中のボタンのコンテキストメニュー（ボタンの左下から開く） |
| `Tab` | 巡回の立ち寄り先: コマンドバー → **フォルダーバー** → ツリー（表示中だけ。`TabStop::FolderBar`）。着いたら `WM_SETFOCUS` が先頭の項目にフォーカス枠を出す。`WM_KILLFOCUS` で枠を消す |

ヒットテストの縦は矩形でなく帯全体で見ます（上下の余白でのクリックを落とさず、キャプチャ中に帯の外で離したクリックは項目扱いにしない）。

### 親へ渡すメッセージ

| `AppMessage` | 送るとき | 受け手 |
| --- | --- | --- |
| `FolderBarActivated { index, generation, new_tab }` | ボタンの左 / 中クリック・`Space` / `Enter` | `FolderBarController::on_activated` |
| `FolderBarContextMenuRequested { index, generation, x, y }` | ボタンの右クリック・`Shift+F10` | `FolderBarController::on_context_menu_requested`（ポップアップを開く。`&mut WindowState` を握らずに呼ぶ） |
| `FolderBarOverflowRequested { generation, x, y }` | 「»」 | `FolderBarController::on_overflow_requested`（同上） |

**宛先は登録の index と、その index を数えた世代の組**で渡します。投函から処理までの間に一覧が変わると、同じ index が別のフォルダーを指しうるためです。`FolderBarController::resolve(state, index, generation)` は世代が一致するときだけパスを返し、食い違えば要求を捨ててバーを張り替えます（別のフォルダーへ移動するより 1 回空振りするほうが害が小さい）。

移動は `NavigationController::navigate_to_path`（アクティブペイン）、新しいタブは `open_path_in_background_tab`（#1418）、もう一方のペインは `NavigationController::open_path_in_other_pane`（#1496）に合流します。

---

## 7. ドロップ（#1431）

ファイルをボタンへドロップすると、そのフォルダーへコピー / 移動します。一覧・ツリー・タブバーと同じ COM 実装 `ExternalDropTarget` に**面を 1 つ足しただけ**で、可否カーソル・修飾キー・右ドラッグメニュー・仮想ドラッグ・move の二重削除抑止は共有です。

- 面: `DropSurface::FolderBar(HWND)`（`ExternalDropTarget::for_folder_bar`）。`FolderBar::new` が `RegisterDragDrop` し、`Drop` で `RevokeDragDrop` する。
- 宛先: `DropDestination::RegisteredFolder { index, generation }`（[リストビュー](listview.md)「宛先の指し方」）。`folder_bar::drop_destination_at` が、バーへ `NFFB_DRAG_OVER` を送って「指しているボタンの index + 1」を受け、世代を同じ状態から読んで組む。ファイルのドラッグでないときは問い合わせない（hover を出さない）。
- 解決: `FileOperationController::resolve_drop_target` → `resolve_registered_folder_drop_target`。`FolderBarController::resolve` で世代を確かめ、**世代の不一致・範囲外・合成ビュー（`is_synthetic_view`。検索結果・タグの一覧）は拒否**する。FS は登録フォルダーへの転送・ツリーのノードと同じく、アクティブペインのナビゲーターで解決する（`resolve_fs`）。
- 「»」はドロップ先にならない。
- 以降の可否（`evaluate_drop`）・修飾キー・右ドラッグメニュー・投入（`submit_transfer`）は既存と共通。
- **手動内部 D&D（`drop_view_at`）は届かない**（タブバーと同じ）。
- **スプリング（滞留で移動）は無い。** タブバーのような滞留タイマーを持たない。指しているボタンの強調はメニュー中も残す（`cancel_dwell_before_modal` が何もしない）。
- **ドロップ説明（カーソル脇の「dstA へ移動」）を出す。** 背の低いバーのボタンは、シェルが描くドラッグ画像（大きなサムネイル）にちょうど覆われ、指しているボタンの強調が見えない（実機で確認）。そこでエクスプローラーと同じ `CFSTR_DROPDESCRIPTION` をドラッグ中の `IDataObject` へ書き、宛先の名前と効果を文字で出す（`itemviews/drop_description.rs`。文言は `drop-desc-move` / `drop-desc-copy` / `drop-desc-link`、`%1` はシェルが `display_label()` に置き換える）。出すのは**ボタンを可で指しているときだけ**（`description_target`）で、外れたら・離れたら・ドロップしたら外す。#2745 でタブバー・一覧・ツリーへ広げた（同じ受け口 `ExternalDropTarget` なので規則は共通。宛先名の引き方と文言の出し分けは下）。`IDataObject` は `DragOver` に渡らないので `DragEnter` で控える。
  - 書き込むだけでは出ない（実機で確認）。2 つ要る: ①説明を出している間は `DragOver` のたびに、ドラッグ画像の窓（データの `DragWindow` 形式に窓ハンドルがある）へ `DDWM_UPDATEWINDOW`（`WM_USER + 3`）を投函して描き直させる（`drop_description::post_update`。窓はドラッグごとに 1 回だけ `drag_window` で引いて控える）。書き換えた直後に 1 回送るだけでは、続く `IDropTargetHelper::DragOver` が表示を作り直して説明を落とし、次に書き換えるまで出ない（実機で確認）。**外した後も、そのドラッグで一度でも書いていれば送り続ける**——外した直後の 1 回だけでは、効果が可のまま（右ドラッグでタグノードから通常のフォルダーへ移る等）だと前の文言が残る（#2745 で実機確認。禁止へ変わる外し方は印ごと消えるので出ない）②ドラッグ元が `IDragSourceHelper2::SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT)` を立てて画像を初期化している。NextFiler 自身のドラッグ（`drag_source::run_file_drag`）は `SHDoDragDrop` の前に同じ窓・同じデータで `InitializeFromWindow` をフラグ付きで済ませる。エクスプローラーからのドラッグは元から立っている。このフラグはどのドロップ先にも効くので、NextFiler から**外部**（エクスプローラー・デスクトップ）へドラッグしたときも相手の説明（「移動先: …」）が出るようになった。
  - 宛先名と文言は `FileOperationController::drop_label_at` が決める。種類分けは可否カーソル・投入と同じ `resolve_drop_target` を通す（別々に導くと「移動」と出したのにタグ付与になる、といった食い違いになる）。
    - フォルダーバーのボタン → 登録フォルダーの `display_label()`
    - タブ → 帯が今表示している見出し（`TabControlOperation::caption`）
    - 一覧のフォルダー行 → その行の名前。余白・ファイル行 → そのペインのアクティブタブの見出し
    - ツリーのノード → ノードの表示文字列
    - タグノード（#1770）→ 「タグ「X」を付ける」（`drop-desc-tag`。画像はリンク）
    - ピン留めセクション内の並べ替え（#1899）→ 「ここへ並べ替え」（`drop-desc-reorder`）。転送ではないので「移動」と書かない
    - 名前はどれも**シェルへ問い合わせずに**引く（`Tab::get_name` の表示名問い合わせは到達不能な NAS で固まる。`DragOver` のたびに呼ばれる）。見出しが無いときはパスだけから作る
    - **列挙中のタブは見出しを使わない。** 見出しは列挙完了まで更新されないのに、現在地（＝宛先）は最初のバッチで進むので、旧フォルダー名を出すと転送先と食い違う。列挙中はカスタム名（#1437）→ パスだけから作った名前
  - 書くのは**宛先か効果が変わったときだけ**（`description_step`。`DragOver` はマウスが止まっていても繰り返し来るうえ、エクスプローラーからのデータはプロセス越しのプロキシ）。外すのは自分が書いたときだけ（他の面やドラッグ元の説明を消さない）。
  - **右ドラッグの間は出さない。** 離すとメニューで効果を選ぶので、修飾キーから求めた「移動」「コピー」はまだ決まっていない。タグノードだけは右ドラッグでもメニューを出さず付与する（#1770）ので出す。
  - **クラウド・書庫が元の仮想ドラッグ（#597）では出ない。** `run_virtual_file_drag` はドラッグ画像そのものを作らず（`DoDragDrop` を画像なしで呼ぶ）、自前のデータオブジェクトは `SetData` を受けて捨てる。説明はドラッグ画像の窓が描くので、画像の無いドラッグでは書いても出ない。手動内部 D&D（`drop_view_at`）は OLE を通らないので書く先が無い。

---

## 8. 一覧の同期

登録フォルダーは全窓で 1 つの `RegisteredFolderManager` を共有し（#798）、変更の経路は多くあります。各経路にバーの更新を覚えさせる代わりに、**manager が中身の変わるたびに世代を進め**、バー側が世代を照合して食い違ったときだけ張り替えます。

- `RegisteredFolderManager::generation()` / `snapshot()`（[登録フォルダー §2](../operations/registered_folders.md)）。中身が実際に変わった変更でだけ進み、何も変えない呼び出しでは進まない。
- `FolderBarController::sync(state)`: バーの世代と manager の世代を比べ、違えば `snapshot()` から `FolderBarItem { label: display_label(), path }` を組んで `set_folders`。照合は安いので、呼び出しが重なっても害は無い。
- `FolderBarController::notify_changed()`: 変更した側が呼ぶ。全窓へ `AppMessage::RegisteredFoldersChanged` を broadcast し、各窓が `sync` する（自窓も投函で受ける——呼び出し元は `&mut WindowState` を握った途中のことが多いため）。

`notify_changed` を呼ぶ経路:

| 経路 | 場所 |
| --- | --- |
| `Q`（`register-folder`）によるトグル | `file_operation_controller/folder_registration.rs` の `handle_toggle_registered_folder` |
| 項目の右クリックのトグル | 同 `handle_toggle_registered_folder_item` |
| クラウド接続ダイアログ | `command_handler/network.rs` |
| SharePoint の追加（3 か所） | `directory_listing_controller.rs`・`tree_controller.rs`・`main_window/app_messages.rs` |
| 設定のインポート（config の読み直し） | `LayoutController::reload_from_config`（登録フォルダーの `load_state` の直後） |

加えて、設定ダイアログは共有の manager を直接書き換えます。OK で全窓へ届く `on_settings_changed` が `show_folder_bar` を写したうえで `sync` します。**Cancel してもメモリ上の変更は残り通知は飛ばない**ので、`WM_ACTIVATE` でも自窓へ `RegisteredFoldersChanged` を投函して取りこぼしを拾います（モーダルを閉じた直後の `WM_ACTIVATE` は、そのモーダルを開いたハンドラーが `&mut WindowState` を握ったまま届くため、同期でなく投函にしている）。

起動時は `main_window_initializer` がバーを作った直後に一度 `sync` します。ロケール切替では `LocaleController` が `apply_accessible_name` を呼び直します。

---

## 9. ツールチップ

`components/tooltip.rs` の `Tooltip`（矩形単位のツール）を使い、**ボタン 1 個につき 1 ツール**でフルパス（`FolderBarItem::path`）を出します。「»」のツールは `folder-bar-overflow`（「その他の登録フォルダー」）。ツール数は登録数 + 「»」ぶんを確保し（最小 `TOOLTIP_MIN_CAPACITY` = 16）、足りなくなったら作り直します。使わないツールは空矩形・空文字で潰します。

---

## 10. アクセシビリティ

`accessible.rs`（MSAA、#1222 の `accessibility/bar.rs` の共通部品）。詳細は [アクセシビリティ](../../development/accessibility.md)。

- コンテナは `TOOLBAR`、名前は `acc-name-folder-bar`（「登録フォルダー」）。項目は `PUSHBUTTON`（名前は `display_label()`）、末尾に「»」（`BUTTONMENU` ＋ `HASPOPUP`）。既定アクションは「移動する」/「展開する」。
- 公開順は「登録フォルダー全件 → 『»』」。child id は登録の index 由来。
- **入りきらず「»」へ回ったボタンも `OFFSCREEN` で並べ、実行もできる**。実行は登録の index で送る（`do_default_action` → `activate`）ので画面に出ていなくても開ける（パンくずの省略された祖先と同じ考え方）。「»」は溢れがあるときだけ有効。
- 状態の変化は `notify_changes`（`wnd_proc` の処理後）が WinEvent で通知する。

---

## 11. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | 自前描画（背景消去は抑止） |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | hover 追跡（`TrackMouseEvent`） |
| `WM_TIMER`（ID 1） | hover フェードのコマ送り。進行中だけ張る |
| `WM_LBUTTONDOWN` / `WM_LBUTTONUP` | 左クリック（移動 / 「»」のポップアップ） |
| `WM_MBUTTONDOWN` / `WM_MBUTTONUP` | 中クリック（新しいタブ） |
| `WM_RBUTTONDOWN` / `WM_RBUTTONUP` | 右クリック（コンテキストメニュー） |
| `WM_GETDLGCODE` / `WM_KEYDOWN` | `←` `→` `Space` `Enter` |
| `WM_CONTEXTMENU` | キーボード由来（`lparam` が `(-1, -1)`）のときだけ、フォーカス中のボタンのコンテキストメニュー。`Shift+F10` は `WM_SYSKEYDOWN` で届くので `WM_KEYDOWN` では拾えず、`DefWindowProc` が `Shift+F10` とアプリケーションキーの両方をこれに変えて送ってくる（ドライブバーと同じ受け方）。マウスの右クリックは `WM_RBUTTONUP` が扱い `DefWindowProc` へ渡さないので、ここには来ない |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | フォーカス枠の表示 / 消去 |
| `WM_GETOBJECT` | 支援技術（MSAA）への公開。`OBJID_CLIENT` のときだけ `accessible::on_get_object` が答える |
| `NFFB_DRAG_OVER`（`WM_USER + 0x31`） | ファイルのドラッグ位置の問い合わせ。`lparam` はクライアント座標（`MAKELPARAM(x, y)`）。戻り値は「指している登録の index + 1」（0 = どこも指していない）。hover の表示も兼ねる（タブバーの `NFTB_DRAG_OVER` と同じ形） |
| `NFFB_DRAG_LEAVE`（`WM_USER + 0x32`） | ドラッグがバーを離れた・終わった（`drag_hover` を消す） |

---

## 12. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `constants::layout`（`FOLDER_BAR_HEIGHT` / `header_band_height`） | 行の高さと帯の高さ |
| `windows/main_window_layout.rs` | `layout_header` が配置・表示を決める |
| `window_state/folder_bar_controller.rs` | 一覧の同期・世代照合・移動 / ポップアップの処理 |
| `application/registered_folder_manager.rs` | 一覧の単一ソース（`generation` / `snapshot`） |
| `itemviews/external_drop_target.rs` | ドロップの受け口（`DropSurface::FolderBar`） |
| `glass_buffer::{GlassBuffer, TextTheme}` / `gdiplus::AaCanvas` | Mica 面への描画 |
| `components/tooltip.rs` | フルパスのツールチップ |
| `components/menu_builder.rs` / `window_state/popup_host.rs` | コンテキストメニューと「»」の一覧（自前ポップアップ。[popup_menu.md](popup_menu.md)） |
| `accessibility/bar.rs` | MSAA の共通部品 |
| `presentation/glyph_icon.rs` | フォルダーのグリフ |
| `keyboard/navigation.rs` | `TabStop::FolderBar`（`Tab` 巡回） |

---

## 13. リソース管理

- `state` は `GWLP_USERDATA` へ生ポインタで登録し、`Drop` で切り離してから `DestroyWindow` する（破棄後に `wnd_proc` が dangling を触らないため）。
- `Drop` は hover タイマーを止め、`RevokeDragDrop` してから破棄する。フォルダーのグリフ `HICON` は `DestroyIcon` で解放する（テーマ・DPI 変更の焼き直しでも旧アイコンを先に破棄）。
- ツールチップは `FolderBar` が持つ。親を共有する別のトップレベル窓なので破棄順に依存しない。
