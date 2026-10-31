# Toolbar（コマンドバー）仕様

## 1. 概要

`Toolbar` は Windows 11 Explorer のコマンドバー相当の帯です（#677）。**帯そのものが 1 枚の自前描画ウィンドウ**で、ボタンごとの子ウィンドウを持ちません。頻出コマンドを主ボタンとして帯へ直接並べ、低頻度コマンドは末尾の「…」オーバーフローメニューへ収めます。`DriveBar` を左端に組み込み、ヘッダー帯全体として管理します。

以前は素の `BS_PUSHBUTTON` を 6 個並べていましたが、#677 で自前描画へ置換しました。子ウィンドウを持たないのは見た目のためだけではありません。ヘッダー帯へ Mica を広げる（#822）には、帯を覆う GDI の子コントロールが居ないことが前提になります。`DriveBar` だけは機能・位置を維持するため子のまま残しています（それ自体も #832 で自前描画化済み。[drive_bar.md](drive_bar.md) 参照）。

コマンドの実体は [`menu`](../../../../src/presentation/components/menu.rs) の `IDM_*` で、クリック時は `WM_COMMAND(IDM_*)` を親へ送るだけです。メニューバー・コマンドパレット（#42）と同じディスパッチへ合流するため、**コマンドバー専用の ID 空間も専用の実行経路も持ちません**。

- **ウィンドウクラス:** 自前登録 `NextFilerCommandBar`（`WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN | WS_CLIPSIBLINGS | WS_TABSTOP`）
- **実装ファイル:** `src/presentation/components/toolbar.rs` ＋ `toolbar/{commands,state,renderer,event_handler,accessible}.rs`（`accessible.rs` は支援技術への公開、#1222。[アクセシビリティ](../../development/accessibility.md)）

### 1.1 表示・非表示（#1505）

帯は「表示」メニューの「ツールバー」・コマンドパレット（`toggle-toolbar`）・設定ダイアログの
「表示 › レイアウト」から隠せます。状態は `LayoutState::show_toolbar` が持ち、`window.show_toolbar`
（既定 `true`）へ永続化します。既定キーは配っていません（`[keybindings]` で割り当て可能）。

隠すと次の 4 つが同時に起きます。切り替えの入口は必ず
`LayoutController::apply_bar_visibility` を通し、この 4 つを 1 か所で面倒みます。

| | 内容 |
| --- | --- |
| 窓 | `MainWindowLayout::layout_header` が帯と `DriveBar` の**両方**へ `ShowWindow(SW_HIDE)`。非表示のあいだは `resize` も呼ばない |
| 帯の高さ | `header_band_height(dpi, false, show_folder_bar)`（#1431 で 3 引数）＝ コマンドバー行**と行間**が落ちる（[レイアウト仕様 2.3](layout.md#23-ヘッダー帯omnibar-行--コマンドバー行--フォルダーバー行)） |
| Mica | フレーム延長量を新しい帯高さで張り直す（`apply_header_backdrop`） |
| `Tab` 巡回 | `TabCycle` の立ち寄り先から外れる（#827）。隠す時点で帯にフォーカスがあればアクティブペインへ戻す |

**`DriveBar`（#832）は帯の子ではなく兄弟です。** 帯へ Mica を通すために GDI の子を帯の内側へ
置けない（#822）ので、`Toolbar::new` は `DriveBar::new(parent, ..)` ＝ **メインウィンドウの子**として
作り、帯の上に重ねています。したがって帯だけを隠しても DriveBar は残ります——縮んだ帯の上に
ドライブのコンボだけが取り残され、アドレスバー行へ重なります（#1505 の実機検証で実際に出た）。
`layout_header` が 2 つのハンドルを並べて隠すのはこのためです。委譲を `ToolbarOperation` の
既定メソッドへ入れないのは `apply_accessible_name` と同じ理由で、委譲そのものが実装側
（本番とモックの両方）へ写ると呼び出し側で落とせなくなるからです。

アドレスバー行は畳みません——Omnibar はパンくずと COMBOBOX のどちらかが常に出ている前提の
作りで、隠す口を持ちません。

---

## 2. 構造体

```rust
pub struct Toolbar {
    handle: HWND,
    state: Box<CommandBarState>,
    drive_bar: Option<DriveBar>,
    tooltip: Option<Tooltip>,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | 自前ウィンドウクラス `NextFilerCommandBar` のハンドル |
| `state` | `Box<CommandBarState>` | `GWLP_USERDATA` 経由で `wnd_proc` と共有する可変状態 |
| `drive_bar` | `Option<DriveBar>` | 帯の左端に置く `DriveBar`（親の子ウィンドウ） |
| `tooltip` | `Option<Tooltip>` | 矩形単位のツールチップ（子 HWND が無いため「HWND ごと」ではなく「矩形ごと」に登録する） |

`CommandBarState`（`toolbar/state.rs`）はボタン実体（`Vec<ButtonItem>` と「…」の `overflow`）、配置（`Vec<ButtonLayout>` と `primary_shown` / `separators`）、hover（`WindowHoverFade<usize>`。フェードの濃さまで持つ, #682）/ pressed / focused、コマンド可否の文脈（`CommandContext`）、配色（`CommandBarColors`）、DPI、Mica 可否（`mica_active`）を保持します。

| 型 | 役割 |
| --- | --- |
| `ButtonItem` | `id`（`IDM_*`）・`enabled`・有効時 / 無効時の `HICON` 2 枚 |
| `ButtonLayout` | バーのクライアント座標での `rect`（ヒットテスト・バックプレート）と `icon_rect`（グリフ） |

---

## 3. 掲載コマンド

id・表示名・グリフ・ショートカット表記・有効条件は [`command_registry`](../../../../src/presentation/command_registry.rs)（#876）が単一ソースとして持ちます。`toolbar/commands.rs` は**どのコマンドをどこにどの順で並べるか**（レイアウト）だけを持ち、その実効構成は**既定構成に `config.toml` の `[command_bar]`（#2604、[configuration.md §1.38](../operations/configuration.md#138-コマンドバーcommand_bar)）を重ねたもの**です。

### 実効構成

`commands::resolve_layout(config, resolve)` が `[command_bar]` を既定へ重ねた `CommandBarLayout { primary, overflow }`（各列は `CommandBarEntry::Command(id)` / `Separator` の並び）を作る純関数です。旧 `PRIMARY` / `PRIMARY_GROUP_BREAKS` / `OVERFLOW` 定数は**非公開の既定構成の材料**で（`default_layout()` が組みます）、帯・「…」はこれを直接見ません。

- 列（`primary` / `overflow`）ごとに独立して、書かれていなければ既定の列、`[]` なら空になります。
- 各要素はコマンド名（パレット・`[keybindings]` と同じ名前・エイリアス。区切り `-` / `_` と大小は無視）、`[[user_commands]]` の alias、または `"separator"`（区切り線）です。
- 不明名・コマンドパレットに載らない（`WM_COMMAND` に配線されていない＝`in_palette == false`）コマンド・重複（primary → overflow の順で先勝ち、両列をまたぐ）は警告ログを出して無視します。区切り線は採否が決まった後で、連続を 1 本に、先頭・末尾を除去します。
- 設定は書かれた文字列のまま保持され、保存で正規化して書き戻しません（不明名も消えません）。

主ボタン列は `split_primary` が「ボタンの id 列（`state.buttons`）」と「直前に区切り線を入れるボタンの位置（`state.group_breaks`）」へ分けます。群の境目は設定の区切り線から導かれます。

### 既定構成

主ボタン（帯へ直接並ぶ 7 個）は、Explorer のコマンドバーに倣い、先頭にナビゲーション群（#1038）を置き、続けて選択に対する頻出操作を並べます。`[command_bar]` で表すと `primary = ["go-back", "go-forward", "go-up", "separator", "copy", "move", "rename", "delete"]` です。

| 群 | 定数 | グリフ |
| --- | --- | --- |
| ナビゲーション | `menu::IDM_NAV_BACK` | `glyph::BACK` |
| ナビゲーション | `menu::IDM_NAV_FORWARD` | `glyph::FORWARD` |
| ナビゲーション | `menu::IDM_NAV_UP` | `glyph::UP` |
| ファイル操作 | `menu::IDM_EDIT_COPY` | `glyph::COPY` |
| ファイル操作 | `menu::IDM_EDIT_MOVE` | `glyph::MOVE` |
| ファイル操作 | `menu::IDM_EDIT_RENAME` | `glyph::RENAME` |
| ファイル操作 | `menu::IDM_EDIT_DELETE` | `glyph::DELETE` |

戻る / 進むの実体は #900 で新設した履歴移動コマンドで、マウスのサイドボタン・`Alt+←` / `Alt+→`（#1037）と同じ `IDM_*` です。グレーアウトは `CommandContext` の `can_go_back` / `can_go_forward` で決まるため、ボタン側に専用の判定はありません。新規タブ（`Ctrl+Insert` / タブバーの + / IPC）を開いた直後は履歴が 1 件だけなので、戻る・進むはどちらもグレーアウトです（#2013。初回列挙は `NavKind::Settle` で、`Tab::new` が仮置きした 1 件を正規化済みのパスで置き換え、積みません）。

「…」メニューの既定は `overflow = ["new-folder", "toggle-grid", "toggle-hidden", "select-all", "attributes"]`（`IDM_DIR_NEW` / `IDM_VIEW_GRID` / `IDM_VIEW_SHOW_HIDDEN` / `IDM_EDIT_SELECT_ALL` / `IDM_FILE_PROPERTIES`）です。

### グリフと表示名

グリフは `commands::glyph_for(id)` が決めます。レジストリに `glyph` があればそれ、無い内蔵コマンドは**仮グリフ**（稲妻 `LightningBolt`、0xE945）、ユーザー定義コマンド（名指し帯）はターミナル（`glyph::TERMINAL`）です。表示名（ツールチップ・読み上げ・「…」メニュー）は `commands::label` / `display_name` が返し、内蔵コマンドはレジストリの `name_key`、ユーザー定義コマンドはエイリアスです。

ユーザー定義コマンドの id は `[keybindings]` / マウスジェスチャと同じ名指し帯（`USER_ALIAS_CMD_FIRST` からの slot）を共有します。帯のクリックは同期 `SendMessageW`、「…」メニューは開いた時点でエイリアスへ解決して `RunUserCommandAlias` で投函します（§8）。

アイコンは原則として **Fluent グリフフォント**（`glyph_icon::render_hicon`）で描きます。テキスト色をそのまま適用できるため、テーマ切替と DPI スケールに追従します（`"Segoe Fluent Icons"` 優先、Windows 10 では `"Segoe MDL2 Assets"` へフォールバック）。有効時・無効時で色が違うため、各ボタンは `HICON` を 2 枚持ちます。

Fluent グリフで表せないコマンドは**独自アイコン**（#2607）を持ちます。原本は SVG（`assets/icons/commands/`）で、フォントに無いコードポイントの予約帯（U+E500〜E57F）を名札にしてフォントグリフと同じ `u16` で流すため、`render_hicon` の着色・無効色・ハイコントラスト色・DPI 追従がそのまま効きます。原本・描き方・出所とライセンス・足し方は [コマンドの独自アイコン](../../development/command_icons.md) を参照してください。

### グリフの割り当て（#2606 / #2607）

任意のコマンドをバーへ置けるようにする（#2604）ため、レジストリの全コマンドを分類しています。「glyph 有り」と「対象外」のちょうど一方に入ることをレジストリのテスト（`command_bar_glyph_inventory_is_complete`）が見張り、どちらにも入らないコマンドを足すとテストが落ちます。

| 分類 | `glyph` | 例 |
| --- | --- | --- |
| Fluent グリフで表せる | `Some(glyph::*)`（フォントのコードポイント） | 開く・実行・圧縮・元に戻す・並べ替えメニュー・設定 |
| 既存グリフで表せない | `Some(glyph::*)`（独自アイコンの名札、#2607。一覧は [コマンドの独自アイコン](../../development/command_icons.md)） | 分割・結合・1 ペイン表示・ごみ箱を開く・マーク反転 |
| バーに置く意味が薄い | `None`（テストの `NOT_FOR_COMMAND_BAR`、または `in_palette = false`） | カーソル移動・並べ替えの個別キー・プレビュー専用・サインイン |

割り当ての方針は次のとおりです。

- **右クリックメニューが既に絵を当てているコマンドは、その絵に合わせます**（属性の変更＝`glyph::PROPERTIES`、エクスプローラーで開く＝`glyph::FOLDER`、ごみ箱を空にする＝`glyph::DELETE`）。右クリックメニューは絵を `add_icon_item` へ直接書いていてレジストリを引かないため、ここで別の絵を選ぶと同じコマンドがメニューとバーで違う絵になります。
- **同じ動詞の変種は同じグリフ**にします。コピーの各種（クリップボード・パスのコピーを含む）が `glyph::COPY`、フォルダーサイズと占有サイズが `glyph::SIZE`、タブロックとツリーのロックが `glyph::LOCK`、プリセット・保存したフィルター・ツリーの絞り込みが `glyph::FILTER`、削除とごみ箱を空にするが `glyph::DELETE` です。
- **動詞の違うコマンドに同じ絵を当てません。** 例外は「元に戻す」と「ごみ箱から復元」（どちらも `Undo`）で、右クリックメニューが既に復元へこの絵を使っています。もう一方のペインで開く（`glyph::DUAL_PANE`）と 2 ペイン表示のように絵が重なるもの、絵が別の意味に読まれるもの（詳細ペイン＝人物など）は独自アイコン側へ回しています。
- フォントグリフは **Segoe MDL2 Assets にも在るコードポイントだけ**を使います（独自アイコンはフォントを通さないので対象外）。Windows 10 では MDL2 へフォールバックするため、Fluent にしか無いグリフはそこで空白になります。`registry_glyphs_exist_in_both_icon_fonts` が両フォントを見ますが、確かめられるのはテストを流した機に入っている MDL2（開発機は Windows 11 同梱版）までで、Windows 10 同梱の旧版は実測していません。
- `in_palette = false` のコマンドは `WM_COMMAND` が配線されていないため、バーから押しても動きません。glyph も持たせません。

---

## 4. 公開メソッド

### トレイト `ToolbarOperation`

#677 で帯を単一ウィンドウにしたため、ボタンごとの `HWND` を返す `get_buttons` は廃止されました。`UIComponents` は `Option<Box<dyn ToolbarOperation>>` として保持し、テストでは `MockToolbar` を差し込みます。

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | バーの `HWND` を返す |
| `get_drive_bar()` | `Option<&dyn DriveBarOperation>` を返す |
| `resize(x, y, w, h)` | バー・`DriveBar` を配置し、ボタンのレイアウトを再計算する |
| `set_focus()` | 帯そのものへフォーカスを移す（#827 の `Tab` 巡回の入口。移す先はボタンではなく常に帯で、どのボタンを指すかは帯自身が持つ） |
| `apply_theme(colors, drive_colors, menu_style, dpi, font)` | 配色・DPI・フォントを反映する（テーマ切替と DPI 変更の双方から呼ばれる）。`menu_style` は `DriveBar` のドロップダウン（自前ポップアップ、#853）用 |
| `set_command_context(context)` | コマンドの実行可否を更新する |
| `set_layout(layout)` | 実効構成（`CommandBarLayout`）を差し替える。構成が同じなら何もしない。差し替え時は hover / 押下 / フォーカスを捨て、ツールチップを作り直す。設定ダイアログの OK（`SettingsChanged`）で `reload_from_config` の直後に `binding::command_bar()` を渡して呼ばれる（再起動不要） |
| `overflow_items()` | 「…」に載せる行を `OverflowItem`（`Command { id, enabled }` / `Separator`）の並びで返す |
| `set_mica_active(active)` | ヘッダー帯の Mica 延長可否（#822）を反映する。既定は no-op（モック用） |
| `apply_accessible_name()` | 支援技術向けの名前を現在のロケールで載せ直す（#1667）。既定は no-op。帯自身の名前だけを載せ、内側の `DriveBar` は呼び出し側が `get_drive_bar()` 越しに載せ直す |

`apply_theme` が `&Theme` ではなく Copy な導出値（`CommandBarColors` / `DriveBarColors`）を受け取るのは、呼び出し側の `LayoutController` が `theme_state` と `ui_components.toolbar` を同時に借りるためです（テーマへの参照を持ったままバーを可変借用できない）。`drive_colors` は `DriveBar` 用の別配色で、Mica 帯上の不透明な島として描くため導出が異なります（#832）。`menu_style`（`MenuPopupStyle`）は `DriveBar` のドロップダウンを自前ポップアップで描くためのテーマで、導出元のトークンを丸ごと要るため、薄い導出ビューの `DriveBarColors` とは別に渡します。

---

## 5. レイアウト

並びは `[DriveBar] ナビ群 │ ファイル操作群… │ 「…」` です。すべてバーのクライアント座標で組み立てます（`recompute_layout`）。

- `DriveBar` は**バーの外**（親の座標系）へ置き、島の高さはボタンと揃えて帯の縦中央に配置します。主ボタンの開始 X は `COMMAND_BAR_DRIVE_WIDTH + COMMAND_BAR_BUTTON_GAP`。
- 群の境目（`state.group_breaks`）では、ボタン間の間隔 `COMMAND_BAR_BUTTON_GAP` を「余白 + 罫線 + 余白」へ置き換えます。区切り線は左から順に `CommandBarState::separators` へ積み、末尾が常に「…」の手前の 1 本です。
- 主ボタンの右には「区切り線 +「…」」の幅を**先に確保**します。幅が足りなければ入るところまでのボタンだけを配置し、残りは落とします（はみ出して描くよりは落とす）。**落としたボタンのコマンドは「…」からは実行できません**（`overflow_items()` は実効構成の `overflow` 列で、落ちた主ボタンは含まれません）。キーボード・メニュー・パレットからは従来どおり実行できます。
- 群の境目のボタンを落とすときは、その区切り線も出しません（ボタンの無い罫線が宙に浮くのを防ぐ）。
- 主ボタンが 1 個も入らないほど狭ければ「…」も置きません。
- 実効構成の主ボタンが **0 個**（`primary = []`）のときは、罫線を引かず「…」だけを帯の先頭（`DriveBar` の右）へ置きます。
- 実効構成の `overflow` にコマンドが 1 つも無いときは、「…」を置いたまま**無効**にします（`overflow_enabled`）。押せると空のメニューが即座に閉じるだけで、読み上げでも「押せます」と言ってしまうためです。
- 「…」の配置インデックスは `primary_shown`（＝**実際に並べた個数**）であって `buttons.len()` ではありません。ボタンを落としたとき両者はずれ、`buttons.len()` を使うと「…」のクリックが別コマンドへずれます（`CommandBarState::overflow_index`）。

### 寸法定数（`constants::layout`、96dpi 基準）

| 定数 | 値 | 用途 |
| --- | --- | --- |
| `COMMAND_BAR_BUTTON_SIZE` | 32 | ボタンの一辺（正方形）。バー高（`TOOLBAR_HEIGHT - TOOLBAR_INNER_TRIM` = 36）に収まる 4px グリッド値 |
| `COMMAND_BAR_ICON_SIZE` | 16 | ボタン内のグリフキャンバス寸法 |
| `COMMAND_BAR_BUTTON_GAP` | 4 | ボタン間の間隔 |
| `COMMAND_BAR_CORNER_RADIUS` | 4 | hover / pressed バックプレートの角丸半径 |
| `COMMAND_BAR_SEPARATOR_MARGIN` | 4 | 区切り線の左右の余白 |
| `COMMAND_BAR_SEPARATOR_HEIGHT` | 16 | 区切り線の高さ（ボタンより短くして帯に馴染ませる） |
| `COMMAND_BAR_DRIVE_WIDTH` | 200 | `DriveBar` の幅 |

---

## 6. DPI スケーリング

すべての寸法は `Toolbar::scale`（`px * dpi / 96`）でスケールします。DPI は `apply_theme(_, _, _, dpi, _)` で受け取り、`WM_DPICHANGED` とテーマ切替の双方がこの 1 点を通ります。DPI が変わるとグリフ `HICON` も現在の色・サイズで描き直します（`rebuild_icons`）。

---

## 7. コマンドの実行可否

`CommandContext`（`command_registry`）は `has_target` / `has_items` / `writable` / `target_writable` / `has_parent` / `clipboard_has_files` / `has_real_dest` / `local_dest` / `can_go_back` / `can_go_forward` などの主なもの（網羅は `command_registry` の `CommandContext` を正典とする）で、`StatusUiController::command_context` がアクティブペインの状態から組み立てます。履歴の 2 つはペインではなく**アクティブタブ**の `Navigator` から取ります（タブを切り替えれば履歴も切り替わる）。「操作対象があるか」は `Pane::get_selected_items` と同じ規則で数えます（チェック集合が空ならフォーカス行が対象。フォーカスがツリーにあればツリーのノード）。ここがずれると「押せるのに何も起きない／押せないのにメニューからは実行できる」不一致になります。

書き込み可否は 2 つに分かれます（#1328）。`writable` は**アクティブペインのカレント**へ書けるか（新規フォルダー・新規ファイル・貼り付けの可否）、`target_writable` は**操作対象そのもの**を書き換えられるか（削除・名前の変更・複製・移動などの可否）です。分かれているのは、対象の FS がカレントの FS と一致するとは限らないためです——リストにフォーカスがあれば対象は今の一覧の項目なので一致し、`writable` をそのまま流します。ツリーにフォーカスがあるときの対象はアクティブペインとは別の場所を指しうる（アーカイブを開いたままツリーのローカルフォルダーを消す等）ので、`target_writable` は真のまま通し、実際に書く FS での判定は実行側（`FileOperationController::writable_or_warn`）へ委ねます。ツリーノードの FS を引くには `Navigator::resolve_fs`（`&mut` を要し、アーカイブなら実体を開きにいく）が必要で、選択のたびに走るこのホットパスには置けない、という制約もあります。例外は同期フォルダーのルート（ツリーの「同期フォルダー」節直下のノード・`sync://` 一覧）で、FS を引かずに構造とパスの形だけで判定できるので、`synced_root_target`（#2449）で移動・削除・切り取りを淡色にします（判定は実行側の門番 `FileOperationController::synced_root_selection` と同じ 1 本。詳細は [treeview.md](treeview.md)）。同じく構造判定で済むものとして、ツリーの改名できない疑似ノード（セクション見出し・ドライブ・クラウドルート・ピン留め・同期フォルダー項目など。全体は [treeview.md](treeview.md) の判定表）では `unrenamable_tree_target`（#2461）で名前の変更・一括リネームを淡色にします（判定は改名の合流点 `rename_target` の拒否と同じ `FileOperationController::unrenamable_tree_selection`）。新規フォルダー・新規ファイルは `writable` に加えて `has_real_dest`（カレントが検索結果・タグの一覧など実体を持たない合成ビューでないか, #2256）も見ます——`writable` だけでは、合成ビューの `as_writable()` が基底 FS へ委譲して真を返す場合（検索結果）を弾けないためです。複製は `has_real_dest` の代わりに `has_real_dest || in_search_view` を見ます（#2261）——検索結果の複製先はカレントではなく各項目の元の親フォルダーに決まるため、`has_real_dest` が偽（実体のある単一の宛先を持たない）でも検索結果（`in_search_view`）なら有効にします。タグの一覧は `in_search_view` が偽のままなので、引き続き無効です。

例外は `..`（`ParentDir`）にフォーカスがあるときです（#1274）。`Pane::get_selected_file_items` は `..` を対象から落とす（＝ファイル操作は空振りする）一方、`has_target` は真のままにします。「開く」（`X`）は `..` でも上へ移動として正当に働き、その対象は選択ではなく `NavigationController::get_focused_item` から来るためです。「実行できるのに押せない」ほうが害が大きい、という実行可否の述語のポリシーに従っています。

同じ `CommandContext` は、トグルコマンドの**現在状態**も併せて運びます（#1266）。例: `tree_visible` / `grid_view` / `show_hidden` / `preview_visible`。これは実行可否ではなくメニューのチェックマーク（`Command::checked`）用で、コマンドバーのボタン外観には現在使っていません。埋めるのは `WM_INITMENUPOPUP` 用の `StatusUiController::menu_command_context` だけで、**`command_context` は原則 `false` のまま残します**——こちらは選択行が動くたびに走るため、config 読み取りを伴う隠しファイルの解決を入れると矢印キー 1 打ごとに UI スレッドでファイル I/O が走ります。例外は `tree_visible`（#1468）と `side_pane_open`（#2611）で、`command_context` も埋めます。この 2 つは `enabled` の述語（`is_tree_visible` など）が参照し、ホットパス側で `false` に固定するとコマンドパレットの候補（`palette_candidates` は `enabled` で絞る）から該当コマンドが消えるためです。値は `LayoutState` の bool を読むだけで、config も FS も触りません。詳細は [レイアウト仕様の「メニューバー」](layout.md#22-メニューバー) を参照してください。

更新の入口は `StatusUiController::update_command_states` です。呼び出し経路は 4 本あります。

| 経路 | 契機 |
| --- | --- |
| `StatusUiController::update_status_bar` の末尾 | ナビゲーション・ファイル操作の完了など、状態が動いた後の再描画点（事実上ここへ集まっている） |
| `listview_notify_handler`（`ILVN_COMMAND_TARGET_CHANGED`） | リストの操作対象（チェック集合 / フォーカス行）が変わったとき。非アクティブペインからも届くが、可否はアクティブペインだけで決まるためそのまま再計算してよい |
| `treeview_notify_handler`（`ILVN_GOT_FOCUS`） | ツリーがフォーカスを得たとき。対象は「フォーカスのあるペイン」で決まるため、選択そのものが動かなくても計算し直す（リスト側はフォーカス獲得が `PanelHost::url_changed` → `update_status_bar` へ流れるので明示呼び出しを持たない） |
| `main_window.rs` の `WM_CLIPBOARDUPDATE` | クリップボードの中身が変わったとき。貼り付けの可否（#873）がクリップボードの中身で変わるため、ボタンへ即時反映する（メニューは `WM_INITMENUPOPUP` で毎回取り直すので不要） |

- `set_command_context` は文脈が同じなら再描画しません。
- 無効になったボタンからは hover / 押下 / フォーカスを外します（押しても何も起きないボタンがフォーカス枠を持ったままになるのを防ぐ）。
- 生成直後は**可否が届くまで全ボタン無効**です（押せてしまうより、押せないほうが害が小さい）。

---

## 8. オーバーフローメニュー

「…」を押すと、`AppMessage::ShowCommandOverflow { x, y }`（「…」の左下の画面座標）を親へ送ります。メニューの構築には i18n 文言とコマンド可否が要り、それらは `WindowState` 側の責務のため、バーは座標を渡すだけです。

親側（`StatusUiController::show_command_overflow`）は `popup_host::with_state`（#1725）の中で `overflow_items()` の並びから `MenuBuilder::with_style` の自前ポップアップ（#853）を組み、選択されたコマンドを `popup_host::forward_as_command` で `WM_COMMAND` としてメインウィンドウへ送り直します（区切り線の行は `add_separator`）。ユーザー定義コマンドの行は、開いた時点の実効表でエイリアスへ解決して持ち越し、選択時は `RunUserCommandAlias` で投函します。これでメニューバー・コマンドパレットと同じディスパッチへ合流します。開閉と借用の区間割りは [popup_menu.md §1.1](popup_menu.md#11-only-popup_host-opens-it-1725) を参照してください。

---

## 9. 描画

WinUI の `AppBarButton` に倣い、通常時はボタンの枠も塗りも描かず帯と一体にします。hover / pressed のときだけ角丸バックプレートを敷き、その上へグリフを載せます。角丸は #675 で導入した `AaCanvas`（GDI+）でアンチエイリアス描画します（GDI の `RoundRect` は角が階段状に濁る）。GDI+ が使えない場合は角丸なしの矩形へフォールバックします。

hover のバックプレートは即時に現れず、短いフェードで出入りします（#682。入場 167ms / 退場 83ms）。Mica 帯（#822）では地を塗らずグラスを透かすため補間の始点になる地の色が無く、ここだけ `AaCanvas::fill_round_rect_alpha` の ARGB 塗りで重ねます。押下（pressed）は手応えなのでフェードしません。詳細は[テーマ 5.5](theme.md)。

- **Mica 有効時（#822）:** 32bpp DIB（`GlassBuffer`）へ描き、背景を塗らず Mica を透かす。アイコン（`DrawIconEx`）と角丸バックプレート（GDI+）はアルファを持つためグラス上でもそのまま載る。区切り線もアルファ付きの GDI+ で描く（GDI の `FillRect` はアルファ 0 で消える）。
- **Mica 無効時:** 従来どおり DDB ＋不透明背景（`bar_bg`）へフォールバックする。`bar_bg` は親の `WM_PAINT` と同色のため、境目が見えないまま溶け込む。

無効なボタンは hover / pressed のバックプレートを敷きません（触れないことを見た目で示す）。キーボードフォーカスの枠だけは hover / pressed や有効・無効に関わらず描きます（フォーカスがどこにあるか分からなくなるのを防ぐ）。

ハイコントラスト（#905）では角丸を 0 にし、hover / pressed を**塗らずに `hover_stroke` の 1px 枠**で示します。アイコンは `apply_theme` の時点で色を焼き込んだ `HICON` なので、面を `COLOR_HIGHLIGHT` で塗るとグリフだけ取り残されてコントラストが崩れるためです。この枠は hover 表現そのものなので、GDI+ が使えない場合も `FrameRect` で必ず描きます（塗りと違って「無くても分かる」装飾ではない）。

配色 `CommandBarColors` は `theme.rs` でカラートークンから導出します（`bar_bg` / `button_hover_bg` / `button_pressed_bg` / `icon` / `icon_disabled` / `separator` / `focus_stroke` / `hover_stroke` / `high_contrast`）。`hover_stroke` はハイコントラストで hover / pressed を示す 1px 枠の色（#905）、`high_contrast` は角丸を落として塗りではなく枠で描くかの旗です。

---

## 10. 入力

### マウス

押下したボタンの上で離されたときだけコマンドを実行します（`WM_LBUTTONDOWN` でキャプチャを取り、`WM_LBUTTONUP` で押下位置と一致を確認）。ヒットテストは**有効なボタンだけ**を対象にするため、無効ボタンは hover も押下もしません。

### キーボード

`WM_GETDLGCODE` で `DLGC_WANTARROWS | DLGC_WANTCHARS` を返し、←→ でフォーカス移動、Space / Enter で実行します。移動は**有効なボタンだけ**を辿り、端で止まります（巡回しない）。主ボタンが全部無効（選択なし）でも、「…」（`overflow` が空の構成でなければ常に有効）へは到達できます。

帯のどこを押してもフォーカスを取ります。ボタン上でしかフォーカスしないと、キーボード操作へ入る唯一の手段が「まずコマンドを 1 個実行すること」になるためです。

Tab 巡回にはアプリ独自の順序として入っています（#827）。メインウィンドウは `IsDialogMessage` を通さないため `WS_TABSTOP` は効かず、巡回は `keyboard/navigation.rs` の `TabCycle` が唯一の定義元です。順序は画面の並びどおり **コマンドバー → フォルダーバー（表示中だけ。#1431） → ツリー → 各ペイン →（先頭へ折り返し）** で、`Tab` で入ると `WM_SETFOCUS` が先頭の有効ボタンから始めます。詳細は [commands.md § ペイン切り替え](../operations/commands.md#ペイン切り替え) を参照してください。

#### `WM_CHAR` の破棄

Space / Enter による実行の直前に、キューへ積まれた `WM_CHAR` を `PeekMessageW(PM_REMOVE)` で 1 件捨てます。メッセージループの `TranslateMessage` は `WM_KEYDOWN(VK_SPACE / VK_RETURN)` から `WM_CHAR` を生成しますが、こちらはその `WM_KEYDOWN` の処理中にメニュー（自前ポップアップ、#853）やダイアログという**入れ子のモーダルループ**へ入るため、残った `WM_CHAR` がそちらへ流れ込みます。実機で確認した症状（どちらもこの 1 行で消える）:

- 「…」を Space / Enter で開くと、メニューが `WM_CHAR` をニーモニック不一致とみなして警告音を鳴らす
- コピー等を Space で実行すると、開いたダイアログの入力欄へ空白が入る

---

## 11. ツールチップ

主ボタン + 「…」ぶんのツールを `Tooltip`（`TTF_SUBCLASS`）へ事前登録し、`resize` / `apply_theme` のたびに矩形と文言を張り替えます。

- ツールはバー自身へ紐づけているため、矩形は**バーのクライアント座標**で渡します（親の座標へ換算してはいけない）。
- 幅が足りず落としたボタンのツールは矩形を空にして当たらなくします（前回の矩形が残ると、そこに居ないボタンのツールチップが出る）。
- 文言は `command_registry` の `name_key` を `tr()` で解決し、ショートカットがあるコマンドは `名前 (キー)` の形で併記します。キー表記は実効の束縛表（`binding::effective()`）から導出するので（`shortcut_label`、#2372）、`[keybindings]` の再割当・解除も表記に届きます。言語切替でも文言が変わり、`[keybindings]` の変更も `SettingsChanged` が実効束縛表を作り直してから `apply_theme` 経由で届くため、どちらも `apply_theme` から張り替えます。
- 「…」メニューの項目も、ショートカットを `\t` 区切りで併記します（`display_name`。自前ポップアップは `\t` 以降を右端の列に描く、[popup_menu.md](popup_menu.md)）。

---

## 12. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `WM_PAINT` / `WM_ERASEBKGND` | 帯全体の自前描画（背景消去は抑止） |
| `WM_MOUSEMOVE` / `WM_MOUSELEAVE` | hover 追跡（`TrackMouseEvent(TME_LEAVE)`） |
| `WM_TIMER`（ID 1） | hover フェードのコマ送り（#682）。進行中だけ張る |
| `WM_LBUTTONDOWN` / `WM_LBUTTONUP` | 押下・実行（`SetCapture` / `ReleaseCapture`） |
| `WM_GETDLGCODE` | ←→ と Space / Enter を自前処理すると宣言 |
| `WM_GETOBJECT` | 支援技術（MSAA）への公開（#1222）。`OBJID_CLIENT` のときだけ `accessible::on_get_object` が答える。`wnd_proc` は処理の後に `accessible::notify_changes` を呼んで変化を通知する。詳細は [アクセシビリティ](../../development/accessibility.md) |
| `WM_KEYDOWN` | フォーカス移動・実行 |
| `WM_SETFOCUS` / `WM_KILLFOCUS` | フォーカス枠の表示 |
| `WM_COMMAND`（親へ送出） | コマンド実行（`code` = 0、メニュー選択と同じ形） |

---

## 13. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<Box<dyn ToolbarOperation>>` として保持 |
| `components/drive_bar.rs` | `DriveBar` を組み込み、配置・配色・Mica 可否を伝播 |
| `components/menu.rs` | コマンド id（`IDM_*`）の正典 |
| `command_registry.rs` | 表示名・グリフ・ショートカット表記・有効条件（#876） |
| `glyph_icon.rs` | Fluent グリフを `HICON` へ描画 |
| `gdiplus::AaCanvas` | 角丸バックプレート・フォーカス枠 |
| `glass_buffer::GlassBuffer` | Mica 面への 32bpp DIB 描画（#822） |
| `components/tooltip.rs` | 矩形単位のツールチップ |
| `main_window/app_message.rs` | `ShowCommandOverflow` で親へメニュー表示を依頼 |
| `window_state/status_ui_controller.rs` | `CommandContext` の供給とオーバーフローメニューの構築 |

---

## 14. リソース管理

- `state` は `GWLP_USERDATA` へ生ポインタで登録し、`Drop` で**先に切り離してから** `DestroyWindow` します（破棄後に `wnd_proc` が dangling を触らないため）。
- グリフ `HICON` は主ボタン・「…」の有効時 / 無効時ぶんすべてを `Drop` で `DestroyIcon` します。描き直し（`rebuild_icons`）のたびに古いアイコンも破棄します。
- `handle` は自前ウィンドウとして `Drop` で破棄します。
