# UIコンポーネントカタログ

## 概要

`src/presentation/components/` 以下に実装された Win32 UI コンポーネントの責務・Win32 メッセージ・ハンドル管理・依存関係の一覧です。

各コンポーネントの公開 API は `src/presentation/components/specs.rs` のトレイトとして定義されています。

---

## コンポーネント一覧

| コンポーネント | 実装ファイル | Win32 コントロール | トレイト |
| --- | --- | --- | --- |
| [ListView](#listview) | `components/listview.rs` | `WC_LISTVIEW`（Report ビュー） | `ListViewOperation` |
| [TabControl](#tabcontrol) | `components/tab_control.rs` | カスタム `NextfilerTabBar` | `TabControlOperation` |
| [AddressBar](#addressbar) | `components/address_bar.rs` | `WC_COMBOBOX`（編集可） | なし |
| [DriveBar](#drivebar) | `components/drive_bar.rs` | `WC_COMBOBOX`（選択のみ） | なし |
| [StatusBar](#statusbar) | `components/status_bar.rs` | `STATUSCLASSNAMEW` | なし |
| [Toolbar](#toolbar) | `components/toolbar.rs` | `BS_PUSHBUTTON` × 6 | なし |
| [TreeView](#treeview) | `components/treeview.rs` | `WC_TREEVIEWW` | なし |
| [ToastNotification](#toastnotification) | `components/toast_notification.rs` | カスタム `NextFilerToast` | なし |

---

## ListView

### 責務・役割

現在のディレクトリに含まれるファイル・フォルダを Report ビューで一覧表示します。チェックボックスによる複数選択と、アイコン・名前・サイズ・種類・更新日時の 4 列表示をサポートします。

### 構造体

```rust
pub struct ListView {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | Win32 List-View コントロールハンドル |

### モジュール構成

| ファイル | 役割 |
| --- | --- |
| `listview.rs` | 構造体定義・コンストラクタ |
| `listview/event_handler.rs` | フォーカス・リサイズ・選択変更イベント |
| `listview/renderer.rs` | カラム初期化・アイテム追加・スタイル適用 |
| `listview/selection.rs` | 複数選択・全選択・選択トグル |

### 公開メソッド（`ListViewOperation` トレイト）

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_visible(visible)` | 表示・非表示を切り替える |
| `set_columns(theme)` | 4 列（名前・サイズ・種類・更新日時）を初期化する |
| `add_item(index, name, size, type_, modified, icon)` | アイテムを追加する |
| `set_item_state_image(index, image_index)` | チェックボックス状態を設定する |
| `delete_all_items()` | 全アイテムを削除する |
| `get_selected_item_index()` | 単一選択のインデックスを返す（`None` = 未選択） |
| `get_selected_item_indices()` | 複数選択のインデックス一覧を返す |
| `get_focused_item_index()` | フォーカス中アイテムのインデックスを返す |
| `ensure_visible(index)` | アイテムをビュー内にスクロールする |
| `set_selected_item(index)` | アイテムを選択状態にする |
| `get_item_count()` | アイテム総数を返す |
| `is_selected(index)` | チェック状態を返す |
| `toggle_selection(index)` | 選択状態を切り替える |
| `select_all(select)` | 全選択・全解除する |
| `remove_selection_and_focus(index)` | 特定アイテムの選択状態をクリアする |
| `has_any_checked()` | チェック済みアイテムの有無を返す |
| `clear_all_selection_and_focus()` | 全アイテムの選択状態をクリアする |
| `apply_theme(theme, font)` | テーマとフォントを適用する |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `LVM_INSERTITEMW` | アイテム追加 |
| `LVM_DELETEALLITEMS` | 全削除 |
| `LVM_GETITEMCOUNT` | アイテム数取得 |
| `LVM_GETITEMW` | アイテム情報取得 |
| `LVM_SETITEMSTATE` | 選択・フォーカス状態設定 |
| `LVM_GETNEXTITEM` | 選択・フォーカスアイテム検索 |
| `LVM_SETEXTENDEDLISTVIEWSTYLE` | 拡張スタイル設定（チェックボックス・ダブルバッファ・全行選択） |
| `LVM_SETBKCOLOR` | 背景色設定 |
| `LVM_SETTEXTCOLOR` | テキスト色設定 |
| `LVM_SETIMAGELIST` | アイコンリスト設定 |
| `WM_SETFONT` | フォント適用 |

### 親ウィンドウからの通知

| 通知コード | タイミング | 処理 |
| --- | --- | --- |
| `NM_DBLCLK` | アイテムダブルクリック | フォルダ遷移またはファイルオープン |
| `LVN_ITEMCHANGED` | 選択状態変更 | ステータスバー更新 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/tab.rs` | `Tab` 内で `Option<Box<dyn ListViewOperation>>` として保持 |
| `components/pane.rs` | `Pane` 経由で active tab にアクセス |
| `presentation/icon_helper` | シェルアイコン取得 |
| `presentation/theme` | カラー・DPI スケーリング |

### Win32 ハンドルのライフタイム管理

- `handle` は `CreateWindowExW` で生成し、親ウィンドウ（`MainWindow`）の `WM_DESTROY` に伴い自動破棄されます。
- `DestroyWindow` を明示的に呼ぶ必要はありません。

---

## TabControl

詳細な仕様は [tab_control.md](tab_control.md) を参照してください。ここでは他コンポーネントとの関係を中心に記載します。

### 責務・役割

タブバーを GDI で全描画するカスタムコントロールです。タブの選択・追加・削除・クローズをサポートし、操作結果を親ウィンドウへカスタムメッセージで通知します。

### 構造体

```rust
pub struct TabControl {
    handle: HWND,
    state: Box<TabState>,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | カスタムクラス `NextfilerTabBar` のウィンドウハンドル |
| `state` | `Box<TabState>` | `GWLP_USERDATA` に格納されるタブ状態（`*mut TabState` として）|

### Win32 メッセージ（WndProc）

| メッセージ | 処理 |
| --- | --- |
| `WM_PAINT` | タブバーをオフスクリーン DC に描画して `BitBlt` で転送 |
| `WM_ERASEBKGND` | `LRESULT(1)` を返してシステム消去を抑止（ちらつき防止） |
| `WM_MOUSEMOVE` | ホバー状態を更新し `TrackMouseEvent(TME_LEAVE)` を登録 |
| `WM_MOUSELEAVE` | ホバー状態をクリアして再描画 |
| `WM_LBUTTONDOWN` | 押下タブを記録し `SetCapture` |
| `WM_LBUTTONUP` | タブ選択またはクローズを確定し `ReleaseCapture` |
| `WM_MBUTTONUP` | 中クリックでタブをクローズ |

### 親ウィンドウへの通知メッセージ

| メッセージ | WPARAM | LPARAM | タイミング |
| --- | --- | --- | --- |
| `WM_APP_TAB_SELECTED` | `pane_idx` | `tab_idx` | タブが左クリックで選択された |
| `WM_APP_CLOSE_TAB` | `pane_idx` | `tab_idx` | × クリックまたは中クリックで閉じた |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `components/pane.rs` | `Pane` 内で `Option<Box<dyn TabControlOperation>>` として保持 |
| `presentation/windows/` (MainWindow) | `WM_APP_TAB_SELECTED` / `WM_APP_CLOSE_TAB` の受信側 |
| `presentation/theme` | `TabColors`・フォント取得 |
| `presentation/icon_helper` | タブ用フォルダアイコン取得 |

### Win32 ハンドルのライフタイム管理

- `handle` は `TabControl::Drop` 時に `GWLP_USERDATA` をゼロクリアし、全 `HICON` を `DestroyIcon` で解放後に `DestroyWindow` します。
- GDI オブジェクト（ブラシ・ペン・リージョン・ビットマップ）は `WM_PAINT` 内で生成し、描画後に `DeleteObject` / `DeleteDC` で解放します。

---

## AddressBar

### 責務・役割

現在のパスを表示・編集するコンボボックスです。ユーザーが手動でパスを入力して Enter を押すとナビゲーションが発生します。過去に訪れたパスをドロップダウン履歴として保持します。

### 構造体

```rust
pub struct AddressBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWN` スタイルの `WC_COMBOBOX` ハンドル |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_path(path)` | 編集フィールドのテキストを設定する |
| `get_path()` | 編集フィールドの現在テキストを返す |
| `get_selected_history()` | ドロップダウン選択項目のテキストを返す |
| `add_history(path)` | ドロップダウンにパス履歴を追加する |
| `select_all()` | 編集フィールド内のテキストを全選択する |
| `apply_font(font)` | フォントを適用する |
| `set_item_height(index, height)` | ドロップダウンアイテムの高さを設定する |
| `delete_word_backwards()` | Ctrl+Backspace で単語単位削除（`\` `/` `:` が区切り） |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_ADDSTRING` | 履歴項目を追加 |
| `CB_SETEDITSEL` | 編集フィールドを全選択 |
| `CB_GETCURSEL` | ドロップダウン選択インデックス取得 |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | 項目テキスト取得 |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `EM_GETSEL` / `EM_SETSEL` | 単語削除用カーソル操作 |
| `WM_SETFONT` | フォント適用 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `Option<AddressBar>` として保持 |
| `presentation/theme` | フォント情報 |

### Win32 ハンドルのライフタイム管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。

---

## DriveBar

### 責務・役割

利用可能なドライブ（`C:` など）を選択するドロップダウンリストです。編集はできず選択のみ可能です。`Toolbar` に組み込まれています。

### 構造体

```rust
pub struct DriveBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWNLIST` スタイルの `WC_COMBOBOX` ハンドル |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `add_drive(drive)` | ドライブ文字列（`"C:"` 等）を追加する |
| `get_selected_drive()` | 選択中のドライブ文字列を返す |
| `select_drive_from_path(path)` | パスからドライブを抽出して選択する |
| `set_cur_sel(index)` | 選択インデックスを設定する |
| `set_item_height(index, height)` | アイテム高さを設定する |
| `apply_font(font)` | フォントを適用する |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_ADDSTRING` | ドライブ項目を追加 |
| `CB_GETCURSEL` | 選択インデックス取得 |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | テキスト取得 |
| `CB_FINDSTRING` | ドライブ文字列を検索 |
| `CB_SETCURSEL` | 選択インデックス設定 |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `WM_SETFONT` | フォント適用 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `components/toolbar.rs` | `Toolbar` 内に `Option<DriveBar>` として保持 |

### Win32 ハンドルのライフタイム管理

- `handle` は親ウィンドウ（`Toolbar` の親）の破棄に伴い自動破棄されます。

---

## StatusBar

### 責務・役割

ウィンドウ下部に現在の状態（選択ファイル数・合計サイズ等）を複数区画に分けて表示します。

### 構造体

```rust
pub struct StatusBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `STATUSCLASSNAMEW` コントロールハンドル |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `resize(width, height, y)` | サイズと Y 座標を設定する |
| `set_parts(widths)` | 区画幅の配列を設定する |
| `set_part_text(part, text)` | 指定区画のテキストを設定する |
| `set_text(text)` | 区画 0 のテキストを設定する |
| `apply_font(font)` | フォントを適用する |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `SB_SETPARTS` | 区画数と各幅を設定 |
| `SB_SETTEXTW` | 指定区画のテキスト設定 |
| `WM_SETFONT` | フォント適用 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `Option<StatusBar>` として保持 |

### Win32 ハンドルのライフタイム管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。

---

## Toolbar

### 責務・役割

コピー・移動・削除・リネーム・フォルダ作成・上へ の 6 つのボタンを提供します。`DriveBar` を左側に組み込み、ツールバー全体として管理します。

### 構造体

```rust
pub struct Toolbar {
    buttons: Vec<(HWND, i32)>,
    icons: Vec<HICON>,
    drive_bar: Option<DriveBar>,
    dpi: u32,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `buttons` | `Vec<(HWND, i32)>` | ボタンハンドルと ID のペア（6 個） |
| `icons` | `Vec<HICON>` | 各ボタンに設定中の `HICON` |
| `drive_bar` | `Option<DriveBar>` | 組み込まれた `DriveBar` |
| `dpi` | `u32` | DPI スケーリング値（デフォルト 96） |

### ボタン ID 定数

| 定数 | 値 | 操作 |
| --- | --- | --- |
| `ID_BTN_COPY` | 1001 | コピー |
| `ID_BTN_MOVE` | 1002 | 移動 |
| `ID_BTN_DELETE` | 1003 | 削除 |
| `ID_BTN_RENAME` | 1004 | リネーム |
| `ID_BTN_MKDIR` | 1005 | フォルダ作成 |
| `ID_BTN_UP` | 1006 | 上へ |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `new(parent, drive_bar_id)` | ツールバーを生成する |
| `update_icons(dpi)` | SVG アイコンをロードしてボタンに設定する |
| `get_drive_bar()` | `DriveBar` の参照を返す |
| `resize(x, y, _width, height)` | ボタンと `DriveBar` をレイアウトする |
| `set_font(font)` | `DriveBar` にフォントを適用する |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `BM_SETIMAGE` | ボタンにアイコン（`IMAGE_ICON`）を設定 |
| `WM_SETFONT` | `DriveBar` にフォント適用 |
| `SetWindowPos` | ボタンと `DriveBar` の位置・サイズ設定 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `Option<Toolbar>` として保持 |
| `components/drive_bar.rs` | `DriveBar` を組み込み |
| `presentation/image_loader` | SVG をリソース ID（101–106）から `HICON` に変換 |

### Win32 ハンドルのライフタイム管理

- ボタンの `HWND` は親ウィンドウの破棄に伴い自動破棄されます。
- `HICON` は `Toolbar` の `Drop` 時に `DestroyIcon` で解放します。

---

## TreeView

### 責務・役割

フォルダツリーを左ペインに表示します。ノードの展開・選択によりパネルのナビゲーションと連動します。ダークモードに対応しています。

### 構造体

```rust
pub struct TreeView {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `WC_TREEVIEWW` コントロールハンドル |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_visible(visible)` | 表示・非表示を切り替える |
| `insert_item(text, parent, param, icon_index)` | ノードを挿入し `HTREEITEM` を返す |
| `delete_all_items()` | 全ノードを削除する |
| `delete_item(h_item)` | 特定ノードを削除する |
| `delete_children(h_item)` | 子ノードをすべて削除する |
| `expand(h_item)` | ノードを展開する |
| `get_selected_item()` | 選択中ノードの `HTREEITEM` を返す |
| `get_child(h_item)` | 最初の子ノードの `HTREEITEM` を返す |
| `get_item_text(h_item)` | ノードのテキストを返す |
| `select_item(h_item)` | ノードを選択する |
| `apply_theme(theme, font)` | テーマとフォントを適用する（ダークモード対応） |

### Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `TVM_INSERTITEMW` | ノード挿入 |
| `TVM_DELETEITEM` | ノード削除 |
| `TVM_EXPAND` | ノード展開 |
| `TVM_GETNEXTITEM` | ノード走査（子・次ノード等） |
| `TVM_SELECTITEM` | ノード選択 |
| `TVM_SETIMAGELIST` | アイコンリスト設定 |
| `TVM_SETEXTENDEDSTYLE` | 拡張スタイル（ダブルバッファ） |
| `TVM_SETBKCOLOR` | 背景色設定（ダークモード） |
| `TVM_SETTEXTCOLOR` | テキスト色設定（ダークモード） |
| `WM_SETFONT` | フォント適用 |
| `SetWindowTheme` | `"DarkMode_Explorer"` テーマ適用 |

### 親ウィンドウからの通知

| 通知コード | タイミング | 処理 |
| --- | --- | --- |
| `TVN_SELCHANGED` | ノード選択変更 | パネルのナビゲーション連動 |
| `TVN_ITEMEXPANDING` | ノード展開前 | 子ノードの非同期ロード要求 |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `presentation/theme` | カラー・DPI 情報 |
| `presentation/dark_mode` | `AllowDarkModeForWindow()` 呼び出し |
| `presentation/icon_helper` | シェルアイコンリスト取得 |

### Win32 ハンドルのライフタイム管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
- ノードの `lParam`（ユーザーデータポインタ）の解放は呼び出し側の責任です。

---

## ToastNotification

### 責務・役割

操作結果（コピー完了・エラー等）を左下にポップアップ通知します。複数のトーストはスタック表示され、一定時間後に自動消去されます。クリックで即座に閉じることもできます。

### 構造体

```rust
pub struct ToastManager {
    parent: HWND,
    bottom_offset: i32,
    dpi: u32,
    active_toasts: Vec<HWND>,
}

pub struct ToastOptions {
    pub message: String,
    pub kind: ToastKind,
    pub duration_ms: Option<u32>,
}

pub enum ToastKind {
    Info,
    Success,
    Warning,
    Error,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `parent` | `HWND` | 親ウィンドウハンドル（位置計算に使用） |
| `bottom_offset` | `i32` | ステータスバー等の高さ（96dpi 基準 px） |
| `dpi` | `u32` | 現在の DPI |
| `active_toasts` | `Vec<HWND>` | 表示中のトーストウィンドウハンドル一覧 |

### レイアウト定数（96dpi 基準）

| 定数 | 値 | 説明 |
| --- | --- | --- |
| `TOAST_WIDTH` | 320px | トースト幅 |
| `TOAST_HEIGHT` | 56px | トースト高さ |
| `TOAST_MARGIN` | 16px | 左端からの余白 |
| `TOAST_SPACING` | 8px | トースト間の間隔 |
| `TOAST_ACCENT_WIDTH` | 6px | 左端アクセントバー幅 |
| `TOAST_DEFAULT_DURATION_MS` | 3000ms | デフォルト表示時間 |

### アクセント色

| 種別 | 色 |
| --- | --- |
| `Info` | `RGB(0, 120, 212)` 青 |
| `Success` | `RGB(16, 124, 16)` 緑 |
| `Warning` | `RGB(202, 80, 16)` オレンジ |
| `Error` | `RGB(196, 43, 28)` 赤 |

### 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `new(parent, bottom_offset)` | `ToastManager` を生成する |
| `update_dpi(dpi)` | DPI 変更時に呼び出す |
| `show(options)` | トーストを表示する |
| `ToastOptions::info(msg)` | Info トーストのオプションを生成する |
| `ToastOptions::success(msg)` | Success トーストのオプションを生成する |
| `ToastOptions::warning(msg)` | Warning トーストのオプションを生成する |
| `ToastOptions::error(msg)` | Error トーストのオプションを生成する |
| `options.with_duration(ms)` | 表示時間を上書きする |

### Win32 メッセージ（WndProc: `NextFilerToast`）

| メッセージ | 処理 |
| --- | --- |
| `WM_NCCREATE` | `lpCreateParams`（`Box<ToastState>` ポインタ）を `GWLP_USERDATA` に保存 |
| `WM_PAINT` | 背景・アクセントバー・テキスト・枠線を描画 |
| `WM_TIMER` | 自動消去（`KillTimer` + `DestroyWindow`） |
| `WM_LBUTTONUP` | クリック消去（`KillTimer` + `DestroyWindow`） |
| `WM_DESTROY` | `Box<ToastState>` を再構築して `drop`（メモリ解放） |

### 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/state.rs` | `UIState` 内に `ToastManager` を保持 |
| `presentation/theme` | DPI 情報 |

### Win32 ハンドルのライフタイム管理

- 各トーストの `HWND` は `WM_TIMER` またはクリックで `DestroyWindow` が呼ばれ破棄されます。
- `ToastManager` は `active_toasts` を監視し、破棄済みウィンドウを `IsWindow` で検出して除去します。
- `GWLP_USERDATA` に格納した `Box<ToastState>` ポインタは `WM_DESTROY` 内で `Box::from_raw` により再構築・解放します。
- カスタムウィンドウクラス `"NextFilerToast"` は `Once::new()` で一度だけ登録します。

---

## コンポーネント間依存関係の全体図

```
MainWindow
├─ UIComponents
│   ├─ AddressBar       (CBS_DROPDOWN)
│   ├─ StatusBar        (STATUSCLASSNAMEW)
│   └─ Toolbar
│       └─ DriveBar     (CBS_DROPDOWNLIST)
├─ Pane (left / right)
│   ├─ TabControl       (NextfilerTabBar)
│   └─ Tab[]
│       └─ ListView     (WC_LISTVIEW)
├─ TreeView             (WC_TREEVIEWW)
└─ UIState
    └─ ToastManager     (NextFilerToast ×N)
```

### メッセージフロー: タブクリック

```
User clicks tab
  ↓
TabControl WM_LBUTTONUP → SendMessageW
  ↓
MainWindow WM_APP_TAB_SELECTED
  ↓
PaneController::on_tab_selected()
  ↓
Pane::active_tab_index 更新 → ListView 表示更新
```

### メッセージフロー: ファイルダブルクリック

```
User double-clicks file
  ↓
MainWindow WM_NOTIFY (NM_DBLCLK from ListView)
  ↓
PaneController::open_item()
  ↓
Navigator::navigate_into() → FileSystem::list_files()
  ↓
Pane::current_items 更新
  ↓
ListView::delete_all_items() + add_item() × N
```

---

## 共通実装パターン

### GWLP_USERDATA ポインタパターン

状態を持つカスタムウィンドウクラスでは `GWLP_USERDATA` に生ポインタを格納します。

```rust
// 登録時
SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);

// WndProc 内での取得
let state = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
if state.is_null() { return DefWindowProcW(hwnd, msg, wp, lp); }
let state = &mut *state;
```

**注意点:**
- `WM_DESTROY` 時に `Box::from_raw` でポインタを再構築して解放する
- `WM_NCCREATE` より前のメッセージではポインタが `null` になるためガードが必要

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
| `src/presentation/app_messages.rs` | カスタムウィンドウメッセージ定数 |
| `src/presentation/window_state/ui_components.rs` | UIComponents 構造体 |
| `src/presentation/window_state/tab.rs` | Tab 構造体（ListView を保持） |
| `src/presentation/components/pane.rs` | Pane 構造体（TabControl・ListView を保持） |
