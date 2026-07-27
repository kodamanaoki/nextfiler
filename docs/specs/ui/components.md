# UIコンポーネントカタログ

## 概要

UI コンポーネントの一覧です。多くは `src/presentation/components/` 以下にありますが、ファイル一覧・フォルダツリーはオーナードロー統一ビュー `src/presentation/itemviews/`（`ItemListView`）が担います。各コンポーネントの詳細は個別の仕様書を参照してください。

---

## コンポーネント一覧

| コンポーネント | 仕様書 | Win32 コントロール | トレイト |
| --- | --- | --- | --- |
| ListView | [listview.md](listview.md) | オーナードロー統一ビュー `ItemListView`（リストモード） | `ListViewOperation` |
| TreeView | [treeview.md](treeview.md) | オーナードロー統一ビュー `ItemListView`（ツリーモード） | `TreeViewOperation` |
| TabControl | [tab_control.md](tab_control.md) | カスタム `NextfilerTabBar` | `TabControlOperation` |
| AddressBar | [address_bar.md](address_bar.md) | `WC_COMBOBOX`（`CBS_DROPDOWN`） | `AddressBarOperation` |
| DriveBar | [drive_bar.md](drive_bar.md) | カスタム `NextfilerDriveBar`（自前描画） | `DriveBarOperation` |
| StatusBar | [status_bar.md](status_bar.md) | `STATUSCLASSNAMEW` | `StatusBarOperation` |
| Toolbar | [toolbar.md](toolbar.md) | カスタム `NextfilerCommandBar`（自前描画） | `ToolbarOperation` |
| ToastNotification | [toast_notification.md](toast_notification.md) | カスタム `NextFilerToast` | なし |

---

## コンポーネント間の依存関係

```text
MainWindow
├─ UIComponents
│   ├─ AddressBar       (CBS_DROPDOWN)
│   ├─ StatusBar        (STATUSCLASSNAMEW)
│   └─ Toolbar
│       └─ DriveBar     (CBS_DROPDOWNLIST)
├─ Pane (left / right)
│   ├─ TabControl       (NextfilerTabBar)
│   └─ Tab[]
│       └─ ListView     (ItemListView / リストモード)
├─ TreeView             (ItemListView / ツリーモード)
└─ UIState
    └─ ToastManager     (NextFilerToast ×N)
```

---

## メッセージフロー

### タブクリック

```
User clicks tab
  ↓
TabControl WM_LBUTTONUP → SendMessageW
  ↓
MainWindow WM_APP_DISPATCH → AppMessage::TabSelected
  ↓
PaneController::on_tab_selected()
  ↓
Pane::active_tab_index 更新 → ListView 表示更新
```

### ファイルダブルクリック

```
User double-clicks file
  ↓
ItemListView がダブルクリックを通知
  ↓
PaneController::open_item()
  ↓
Navigator::navigate_into() → FileSystem::list_directory()
  ↓
ListViewOperation::set_model() で ItemModel を差し替え（一覧の唯一の保持先, #625）
```

---

## 共通実装パターン

### GWLP_USERDATA ポインタパターン

カスタムウィンドウクラス（`TabControl`・`ToastNotification`）では `GWLP_USERDATA` に状態の生ポインタを格納します。

```rust
// 登録時
SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

// WndProc 内での取得
let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
if state.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
```

`WM_NCCREATE` より前のメッセージではポインタが `null` になるためガードが必要です。`WM_DESTROY` 時に `Box::from_raw` で再構築して解放します。

### DPI スケーリング

すべてのピクセル値は 96dpi 基準で定義し、描画・レイアウト時に変換します。

```rust
fn scale(px: i32, dpi: u32) -> i32 {
    px * dpi as i32 / 96
}
```

DPI 変更は `WM_DPICHANGED` で検出し、各コンポーネントの `set_dpi()` または `apply_theme()` を呼び出します。

### スレッド安全性

バックグラウンドスレッドから UI を更新する場合は `PostMessageW` のみ使用します。`SendMessageW` は UI スレッドからのみ呼び出します。

---

## 関連ファイル

| ファイル | 役割 |
| --- | --- |
| `src/presentation/components/specs.rs` | コンポーネントトレイト定義 |
| `src/presentation/constants.rs` | レイアウト定数（DPI 基準値） |
| `src/presentation/theme.rs` | テーマ・カラー・フォント管理 |
| `src/presentation/icon_helper.rs` | シェルアイコン取得ユーティリティ |
| `src/presentation/dark_mode.rs` | ダークモード API ラッパー |
| `src/presentation/windows/main_window/app_message.rs` | `AppMessage` enum の定義と `WM_APP_DISPATCH` による搬送 |
| `src/presentation/windows/main_window/app_messages.rs` | `AppMessage` の受信ディスパッチ |
| `src/presentation/windows/window_state/ui_components.rs` | UIComponents 構造体 |
| `src/presentation/windows/window_state/tab.rs` | Tab 構造体（ListView を保持） |
| `src/presentation/components/pane.rs` | Pane 構造体（TabControl・ListView を保持） |
