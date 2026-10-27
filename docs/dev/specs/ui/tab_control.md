# タブコントロール仕様 (TabControl)

## 1. 概要

`TabControl` は Win32 カスタムコントロールとして自前実装したタブバーです。
OS 標準の `SysTabControl32` は使用せず、GDI で全描画します。

- **ウィンドウクラス名:** `NextFilerTabBar`
- **ウィンドウスタイル:** `WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN`
- **実装ファイル:** `src/presentation/components/tab_control.rs` と同名サブディレクトリ
  - `tab_control.rs` … ウィンドウ生成・`wnd_proc` のディスパッチ・`TabControlOperation` 実装
  - `tab_control/state.rs` … `TabItem` / `TabLayout` / `TabDrag` / `TabState`、ホバー対象 `TabHoverTarget`、ペインをまたぐドラッグ `CrossDrag`（#1417）、落とし先 `TabDropTarget`（`Slot` / `NewTab`）
  - `tab_control/layout.rs` … タブ矩形の計算とタブ幅圧縮（#1255）。幅の決め方は純関数
  - `tab_control/renderer.rs` … `WM_PAINT` 処理と全描画
  - `tab_control/event_handler.rs` … マウス系メッセージのハンドラー
  - `tab_control/drag.rs` … ドラッグ並べ替え（#901）の幾何と index 追随（純関数）
  - `tab_control/scroll.rs` … 横スクロール（#1257）の幾何と送り量（純関数 + `set_scroll`）
  - `tab_control/new_tab_button.rs` … 新規タブ(+)ボタン（#679）の配置（純関数）
  - `tab_control/spinner.rs` … 読み込み中スピナー（#679）の幾何とアニメーション可否
  - `tab_control/accessible.rs` … 支援技術への項目公開（#1222）
- **公開インターフェース:** `TabControlOperation` トレイト（`src/presentation/components/specs.rs`）
- **ファイルドラッグ中の `IDropTarget`（8.8）は帯が持ちません。** 一覧・ツリーと同じ `itemviews/external_drop_target.rs` に「帯という面」を渡して登録します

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
| `TAB_NEW_BUTTON_SIZE` | 24 | 新規タブ(+)ボタンの一辺（正方形） |
| `TAB_NEW_BUTTON_GAP` | 2 | 末尾タブ右端〜+ボタン左端の間隔 |
| `TAB_NEW_BUTTON_MARGIN` | 4 | +ボタン右端〜帯の右端の余白（クランプ位置） |
| `TAB_NEW_BUTTON_GLYPH_SIZE` | 16 | +ボタン内のグリフキャンバス寸法 |
| `TAB_SCROLL_BUTTON_SIZE` | 24 | 横スクロールのシェブロン 1 つの一辺（#1257） |
| `TAB_SCROLL_BUTTON_GAP` | 2 | シェブロンとタブ列（窓）の間隔 |
| `TAB_SCROLL_BUTTON_MARGIN` | 4 | 左シェブロン左端〜帯の左端の余白 |
| `TAB_SCROLL_GLYPH_SIZE` | 12 | シェブロン内のグリフキャンバス寸法 |
| `TAB_SCROLL_WHEEL_STEP` | 60 | ホイール 1 ノッチで送る幅（最小幅のタブ 1 枚ぶん） |
| `TAB_DRAG_SCROLL_STEP` | 12 | ドラッグ中に帯の端で送る 1 コマの幅 |
| `TAB_DRAG_SCROLL_INTERVAL_MS` | 30 | 端で送り続ける間隔（ミリ秒） |
| `TAB_SPINNER_THICKNESS` | 2 | 読み込み中スピナー（進行リング）の線幅 |
| `TAB_SPINNER_INSET` | 1 | アイコン矩形からリング外周までのインセット |
| `TAB_SPINNER_INTERVAL_MS` | 100 | スピナー 1 コマの間隔（ミリ秒） |

定数の定義場所: `src/presentation/constants.rs` の `layout` モジュール。

---

## 3. タブアイテムの構造

各タブは内部の `TabItem` 構造体として管理されます。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `caption` | `String` | タブに表示するテキスト |
| `icon` | `Option<HICON>` | タブアイコン（省略可） |
| `loading` | `bool` | ディレクトリ列挙中か（#679）。立っている間はアイコンの代わりにスピナーを描く |
| `locked` | `bool` | タブがロック中か（#1395）。× の代わりに錠を描き、× の当たり判定を立てない |
| `color` | `Option<TagColor>` | タブの色分け（#1437）。下辺に色帯を描く（6.3.1） |

アイコンの所有権は `TabControl` が保持します。タブ削除時・アイコン差し替え時・`Drop` 時に `DestroyIcon` が呼ばれます。

`caption` にはカスタム名（#1437）があればそれが入ります。帯へ名前を書く経路（`Pane::sync_tabs` / `refresh_tab_label` / `relabel_tab_for_locale` / `add_tab_at` / `apply_decoration`）とタブ一覧（#1392）はすべて `Pane::tab_caption` を通ります。色と名前は**パス単位**（`VirtualPath::to_canonical_url()` の完全一致、`folder_views` と同じ流儀）で `TabDecorationManager` が持ち、同じ場所を開いたタブすべてに付きます。移動すればそのタブは移動先の装飾に替わります。書き込み口は `tab_ops::set_tab_color` と `tab_ops::rename_tab` の 2 つで、どちらも即座に `config.toml` の `tab_decorations` へ保存し、キーが一致するタブだけを `Pane::apply_decoration` で作り直します（無関係なタブの表示名を FS へ問い合わせ直さない）。装飾は全ウィンドウで共有しているので、他のウィンドウへは `AppMessage::TabDecorationsChanged { keys, text_changed }` を投函して同じ作り直しをさせます（`tab_ops::propagate_decorations`）。設定のインポートで装飾が変わったときも、変わった場所を同じ経路で全ウィンドウへ届けます。

`loading`・`locked`・`color` は index ではなく**項目**に持たせます。タブの増減・並べ替え（#901）で `items` ごと動くため、追随の規則を別途書かずに済みます。

---

## 4. 状態管理

`TabState` が `GWLP_USERDATA` に生ポインタとして格納され、`wnd_proc` から参照されます。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `items` | `Vec<TabItem>` | タブアイテムの一覧 |
| `layouts` | `Vec<TabLayout>` | 各タブの矩形（`layout::recompute` で再計算） |
| `selected_index` | `Option<usize>` | 選択中タブのインデックス |
| `hover` | `WindowHoverFade<TabHoverTarget>` | ホバー中の対象（タブ本体 / + ボタン / シェブロン）とフェード（#682）。3 者は幾何的に排他なので 1 本 |
| `close_hover` | `WindowHoverFade<usize>` | ホバー中クローズボタンのタブインデックスとフェード（#682）。× はタブ本体と**同時に**ホバーするので別建て |
| `pressed_tab_index` | `Option<usize>` | マウス押下中のタブインデックス |
| `press_origin` | `Option<POINT>` | 左ボタンを押した位置（#901）。ドラッグ開始のしきい値判定にだけ使う |
| `drag` | `Option<TabDrag>` | 進行中のドラッグ並べ替え（#901） |
| `client_width` | `i32` | 帯の幅（#679）。`WM_SIZE` で更新し、タブ幅圧縮（#1255）と + ボタンの位置に使う |
| `scroll_x` | `i32` | タブ列を左へ送った量（#1257）。0 が先頭。`layouts` には焼き込み済み |
| `geometry` | `StripGeometry` | タブを見せる範囲・溢れているか・送り量の上限（#1257） |
| `pressed_scroll` | `Option<ScrollDir>` | 押下中のシェブロン（#1257） |
| `wheel_accum` | `i32` | 高分解能ホイールの `WHEEL_DELTA` 未満の回転を溜める（#1257） |
| `drag_scroll_timer` | `bool` | ドラッグ中の端送り用 `SetTimer` を張っているか（#1257） |
| `drag_hover_tab` | `Option<usize>` | ファイルドラッグが滞留しているタブ（#1498）。変わったときだけ切替タイマーを張り直す |
| `drag_switch_timer` | `bool` | 自動切替用 `SetTimer` を張っているか（#1498） |
| `drag_hover_pt` | `POINT` | 滞留している位置（#1498）。発火時に引き直して配置のずれを確かめる |
| `pressed_new_tab` | `bool` | + ボタンを押下中か（#679） |
| `spinner_phase` | `u32` | スピナーのコマ番号（#679）。`WM_TIMER` ごとに 1 増える |
| `spinner_timer` | `bool` | スピナー用 `SetTimer` を張っているか（#679） |
| `font` | `HFONT` | テキスト描画フォント |
| `dpi` | `u32` | 現在の DPI（デフォルト 96） |
| `colors` | `TabColors` | 描画カラーセット |
| `tracking_mouse` | `bool` | `TrackMouseEvent` 登録済みフラグ |
| `menu_target` | `Option<usize>` | 開いている右クリックメニューが対象にしているタブ（#1734）。表示 index で持ち、立っている間そのタブはポインタが離れていても hover の見た目で描く（8.9） |
| `cross_drop_hint` | `Option<TabDropTarget>` | 反対ペインから運ばれてきたタブの落とし先の目印（#1417）。`NFTB_TAB_DRAG_OVER` で立ち `NFTB_TAB_DRAG_LEAVE` で倒れる。スロットなら挿入位置の縦線、+ ボタンならその hover |
| `last_a11y` | `BarSignature` | 最後に支援技術へ WinEvent を送ったときの状態（#1222） |
| `locale_epoch` | `Cell<u32>` | 言語切替（#1667）の版数（#1437）。タブの支援技術向け名前は色名を今のロケールで訳すが、変化検知の digest は訳す前の材料しか畳まないので、`apply_accessible_name` がこれを進めて digest に混ぜる |

初期値は `TabState::default()` が与えます（`dpi = 96`、`client_width = TAB_MIN_WIDTH` ＝ 生成時のプレースホルダー幅、他はゼロ値）。

`pressed_tab_index` / `press_origin` / `drag` は**表示順の index と押下の途中状態**なので、タブの増減・並べ替えの前後で必ず捨てます（`forget_press`）。持ち越すと、離した時点で別のタブを動かしてしまいます（#901）。

---

## 5. タブレイアウト計算

`layout::recompute(state, hwnd)` が各タブの矩形を左から順に計算します。**枚数・キャプション・DPI・帯の幅が変わったら必ず呼びます**（`WM_SIZE` からも呼ぶため、`TabControl` のメソッドではなく `TabState` を取る自由関数です。`wnd_proc` が `GWLP_USERDATA` から引けるのは状態だけです）。

```text
[left_pad][icon(16px)][icon_gap][  text  ][close_gap][×(16px)][right_pad]
 ←————————————————— tab_w (≥ TAB_MIN_WIDTH) —————————————————→
```

- 自然幅 `= left_pad + icon_size + icon_gap + text_w + close_gap + close_size + right_pad`
- 自然幅は `TAB_MIN_WIDTH` を下回らない
- テキスト幅は `GetTextExtentPoint32W` で実測（フォント未設定時は `文字数 × 8px`）
- アイコン・クローズボタンは縦中央揃え

`TabLayout` が保持する矩形:

| フィールド | 説明 |
| --- | --- |
| `tab_rect` | タブ全体の矩形 |
| `icon_rect` | アイコン描画領域 |
| `text_rect` | テキスト描画領域 |
| `close_btn_rect` | クローズボタン（×）の当たり判定・描画領域 |

### 5.1 タブ幅圧縮（#1255）

タブが増えて自然幅のままでは収まらないとき、**上限幅を下げて**全タブを帯へ収めます（Explorer / Files と同じ振る舞い）。

- タブに使える幅 ＝ `client_width - new_tab_button::reserved_width(dpi)`（+ ボタンの場所を必ず残す）
- `Σ min(自然幅ᵢ, cap) ≤ 使える幅` を満たす**最大の `cap`** を二分探索し、各タブを `min(自然幅, cap)` で並べる
- したがって**短いタブは自然幅のまま、長いタブだけが `cap` まで詰まります**。一律の比例縮小にすると、収まっている短いタブまで無駄に縮んでキャプションが消えます
- `cap` の下限は `TAB_MIN_WIDTH`。これはキャプション以外が占める幅（`chrome_width`）を上回るよう決めてあり、最小幅まで詰めてもアイコンと×は潰れず、テキスト矩形も反転しません。溢れたキャプションは `DT_END_ELLIPSIS` で省略されます
- **最小幅でも収まらない枚数**（96dpi・帯 800px でおよそ 13 枚以上、144dpi・帯 749px では 8 枚以上）では `cap` は下限で止まり、タブ列は帯を超えます。ここから先へは横スクロール（5.3）で届きます

圧縮量は状態として持たず毎回導出するので、帯を広げれば自然幅へ戻ります。

### 5.2 新規タブ(+)ボタンの配置（#679）

+ ボタンは `layouts` には入らず、`new_tab_button::rect_for(layouts, geometry, client_width, dpi)` が使用時に導出します。

```text
[ タブ1 ][ タブ2 ][ タブ3 ] gap [ + ] … margin … │帯の右端
```

- 既定位置は末尾タブの右端 + `TAB_NEW_BUTTON_GAP`
- 帯からはみ出す場合は **右端（`client_width - TAB_NEW_BUTTON_MARGIN`）へクランプ**する
- `reserved_width(dpi) = GAP + SIZE + MARGIN`（DPI スケール後の和）がボタンの占有幅で、タブ幅圧縮（5.1）はこれを差し引いた残りへタブを収めます。クランプが効き始める境界そのものなので、**同じ定数から同じ順序で**導きます（別々に組み立てると DPI スケールの端数でずれ、圧縮したのにクランプが起きます）

横スクロール中（5.3）は末尾タブを見ずに**常に右端へ固定**します。送り量で末尾タブの右端が動くため、追従させると末尾まで送ったときにボタンが右シェブロンの上へ戻ってしまうからです。窓の外側は最初からボタンの場所として予約されているので、タブと重なることはありません（重なった場合に**描画・ヒットテストとも + が優先**される規則は保険として残っています。描画順もタブの後）。

### 5.3 横スクロール（#1257）

タブ幅圧縮（5.1）が下限で止まる枚数では、タブ列は見せる範囲（窓）を超えます。そこへ到達する手段が横スクロールで、送り量は `TabState::scroll_x` 1 本に集約します。

```text
溢れていない: │[ タブ1 ][ タブ2 ] gap [ + ] … margin … │
溢れている  : │[◀]  [ タブ列を覗く窓 ]  [▶] [+] │
```

- **送り量は配置へ焼き込みます。** `layout::place` の原点が「窓の左端 − `scroll_x`」なので、`layouts` は**常にクライアント座標**です。ヒットテスト・ドラッグ並べ替え（#901）・支援技術への公開（#1222）・+ ボタン（#679）はどれも `layouts` を読むだけで、送り量を各経路で足し直す必要がありません（足し忘れは経路の数だけ再発するため、変換は 1 か所に閉じ込めます）
- `scroll_x` を書き換える入口は `scroll::set_scroll` だけです。配置は作り直さず平行移動で済ませます（送っても幅は変わらないのでキャプションを測り直す必要がない）
- **窓**は溢れているときだけ狭まります。`scroll::viewport` が `reserved_left = MARGIN + SIZE + GAP` と `reserved_right = GAP + SIZE`、そして + ボタンの `reserved_width` を差し引いて決め、シェブロンの矩形（`scroll::button_rect`）も**同じ値から**組み立てます
- 送る手段は 3 つ。**シェブロン**は 1 クリックで「切れている次の 1 枚がちょうど収まる位置」まで（固定幅で送ると幅がまちまちなとき端で必ず 1 枚が半端に切れます）。**ホイール**は 1 ノッチ `TAB_SCROLL_WHEEL_STEP`（手前へ回すと右へ送る。高分解能ホイールの端数は `wheel_accum` に溜める）。**ドラッグ中の端送り**は 8.6 を参照
- 端に着いたシェブロンは押しても動かず、`tab_disabled_text_color` で淡く描き、hover も出しません。支援技術へは `UNAVAILABLE` として公開します（13）
- 選択が変わる経路（`set_current_sel` / `select_tab`）は `scroll_into_view` でそのタブが窓に入るまで送ります。**配置を作り直す `layout::recompute` では追いかけません** — 背景の列挙がキャプションを書き換えるたびに、手で送った位置が巻き戻るためです。帯が広がって溢れが解消したときは `scroll_x` が 0 へ丸め戻されます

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
| ホバー中（非選択） | `tab_hover_bg`（`tab_normal_bg` からの補間で出入りする, #682） |
| 通常 | `tab_normal_bg` |

選択中またはホバー中のタブは **上辺のみ角丸** で描画します。
実装: `CreateRoundRectRgn` と `CreateRectRgn` を `RGN_OR` で合成し `FillRgn` で塗りつぶします。

ハイコントラスト（#905）では角丸を落として直角で塗り、ホバーは面ではなく `hover_stroke` の 1px 枠で示します。選択タブだけは面（`COLOR_HIGHLIGHT`）を残します — 地とコンテンツレイヤーが同色になるため、面を作らないとどのタブが選択中か分からなくなるからです。

### 6.3 下辺区切り線

非選択タブの下辺に `tab_separator_color` で 1px の区切り線を描画します。
選択中タブには描画しません。

### 6.3.1 色帯（#1437）

`TabItem::color` が立っているタブは、区切り線の**後**に下辺へ高さ `3 * dpi / 96`（最低 1px）の色帯を塗ります（区切り線を覆う）。選択中タブにも描きます。色はタグと同じ固定パレット（`TagColor`、実効色は `tag_badges::palette_colorref` がライト/ダークで引き分ける）で、`TabColors::tab_accent` に解決済みの値を持ちます。ハイコントラストでは色帯を描きません（名前は残る。タグの色の丸と同じ扱い）。色が唯一の手掛かりにならないよう、支援技術向けの名前は `"{キャプション}, {色名}"` になります（13 節）。

### 6.4 アイコン

`HICON` が設定されている場合のみ `DrawIconEx` で描画します（`DI_NORMAL`）。

`loading` が立っているタブでは、アイコンの代わりに読み込み中スピナー（6.7）を同じ `icon_rect` へ描きます。`HICON` は保持したままなので、列挙が終われば元の絵に戻ります。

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

**ロック中のタブ（`TabItem::locked`, #1395）は × を描かず、同じ矩形に錠のグリフ**
（Segoe Fluent Icons `U+E72E`、`glyph_icon::icon_font`）を通常色（`tab_close_normal_color`）で描きます。
hover の面・警告色への寄せは出しません——押しても閉じないので、押せそうに見せないためです。
当たり判定も同じ規則で、`event_handler::hits_close_button` がロック中のタブでは常に偽を返します
（hover の追跡と `WM_LBUTTONUP` の両方がここを通る）。錠の上で左クリックするとタブの選択になります。
値の出どころは `Tab::attrs.locked` で、`Pane::sync_tab_locks` / `TabControlOperation::set_tab_locked` が押し込みます。

### 6.6.1 ドラッグ中の描画（#901）

ドラッグ並べ替えの進行中は `layouts` を作り直さず、描画時に平行移動して見せます。

- 掴んでいないタブは「落とした後の並び」で詰め直した位置（`drag::slide_offsets`）へ描く
- 掴んだタブはポインタ追従の移動量（`drag::clamp_offset`）で、**最後に**（他タブの上へ）描く
- 掴んでいる間は hover 扱いで描いて地から浮かせる。×ボタンの hover は出さない

ドロップ先のインジケーターは引きません。詰め直しでできた**空き**がその合図になります（線を引いても、追従して浮いているタブがちょうどその上に重なって見えない）。

### 6.7 読み込み中スピナー（#679）

ディレクトリ列挙中（`Tab::in_flight_listing`, #533）のタブは、アイコン領域に Win11 の ProgressRing 風の円弧を描きます。

| 項目 | 値 |
| --- | --- |
| 描画領域 | `icon_rect` を `TAB_SPINNER_INSET` だけ内側へ寄せた矩形 |
| 線幅 | `TAB_SPINNER_THICKNESS × dpi / 96`（最低 1px） |
| 円弧の角度 | 90°（`SWEEP_DEGREES`） |
| 1 コマの回転 | 24°（15 コマで 1 回転 ＝ 1.5 秒） |
| 色 | `tab_spinner_color` |

- 描画は GDI+（`AaCanvas::draw_arc`）でアンチエイリアス付き。GDI+ が使えない環境では GDI の `AngleArc` へフォールバックします（回転の向きは GDI+ と揃わないことがあります）
- コマ送りは `SetTimer`（`TAB_SPINNER_INTERVAL_MS` = 100ms）。読み込み中のタブが 1 枚も無くなったら `KillTimer` してコマ番号を 0 へ戻します
- **アニメーション無効時**（`SPI_GETCLIENTAREAANIMATION` が false）はタイマーを張らず、コマ 0 の静止画として描きます。取得に失敗した場合は有効側（＝既定）に倒します
- 設定の**変更**にも追随します。子ウィンドウには `WM_SETTINGCHANGE` が届かないため、メインウィンドウが `SPI_SETCLIENTAREAANIMATION` を受けて `LayoutController::refresh_animation_setting` から各タブバーの `refresh_animation_setting()` を呼びます（読み込み状態は変えず、タイマーだけ張り直す）

### 6.8 新規タブ(+)ボタン（#679）

コマンドバーの `AppBarButton`（#677）に倣い、通常時は枠も塗りも描かず帯と一体にします。

| 状態 | 表現 |
| --- | --- |
| ホバー中 | `tab_hover_bg` の角丸バックプレート（`AaCanvas::fill_round_rect`、半径 `TAB_CORNER_RADIUS`） |
| ホバー中（ハイコントラスト） | `hover_stroke` の 1px 枠（`FrameRect`） |
| 通常 | バックプレートなし |

グリフは Fluent の `Add`（`E710`）を `tab_text_color` で描きます。`HICON` は作らず、アイコンフォント（`glyph_icon::icon_font`）のまま `DrawTextW` で中央へ置きます（パンくずのシェブロン #676 と同じ）。

### 6.9 横スクロールのシェブロン（#1257）

溢れているときだけ、窓の外側に `ChevronLeft`（`E76B`）/ `ChevronRight`（`E76C`）を描きます。作りは + ボタン（6.8）と共通（`draw_bar_button`）で、hover のバックプレートも同じです。

| 状態 | グリフ色 | hover |
| --- | --- | --- |
| 送れる | `tab_text_color` | バックプレートあり |
| 端に着いた | `tab_disabled_text_color` | 出さない |

**タブは窓でクリップしてから描きます**（`SaveDC` → `IntersectClipRect` → 描画 → `RestoreDC`）。窓の外までタブ列が続くので、切らずに描くとシェブロンや + の上へ被さります。GDI+ の描画面（`AaCanvas`）は生成時の HDC のクリップを引き継ぐため、**クリップを張ってから作ります**（後から張ってもスピナーの円弧には効きません）。帯の付属物はクリップを外してから描きます。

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
| `tab_spinner_color` | `accent_fill_default`（HC: `text_primary`） | 読み込み中スピナーの色 |
| `tab_disabled_text_color` | `text_disabled` | 端に着いた横スクロールのシェブロンの色（#1257） |
| `high_contrast` | `high_contrast` | HC 配色か（角丸とホバー塗りを落とす） |
| `tab_accent` | タグのパレット（`tag_badges::palette_colorref`。HC: すべて `None`） | 色帯の色（#1437）。`TagColor::ALL` の順。`accent_for(color)` で引く |

定義場所: `src/presentation/theme.rs`（トークンの実値は [テーマ仕様](theme.md)）

---

## 8. マウス操作とイベント

### 8.0 タブの当たり判定は `tab_at` 1 か所（#1257）

ホバー・押下・離し・中クリック・`TabControlOperation::hit_test`（コンテキストメニューの「タブを閉じる」）は、**すべて `event_handler::tab_at` を通ります**。規則は 2 つ:

- 帯の付属物（+ ボタン #679 / シェブロン #1257）の上は「タブではない」
- **窓の外も「タブではない」** — 配置は窓の外まで続いているので、素の矩形走査だと横スクロールで切れているタブが付属物の隙間から掴めてしまい、見えていないタブが選ばれたり閉じたりします

判定を各ハンドラーに書くと、入口の数だけ取りこぼしが再発します。

### 8.1 タブ選択（左クリック）

`WM_LBUTTONDOWN` で押下タブを記録し、`WM_LBUTTONUP` で同一タブ上でリリースされた場合に選択を確定します。

- クローズボタン上でなければ → タブ選択（`AppMessage::TabSelected` を親に送信）
- クローズボタン上であれば → タブを閉じる（`AppMessage::CloseTab` を親に送信）

`SetCapture` / `ReleaseCapture` でドラッグアウト時のリリース漏れを防ぎます。

押下・ドラッグの状態は `ReleaseCapture` より**先に**回収します。解放は `WM_CAPTURECHANGED` を同期で呼び、そのハンドラーは（奪われた場合と区別が付かないため）押下ごと中止として捨てるからです。

### 8.2 タブを閉じる（中クリック）

`WM_MBUTTONUP` でカーソル下のタブに `AppMessage::CloseTab` を送信します。判定は 8.0 の `tab_at` なので、帯の付属物の上や窓の外では何も閉じません。

ロック中のタブ（#1395）でも帯は `CloseTab` を送ります。拒否と警告トーストは受信側（`PaneLifecycleController::close_tab`）の仕事で、
`Ctrl+F4` と右クリックメニューも同じ規則に揃えるためです（[コマンド仕様](../operations/commands.md#タブをロック)）。

### 8.3 ホバー

`WM_MOUSEMOVE` でホバー中タブ・クローズボタン・+ ボタン・シェブロンを特定し、変化があれば再描画します。
ウィンドウ外への移動を検知するため `TrackMouseEvent(TME_LEAVE)` を登録し、`WM_MOUSELEAVE` でホバー状態をリセットします。

ホバーの出入りは即時ではなく短いフェードで繋ぎます（#682。入場 167ms / 退場 83ms）。再描画とコマ送りタイマー（ID 3 = 本体・4 = ×）は `WindowHoverFade` が持つので、ここは対象を渡すだけです。並べ替え（`move_tab`）ではフェードごと捨てます — キーが表示順 index なので、残すと別のタブが光りながら消えます。詳細は[テーマ 5.5](theme.md)。

帯の付属物を**先に**判定し、その上ではタブのホバーを立てません（重なった位置で二重に光るのを防ぐ）。端に着いたシェブロンは押しても動かないので、ホバーも立てません。

### 8.4 タブのドラッグ並べ替え（#901）

タブ上で左ボタンを押したまま `SM_CXDRAG` / `SM_CYDRAG` を超えて動かすとドラッグが始まります（`DragDetect` は使いません。内部で独自のメッセージループを回し、このバーのキャプチャと描画に割り込むため）。

- 落とし先は `drag::drop_index`（各スロット中心との距離が最小のもの）。「相手の中心を追い越したら入れ替え」だと、幅が違うときに端のスロットへ届きません
- 移動量は**タブ列の実寸と窓の交わり**へ丸めます（`drag::clamp_offset`）＝ **落とし先は常に見えている**。窓の外のスロットへは 8.6 の端送りで届きます
- バーは並べ替えを**自分では行わず**、落とし先を `AppMessage::TabReordered` で親へ渡します。順序の実体は `Pane::tabs` にあり、親がモデルとバーの両方を `move_tab` で一度に入れ替えます
- `WM_CAPTURECHANGED`（キャプチャを奪われた）では、ドラッグだけでなく**押下ごと**中止します。ドラッグだけ捨てて押下を残すと、ポインタが戻ったときに再開でき、そのまま `WM_LBUTTONUP` が届けば中止したはずのタブを選択／クローズしてしまいます

### 8.4.1 反対ペインへのドラッグ（#1417）

掴んだタブを**反対ペインのタブバー**の上まで運んで離すと、ペインをまたいで移動／複製します。落とし先は相手の帯の当たり判定で決まります。

- 相手の帯の **+ ボタン**の上 → **複製**（元のタブは残る。挿す位置は新規タブと同じ設定 `window.new_tab_position`）
- それ以外の相手の帯の上 → **移動**。挿入位置は「ポインタより右に中心があるタブの手前」（`drag::cross_drop_slot`）で、幅が違っても両端へ届きます
- 実体は `tab_ops::transfer_tab`。コマンド・右クリックメニューと同じ合流点で、引き継ぐもの（履歴・カーソル・マーク・スクロール）・ロックの扱い・最後の 1 枚の拒否は [コマンド仕様](../operations/commands.md#タブを反対のペインへ移動--複製) のとおりです

帯どうしのやり取りは親を通さず、掴んだ側の帯が相手の帯へ private メッセージを直接 `SendMessage` します（ファイルドラッグの `NFTB_DRAG_OVER`（8.8）と同じ分け方で、相手の矩形や並びは相手の帯だけが知っています）。

- `NFTB_TAB_DRAG_OVER`: `lparam` は**相手の**クライアント座標。戻り値は落とし先（`0` = 落とせない / `1` = + / `i + 2` = スロット `i`）。副作用として相手は目印を出します——スロットなら挿入位置に縦線、+ なら hover の見た目
- `NFTB_TAB_DRAG_LEAVE`: 目印を畳む

相手の帯は `WindowFromPoint` で探し、**同じクラス（`NextFilerTabBar`）かつ同じ親**のものに限ります。クラスだけで判定すると別プロセスの NextFiler（`new-window`）の帯まで拾いますが、そちらのペインへは通知が届きません。

反対ペインの帯の上に居る間の掴んだ側は、**端送り（8.6）を止め、掴んだタブを元の位置へ戻して描きます**。自分の帯の外へ運び出している最中に帯が流れたり、自分の帯に落とし先があるように見えたりしないためです。並べ替えでインジケーターを引かない（8.4）のは掴んだタブが線に重なるためで、ペイン間では掴んだタブは相手の帯に居ないので縦線がそのまま見えます。

離したときは**離した点で相手を引き直し**、目印を畳ませてから親へ `AppMessage::TabDroppedOnPane` を送ります。ドラッグが終わるほかの経路（キャプチャを奪われた・ボタンが離れていた・タブの増減で押下を捨てた）でも、必ず相手へ `NFTB_TAB_DRAG_LEAVE` を送ります（`event_handler::abandon_cross_drag`）。1 つでも漏れると相手の帯に縦線が居座ります。

### 8.4.2 一覧の右端へのドラッグで 2 ペイン化（#1497）

単一ペインのとき、掴んだタブを**一覧の右端 1/4**（タブ帯の下、ツリー・プレビューを除いた一覧面）まで運んで離すと、2 ペインになってそのタブが右のペインへ移ります。

- 左ペインに 2 枚以上あれば**移動**、最後の 1 枚なら**複製**（`tab_ops::split_transfer_mode`）。移動すると左ペインが空になるため、最後の 1 枚は「2 ペイン化して同じ場所を開く」に倒します
- 実体は `tab_ops::split_tab_to_new_pane`。`LayoutController::set_pane_mode` で 2 ペインにしてから 8.4.1 と同じ `transfer_tab` で運び、`set_dual_mode` が作った仮タブ（左の現在地）を記録せずに閉じます（`close_tabs_unrecorded`。閉じたタブ履歴には積みません）。引き継ぐもの・ロックの扱いは 8.4.1 と同じです
- 受けるのは右端だけです。ペインの左右は ID（`TAB_CONTROL_1` / `LIST_VIEW_2` …）で固定されていて、新しいペインは必ず右に出ます。幅を半分にしないのは、並べ替えのつもりで帯から下へ滑らせただけのドラッグをペイン化に取らないためです
- 2 ペインのときは何もしません（ペイン間は 8.4.1 の帯どうし）
- 仮タブは作ってすぐ閉じるので、その列挙（と `set_dual_mode` が走らせる全ペインの再列挙・監視の張り替え）は捨てられます。NAS やクラウドでは往復のぶん無駄が出ますが、結果は `view_id` で捨てられるので正しさには影響しません。避けるには `set_dual_mode` に初期タブを渡す入口が要ります

一覧面の矩形は帯の外（メインウィンドウの配置）にしか無いので、8.4.1 と違い**判定は親が持ちます**。

- 帯はドラッグ中の `WM_MOUSEMOVE` ごと（反対ペインの帯の上に居る間を除く）に親へ `AppMessage::TabSplitHover { screen_pt }` を同期で送ります。帯の上や 2 ペインのときも送りますが、親の判定が単一ペインと一覧面（タブ帯の下）で絞るので落とし先にはなりません。親は落とし先なら新しいペインの一覧が占める範囲（右ペインと同じ式で、ペイン境界＋余白から右端・タブ帯の下）に半透明の目印を出して `LRESULT(1)`、そうでなければ目印を消して `0` を返し、帯は答えを `TabDrag::split` に控えます
- 離したときは 8.4.1 の判定の次に、**離した点で親に問い直して**から `AppMessage::TabDroppedToSplit` を送ります（並べ替えより先に見ます。帯の外の点は並べ替えでは端のスロットへ丸められるため）。親は同じ判定（`tab_ops::split_drop_preview`）をもう一度通してから実行します。掲載（目印）と実行の判定はこの関数 1 つです
- 落とし先の上に居る間は、反対ペインの帯の上と同じく端送りを止め、掴んだタブを元の位置へ戻して描きます（`TabDrag::is_carried_out`）
- 区域と範囲は `MainWindowLayout::split_drop_zone` / `split_preview_rect`。一覧面は配置のたびに `LayoutState::pane_content_rect` へ控えた値で、ペインの配置と同じ数から引きます（別に計算すると目印と実際のペインがずれます）

目印（`components/split_drop_overlay.rs`）は所有者付きの `WS_POPUP` を `WS_EX_LAYERED` で透かし、`WS_EX_TRANSPARENT` と `HTTRANSPARENT` でマウスを奪いません。一覧の子窓の上へ重ねるので、親の `WM_PAINT` では描けないためです。ハイコントラストでは塗らずに枠だけを描きます（内側はカラーキーで抜く）。

**目印はドラッグが終わる全経路で消します**（`event_handler::abandon_cross_drag`）。ここは親が `&mut WindowState` を借りている最中（`TabControl::forget_press`）にも呼ばれるので、目印の窓はスレッドに 1 つだけ持ち、`WindowState` を見ない自由関数 `split_drop_overlay::hide` で直接消します。親へ送ると排他参照が重なります。

### 8.5 新規タブ（+ ボタン, #679）

`WM_LBUTTONDOWN` が + ボタン上なら `pressed_new_tab` を立て、**タブは掴みません**（ドラッグの開始点にしない）。`WM_LBUTTONUP` が同じボタンの上なら `AppMessage::NewTab` を親へ送ります。ボタンから外れた位置で離した場合・キャプチャを奪われた場合は、押下を畳んで発火しません。シェブロン（#1257）も同じ扱いで、押したシェブロンの上で離したときだけ送ります（親への通知は無く、帯の中で完結します）。

### 8.5.1 バックグラウンドの新規タブ（#1418）

一覧・ツリーのフォルダーを**中クリック**すると、そのフォルダーがバックグラウンドの新規タブとして開きます。右クリックメニュー「新しいタブで開く」（一覧・ツリー・パンくずセグメント（#1714））とコマンド `open-in-new-tab` も同じ経路（`tab_ops::open_path_in_background_tab`）です。詳細は [コマンド仕様](../operations/commands.md#新しいタブで開く)。

タブバーから見た違いは 2 点です。

- **選択タブ（`set_current_sel`）を動かしません。** 帯には末尾へ 1 枚増えるだけで、強調は今のタブに残ります
- **生成した時点では列挙を投入しません。** スピナー（§6.7）はそのタブへ切り替えるまで回りません。切替の 3 経路（`Ctrl+PageUp`/`PageDown`・帯のクリック・タブクローズ）がいずれも切替後に `refresh_pane` を呼ぶため、そこで初めて読み込みが走ります

設定 `window.new_tab_find_existing = "pane"`（#1712）が有効なときは、**そのペインに同じ場所のタブが既にあれば新規タブを作らず、そのタブへ切り替えます**。帯から見ると 1 枚も増えず、選択（`set_current_sel`）だけが動きます。切替そのものは `Ctrl+PageUp`/`PageDown` と共通の `tab_ops::activate_tab` を通るので、可視の入れ替え・再列挙・監視の張り替え・Panel 通知は本物のタブ切替とまったく同じ手順になります。フォーカスの扱いだけが違い、**切替で隠れる一覧がフォーカスを持っていたときだけ**置き直します（中クリックはツリーやアドレス欄に手を置いたまま押せるため、キー操作の切替と違って一覧へ引き寄せません）。

新規タブが帯のどこへ入るかは設定 `window.new_tab_position`（#1994）に従います。既定は末尾で、
帯の右端に増えていきます。`"adjacent"` を選んでいるときはアクティブタブの右隣に挿さり、
**同じタブから連続して開いた分は開いた順に右へ並びます**（毎回その隣へ挿すと逆順になるため、
直前に挿したタブの隣へ続けて挿す連鎖を持ちます）。連鎖は入口で分けないので、中クリック・
`Ctrl+Insert`・複製が混ざっても開いた順のままです。帯側の選択（`selected_index`）と
右クリックメニューの対象（`menu_target`）は、挿し込み位置がその index 以下なら 1 つ後ろへ
ずれて追随します——`TabControlOperation::insert_tab` が挿し込み位置に応じてずらすので、末尾以外へ
挿すときも選択やメニュー対象が別のタブへ移ってしまうことはありません。

### 8.6 ドラッグ中の端送り（#1257 × #901）

掴んだタブを窓の外まで運ぶと、`WM_TIMER`（`TAB_DRAG_SCROLL_INTERVAL_MS`）で帯が送られ続けます。ポインタが止まっていても進むので、`TabDrag::pointer_x` に直近のカーソル位置を持ちます。

- `TabDrag::origin_x` は**タブ列座標**（クライアント座標 + そのときの `scroll_x`）です。クライアント座標のままだと、送りで配置が左へずれたぶん掴んだタブだけが帯と一緒に流れていきます。タブ列座標なら送りが移動量へそのまま乗り、配置のずれと打ち消し合ってポインタの下に留まります
- タイマーは `sync_drag_scroll_timer` が状況へ合わせます。**ドラッグの状態やポインタ位置が変わる経路すべてで呼びます**（離し・キャプチャ喪失・`forget_press`）。張りっぱなしにすると掴んでいないのに帯が動き続けます
- 端に着いたら（これ以上送れない）タイマーを畳みます。反対へ運べば張り直ります

### 8.7 ホイール（#1257）

`WM_MOUSEWHEEL` はフォーカスを持つ窓へ届く仕様ですが、**タブバーは `set_focus` を呼ばれる経路が無くフォーカスを持ちません**。バー側でハンドラーを書いても永久に届かないため、メッセージループ（`ui_thread.rs` の `run_message_loop`。#798）が `tab_control::retarget_wheel` で宛先を振り替えます。

- 振り替えるのは **カーソル下がタブバー（`WindowFromPoint` の結果がクラス `NextFilerTabBar`）のときだけ**。全コントロールをホバー優先にすると、編集欄やコンボまで含めた既存の経路の意味が変わります（それは別の判断）
- バー側の `handle_mouse_wheel` は `scroll::wheel_delta` で送り量と端数（`wheel_accum`）を出します

### 8.8 ファイルドラッグとタブ（自動切替 #1498 / 直接ドロップ #1730）

ファイルをドラッグしたままタブの上に **700ms** 留まるとそのタブへ切り替わり（#1498）、タブの上で離せばそのタブが開いているフォルダーへ転送されます（#1730）。尺は一覧のスプリングローディング（#590 / #902）と共有の `constants::drag::SPRING_DELAY_MS` です。**両方あって困りません**——滞留での切替は「切替先で行を選んで落とす」ため、直接ドロップは「フォルダーごと渡す」ためのもので、Explorer / Files も同じく併存しています。

役割は 2 段に分かれています。

- **COM 側（`itemviews/external_drop_target.rs`）** … 一覧・ツリーと**同じ実装**に「帯という面」（`DropSurface::TabBar`）を渡したもの。「ファイルのドラッグか」（`CF_HDROP` か自インスタンス由来の仮想ドラッグ #597。ブラウザーからのテキストドラッグでタブを飛ばさないため）を見て、通過位置を私的メッセージ `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE`（`WM_USER + 0x100 / 0x101`、`lparam` は帯のクライアント座標）で帯へ渡す
- **帯側（`event_handler.rs`）** … 当たり判定・滞留の計測・親への通知

この分け方により、内部ドラッグ（#589 / #597）も Explorer からのドラッグ（#588）も **OLE 経由の同じ 1 経路**に乗り、かつ **OLE ドラッグを合成できない実機検証でも `NFTB_DRAG_OVER` を外から Send して駆動できます**（一覧が外部 D&D を `ILVM_DRAG_OVER` へ合流させているのと同じ作り）。

**当たり判定は帯の外へ出しません。** `NFTB_DRAG_OVER` は「その点の下のタブ」を戻り値で返し、COM 側はそれを宛先（`DropDestination::Tab`）に翻訳するだけです。符号化は `None`＝`0` / タブ `i`＝`i + 1`——`LRESULT(0)` は「処理しなかった」とも読める値なので、素直に index を返すと**先頭タブへのドロップだけが効かなく**なります。

可否判定と投入は一覧・ツリーとまったく同じ門番（`evaluate_drop` → `submit_transfer`）を通ります。右ドラッグメニュー（#590）・仮想ドラッグ（#597）・move でもソースへ `COPY` を返す二重削除の抑止も、面ごとに書き足すのではなく 1 つの実装が持ちます。宛先にできない場所（アーカイブ・疑似ルート・検索結果タブ）の切り分けは [listview.md](listview.md) の「宛先の指し方」を参照してください。

**滞留の対象と直接ドロップの宛先は別物です。** 前者は選択中のタブを除き（下記）、後者は含みます——見えている場所へ落とすのは意味のある操作で、無意味なら門番が `Redundant` で禁止カーソルを出します。

自動切替の規則は 4 つです。

- 対象の判定は帯の唯一の当たり判定 `tab_at`（8.0）。+ ボタン・シェブロンの上と窓の外では切り替わりません
- **選択中のタブは対象外**。切り替える先が無いのに加えて、これが「1 度切り替えたらそこでは二度と発火しない」歯止めになります（切り替えるとそのタブが選択中になるため）
- タイマーを張り直すのは**滞留先が変わったときだけ**。`SetTimer` は同じ ID なら数え直しになるので、`DragOver` のたびに張り直すとポインタが震えている限り永久に発火しません。発火側は 1 回きり（周期タイマーなので取り出したら畳む）
- 滞留中は hover を出します。OLE ドラッグ中はこの帯へ `WM_MOUSEMOVE` も `WM_MOUSELEAVE` も届かないため、hover の出入りは `NFTB_DRAG_OVER` / `NFTB_DRAG_LEAVE` でしか動きません
- 滞留先は表示順の index なので、**タブの増減・並べ替えの前後で捨てます**（`forget_press`）。持ち越すと 700ms 後にカーソルの下に無い別のタブが表に出ます。押下（8.4）と同じ規則ですが、こちらは離すのを待たずに背景のジョブがタブを 1 枚閉じただけでも起きます
- **発火時には滞留していた点を引き直して確かめます。** キャプション更新（`set_item_text`）・リサイズ・DPI 変更はタブの増減を伴わないので `forget_press` を通らず配置だけが動き、ポインタが静止していれば次の `DragOver` も来ません。index だけを信じると同じ事故になります。ずれていたらその点の滞留として数え直し、**強調も同じ点へ引き直します**（この分岐へ来る前提はポインタの静止なので、次の `NFTB_DRAG_OVER` による自己修復を当てにできません）。一覧のスプリング（`on_spring_tick` が「対象がまだフォルダー行か」を確かめてから遷移する）と同じ形です

切替の実体は親側（`tab_ops::switch_tab_for_drag_hover`）で、一覧のスプリング遷移（#902）と同じ 2 つを守ります。**アクティブペインを切り替えない**（選択由来ソースのドラッグはドロップ時にアクティブペインの選択を読むため、切り替えると別ペインの選択を転送してしまう）ことと、**切替の前に `FileOperationController::freeze_drag_source` でソースを凍結する**（切替でその一覧が隠れるため、凍結しないと選択由来ソースが失われる）ことです。したがって合流先は帯のクリック（`AppMessage::TabSelected` → `on_tab_selected`。あちらはアクティブペインも切り替える）ではなく `tab_ops::activate_tab` です。フォーカスは「切替で隠れる一覧が持っていたときだけ置き直す」（`TabFocus::KeepUnlessHidden`）——ドラッグ中はポインタが操作の主なので。

手動内部 D&D（OLE の `IDataObject` をどちらも作れなかったときのフォールバック）はマウスキャプチャで駆動され OLE を通らないため、自動切替・直接ドロップのどちらにも乗りません。

**ドロップ説明（#2745）。** タブを可で指している間は、カーソル脇に「（タブの見出し） へ移動 / へコピー / にショートカットを作成」を出します（`CFSTR_DROPDESCRIPTION`。仕組みと出る条件は [folder_bar.md](folder_bar.md) の同名の項）。背の低い帯はシェルのドラッグ画像に覆われ、hover が見えないためです。宛先名は**帯が今表示している見出し**（`TabControlOperation::caption`。カスタム名 #1437 があればそれ）で、`Tab::get_name` は引きません——あちらはシェルへ表示名を問い合わせるので、`DragOver` のたびに呼ぶと到達不能な NAS を開いたタブで固まります。一覧・ツリーと同じ受け口なので、規則（禁止では出さない・右ドラッグ中は出さない・自分が書いた説明だけを外す）も共通です。

### 8.9 右クリックメニュー（#1734）

タブを右クリックすると、**押したタブ**を対象にしたメニューが出ます。中身は「新しいタブ / タブを複製 / タブを反対のペインへ移動 / 複製（#1417。単一ペイン・最後の 1 枚の移動では淡色） / タブをロック（#1395。押したタブのロックをチェックで示す）/ タブ名を変更… / タブの色 ▸（#1437。「なし」と 7 色、押したタブの場所の現在色をチェックで示す。どちらも余白では出ない）/ タブを閉じる / 他のタブを閉じる / 左のタブをすべて閉じる / 右のタブをすべて閉じる / 閉じたタブを開き直す（#1343）/ タブセットを保存… / タブセットを開く…（#1396。どちらも押したタブに依らず、余白でも出る）」で、末尾に `context_menus = ["tab"]` を書いたユーザーコマンド（#1440）が並びます。「閉じたタブを開き直す」は閉じたタブの記録（`PaneManager::closed_tabs`）が空なら淡色で、押すと**押したバーのペイン**へ開きます（[コマンド仕様](../operations/commands.md#閉じたタブを開き直す)）。

**この帯は `WM_RBUTTONDOWN` も `WM_CONTEXTMENU` も自分では扱いません。** 既定処理（`DefWindowProc`）が `WM_RBUTTONUP` から `WM_CONTEXTMENU` を生み、それを親へ転送します。帯はメインウィンドウの直接の子（`main_window_initializer`）なので、一覧・ツリー・列ヘッダーと**同じ入口**（`MainWindowActions::handle_wm_context_menu`）に `hwnd_target` = 帯で届きます。組み立ては `main_window_actions::show_tab_context_menu` です。

規約は 4 つ:

- **対象は押したタブで、アクティブタブでは代用しません。** 当たり判定は `TabControlOperation::hit_test`（= `tab_at`。8.0 の関門を通るので、スクロールで窓の外へ出ているタブは対象になりません）。決め方そのものは一覧・ツリーと共有の `context_menu_target` です
- **ペインもタブもアクティブにしません。** メニューが対象（ペイン番号と表示 index）を明示で運ぶので、開くために見えている状態を動かす理由がありません。一覧の右クリックがペインを活性化するのは、あちらの項目が「アクティブペイン」を見て動くためです
- **落とし先は `WM_COMMAND` へ流しません。** `WM_COMMAND` は id しか運べず、`tab_ops` の既存の入口はどれもアクティブタブを基準に取ります。並びも淡色化も落とし先も `main_window_actions::TAB_MENU_ITEMS` という 1 つの表から引き、押されたら `AppMessage` で押したタブごと親へ渡します
- **押したタブは同一性（`Tab::view_id`）で持ち回り、閉じた後に表示 index を引き直します**（`tab_index_of`）。メニューを開いている間はモーダルループが `AppMessage` を配送するので、その間に並びが動けば開いたときの index は別のタブを指します——#1991 の自動クローズ（`DirWatcherController::apply_fallback` → `close_gone_tab`）は監視イベントと存在確認の**非同期な結果**が起点で、利用者の入力を待ちません。押したタブが閉じていれば**何もしません**（別のタブを対象にするより取りやめるほうが正しい）
- **淡色化と「実際に閉じる対象」は同じ関数から引きます**（`tab_ops::close_range_targets`）。このメニューは `WM_INITMENUPOPUP` を通らないので、押した後に有効・無効が直る余地がありません
- **対象のタブに目印を出します**（`TabControlOperation::set_menu_target`）。メニューを開く直前に立て、閉じた直後に倒す 1 往復で、立っている間そのタブは**ポインタが離れていても hover の見た目**で描かれます（`renderer::tab_hover_alpha`）。目印は選択（`selected_index`）と同じく表示 index で持つので、`insert_tab` / `delete_tab` / `move_tab` が選択と並べて追随させます——#1991 の自動クローズはメニューを開いている間にタブを減らすため、据え置くと目印が別のタブへ移り、破壊的な項目の唯一の対象表示と実際の対象が食い違います。**対象自身が消えたときだけは隣へ寄せずに落とします**（コマンド側は `view_id` で引き直して「消えていたら何もしない」ので、寄せると何も起きない操作の対象として無関係なタブが光ります）。選択もアクティブ化もしない設計なので、これが無いと「他 / 左 / 右を閉じる」を選ぶ瞬間にどのタブを基準にしているかを示すものが画面上に 1 つも無くなります——ポインタの hover は、ポップアップがキャプチャを取った時点で届く `WM_MOUSELEAVE` で消えるためです。倒すのは選ばれずに閉じたときも同じ（`popup_host::with_state` の `act` は選択が無くても呼ばれます）。選択中のタブを押したときは見た目が変わりませんが、そちらは選択の強調そのものが目印になっています

タブの無い余白（+ ボタンやスクロールボタンの脇を含む）では「新しいタブ」「閉じたタブを開き直す」「タブセットを保存…」「タブセットを開く…」の 4 つ（`TabMenuEffect::needs_tab` が偽のもの）だけの別メニューになります。押したタブを取る項目は 1 つも出さず、ユーザーコマンドの帯も並べません（対象になるタブが無く、アクティブタブで代用すると押していない場所で外部プロセスが動きます）。掲載の絞り込みは `TabMenuEffect::needs_tab` そのもので行うため、「余白に出すかどうか」を別のフラグに持たせて食い違う余地がありません。ツリー余白（#1752）と同じ線引きです。

キーボード（`Shift+F10`）からは**今のところ届きません**。帯は `TabControlOperation::set_focus` の実装を持ちますが呼び出し元が 1 か所も無く（ホイールを `retarget_wheel` で振り替えているのも同じ理由, 8.7）、フォーカスを持てない窓はキーボード由来 `WM_CONTEXTMENU` の宛先になりません。将来フォーカスを持たせたときに黙って壊れないよう、共有の `context_menu_target` へアクティブタブを渡す形だけ揃えてあります。

---

## 9. 親ウィンドウへの通知メッセージ

`send_app_message`（`SendMessageW`）で親ウィンドウ（メインウィンドウ）へ**同期**通知します。
搬送は `WM_APP_DISPATCH` 1 本で、値は `AppMessage` のバリアントに内包されます（`WPARAM` は未使用）。

| メッセージ | ペイロード | タイミング |
| --- | --- | --- |
| `AppMessage::TabSelected` | `{ pane_index, tab_index }` | タブがクリックで選択された |
| `AppMessage::CloseTab` | `{ pane_index, tab_index }` | ×クリックまたは中クリックで閉じた |
| `AppMessage::TabReordered` | `{ pane_index, from_index, to_index }` | タブがドラッグで並べ替えられた（#901） |
| `AppMessage::TabDroppedOnPane` | `{ from_pane, tab_index, to_pane, target }` | タブが反対ペインの帯の上で離された（#1417。`target` は + なら複製、スロットならそこへの移動） |
| `AppMessage::NewTab` | `{ pane_index }` | + ボタンが押された（#679） |
| `AppMessage::TabDragHoverSwitch` | `{ pane_index, tab_index }` | ファイルドラッグがタブの上に 700ms 留まった（#1498） |
| `AppMessage::TabSplitHover` | `{ screen_pt }` | タブのドラッグ中、帯の外（一覧の上）を運ばれている（#1497）。**同期送信**で、2 ペイン化の落とし先なら親が目印を出して `1`、そうでなければ目印を消して `0` を返す（8.4.2） |
| `AppMessage::TabDroppedToSplit` | `{ from_pane, tab_index, screen_pt }` | タブが一覧の右端（2 ペイン化の落とし先）で離された（#1497。8.4.2） |
| `AppMessage::TabMenuCommand` | `{ pane_index, tab_index, action }` | 右クリックメニューで複製 / 範囲クローズ / ロック / 反対ペインへの移動・複製（#1417）/ タブ名の変更・色（#1437）が選ばれた（#1734） |
| `AppMessage::ReopenClosedTab` | `{ pane_index }` | 右クリックメニューで「閉じたタブを開き直す」が選ばれた（#1343） |

- `pane_index`: ペインのインデックス（0 = 左/単独, 1 = 右）
- `tab_index`: タブのインデックス
- `to_index`: **`from_index` を取り除いたあとの列**に対する挿入位置（`Vec::remove` → `Vec::insert` と同じ規約）

`TabMenuCommand` と `ReopenClosedTab` の送出元だけは帯ではなく `main_window_actions::show_tab_context_menu`（メニューを閉じた後）です。`ReopenClosedTab` は `NewTab` と同じく押したタブに依らずペインだけを運び、受信側は `tab_ops::reopen_closed_tab` へ流します。`tab_index` は**押したタブ**で、アクティブタブではありません。メニューの「新しいタブ」「タブを閉じる」は `NewTab` / `CloseTab` が既に同じ対象を運ぶのでそちらへ合流します（8.9）。

`NewTab` は押されたバーのペインを指定します（アクティブペインではありません）。受信側は `tab_ops::open_new_tab_in_pane` へ流し、新しいタブを開きます — `Ctrl+Insert` と同じ経路です。開く場所は設定 `window.new_tab_location`（#1261。設定ダイアログ「移動 › タブ」）に従い、既定はそのペインのカレントパス、「ホーム」設定なら `home://` です。

通知の送出は状態の借用を落としてから行います。親はこの同期通知の中でバーを読み書きする（タブ内容の差し替え・並べ替え）ためです。

`pane_index` はコントロール ID から `ctrl_id_to_pane_idx` で算出します（`TAB_CONTROL_1` → 0、`TAB_CONTROL_2` → 1）。

---

## 10. DPI スケーリング

すべての寸法定数は 96dpi 基準の論理ピクセルで定義されています。
描画・レイアウト計算時は `scale(px) = px * dpi / 96` で変換します。

DPI の更新は `set_dpi(dpi)` を呼び出すと `layout::recompute` + 再描画が行われます。帯の幅が変わったとき（`WM_SIZE`）も同じ関数で配置を作り直します — 幅はタブの圧縮量（5.1）に効くためです。

+ ボタン（#679）は `layouts` に含まれないため、`set_dpi` の再計算とは別に、使用時の導出（`new_tab_button::rect_for`）が `dpi` を受け取って追従します。

---

## 11. `TabControlOperation` トレイト（公開 API）

| メソッド | 説明 |
| --- | --- |
| `get_handle()` | ウィンドウハンドル (`HWND`) を返す。位置・サイズは `windows/pane_layout/{dual,single}.rs` がこのハンドルを `DeferWindowPos` へ渡して与える（1 バッチ配置。#1194 でコントロール側の `resize()` は廃止） |
| `set_focus()` | フォーカスを移す |
| `invalidate()` | 再描画をスケジュールする |
| `insert_tab(index, text, icon)` | 指定位置にタブを挿入する。アイコン所有権を移す |
| `delete_tab(index)` | 指定タブを削除する。アイコンを `DestroyIcon` で解放 |
| `move_tab(from, to)` | タブを移す（#901）。`to` は `from` を除いた列に対する挿入位置。選択中タブは index ではなく同一性で追随する |
| `set_item_text(index, text)` | タブのキャプションを変更する |
| `set_tab_icon(tab_index, icon)` | タブのアイコンを差し替える。旧アイコンを解放 |
| `set_tab_loading(tab_index, loading)` | タブの「読み込み中」を設定する（#679）。値が変わったときだけ再描画し、タイマーを張り直す |
| `set_tab_locked(tab_index, locked)` | タブロック（#1395）の表示状態を設定する。立っているタブは × の代わりに錠を描き、× の当たり判定を立てない |
| `set_tab_color(tab_index, color)` | タブの色帯を設定する（#1437）。値が変わったときだけ再描画する |
| `refresh_animation_setting()` | アニメーション設定を読み直してスピナーの回転を合わせ直す（#679）。読み込み状態は変えない |
| `get_current_sel()` | 選択中タブのインデックスを返す（なければ `None`） |
| `set_current_sel(index)` | 選択タブをプログラムから変更する |
| `apply_theme(theme, font)` | テーマとフォントを適用してレイアウトを再計算する |
| `set_dpi(dpi)` | DPI を更新してレイアウトを再計算する |
| `hit_test(pt)` | クライアント座標からタブインデックスを返す。判定はバー内部と同じ `tab_at`（8.0）を通すので、帯の付属物の上と窓の外は `None` |
| `set_menu_target(index)` | 右クリックメニューが対象にしているタブを立てる / 倒す（#1734、8.9）。呼ぶのは `show_tab_context_menu` だけで、開く直前に `Some`、閉じた直後に `None` を渡す 1 往復。選ばれずに閉じても倒す |
| `apply_accessible_name()` | 支援技術向けの名前を現在のロケールで載せ直す（#1667）。既定は no-op |

---

## 12. リソース管理

- タブの `HICON` は `TabControl` が所有し、不要になった時点で `DestroyIcon` を呼びます
- `Drop` 実装で `GWLP_USERDATA` をゼロクリアし、スピナー（#679）・hover フェード（#682。タブ本体と × の 2 本、タイマー ID 3 / 4）・ドラッグ端送り（#1257）・自動切替（#1498）のタイマーを止め、`RevokeDragDrop` で `IDropTarget` を外し、全アイコンを解放してから `DestroyWindow` します
- GDI オブジェクト（ブラシ・ペン・リージョン・ビットマップ）は描画関数内で生成し、使用後に `DeleteObject` / `DeleteDC` で解放します
- スピナーのタイマーは「読み込み中のタブが 1 枚も無くなった時点」で落とします。タブを閉じて最後の 1 枚が消えた場合も含みます

---

## 13. 支援技術への公開（#1222）

`WM_GETOBJECT`（`OBJID_CLIENT`）に応答し、`accessibility::bar` の共通プロバイダー経由で項目を公開します。バー自身のロールは `ROLE_SYSTEM_PAGETABLIST`。

| child id | 項目 | ロール | 既定アクション |
| --- | --- | --- | --- |
| 1..=N | 表示順のタブ | `ROLE_SYSTEM_PAGETAB` | `acc-action-switch`（切り替える） |
| N+1 | 新規タブ(+)ボタン（#679） | `ROLE_SYSTEM_PUSHBUTTON` | `acc-action-press`（押す） |
| N+2 / N+3 | 横スクロールの ◀ / ▶（#1257、溢れている間だけ） | `ROLE_SYSTEM_PUSHBUTTON` | `acc-action-press`（押す） |

- **並びは `accessible::item_actions` 1 か所から作ります。** 数え上げ（`snapshot`）・既定アクション・件数（`BarSignature::item_count`）を別々に書くと、「最後のタブを選んだつもりが + が押される」形のずれが出ます
- 窓からはみ出したタブは `STATE_SYSTEM_OFFSCREEN` として報告します。**タブの可視はクライアント矩形ではなく「クライアント矩形 ∩ 窓」で判定します**（`visible_band`）— 左へ送ってシェブロンの裏側へ回ったタブはクライアント矩形には掛かっていますが、描画は窓でクリップされるので見えていません。タブ幅圧縮（5.1）が効いている間ははみ出しが起きないため、実際に報告されるのは横スクロール（5.3）へ切り替わったときだけで、**送るたびに出入りします**。+ ボタンとシェブロンは窓の外に居るので、そちらの可視はクライアント矩形で見ます
- 端に着いたシェブロンは `STATE_SYSTEM_UNAVAILABLE`。押しても動かないことを、見た目（淡色）と同じだけ支援技術にも伝えます
- 色分け（#1437）されたタブの名前は `"{キャプション}, {色名}"`（`accessible::tab_display_name`）。変化検知の digest はキャプションと色を畳む（`tab_digest_key`）ので、色だけを変えても `EVENT_OBJECT_REORDER` が出て支援技術が名前を読み直します
- タブは項目単位のキーボードフォーカスを持たないため、**選択中のタブ＝フォーカス位置**として扱います（Explorer のタブと同じ）
- 変化の通知は毎メッセージ後に現在値を導出し、前回値と比べて `NotifyWinEvent` を送ります。`BarSignature::states` は**報告する値そのもの**（各タブの可視とシェブロンの可否, `item_states`）を畳んだものなので、ただのリサイズや幅圧縮では流れず、見え方が実際に変わったときだけ通知が出ます
