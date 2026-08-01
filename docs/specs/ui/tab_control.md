# タブコントロール仕様 (TabControl)

## 1. 概要

`TabControl` は Win32 カスタムコントロールとして自前実装したタブバーです。
OS 標準の `SysTabControl32` は使用せず、GDI で全描画します。

- **ウィンドウクラス名:** `NextfilerTabBar`
- **ウィンドウスタイル:** `WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN`
- **実装ファイル:** `src/presentation/components/tab_control.rs` と同名サブディレクトリ
  - `tab_control.rs` … ウィンドウ生成・`wnd_proc` のディスパッチ・レイアウト計算・`TabControlOperation` 実装
  - `tab_control/state.rs` … `TabItem` / `TabLayout` / `TabState`
  - `tab_control/renderer.rs` … `WM_PAINT` 処理と全描画
  - `tab_control/event_handler.rs` … マウス系メッセージのハンドラ
- **公開インターフェース:** `TabControlOperation` トレイト（`src/presentation/components/specs.rs`）

---

## 2. レイアウト定数

すべて 96dpi 基準の論理ピクセル値です。実際の描画時は DPI に応じてスケールされます。

| 定数名 | 値 (px) | 説明 |
| --- | --- | --- |
| `TAB_CONTROL_HEIGHT` | 32 | タブバー全体の高さ |
| `TAB_MIN_WIDTH` | 60 | タブ 1 枚の最小幅 |
| `TAB_LEFT_PADDING` | 8 | タブ左端〜アイコン左端の余白 |
| `TAB_RIGHT_PADDING` | 4 | クローズボタン右端〜タブ右端の余白 |
| `TAB_ICON_SIZE` | 16 | アイコンの幅・高さ |
| `TAB_ICON_GAP` | 4 | アイコン右端〜テキスト左端の間隔 |
| `TAB_CLOSE_BUTTON_SIZE` | 16 | クローズボタン（×）の幅・高さ |
| `TAB_CLOSE_GAP` | 4 | テキスト右端〜クローズボタン左端の間隔 |
| `TAB_CORNER_RADIUS` | 4 | 選択中・ホバー中タブの角丸半径 |

定数の定義場所: `src/presentation/constants.rs` の `layout` モジュール。

---

## 3. タブアイテムの構造

各タブは内部の `TabItem` 構造体として管理されます。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `caption` | `String` | タブに表示するテキスト |
| `icon` | `Option<HICON>` | タブアイコン（省略可） |

アイコンの所有権は `TabControl` が保持します。タブ削除時・アイコン差し替え時・`Drop` 時に `DestroyIcon` が呼ばれます。

---

## 4. 状態管理

`TabState` が `GWLP_USERDATA` に生ポインタとして格納され、`wnd_proc` から参照されます。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `items` | `Vec<TabItem>` | タブアイテムの一覧 |
| `layouts` | `Vec<TabLayout>` | 各タブの矩形（`recompute_layout` で再計算） |
| `selected_index` | `Option<usize>` | 選択中タブのインデックス |
| `hovered_tab_index` | `Option<usize>` | ホバー中タブのインデックス |
| `hovered_close_index` | `Option<usize>` | ホバー中クローズボタンのタブインデックス |
| `pressed_tab_index` | `Option<usize>` | マウス押下中のタブインデックス |
| `font` | `HFONT` | テキスト描画フォント |
| `dpi` | `u32` | 現在の DPI（デフォルト 96） |
| `colors` | `TabColors` | 描画カラーセット |
| `tracking_mouse` | `bool` | `TrackMouseEvent` 登録済みフラグ |

---

## 5. タブレイアウト計算

`recompute_layout()` が各タブの矩形を左から順に計算します。

```text
[left_pad][icon(16px)][icon_gap][  text  ][close_gap][×(16px)][right_pad]
 ←————————————————— tab_w (≥ TAB_MIN_WIDTH) —————————————————→
```

- `tab_w = left_pad + icon_size + icon_gap + text_w + close_gap + close_size + right_pad`
- `tab_w` は `TAB_MIN_WIDTH` を下回らない
- テキスト幅は `GetTextExtentPoint32W` で実測（フォント未設定時は `文字数 × 8px`）
- アイコン・クローズボタンは縦中央揃え

`TabLayout` が保持する矩形:

| フィールド | 説明 |
| --- | --- |
| `tab_rect` | タブ全体の矩形 |
| `icon_rect` | アイコン描画領域 |
| `text_rect` | テキスト描画領域 |
| `close_btn_rect` | クローズボタン（×）の当たり判定・描画領域 |

---

## 6. 描画仕様

### 6.1 ちらつき防止

- `WM_ERASEBKGND` を抑止（`LRESULT(1)` を返す）
- `WM_PAINT` でオフスクリーンの互換 DC にすべて描画してから `BitBlt` で転送（ダブルバッファリング）

### 6.2 タブ背景

選択状態・ホバー状態に応じて背景色を切り替えます。

| 状態 | 使用色 |
| --- | --- |
| 選択中 | `tab_selected_bg` |
| ホバー中（非選択） | `tab_hover_bg` |
| 通常 | `tab_normal_bg` |

選択中またはホバー中のタブは **上辺のみ角丸** で描画します。
実装: `CreateRoundRectRgn` と `CreateRectRgn` を `RGN_OR` で合成し `FillRgn` で塗りつぶします。

ハイコントラスト（#905）では角丸を落として直角で塗り、ホバーは面ではなく `hover_stroke` の 1px 枠で示します。選択タブだけは面（`COLOR_HIGHLIGHT`）を残します — 地とコンテンツレイヤーが同色になるため、面を作らないとどのタブが選択中か分からなくなるからです。

### 6.3 下辺区切り線

非選択タブの下辺に `tab_separator_color` で 1px の区切り線を描画します。
選択中タブには描画しません。

### 6.4 アイコン

`HICON` が設定されている場合のみ `DrawIconEx` で描画します（`DI_NORMAL`）。

### 6.5 テキスト

- フォント: `apply_theme` で設定された `HFONT`
- 背景モード: `TRANSPARENT`
- 描画は `presentation::text_draw::draw_text` 経由（`DrawTextW` の直呼びではない）
- 描画フラグ: `DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX`
- テキストが長すぎる場合は末尾を `…` で省略

文字色は選択状態で切り替えます。

| 状態 | 使用色 |
| --- | --- |
| 選択中 | `tab_selected_text_color` |
| 通常 | `tab_text_color` |

ライト/ダークでは両者が同値のため、実際に差が出るのはハイコントラスト（#905）のときだけです。

### 6.6 クローズボタン（×）

2 本の斜め線を `BeginPath / StrokePath` で描画します。

| 状態 | 使用色 |
| --- | --- |
| ホバー中 | `tab_close_hover_color` |
| 選択中タブ上（ハイコントラストのみ） | `tab_selected_text_color` |
| 通常 | `tab_close_normal_color` |

上から順に評価されます。ハイコントラストで選択タブの ×が選択面へ沈むのを防ぐため、
選択タブ上ではテキストと同じ色に揃えます（#905）。ライト/ダークでは補助色のままです。

ペン幅: `(dpi × 2 / 96).max(2)` px（96dpi で 2px）

---

## 7. カラー仕様

`TabColors` 構造体で管理し、`apply_theme` 経由でテーマから設定されます。実値はハードコードでは
なく、`TabColors::from_tokens(&ColorTokens)` がカラートークン（#671）から導出します。

| フィールド | 由来するトークン | 説明 |
| --- | --- | --- |
| `tab_selected_bg` | `layer_fill_default`（HC: `selection_fill`） | 選択中タブの背景色 |
| `tab_normal_bg` | `solid_background_base` | 非選択タブの背景色 |
| `tab_hover_bg` | `subtle_fill_secondary` | ホバー中タブの背景色 |
| `tab_text_color` | `text_primary` | タブテキスト色 |
| `tab_selected_text_color` | `text_primary`（HC: `selection_text`） | 選択中タブのテキスト色。HC 以外は `tab_text_color` と同値 |
| `tab_close_normal_color` | `text_secondary` | クローズボタン通常色 |
| `tab_close_hover_color` | `system_fill_critical` | クローズボタンホバー色 |
| `tab_separator_color` | `divider_stroke_default` | 下辺区切り線色 |
| `hover_stroke` | `hover_stroke` | HC でホバーを示す 1px 枠の色 |
| `high_contrast` | `high_contrast` | HC 配色か（角丸とホバー塗りを落とす） |

定義場所: `src/presentation/theme.rs`（トークンの実値は [テーマ仕様](theme.md)）

---

## 8. マウス操作とイベント

### 8.1 タブ選択（左クリック）

`WM_LBUTTONDOWN` で押下タブを記録し、`WM_LBUTTONUP` で同一タブ上でリリースされた場合に選択を確定します。

- クローズボタン上でなければ → タブ選択（`AppMessage::TabSelected` を親に送信）
- クローズボタン上であれば → タブを閉じる（`AppMessage::CloseTab` を親に送信）

`SetCapture` / `ReleaseCapture` でドラッグアウト時のリリース漏れを防ぎます。

### 8.2 タブを閉じる（中クリック）

`WM_MBUTTONUP` でカーソル下のタブに `AppMessage::CloseTab` を送信します。

### 8.3 ホバー

`WM_MOUSEMOVE` でホバー中タブおよびクローズボタンを特定し、変化があれば再描画します。
ウィンドウ外への移動を検知するため `TrackMouseEvent(TME_LEAVE)` を登録し、`WM_MOUSELEAVE` でホバー状態をリセットします。

---

## 9. 親ウィンドウへの通知メッセージ

`send_app_message`（`SendMessageW`）で親ウィンドウ（メインウィンドウ）へ**同期**通知します。
搬送は `WM_APP_DISPATCH` 1 本で、値は `AppMessage` のバリアントに内包されます（`WPARAM` は未使用）。

| メッセージ | ペイロード | タイミング |
| --- | --- | --- |
| `AppMessage::TabSelected` | `{ pane_index, tab_index }` | タブがクリックで選択された |
| `AppMessage::CloseTab` | `{ pane_index, tab_index }` | ×クリックまたは中クリックで閉じた |

- `pane_index`: ペインのインデックス（0 = 左/単独, 1 = 右）
- `tab_index`: タブのインデックス

`pane_index` はコントロール ID から `ctrl_id_to_pane_idx` で算出します（`TAB_CONTROL_1` → 0、`TAB_CONTROL_2` → 1）。

---

## 10. DPI スケーリング

すべての寸法定数は 96dpi 基準の論理ピクセルで定義されています。
描画・レイアウト計算時は `scale(px) = px * dpi / 96` で変換します。

DPI の更新は `set_dpi(dpi)` を呼び出すと `recompute_layout` + 再描画が行われます。

---

## 11. `TabControlOperation` トレイト（公開 API）

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | ウィンドウハンドル (`HWND`) を返す。位置・サイズは `windows/pane_layout/{dual,single}.rs` がこのハンドルを `DeferWindowPos` へ渡して与える（1 バッチ配置。#1194 でコントロール側の `resize()` は廃止） |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `insert_tab(index, text, icon)` | 指定位置にタブを挿入する。アイコン所有権を移す |
| `delete_tab(index)` | 指定タブを削除する。アイコンを `DestroyIcon` で解放 |
| `set_item_text(index, text)` | タブのキャプションを変更する |
| `set_tab_icon(tab_index, icon)` | タブのアイコンを差し替える。旧アイコンを解放 |
| `get_current_sel()` | 選択中タブのインデックスを返す（なければ `None`） |
| `set_current_sel(index)` | 選択タブをプログラムから変更する |
| `apply_theme(theme, font)` | テーマとフォントを適用してレイアウトを再計算する |
| `set_dpi(dpi)` | DPI を更新してレイアウトを再計算する |
| `hit_test(pt)` | クライアント座標からタブインデックスを返す |

---

## 12. リソース管理

- タブの `HICON` は `TabControl` が所有し、不要になった時点で `DestroyIcon` を呼びます
- `Drop` 実装で `GWLP_USERDATA` をゼロクリアし、全アイコンを解放してから `DestroyWindow` します
- GDI オブジェクト（ブラシ・ペン・リージョン・ビットマップ）は描画関数内で生成し、使用後に `DeleteObject` / `DeleteDC` で解放します
