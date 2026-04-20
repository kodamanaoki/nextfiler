# ListView 仕様

## 1. 概要

`ListView` は Win32 `WC_LISTVIEW` コントロールを Report ビューで使用し、現在ディレクトリのファイル・フォルダを一覧表示します。チェックボックスによる複数選択と、名前・サイズ・種類・更新日時の 4 列表示をサポートします。

- **ウィンドウクラス:** `WC_LISTVIEW`（`WS_CHILD | WS_VISIBLE | LVS_REPORT`）
- **実装ファイル:** `src/presentation/components/listview.rs`
- **公開インターフェース:** `ListViewOperation` トレイト（`src/presentation/components/specs.rs`）

---

## 2. モジュール構成

| ファイル | 役割 |
| --- | --- |
| `listview.rs` | 構造体定義・コンストラクタ |
| `listview/event_handler.rs` | フォーカス・リサイズ・選択変更イベント |
| `listview/renderer.rs` | カラム初期化・アイテム追加・スタイル適用 |
| `listview/selection.rs` | 複数選択・全選択・選択トグル |

---

## 3. 構造体

```rust
pub struct ListView {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | Win32 List-View コントロールハンドル |

---

## 4. 拡張スタイル

| スタイル | 効果 |
| --- | --- |
| `LVS_EX_CHECKBOXES` | チェックボックスによる複数選択 |
| `LVS_EX_DOUBLEBUFFER` | ダブルバッファリングでフリッカー防止 |
| `LVS_EX_FULLROWSELECT` | 行全体を選択領域とする |

---

## 5. 列定義

`set_columns(theme)` で初期化される 4 列の構成です。

| インデックス | 列名 | 説明 |
| --- | --- | --- |
| 0 | 名前 | ファイル・フォルダ名（アイコン付き） |
| 1 | サイズ | ファイルサイズ |
| 2 | 種類 | ファイルの種類 |
| 3 | 更新日時 | 最終更新日時 |

---

## 6. `ListViewOperation` トレイト（公開 API）

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `resize(x, y, w, h)` | 位置・サイズを変更する |
| `set_visible(visible)` | 表示・非表示を切り替える |
| `set_columns(theme)` | 4 列を初期化する |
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

---

## 7. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `LVM_INSERTITEMW` | アイテム追加 |
| `LVM_DELETEALLITEMS` | 全削除 |
| `LVM_GETITEMCOUNT` | アイテム数取得 |
| `LVM_GETITEMW` | アイテム情報取得 |
| `LVM_SETITEMSTATE` | 選択・フォーカス状態設定 |
| `LVM_GETNEXTITEM` | 選択・フォーカスアイテム検索 |
| `LVM_SETEXTENDEDLISTVIEWSTYLE` | 拡張スタイル設定 |
| `LVM_SETBKCOLOR` | 背景色設定 |
| `LVM_SETTEXTCOLOR` | テキスト色設定 |
| `LVM_SETIMAGELIST` | アイコンリスト設定 |
| `WM_SETFONT` | フォント適用 |

---

## 8. 親ウィンドウへの通知

| 通知コード | タイミング | 処理 |
| --- | --- | --- |
| `NM_DBLCLK` | アイテムダブルクリック | フォルダ遷移またはファイルオープン |
| `LVN_ITEMCHANGED` | 選択状態変更 | ステータスバー更新 |

---

## 9. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/tab.rs` | `Tab` 内で `Option<Box<dyn ListViewOperation>>` として保持 |
| `components/pane.rs` | `Pane` 経由で active tab にアクセス |
| `presentation/icon_helper` | シェルアイコン取得 |
| `presentation/theme` | カラー・DPI スケーリング |

---

## 10. リソース管理

- `handle` は親ウィンドウ（`MainWindow`）の破棄に伴い自動破棄されます。`DestroyWindow` の明示的な呼び出しは不要です。
- アイコンリスト（`HIMAGELIST`）は `icon_helper` が所有し、`ListView` は参照のみです。
