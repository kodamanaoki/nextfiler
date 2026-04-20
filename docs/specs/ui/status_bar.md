# StatusBar 仕様

## 1. 概要

`StatusBar` はウィンドウ下部に現在の状態（選択ファイル数・合計サイズ等）を複数区画に分けて表示します。

- **ウィンドウクラス:** `STATUSCLASSNAMEW`（`WS_CHILD | WS_VISIBLE | SBARS_SIZEGRIP`）
- **実装ファイル:** `src/presentation/components/status_bar.rs`

---

## 2. 構造体

```rust
pub struct StatusBar {
    handle: HWND,
}
```

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `handle` | `HWND` | `STATUSCLASSNAMEW` コントロールハンドル |

---

## 3. 区画管理

`set_parts(widths)` で区画数と各区画の右端 X 座標を設定します。最後の要素に `-1` を渡すと残り幅をすべて使用します。

```rust
// 例: 左から 200px・300px・残り全部 の 3 区画
status_bar.set_parts(&[200, 300, -1]);
```

---

## 4. 公開メソッド

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | `HWND` を返す |
| `resize(width, height, y)` | サイズと Y 座標を設定する |
| `set_parts(widths)` | 区画幅の配列を設定する |
| `set_part_text(part, text)` | 指定区画のテキストを設定する |
| `set_text(text)` | 区画 0 のテキストを設定する |
| `apply_font(font)` | フォントを適用する |

---

## 5. Win32 メッセージ

| メッセージ | 用途 |
| --- | --- |
| `SB_SETPARTS` | 区画数と各幅を設定 |
| `SB_SETTEXTW` | 指定区画のテキスト設定 |
| `WM_SETFONT` | フォント適用 |

---

## 6. 依存関係

| 依存先 | 用途 |
| --- | --- |
| `window_state/ui_components.rs` | `UIComponents` 内で `Option<StatusBar>` として保持 |

---

## 7. リソース管理

- `handle` は親ウィンドウの破棄に伴い自動破棄されます。
