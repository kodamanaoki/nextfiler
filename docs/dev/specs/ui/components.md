# UIコンポーネントカタログ

## 概要

UI コンポーネントの一覧です。多くは `src/presentation/components/` 以下にありますが、ファイル一覧・フォルダーツリーはオーナードロー統一ビュー `src/presentation/itemviews/`（`ItemListView`）が担います。専用の仕様書があるものは仕様書列から辿ってください（列が `—` のものは本書の記述が唯一です）。

ダイアログ内のコントロールは `src/presentation/dialogs/` の管轄で、本書では扱いません（例外は `DateTimeField`。実装は `components/` にありますが、使うのはダイアログだけです）。

---

## コンポーネント一覧

| コンポーネント | 実装 | 仕様書 | ウィンドウクラス | トレイト |
| --- | --- | --- | --- | --- |
| ListView | `itemviews/item_list_view.rs` | [listview.md](listview.md) | 自前 `NextFilerItemListView`（リストモード） | `ListViewOperation` |
| TreeView | `itemviews/item_list_view.rs` | [treeview.md](treeview.md) | 自前 `NextFilerItemListView`（ツリーモード） | `TreeViewOperation` |
| TabControl | `components/tab_control.rs` | [tab_control.md](tab_control.md) | 自前 `NextFilerTabBar` | `TabControlOperation` |
| AddressBar（Omnibar #644） | `components/address_bar.rs` | [address_bar.md](address_bar.md) | システム `COMBOBOX`（`CBS_DROPDOWN` / `WS_BORDER` / `WS_VSCROLL`） | `AddressBarOperation` |
| BreadcrumbBar（#676） | `components/breadcrumb_bar.rs` | [address_bar.md](address_bar.md) | 自前 `NextFilerBreadcrumbBar` | `BreadcrumbBarOperation` |
| Toolbar＝コマンドバー（#677） | `components/toolbar.rs` | [toolbar.md](toolbar.md) | 自前 `NextFilerCommandBar` | `ToolbarOperation` |
| DriveBar（#832） | `components/drive_bar.rs` | [drive_bar.md](drive_bar.md) | 自前 `NextFilerDriveBar` | `DriveBarOperation` |
| HomeView（#681） | `components/home_view.rs` | [home_view.md](home_view.md) | 自前 `NextFilerHomeView`（`WS_CHILD` / `WS_VSCROLL`） | なし（ペインが直接保持） |
| StatusBar | `components/status_bar.rs` | [status_bar.md](status_bar.md) | システム `STATUSCLASSNAMEW`（`CCS_NORESIZE`） | `StatusBarOperation` |
| CloudStatusIcons | `components/cloud_status_icons.rs` | [status_bar.md](status_bar.md) | 独自クラス無し（ステータスバーのオーナードロー区画へ直接描画）＋ `TOOLTIPS_CLASS` | なし |
| PreviewHost（#795。［詳細｜プレビュー］タブ #1507 は `preview_host/info_view.rs`） | `components/preview_host.rs` | — | 自前 `NextFilerPreviewHost`（`WS_CHILD`） | なし |
| ToastNotification | `components/toast_notification.rs` | [toast_notification.md](toast_notification.md) | 自前 `NextFilerToast`（`WS_POPUP` ×N） | なし |
| InfoTip（#896） | `components/info_tip.rs` | — | 自前 `NextFilerInfoTip`（`WS_POPUP`） | なし |
| PopupMenu（#853） | `components/popup_menu.rs`＋`components/menu_builder.rs` | [popup_menu.md](popup_menu.md) | 自前 `NextFilerPopupMenu`（`WS_POPUP` ×N） | なし（`MenuBuilder` が直接開く） |
| Tooltip | `components/tooltip.rs` | [toolbar.md](toolbar.md) | システム `TOOLTIPS_CLASS` | なし |
| SplitDropOverlay（#1497） | `components/split_drop_overlay.rs` | [tab_control.md](tab_control.md) §8.4.2 | 自前 `NextFilerSplitDropOverlay`（所有者付きの `WS_POPUP`＋`WS_EX_LAYERED`。マウスは `WS_EX_TRANSPARENT` で奪わない） | なし |
| DateTimeField（#996） | `components/date_time_field.rs` | [dialogs/properties.md](dialogs/properties.md) | 自前 `NextFilerDateTimeField` | `DateTimeFieldOperation` |

- ウィンドウクラス名はクラス登録時に渡している実文字列で、すべて `NextFiler` 接頭辞に揃えてあります（#1662。綴りは `tests/product_name_test.rs` が機械で固定しています）。
- **窓を持たないものはこの表に載せません。** `components/notification_history.rs`（#1411。`ToastManager` が抱える通知の控え）は `src/presentation/components/` 以下にありますが、描画も入力も担わない純データなので、下の所有関係の図にだけ現れます。同じく窓を持たない純データの例は `job_history.rs`（#2020。完了ジョブの控え）・`job_list.rs`（#2019）・`undo_history.rs`（#1463）・`path_completion.rs` / `path_completion_session.rs`・`omnibar.rs`（`OmnibarMode`）・`view_factory.rs` など（網羅は `components/` の各ファイルを正典とする）です。
- **トレイトを実装していても差し替えられるとは限りません。** `Box<dyn ...>` として保持しているのは ListView / TreeView / TabControl / AddressBar / Toolbar の 5 つだけです。BreadcrumbBar・StatusBar・DateTimeField は保持側が具象型なので、トレイトはインターフェースの宣言にとどまり、テスト用モックへ差し替える余地はありません（DriveBar は `ToolbarOperation::get_drive_bar` が `&dyn DriveBarOperation` として公開するため、Toolbar ごと差し替えれば届きます）。

---

## コンポーネント間の依存関係

以下は **Rust の所有関係**です（Win32 の親子関係は後述のとおり別物です）。

```text
MainWindow（HWND / GWLP_USERDATA → WindowState）
└─ WindowState
    ├─ services: WindowServices（FileSystem / JobManager / DialogService …）
    └─ ui: UIState
        ├─ ui_components: UIComponents
        │   ├─ address_bar: Box<dyn AddressBarOperation> → AddressBar（COMBOBOX）
        │   ├─ breadcrumb_bar: BreadcrumbBar（address_bar と同じ矩形に排他で可視）
        │   ├─ omnibar_mode: OmnibarMode（#644。address_bar の意味とパンくずとの入替を決める）
        │   ├─ toolbar: Box<dyn ToolbarOperation> → Toolbar
        │   │   ├─ drive_bar: DriveBar
        │   │   └─ tooltip: Tooltip
        │   ├─ status_bar: StatusBar
        │   ├─ cloud_status_icons: CloudStatusIcons（status_bar のオーナードロー区画へ描画）
        │   └─ preview_host: PreviewHost（#795。プレビューペイン ON で遅延生成）
        │       ├─ text_body: TextBody（#1362。本文を載せる読み取り専用 EDIT）
        │       ├─ find: FindBar（#1362。本文内検索の帯。入力欄 1 枚の EDIT）
        │       └─ handler_sessions: SessionTable（#1363。IPreviewHandler を UI スレッドの外でホストする生成の締切と隔離を持つ）
        ├─ pane_manager: PaneManager
        │   └─ panes: Vec<Pane>（単一ペインなら 1 個、2 ペイン表示で 2 個）
        │       ├─ tab_control: Box<dyn TabControlOperation> → TabControl
        │       └─ tabs: Vec<Tab>
        │           └─ list_view: Box<dyn ListViewOperation> → ItemListView（リストモード）
        │               └─ InfoTip（#896。ウィンドウは初回表示まで作らない）
        ├─ tree_view_state: TreeViewState
        │   └─ view: Box<dyn TreeViewOperation> → ItemListView（ツリーモード）
        ├─ toast_manager: ToastManager → NextFilerToast ×N
        │   └─ history: NotificationHistory（#1411。出した通知の控え。窓は持たない）
        ├─ job_history: JobHistory（#2020。完了ジョブの控え。窓は持たない）
        └─ panels: Vec<Box<dyn Panel>>（#483。AddressBarPanel / TreeViewPanel）
```

- **Win32 の親子は上図と一致しません。** `DriveBar` は Rust では `Toolbar` が所有しますが、ウィンドウとしてはコマンドバーの子ではなくメインウィンドウの子（`WS_CHILD`）です（`Toolbar::new` が受け取った `parent` へ直接作るため、帯とは兄弟）。プレビューペインの `PreviewHost` も同じくメインウィンドウの子で、ペインの子ではありません。
- **`WS_POPUP` のウィンドウは親ではなくオーナーを持ちます。** `CreateWindowExW` の同じ引数でも、`WS_CHILD` なら親、`WS_POPUP` ならオーナーとして解釈されます。トースト・InfoTip・`Tooltip`（コマンドバー用と `CloudStatusIcons` 用の 2 つ）がこれに当たり、いずれもオーナーはメインウィンドウです。**`Tooltip` は Rust では `Toolbar` の所有ですが、`DriveBar` のような子ウィンドウではありません**（ツール自体は `TTF_SUBCLASS` で対象ウィンドウの矩形へ登録します）。
- **`PreviewHost` の子は Win32 の子ウィンドウでもあります**（#1362）。本文の `TextBody` と検索バーの `FindBar` はどちらもホストの `WS_CHILD` な EDIT で、上の 2 つ（`DriveBar` / `Tooltip`）と違ってRust の所有と Win32 の親子が一致します。地と文字色はホストが `WM_CTLCOLOREDIT` で返し、スクロールバーだけは `SetWindowTheme` を明暗で切り替えます（非クライアント側には `WM_CTLCOLOREDIT` が効かないため）。
- **`IPreviewHandler`（#1363）の holder も Win32 の子です。** `PreviewHost` の子として `Static` の `WS_CHILD` を `handler_session.rs` が作り、ハンドラーはそこへ `SetWindow` で描きます。holder は**ワーカースレッドで作られる**ので、作った時点で UI スレッドの窓と結ばれ、UI 側の同期の窓操作（ホストの破棄など）がそのスレッドを待つようになります。ハンドラーの初期化（ファイルを同期 I/O で開く）は holder を作る前に済ませ、UI まで止まらないようにしています。
- **`PreviewHost` は 1 個だけ**です（`UIComponents::preview_host`）。かつては Quick Look ポップアップ（#40）が自分のクライアント全域にもう 1 個敷いており、開いている間はそちらが描画先を奪っていましたが、#1531 でポップアップごと廃止してプレビューペインへ一本化しました。
- `Panel`（#483）はコンポーネントを所有しません。アクティブ URL を保持し、変化したときに `PanelContext` 経由でアドレスバー／ツリーを更新させる薄いアダプターです。
- `ItemListView` はリストとツリーで**同じウィンドウクラスの同じ実装**で、モードだけが異なります。リストはタブごとに 1 個、ツリーはウィンドウ全体で 1 個です。`InfoTip` を持つ内部状態も両モード共通ですが、チップを出すのはリストだけなので、ツリー側ではポップアップが 1 つも作られません。

---

## メッセージフロー

### タブクリック

```
User clicks tab
  ↓
TabControl WM_LBUTTONUP → send_app_message()（SendMessageW・同期）
  ↓
MainWindow WM_APP_DISPATCH → app_messages::handle → AppMessage::TabSelected
  ↓
on_tab_selected()（main_window/app_messages.rs）
  ↓
旧タブの ListView を隠す → Pane::active_tab_index 更新 → 新タブの ListView を表示
  ↓
NavigationController::refresh_pane() で再列挙
```

子ウィンドウ起点の通知（`CloseTab` / `TabSelected` / `ShowCommandOverflow` / `BreadcrumbSegmentClicked` / `BreadcrumbEditRequested` / タブドラッグ中の `TabSplitHover`〔#1497。戻り値で 2 ペイン化の落とし先かを返す〕など）は宛先の親が常に有効なので同期送信です。例外はパンくずの `BreadcrumbFlyoutRequested`（#825）で、親の処理がそのバーの状態を書き換えるため投函します。ほかにも子の側から投函するものがあります（詳細パネルの `InfoPaneAction`〔`preview_host.rs`、#1507〕、ハンドラー生成の決着を知らせる `PreviewHandlerSettled`〔#1363〕、マウスジェスチャの `RunUserCommandAlias`〔`gesture.rs`、#1436〕など）。詳細は [async_message_flow.md](../../architecture/async_message_flow.md) を参照してください。

### ファイルダブルクリック

```
User double-clicks file（Enter キーも同じ）
  ↓
ItemListView が親へ WM_NOTIFY（ILVN_ITEM_ACTIVATED）
  ↓
listview_notify_handler::handle_item_activated()
  ↓
項目の FileType で分岐
  ├─ ParentDir  → NavigationController::navigate_go_up_ignoring_filter()（#1442。行を選んで開く操作なので、即時フィルター中でもそのまま移動する）
  ├─ Directory  → listview_notify_handler::open_directory_listing_item()（検索結果・ID ベースのクラウドの行き先の規則は VirtualPath::child_for_listing_item が持つ）→ navigate_to_path()
  ├─ Archive    → VirtualPath::enter_archive() → navigate_to_path()
  └─ File 他    → FileExecuteController::open_file_item()（#857 の能力ベース分岐）
  ↓（ディレクトリ系）
NavigationController::request_navigation() → JobManager::request_list_directory()（Concurrent レーン）
  ↓
ワーカー → AppMessage::ListDirPartial / ListDirComplete（PostMessageW・非同期）
  ↓
DirectoryListingController::handle_list_dir_partial / handle_list_dir_complete
  ↓
ListViewOperation::set_model() で ItemModel を差し替え（一覧の唯一の保持先, #625）
```

列挙は逐次表示（#533）なので、`set_model` は完了時だけでなく最初の partial バッチ受信時にも呼ばれます。以降の同一ジョブの partial はモデルへ追加していきます。

---

## 共通実装パターン

### GWLP_USERDATA ポインタパターン

自前ウィンドウクラスは `GWLP_USERDATA` に状態の生ポインタを格納します（例外は `SplitDropOverlay`〔#1497〕で、窓がスレッドに 1 つだけなので `thread_local!` に持ち、`GWLP_USERDATA` を使いません）。**置き方と解放のしかたは 3 通り**あり、どれを使うかで「いつ null になるか」が変わります。

| 型 | ポインタの置き方 | 解放 | 使用箇所 |
| --- | --- | --- | --- |
| A: Rust 側が `Box` を持つ | `CreateWindowExW` の**後**に `SetWindowLongPtrW`（`Box` はラッパー構造体のフィールド） | ラッパーの `Drop` でポインタを 0 にするだけ（`Box` は通常どおり落ちる） | `TabControl` / `BreadcrumbBar` / `DriveBar` / コマンドバー / `HomeView`（`home_view.rs`） |
| B: `lpCreateParams` で渡す | `CreateWindowExW` の最終引数へ `Box::into_raw`、`WM_NCCREATE` で `SetWindowLongPtrW` | `WM_DESTROY` でポインタを 0 にしてから `Box::from_raw` | `ToastNotification` / `PreviewHost` / `ItemListView` |
| C: 生成後に `Box::into_raw` | `CreateWindowExW` の後に `SetWindowLongPtrW(..., Box::into_raw(state))` | `WM_NCDESTROY`（`DateTimeField`）/ `WM_DESTROY`（`InfoTip` / `PopupMenu`）で `Box::from_raw` | `DateTimeField` / `InfoTip` / `PopupMenu`（`popup_menu/window.rs`） |

```rust
// A: ラッパーが Box を持ち、ウィンドウへは借用ポインタだけ渡す
let mut state = Box::new(State::new());
SetWindowLongPtrW(handle, GWLP_USERDATA, state.as_mut() as *mut State as isize);
// … Drop 側
SetWindowLongPtrW(self.handle, GWLP_USERDATA, 0);

// B: 所有権をウィンドウへ渡し、破棄時に回収する
// CreateWindowExW(..., Some(Box::into_raw(state) as *mut _))
WM_NCCREATE => {
    let create = &*(lparam.0 as *const CREATESTRUCTW);
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
}
WM_DESTROY => {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
    if !ptr.is_null() {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0); // 先に切り離す
        drop(Box::from_raw(ptr));
    }
}

// 取得側は型によらず共通
let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
if state.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
```

- **null ガードは必須です。** B は `WM_NCCREATE` より前だけが null ですが、**A と C は `CreateWindowExW` から戻った後にポインタを置くため、生成中に届くメッセージ（`WM_NCCREATE`・`WM_CREATE`・`WM_SIZE` など）はすべて null** になります。
- 解放時は**必ずポインタを 0 にしてから `Box` を落とします**。破棄後に届くメッセージが解放済みメモリを触るのを防ぐためです。A も同じ理由で、`DestroyWindow` より先にポインタを外します。
- `InfoTip` は表示のたびに状態を作り直して差し替え、入れ替えたその場で旧状態を解放します（フォントを抱えているため）。

### DPI スケーリング

ピクセル寸法は原則として 96dpi 基準で扱い、描画・レイアウト時に現在の DPI へ換算します。名前付き定数の置き場所は 2 段構えで、**ウィンドウ配置に関わる共通のレイアウト定数**は `presentation/constants.rs` の `layout`（`TOOLBAR_HEIGHT` / `STATUS_BAR_HEIGHT` / `header_band_height` など）、**コンポーネント固有の寸法は各実装のファイル内**です（`info_tip.rs` の `PAD_X` / `MAX_CONTENT_WIDTH`、`toast_notification.rs` の `TOAST_WIDTH`、`preview_host.rs` の `PADDING`、`date_time_field/renderer.rs` の `SPIN_WIDTH` など）。

ただし**すべてが名前付き定数というわけではありません**。`drive_bar/layout.rs` の `scale(4)`、`preview_host.rs` の `20 * dpi as i32 / 96`、`breadcrumb_bar.rs` の文字幅近似 `8 * dpi / 96` のように、その場限りの寸法は直値で書かれています。96dpi 基準で書いて換算する規約が守られていれば、定数化までは求めていません。

```rust
// Theme::scale と各コンポーネントの私的ヘルパーはどちらもこの式
fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}
```

DPI 変更はメインウィンドウの `WM_DPICHANGED` で検出し、次の順で配ります（`main_window/layout.rs`）。

1. `ThemeState::update_dpi()` で `Theme` の DPI を更新し、タイトルバー・タスクバーのアイコンを新しい DPI の大きさで付け直し（`icon_helper::apply_app_icon`、#2193）、フォントを作り直す
2. Windows が渡してくる推奨矩形へ `SetWindowPos`
3. `LayoutController::apply_theme_all()` が各コンポーネントへ配る
4. `CloudStatusIcons::on_dpi_change()` / `ToastManager::update_dpi()`
5. `MainWindowLayout::layout()` で再レイアウト

**受け口のメソッド名は統一されていません**（`BreadcrumbBar::set_dpi` / `PreviewHost::update_dpi` / `ToolbarOperation::apply_theme` の `dpi` 引数 / `CloudStatusIcons::on_dpi_change`）。テーマ切替（`WM_SETTINGCHANGE` / `WM_THEMECHANGED`）も同じ `apply_theme_all` を通るため、自前描画のコンポーネントは配色と DPI をこの 1 経路で受け取ります。

なお、複数の寸法を積み上げる場合は**項ごとにスケールしてから合算**します（`constants::layout::header_band_height`）。総和をまとめてスケールすると項ごとの丸めと 1px ずれ、帯と本体の境目に継ぎ目が出ます。

### スレッド安全性

バックグラウンドスレッドから UI を更新する場合は `post_app_message()`（`PostMessageW`・非同期）だけを使います。`send_app_message()`（`SendMessageW`・同期）は UI スレッド上の子ウィンドウ → 親の通知専用です。どちらも搬送は `WM_APP_DISPATCH` 1 本で、`LPARAM` に `Box<AppMessage>` の生ポインタを載せ、受信側が 1 回だけ回収します（#685）。

---

## 関連ファイル

| ファイル | 役割 |
| --- | --- |
| `src/presentation/components/specs.rs` | コンポーネントトレイト定義 |
| `src/presentation/constants.rs` | 共通レイアウト定数（96dpi 基準値）とヘッダー帯の高さ計算 |
| `src/presentation/theme.rs` / `src/presentation/theme/` | テーマ・カラートークン・タイポグラフィ・DPI |
| `src/presentation/glyph_icon.rs` | Segoe Fluent Icons のグリフと独自アイコン（SVG、#2607）を `HICON` へ描くヘルパー（自前描画バーのアイコン） |
| `src/presentation/text_draw.rs` | `DrawTextW` の共通ラッパー（空文字列でのアクセス違反を断つ, #1073） |
| `src/presentation/text_ellipsis.rs` | 拡張子を残した中間省略。`DT_*` に無いので描く前に文字列を組み立てる（一覧の名前列とグリッドのラベル, #1470 / #1554） |
| `src/presentation/icon_helper.rs` | シェルアイコン取得ユーティリティ・アプリアイコン（主窓・ダイアログ・トレイ、#2193） |
| `src/presentation/dark_mode.rs` | ダークモード API ラッパー |
| `src/presentation/panels.rs` | `Panel` トレイトと `PanelHost`（#483） |
| `src/presentation/windows/main_window/app_message.rs` | `AppMessage` enum の定義と `WM_APP_DISPATCH` による搬送 |
| `src/presentation/windows/main_window/app_messages.rs` | `AppMessage` の受信ディスパッチ |
| `src/presentation/windows/listview_notify_handler.rs` | リストの `ILVN_*` 通知の受け口 |
| `src/presentation/windows/treeview_notify_handler.rs` | ツリーの `ILVN_*` 通知の受け口 |
| `src/presentation/windows/window_state/ui_components.rs` | `UIComponents` 構造体 |
| `src/presentation/windows/window_state/layout_controller.rs` | テーマ・DPI を各コンポーネントへ配る |
| `src/presentation/windows/window_state/tab.rs` | `Tab` 構造体（ListView を保持） |
| `src/presentation/components/pane.rs` | `Pane` 構造体（TabControl と `Vec<Tab>` を保持） |
