# TreeView 仕様

## 1. 概要

`TreeView` はフォルダツリーを左ペインに表示します。ノードの展開・選択によりパネルのナビゲーションと連動します。ダークモードに対応しています。

- **ウィンドウクラス:** `WC_TREEVIEWW`（`WS_CHILD | WS_VISIBLE | TVS_HASLINES | TVS_LINESATROOT | TVS_HASBUTTONS | TVS_SHOWSELALWAYS`）
- **実装ファイル:** `src/presentation/components/treeview.rs`

---

## 2. 構造体

```rust
pub struct TreeView {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `WC_TREEVIEWW` コントロールハンドル |

---

## 3. 公開メソッド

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

---

## 4. Win32 メッセージ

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

---

## 5. 親ウィンドウへの通知

| 通知コード | タイミング | 処理 |
| --- | --- | --- |
| `TVN_SELCHANGED` | ノード選択変更 | パネルのナビゲーション連動 |
| `TVN_ITEMEXPANDING` | ノード展開前 | 子ノードの非同期ロード要求 |

非同期ロード完了後は `WM_APP_TREE_CHILDREN_LOADED` を `PostMessageW` で親ウィンドウに通知します。

---

## 6. ダークモード対応

`apply_theme` 内で以下を実行します。

1. `SetWindowTheme(handle, "DarkMode_Explorer", None)` でシステムテーマを切り替える
2. `dark_mode::AllowDarkModeForWindow(handle, enabled)` を呼び出す
3. `TVM_SETBKCOLOR` / `TVM_SETTEXTCOLOR` で色を明示設定する

---

## 7. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `presentation/theme` | カラー・DPI 情報 |
| `presentation/dark_mode` | `AllowDarkModeForWindow()` 呼び出し |
| `presentation/icon_helper` | シェルアイコンリスト取得 |

---

## 8. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
- ノードの `lParam`（ユーザーデータポインタ）の解放は呼び出し側の責任です。`TreeView` は `lParam` の所有権を持ちません。
