# タブコントロール仕様 (TabControl)

## 1. 概要

`TabControl` は Win32 カスタムコントロールとして自前実装したタブバーです。
OS 標準の `SysTabControl32` は使用せず、GDI で全描画します。

- **ウィンドウクラス名:** `NextfilerTabBar`
- **ウィンドウスタイル:** `WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN`
- **実装ファイル:** `src/presentation/components/tab_control.rs` と同名サブディレクトリ
  - `tab_control.rs` … ウィンドウ生成・`wnd_proc` のディスパッチ・`TabControlOperation` 実装
  - `tab_control/state.rs` … `TabItem` / `TabLayout` / `TabDrag` / `TabState`
  - `tab_control/layout.rs` … タブ矩形の計算とタブ幅圧縮（#1255）。幅の決め方は純関数
  - `tab_control/renderer.rs` … `WM_PAINT` 処理と全描画
  - `tab_control/event_handler.rs` … マウス系メッセージのハンドラ
  - `tab_control/drag.rs` … ドラッグ並べ替え（#901）の幾何と index 追随（純関数）
  - `tab_control/new_tab_button.rs` … 新規タブ(+)ボタン（#679）の配置（純関数）
  - `tab_control/spinner.rs` … 読み込み中スピナー（#679）の幾何とアニメーション可否
  - `tab_control/accessible.rs` … 支援技術への項目公開（#1222）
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
| `TAB_NEW_BUTTON_SIZE` | 24 | 新規タブ(+)ボタンの一辺（正方形） |
| `TAB_NEW_BUTTON_GAP` | 2 | 末尾タブ右端〜+ボタン左端の間隔 |
| `TAB_NEW_BUTTON_MARGIN` | 4 | +ボタン右端〜帯の右端の余白（クランプ位置） |
| `TAB_NEW_BUTTON_GLYPH_SIZE` | 16 | +ボタン内のグリフキャンバス寸法 |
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

アイコンの所有権は `TabControl` が保持します。タブ削除時・アイコン差し替え時・`Drop` 時に `DestroyIcon` が呼ばれます。

`loading` は index ではなく**項目**に持たせます。タブの増減・並べ替え（#901）で `items` ごと動くため、追随の規則を別途書かずに済みます。

---

## 4. 状態管理

`TabState` が `GWLP_USERDATA` に生ポインタとして格納され、`wnd_proc` から参照されます。

| フィールド | 型 | 説明 |
| --- | --- | --- |
| `items` | `Vec<TabItem>` | タブアイテムの一覧 |
| `layouts` | `Vec<TabLayout>` | 各タブの矩形（`layout::recompute` で再計算） |
| `selected_index` | `Option<usize>` | 選択中タブのインデックス |
| `hovered_tab_index` | `Option<usize>` | ホバー中タブのインデックス |
| `hovered_close_index` | `Option<usize>` | ホバー中クローズボタンのタブインデックス |
| `pressed_tab_index` | `Option<usize>` | マウス押下中のタブインデックス |
| `press_origin` | `Option<POINT>` | 左ボタンを押した位置（#901）。ドラッグ開始のしきい値判定にだけ使う |
| `drag` | `Option<TabDrag>` | 進行中のドラッグ並べ替え（#901） |
| `client_width` | `i32` | 帯の幅（#679）。`WM_SIZE` で更新し、タブ幅圧縮（#1255）と + ボタンの位置に使う |
| `hovered_new_tab` | `bool` | + ボタン上にカーソルがあるか（#679） |
| `pressed_new_tab` | `bool` | + ボタンを押下中か（#679） |
| `spinner_phase` | `u32` | スピナーのコマ番号（#679）。`WM_TIMER` ごとに 1 増える |
| `spinner_timer` | `bool` | スピナー用 `SetTimer` を張っているか（#679） |
| `font` | `HFONT` | テキスト描画フォント |
| `dpi` | `u32` | 現在の DPI（デフォルト 96） |
| `colors` | `TabColors` | 描画カラーセット |
| `tracking_mouse` | `bool` | `TrackMouseEvent` 登録済みフラグ |
| `last_a11y` | `BarSignature` | 最後に支援技術へ WinEvent を送ったときの状態（#1222） |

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
- **最小幅でも収まらない枚数**（96dpi・帯 800px でおよそ 13 枚以上）では `cap` は下限で止まり、タブ列は帯からはみ出したままになります。はみ出したタブは配置だけあって見えず（#1222 は `OFFSCREEN` として報告）、+ ボタンは右端へクランプされます。横スクロール／オーバーフローメニューは別 Issue です

圧縮量は状態として持たず毎回導出するので、帯を広げれば自然幅へ戻ります。

### 5.2 新規タブ(+)ボタンの配置（#679）

+ ボタンは `layouts` には入らず、`new_tab_button::rect_for(layouts, client_width, dpi)` が使用時に導出します。

```text
[ タブ1 ][ タブ2 ][ タブ3 ] gap [ + ] … margin … │帯の右端
```

- 既定位置は末尾タブの右端 + `TAB_NEW_BUTTON_GAP`
- 帯からはみ出す場合は **右端（`client_width - TAB_NEW_BUTTON_MARGIN`）へクランプ**する
- `reserved_width(dpi) = GAP + SIZE + MARGIN`（DPI スケール後の和）がボタンの占有幅で、タブ幅圧縮（5.1）はこれを差し引いた残りへタブを収めます。クランプが効き始める境界そのものなので、**同じ定数から同じ順序で**導きます（別々に組み立てると DPI スケールの端数でずれ、圧縮したのにクランプが起きます）

圧縮が下限（最小幅）で止まる枚数では帯を超えたタブが残り、そのぶんは配置だけあって見えません。末尾タブへ素直に続けると + ごと画面外へ出て押せなくなるため、末尾タブへ重なることを許してでも帯の内側へ留めます。重なった位置では**描画・ヒットテストとも + が優先**されます（描画順もタブの後）。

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
| `high_contrast` | `high_contrast` | HC 配色か（角丸とホバー塗りを落とす） |

定義場所: `src/presentation/theme.rs`（トークンの実値は [テーマ仕様](theme.md)）

---

## 8. マウス操作とイベント

### 8.1 タブ選択（左クリック）

`WM_LBUTTONDOWN` で押下タブを記録し、`WM_LBUTTONUP` で同一タブ上でリリースされた場合に選択を確定します。

- クローズボタン上でなければ → タブ選択（`AppMessage::TabSelected` を親に送信）
- クローズボタン上であれば → タブを閉じる（`AppMessage::CloseTab` を親に送信）

`SetCapture` / `ReleaseCapture` でドラッグアウト時のリリース漏れを防ぎます。

押下・ドラッグの状態は `ReleaseCapture` より**先に**回収します。解放は `WM_CAPTURECHANGED` を同期で呼び、そのハンドラは（奪われた場合と区別が付かないため）押下ごと中止として捨てるからです。

### 8.2 タブを閉じる（中クリック）

`WM_MBUTTONUP` でカーソル下のタブに `AppMessage::CloseTab` を送信します。ただし + ボタンの上では何も閉じません（重なった位置で見えていないタブを閉じてしまうため。判定は `close_target`）。

### 8.3 ホバー

`WM_MOUSEMOVE` でホバー中タブ・クローズボタン・+ ボタンを特定し、変化があれば再描画します。
ウィンドウ外への移動を検知するため `TrackMouseEvent(TME_LEAVE)` を登録し、`WM_MOUSELEAVE` でホバー状態をリセットします。

+ ボタンはタブへ重なりうるため**先に**判定し、その上ではタブのホバーを立てません（重なった位置で二重に光るのを防ぐ）。

### 8.4 タブのドラッグ並べ替え（#901）

タブ上で左ボタンを押したまま `SM_CXDRAG` / `SM_CYDRAG` を超えて動かすとドラッグが始まります（`DragDetect` は使いません。内部で独自のメッセージループを回し、このバーのキャプチャと描画に割り込むため）。

- 落とし先は `drag::drop_index`（各スロット中心との距離が最小のもの）。「相手の中心を追い越したら入れ替え」だと、幅が違うときに端のスロットへ届きません
- バーは並べ替えを**自分では行わず**、落とし先を `AppMessage::TabReordered` で親へ渡します。順序の実体は `Pane::tabs` にあり、親がモデルとバーの両方を `move_tab` で一度に入れ替えます
- `WM_CAPTURECHANGED`（キャプチャを奪われた）では、ドラッグだけでなく**押下ごと**中止します。ドラッグだけ捨てて押下を残すと、ポインタが戻ったときに再開でき、そのまま `WM_LBUTTONUP` が届けば中止したはずのタブを選択／クローズしてしまいます

### 8.5 新規タブ（+ ボタン, #679）

`WM_LBUTTONDOWN` が + ボタン上なら `pressed_new_tab` を立て、**タブは掴みません**（ドラッグの開始点にしない）。`WM_LBUTTONUP` が同じボタンの上なら `AppMessage::NewTab` を親へ送ります。ボタンから外れた位置で離した場合・キャプチャを奪われた場合は、押下を畳んで発火しません。

---

## 9. 親ウィンドウへの通知メッセージ

`send_app_message`（`SendMessageW`）で親ウィンドウ（メインウィンドウ）へ**同期**通知します。
搬送は `WM_APP_DISPATCH` 1 本で、値は `AppMessage` のバリアントに内包されます（`WPARAM` は未使用）。

| メッセージ | ペイロード | タイミング |
| --- | --- | --- |
| `AppMessage::TabSelected` | `{ pane_index, tab_index }` | タブがクリックで選択された |
| `AppMessage::CloseTab` | `{ pane_index, tab_index }` | ×クリックまたは中クリックで閉じた |
| `AppMessage::TabReordered` | `{ pane_index, from_index, to_index }` | タブがドラッグで並べ替えられた（#901） |
| `AppMessage::NewTab` | `{ pane_index }` | + ボタンが押された（#679） |

- `pane_index`: ペインのインデックス（0 = 左/単独, 1 = 右）
- `tab_index`: タブのインデックス
- `to_index`: **`from_index` を取り除いたあとの列**に対する挿入位置（`Vec::remove` → `Vec::insert` と同じ規約）

`NewTab` は押されたバーのペインを指定します（アクティブペインではありません）。受信側は `tab_ops::open_new_tab_in_pane` へ流し、新しいタブを開きます — `Ctrl+Insert` と同じ経路です。開く場所は設定 `window.new_tab_location`（#1261）に従い、既定はそのペインのカレントパス、「ホーム」設定なら `home://` です。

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
| `refresh_animation_setting()` | アニメーション設定を読み直してスピナーの回転を合わせ直す（#679）。読み込み状態は変えない |
| `get_current_sel()` | 選択中タブのインデックスを返す（なければ `None`） |
| `set_current_sel(index)` | 選択タブをプログラムから変更する |
| `apply_theme(theme, font)` | テーマとフォントを適用してレイアウトを再計算する |
| `set_dpi(dpi)` | DPI を更新してレイアウトを再計算する |
| `hit_test(pt)` | クライアント座標からタブインデックスを返す |

---

## 12. リソース管理

- タブの `HICON` は `TabControl` が所有し、不要になった時点で `DestroyIcon` を呼びます
- `Drop` 実装で `GWLP_USERDATA` をゼロクリアし、スピナーのタイマーを `KillTimer` し、全アイコンを解放してから `DestroyWindow` します
- GDI オブジェクト（ブラシ・ペン・リージョン・ビットマップ）は描画関数内で生成し、使用後に `DeleteObject` / `DeleteDC` で解放します
- スピナーのタイマーは「読み込み中のタブが 1 枚も無くなった時点」で落とします。タブを閉じて最後の 1 枚が消えた場合も含みます

---

## 13. 支援技術への公開（#1222）

`WM_GETOBJECT`（`OBJID_CLIENT`）に応答し、`accessibility::bar` の共通プロバイダ経由で項目を公開します。バー自身のロールは `ROLE_SYSTEM_PAGETABLIST`。

| child id | 項目 | ロール | 既定アクション |
| --- | --- | --- | --- |
| 1..=N | 表示順のタブ | `ROLE_SYSTEM_PAGETAB` | `acc-action-switch`（切り替える） |
| N+1 | 新規タブ(+)ボタン（#679） | `ROLE_SYSTEM_PUSHBUTTON` | `acc-action-press`（押す） |

- 帯からはみ出したタブは `STATE_SYSTEM_OFFSCREEN` として報告します（矩形の有無ではなく帯との重なりで判定）。タブ幅圧縮（5.1）が効いている間ははみ出しが起きないため、実際に報告されるのは圧縮が下限で止まる枚数のときだけです。+ ボタンは右端へクランプされるため、原則はみ出しません
- タブは項目単位のキーボードフォーカスを持たないため、**選択中のタブ＝フォーカス位置**として扱います（Explorer のタブと同じ）
- 変化の通知は毎メッセージ後に現在値を導出し、前回値と比べて `NotifyWinEvent` を送ります
