# AddressBar 仕様

## 1. 概要

`AddressBar` は編集可能なコンボボックスで、現在のパスを表示・編集します。ユーザーが手動でパスを入力して Enter を押すとナビゲーションが発生します。過去に訪れたパスをドロップダウン履歴として保持します。

- **ウィンドウクラス:** `WC_COMBOBOX`（`CBS_DROPDOWN | WS_CHILD | WS_VISIBLE`）
- **実装ファイル:** `src/presentation/components/address_bar.rs`

---

## 2. 構造体

```rust
pub struct AddressBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWN` スタイルの `WC_COMBOBOX` ハンドル |

`CBS_DROPDOWN` により編集フィールドとドロップダウンリストの両方を持ちます（`CBS_DROPDOWNLIST` と異なり直接入力が可能です）。

---

## 3. 公開メソッド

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
| `delete_word_backwards()` | Ctrl+Backspace で単語単位削除する |

---

## 4. 単語削除の仕様

`delete_word_backwards()` は Ctrl+Backspace に対応するカスタム実装です。`\`・`/`・`:` をパス区切り文字として認識し、直前のパスセグメントを削除します。

Win32 の `EM_GETSEL` / `EM_SETSEL` でカーソル位置を操作します。

---

## 5. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_ADDSTRING` | 履歴項目を追加 |
| `CB_SETEDITSEL` | 編集フィールドを全選択 |
| `CB_GETCURSEL` | ドロップダウン選択インデックス取得 |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | 項目テキスト取得 |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `EM_GETSEL` / `EM_SETSEL` | 単語削除用カーソル操作 |
| `WM_SETFONT` | フォント適用 |

---

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<AddressBar>` として保持 |
| `presentation/theme` | フォント情報 |

---

## 7. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
