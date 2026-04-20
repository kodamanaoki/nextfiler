# Toolbar 仕様

## 1. 概要

`Toolbar` はコピー・移動・削除・リネーム・フォルダ作成・上へ の 6 つのボタンを提供します。`DriveBar` を左側に組み込み、ツールバー全体として管理します。

- **ウィンドウクラス:** `BS_PUSHBUTTON`（ボタン × 6）
- **実装ファイル:** `src/presentation/components/toolbar.rs`

---

## 2. 構造体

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

---

## 3. ボタン定義

| 定数 | 値 | 操作 | SVG リソース ID |
| --- | --- | --- | --- |
| `ID_BTN_COPY` | 1001 | コピー | 101 |
| `ID_BTN_MOVE` | 1002 | 移動 | 102 |
| `ID_BTN_DELETE` | 1003 | 削除 | 103 |
| `ID_BTN_RENAME` | 1004 | リネーム | 104 |
| `ID_BTN_MKDIR` | 1005 | フォルダ作成 | 105 |
| `ID_BTN_UP` | 1006 | 上へ | 106 |

---

## 4. 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `new(parent, drive_bar_id)` | ツールバーを生成する |
| `update_icons(dpi)` | SVG アイコンをロードしてボタンに設定する |
| `get_drive_bar()` | `DriveBar` の参照を返す |
| `resize(x, y, _width, height)` | ボタンと `DriveBar` をレイアウトする |
| `set_font(font)` | `DriveBar` にフォントを適用する |

---

## 5. DPI スケーリング

`update_icons(dpi)` でアイコンサイズとボタン間隔を `dpi * px / 96` でスケーリングします。`WM_DPICHANGED` を受け取った `MainWindow` から呼び出されます。

---

## 6. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `BM_SETIMAGE` | ボタンにアイコン（`IMAGE_ICON`）を設定 |
| `WM_SETFONT` | `DriveBar` にフォント適用 |
| `SetWindowPos` | ボタンと `DriveBar` の位置・サイズ設定 |

---

## 7. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<Toolbar>` として保持 |
| `components/drive_bar.rs` | `DriveBar` を組み込み |
| `presentation/image_loader` | SVG をリソース ID から `HICON` に変換 |

---

## 8. リソース管理

- ボタンの `HWND` は親ウィンドウの破棄に伴い自動破棄されます。
- `HICON` は `Toolbar` の `Drop` 時に `DestroyIcon` で解放します。
