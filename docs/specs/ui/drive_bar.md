# DriveBar 仕様

## 1. 概要

`DriveBar` は利用可能なドライブ（`C:` 等）を選択するドロップダウンリストです。編集はできず選択のみ可能です。`Toolbar` に組み込まれています。

- **ウィンドウクラス:** `WC_COMBOBOX`（`CBS_DROPDOWNLIST | WS_CHILD | WS_VISIBLE`）
- **実装ファイル:** `src/presentation/components/drive_bar.rs`

---

## 2. 構造体

```rust
pub struct DriveBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `CBS_DROPDOWNLIST` スタイルの `WC_COMBOBOX` ハンドル |

`CBS_DROPDOWNLIST` により選択のみ可能です（`AddressBar` の `CBS_DROPDOWN` とは異なり、直接入力はできません）。

---

## 3. 公開メソッド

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

---

## 4. パス解析の仕様

`select_drive_from_path(path)` は `std::path::Path::components()` でパスを解析し、`Prefix::Disk` からドライブレターを抽出します。その後 `CB_FINDSTRING` で一致する項目を検索して `CB_SETCURSEL` で選択します。

---

## 5. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `CB_ADDSTRING` | ドライブ項目を追加 |
| `CB_GETCURSEL` | 選択インデックス取得 |
| `CB_GETLBTEXTLEN` / `CB_GETLBTEXT` | テキスト取得 |
| `CB_FINDSTRING` | ドライブ文字列を検索 |
| `CB_SETCURSEL` | 選択インデックス設定 |
| `CB_SETITEMHEIGHT` | アイテム高さ設定 |
| `WM_SETFONT` | フォント適用 |

---

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `components/toolbar.rs` | `Toolbar` 内で `Option<DriveBar>` として保持 |

---

## 7. リソース管理

- `handle` は親ウィンドウ（`Toolbar` の親）の破棄に伴い自動破棄されます。
